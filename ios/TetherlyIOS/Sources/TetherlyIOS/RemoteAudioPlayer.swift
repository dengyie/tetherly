// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import Foundation
import TetherlyIOSCore

/// Streams decoded remote desktop PCM audio packets into `AVAudioEngine` + `AVAudioPlayerNode`
/// with dynamic sample-rate/channel reconfiguration, jitter-capped buffer queueing, and audio-session lifecycle handling.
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

    public init() {}

    deinit {
        core.teardown()
    }

    public func start() {
        guard core.beginStart() else { return }
        core.setMuted(isMuted)
        configureAudioSession(active: true)
        core.installObservers()
        isPlaying = true

        let coreRef = core
        audioQueue.async {
            coreRef.runLoop()
        }
    }

    public func stop() {
        core.teardown()
        configureAudioSession(active: false)
        isPlaying = false
    }

    public func toggleMute() {
        isMuted.toggle()
    }

    private func configureAudioSession(active: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            if active {
                try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
                try session.setActive(true)
            } else {
                try session.setActive(false, options: .notifyOthersOnDeactivation)
            }
        } catch {
            // Audio playback is best-effort; video stream continues unaffected if audio route is unavailable.
        }
    }

    private final class PlaybackCore: @unchecked Sendable {
        private static let maxPendingBuffers = 6

        private let stateLock = NSLock()
        private var running = false
        private var pendingBuffers = 0
        private var muted = false

        private let engineLock = NSLock()
        private var engine: AVAudioEngine?
        private var playerNode: AVAudioPlayerNode?
        private var audioFormat: AVAudioFormat?
        private var currentSampleRate: UInt32 = 0
        private var currentChannels: UInt8 = 0

        private let observerLock = NSLock()
        private var interruptionObserver: NSObjectProtocol?
        private var routeObserver: NSObjectProtocol?

        func beginStart() -> Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            if running {
                return false
            }
            running = true
            pendingBuffers = 0
            return true
        }

        var isRunning: Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return running
        }

        func setMuted(_ isMuted: Bool) {
            stateLock.lock()
            muted = isMuted
            stateLock.unlock()

            engineLock.lock()
            playerNode?.volume = isMuted ? 0.0 : 1.0
            engineLock.unlock()
        }

        func runLoop() {
            var lastGen: UInt64 = 0
            while isRunning {
                guard let pkt = TetherlyBridge.pollAudioPacket(afterGen: lastGen, timeoutMs: 45) else {
                    continue
                }
                lastGen = pkt.generation
                enqueuePacket(pkt)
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
            ) { [weak self] _ in
                self?.handleRouteChange()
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
            stateLock.lock()
            running = false
            pendingBuffers = 0
            stateLock.unlock()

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
            teardownEngineLocked()
            engineLock.unlock()
        }

        private func enqueuePacket(_ pkt: AudioPackedPacket) {
            stateLock.lock()
            let active = running
            let pending = pendingBuffers
            let currentMuted = muted
            stateLock.unlock()

            guard active, pending < Self.maxPendingBuffers else { return }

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

            guard isRunning else { return }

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
            let canSchedule = running && pendingBuffers < Self.maxPendingBuffers
            if canSchedule {
                pendingBuffers += 1
            }
            stateLock.unlock()

            guard canSchedule else { return }

            activePlayer.scheduleBuffer(pcmBuffer) { [weak self] in
                self?.decrementPending()
            }
        }

        private func decrementPending() {
            stateLock.lock()
            if pendingBuffers > 0 {
                pendingBuffers -= 1
            }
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
                newPlayer.play()
            } catch {
                newEngine.stop()
                newEngine.detach(newPlayer)
                return false
            }

            engine = newEngine
            playerNode = newPlayer
            audioFormat = format
            currentSampleRate = sampleRate
            currentChannels = channels
            return true
        }

        private func teardownEngineLocked() {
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

        private func handleRouteChange() {
            guard isRunning else { return }
            resumeEngineIfNeeded()
        }

        private func resumeEngineIfNeeded() {
            engineLock.lock()
            defer { engineLock.unlock() }
            guard isRunning, let activeEngine = engine, let activePlayer = playerNode else {
                return
            }
            if !activeEngine.isRunning {
                try? activeEngine.start()
            }
            if !activePlayer.isPlaying {
                activePlayer.play()
            }
        }
    }
}
