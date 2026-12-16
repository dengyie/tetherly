// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import Foundation
import TetherlyIOSCore

/// Coordinates shared `AVAudioSession` activation across `RemoteAudioPlayer` and
/// `MirrorBackgroundKeepalive` so stopping one consumer never breaks another active consumer.
internal enum TetherlyAudioSessionCoordinator {
    static let remoteDesktopClientID = "remote-desktop-audio"
    private static let lock = NSLock()
    private static var activeClients = Set<String>()

    static func activate(client: String) {
        lock.lock()
        activeClients.insert(client)
        lock.unlock()

        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try session.setActive(true)
        } catch {
            // Audio playback/keepalive is best-effort; video stream continues unaffected if unavailable.
        }
    }

    static func deactivate(client: String) {
        lock.lock()
        activeClients.remove(client)
        let shouldDeactivate = activeClients.isEmpty
        lock.unlock()

        guard shouldDeactivate else { return }
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}

/// Streams decoded remote desktop PCM audio packets into `AVAudioEngine` + `AVAudioPlayerNode`
/// with dynamic sample-rate/channel reconfiguration, generation-gated jitter buffer queueing,
/// mute short-circuiting, and audio-session lifecycle handling.
@MainActor
public final class RemoteAudioPlayer: ObservableObject {
    @Published public var isMuted: Bool = false {
        didSet {
            core.setMuted(isMuted)
        }
    }
    @Published public private(set) var isPlaying: Bool = false

    private let audioQueue = DispatchQueue(
        label: "app.tetherly.ios.audio-playback",
        qos: .userInteractive
    )
    private let core = PlaybackCore()
    private var activeSessionNonce: UInt64 = 0

    public init() {}

    deinit {
        core.teardown()
        TetherlyAudioSessionCoordinator.deactivate(client: TetherlyAudioSessionCoordinator.remoteDesktopClientID)
    }

    public func start() {
        ensureStarted(sessionNonce: activeSessionNonce)
    }

    public func ensureStarted(sessionNonce: UInt64) {
        if core.isRunning {
            guard activeSessionNonce != sessionNonce else { return }
            stop()
        }

        activeSessionNonce = sessionNonce
        guard let runToken = core.beginStart() else { return }
        core.setMuted(isMuted)
        TetherlyAudioSessionCoordinator.activate(client: TetherlyAudioSessionCoordinator.remoteDesktopClientID)
        core.installObservers()
        isPlaying = true

        let coreRef = core
        audioQueue.async {
            coreRef.runLoop(runToken: runToken)
        }
    }

    public func stop() {
        core.teardown()
        TetherlyAudioSessionCoordinator.deactivate(client: TetherlyAudioSessionCoordinator.remoteDesktopClientID)
        isPlaying = false
    }

    public func toggleMute() {
        isMuted.toggle()
    }

    private final class PlaybackCore: @unchecked Sendable {
        // Lock hierarchy: always acquire `engineLock` before `stateLock` (never reverse).
        private let stateLock = NSLock()
        private var gate = AudioBufferGate(maxPendingBuffers: 6)
        private var runToken: UInt64 = 0

        private let engineLock = NSLock()
        private var engine: AVAudioEngine?
        private var playerNode: AVAudioPlayerNode?
        private var audioFormat: AVAudioFormat?
        private var currentSampleRate: UInt32 = 0
        private var currentChannels: UInt8 = 0

        private let observerLock = NSLock()
        private var interruptionObserver: NSObjectProtocol?
        private var routeObserver: NSObjectProtocol?

        func beginStart() -> UInt64? {
            stateLock.lock()
            defer { stateLock.unlock() }
            guard gate.beginStart() else { return nil }
            runToken &+= 1
            return runToken
        }

        var isRunning: Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return gate.isRunning
        }

        private func isRunning(token expectedToken: UInt64) -> Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return gate.isRunning && runToken == expectedToken
        }

        func setMuted(_ isMuted: Bool) {
            stateLock.lock()
            gate.setMuted(isMuted)
            stateLock.unlock()

            engineLock.lock()
            playerNode?.volume = isMuted ? 0.0 : 1.0
            if isMuted {
                playerNode?.stop()
                stateLock.lock()
                gate.advanceEngineGeneration()
                stateLock.unlock()
            } else if isRunning {
                if let activeEngine = engine, !activeEngine.isRunning {
                    try? activeEngine.start()
                }
                if let activePlayer = playerNode, !activePlayer.isPlaying {
                    activePlayer.play()
                }
            }
            engineLock.unlock()
        }

        func runLoop(runToken expectedToken: UInt64) {
            var lastGen: UInt64 = 0
            while isRunning(token: expectedToken) {
                guard let pkt = TetherlyBridge.pollAudioPacket(afterGen: lastGen, timeoutMs: 45) else {
                    continue
                }
                guard isRunning(token: expectedToken) else { break }
                lastGen = pkt.generation
                enqueuePacket(pkt, runToken: expectedToken)
            }
        }

        func installObservers() {
            let center = NotificationCenter.default
            let intObs = center.addObserver(
                forName: AVAudioSession.interruptionNotification,
                object: nil,
                queue: nil
            ) { [weak self] notification in
                let typeRaw = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
                let optRaw = notification.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt
                self?.handleInterruption(typeRaw: typeRaw, optionsRaw: optRaw)
            }
            let routeObs = center.addObserver(
                forName: AVAudioSession.routeChangeNotification,
                object: nil,
                queue: nil
            ) { [weak self] notification in
                let reasonRaw = notification.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
                self?.handleRouteChange(reasonRaw: reasonRaw)
            }

            observerLock.lock()
            let oldInt = interruptionObserver
            let oldRoute = routeObserver
            interruptionObserver = intObs
            routeObserver = routeObs
            observerLock.unlock()

            if let oldInt { center.removeObserver(oldInt) }
            if let oldRoute { center.removeObserver(oldRoute) }
        }

        func teardown() {
            observerLock.lock()
            let intObs = interruptionObserver
            let routeObs = routeObserver
            interruptionObserver = nil
            routeObserver = nil
            observerLock.unlock()

            let center = NotificationCenter.default
            if let intObs { center.removeObserver(intObs) }
            if let routeObs { center.removeObserver(routeObs) }

            engineLock.lock()
            stateLock.lock()
            gate.stop()
            runToken &+= 1
            stateLock.unlock()
            teardownEngineLocked()
            engineLock.unlock()
        }

        private func enqueuePacket(_ pkt: AudioPackedPacket, runToken expectedToken: UInt64) {
            stateLock.lock()
            let shouldDecode = gate.canDecodePacket && runToken == expectedToken
            stateLock.unlock()

            // Short-circuit immediately when muted, stopped, or jitter queue is full.
            guard shouldDecode else { return }

            let channels = Int(pkt.channels)
            let channelFloats = PCMConverter.s16leToFloat32NonInterleaved(
                pcm: pkt.pcmData,
                channels: channels
            )
            guard let firstChannel = channelFloats.first, !firstChannel.isEmpty else {
                return
            }

            let frameCount = AVAudioFrameCount(firstChannel.count)

            engineLock.lock()
            defer { engineLock.unlock() }

            guard isRunning(token: expectedToken) else { return }

            stateLock.lock()
            let currentMuted = gate.isMuted
            stateLock.unlock()
            guard !currentMuted else { return }

            if engine == nil || currentSampleRate != pkt.sampleRate || currentChannels != pkt.channels {
                guard configureEngineLocked(
                    sampleRate: pkt.sampleRate,
                    channels: pkt.channels,
                    muted: currentMuted
                ) else {
                    return
                }
            }

            guard let activeEngine = engine,
                  let activePlayer = playerNode,
                  let format = audioFormat else {
                return
            }

            if !activeEngine.isRunning {
                do {
                    try activeEngine.start()
                } catch {
                    teardownEngineLocked()
                    return
                }
            }
            if !activePlayer.isPlaying {
                activePlayer.play()
            }

            guard let pcmBuffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frameCount),
                  let floatChannelData = pcmBuffer.floatChannelData else {
                return
            }
            pcmBuffer.frameLength = frameCount

            let sampleCount = Int(frameCount)
            for ch in 0..<min(channels, Int(format.channelCount)) {
                let dst = floatChannelData[ch]
                channelFloats[ch].withUnsafeBufferPointer { srcBuf in
                    if let src = srcBuf.baseAddress {
                        dst.update(from: src, count: sampleCount)
                    }
                }
            }

            stateLock.lock()
            let reservedToken = (runToken == expectedToken) ? gate.tryReserveScheduleToken() : nil
            stateLock.unlock()

            guard let genToken = reservedToken else { return }

            activePlayer.scheduleBuffer(pcmBuffer) { [weak self] in
                self?.completeScheduledBuffer(token: genToken)
            }
        }

        private func completeScheduledBuffer(token: UInt64) {
            stateLock.lock()
            gate.completeScheduledBuffer(token: token)
            stateLock.unlock()
        }

        private func configureEngineLocked(
            sampleRate: UInt32,
            channels: UInt8,
            muted: Bool
        ) -> Bool {
            teardownEngineLocked()

            guard let format = AVAudioFormat(
                standardFormatWithSampleRate: Double(sampleRate),
                channels: AVAudioChannelCount(channels)
            ) else {
                return false
            }

            let newEngine = AVAudioEngine()
            let newPlayer = AVAudioPlayerNode()
            newEngine.attach(newPlayer)
            newEngine.connect(newPlayer, to: newEngine.mainMixerNode, format: format)
            newPlayer.volume = muted ? 0.0 : 1.0

            do {
                try newEngine.start()
                if !muted {
                    newPlayer.play()
                }
            } catch {
                newEngine.stop()
                newEngine.detach(newPlayer)
                return false
            }

            stateLock.lock()
            gate.advanceEngineGeneration()
            stateLock.unlock()

            engine = newEngine
            playerNode = newPlayer
            audioFormat = format
            currentSampleRate = sampleRate
            currentChannels = channels
            return true
        }

        private func teardownEngineLocked() {
            stateLock.lock()
            gate.advanceEngineGeneration()
            stateLock.unlock()

            if let player = playerNode {
                player.stop()
                engine?.detach(player)
            }
            engine?.stop()
            playerNode = nil
            engine = nil
            audioFormat = nil
            currentSampleRate = 0
            currentChannels = 0
        }

        private func handleInterruption(typeRaw: UInt?, optionsRaw: UInt?) {
            guard isRunning,
                  let typeRaw,
                  let type = AVAudioSession.InterruptionType(rawValue: typeRaw) else {
                return
            }

            switch type {
            case .began:
                engineLock.lock()
                playerNode?.pause()
                engine?.pause()
                engineLock.unlock()
            case .ended:
                let shouldResume = optionsRaw.map {
                    AVAudioSession.InterruptionOptions(rawValue: $0).contains(.shouldResume)
                } ?? false
                if shouldResume {
                    try? AVAudioSession.sharedInstance().setActive(true)
                    resumeEngineIfNeeded()
                }
            @unknown default:
                break
            }
        }

        private func handleRouteChange(reasonRaw: UInt?) {
            guard isRunning else { return }
            let reason = reasonRaw.flatMap { AVAudioSession.RouteChangeReason(rawValue: $0) }
            switch reason {
            case .oldDeviceUnavailable, .newDeviceAvailable, .override:
                // Rebuild AVAudioEngine cleanly on next packet so hardware output route changes take effect.
                engineLock.lock()
                teardownEngineLocked()
                engineLock.unlock()
            default:
                resumeEngineIfNeeded()
            }
        }

        private func resumeEngineIfNeeded() {
            engineLock.lock()
            defer { engineLock.unlock() }
            guard isRunning, let activeEngine = engine, let activePlayer = playerNode else {
                return
            }
            stateLock.lock()
            let currentMuted = gate.isMuted
            stateLock.unlock()

            if !activeEngine.isRunning {
                try? activeEngine.start()
            }
            if !currentMuted && !activePlayer.isPlaying {
                activePlayer.play()
            }
        }
    }
}
