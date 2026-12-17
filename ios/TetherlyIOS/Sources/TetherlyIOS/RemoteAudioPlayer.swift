// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import Foundation
import TetherlyIOSCore

/// Coordinates shared `AVAudioSession` activation across `RemoteAudioPlayer` and
/// `MirrorBackgroundKeepalive` via a serialized queue so stopping one consumer never
/// breaks another active consumer and session IPC never runs under consumer locks.
internal enum TetherlyAudioSessionCoordinator {
    static let remoteDesktopClientID = "remote-desktop-audio"
    static let locateAlertClientID = "locate-alert"

    private final class CoordinatorState {
        var clientPlaybackRequirements: [String: Bool] = [:]
    }

    private static let queue = DispatchQueue(
        label: "app.tetherly.ios.audio-session",
        qos: .userInitiated
    )
    private static let state = CoordinatorState()

    static func activate(
        client: String,
        requiresPlayback: Bool = true,
        completion: (@Sendable () -> Void)? = nil
    ) {
        queue.async {
            state.clientPlaybackRequirements[client] = requiresPlayback
            configureAndActivateSession(requiresPlayback: state.clientPlaybackRequirements.values.contains(true))
            completion?()
        }
    }

    static func reactivateIfNeeded(client: String, completion: (@Sendable () -> Void)? = nil) {
        queue.async {
            guard state.clientPlaybackRequirements[client] != nil else { return }
            configureAndActivateSession(requiresPlayback: state.clientPlaybackRequirements.values.contains(true))
            completion?()
        }
    }

    static func deactivate(client: String) {
        queue.async {
            state.clientPlaybackRequirements.removeValue(forKey: client)
            if state.clientPlaybackRequirements.isEmpty {
                try? AVAudioSession.sharedInstance().setActive(
                    false,
                    options: .notifyOthersOnDeactivation
                )
            } else {
                configureAndActivateSession(requiresPlayback: state.clientPlaybackRequirements.values.contains(true))
            }
        }
    }

    private static func configureAndActivateSession(requiresPlayback: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            let category: AVAudioSession.Category = requiresPlayback ? .playback : .ambient
            try session.setCategory(category, mode: .default, options: [.mixWithOthers])
            try session.setActive(true)
        } catch {
            // Audio playback/keepalive is best-effort; video stream continues unaffected if unavailable.
        }
    }
}

/// Streams decoded remote desktop PCM audio packets into `AVAudioEngine` + `AVAudioPlayerNode`
/// with dynamic sample-rate/channel reconfiguration, generation-gated jitter buffer queueing,
/// mute & volume control, and resilient audio-session lifecycle recovery.
@MainActor
public final class RemoteAudioPlayer: ObservableObject {
    @Published public var isMuted: Bool = false {
        didSet {
            core.setMuted(isMuted)
        }
    }
    @Published public var volume: Float = 1.0 {
        didSet {
            let clamped = RemoteDesktopSettingsNormalizer.clampVolume(volume)
            if clamped != volume {
                volume = clamped
            }
            core.setVolume(clamped)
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
        core.setVolume(volume)
        core.installObservers()
        isPlaying = true

        let coreRef = core
        let queueRef = audioQueue
        TetherlyAudioSessionCoordinator.activate(client: TetherlyAudioSessionCoordinator.remoteDesktopClientID) {
            queueRef.async {
                coreRef.runLoop(runToken: runToken)
            }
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
        private var volume: Float = 1.0

        private let engineLock = NSLock()
        private var engine: AVAudioEngine?
        private var playerNode: AVAudioPlayerNode?
        private var audioFormat: AVAudioFormat?
        private var currentSampleRate: UInt32 = 0
        private var currentChannels: UInt8 = 0

        private let recoveryQueue = DispatchQueue(
            label: "app.tetherly.ios.audio-recovery",
            qos: .userInitiated
        )
        private let observerLock = NSLock()
        private var observers: [NSObjectProtocol] = []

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
            let targetVolume = isMuted ? Float(0.0) : volume
            let interrupted = gate.isInterrupted
            let active = gate.isRunning
            stateLock.unlock()

            engineLock.lock()
            playerNode?.volume = targetVolume
            if isMuted {
                playerNode?.stop()
                stateLock.lock()
                gate.advanceEngineGeneration()
                stateLock.unlock()
            } else if active && !interrupted {
                if let activeEngine = engine, !activeEngine.isRunning {
                    try? activeEngine.start()
                }
                if let activePlayer = playerNode, !activePlayer.isPlaying {
                    activePlayer.play()
                }
            }
            engineLock.unlock()
        }

        func setVolume(_ rawVolume: Float) {
            let clamped = RemoteDesktopSettingsNormalizer.clampVolume(rawVolume)
            stateLock.lock()
            volume = clamped
            let targetVolume = gate.isMuted ? Float(0.0) : clamped
            stateLock.unlock()

            engineLock.lock()
            playerNode?.volume = targetVolume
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
                self?.handleInterruptionNotification(typeRaw: typeRaw)
            }
            let routeObs = center.addObserver(
                forName: AVAudioSession.routeChangeNotification,
                object: nil,
                queue: nil
            ) { [weak self] notification in
                let reasonRaw = notification.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
                self?.recoveryQueue.async {
                    self?.handleRouteChange(reasonRaw: reasonRaw)
                }
            }
            let cfgObs = center.addObserver(
                forName: .AVAudioEngineConfigurationChange,
                object: nil,
                queue: nil
            ) { [weak self] notification in
                let sourceEngine = notification.object as? AVAudioEngine
                self?.recoveryQueue.async {
                    self?.handleEngineConfigurationChange(sourceEngine: sourceEngine)
                }
            }
            let resetObs = center.addObserver(
                forName: AVAudioSession.mediaServicesWereResetNotification,
                object: nil,
                queue: nil
            ) { [weak self] _ in
                self?.handleMediaServicesResetNotification()
            }

            observerLock.lock()
            let oldObservers = observers
            observers = [intObs, routeObs, cfgObs, resetObs]
            observerLock.unlock()

            for old in oldObservers {
                center.removeObserver(old)
            }
        }

        func teardown() {
            observerLock.lock()
            let oldObservers = observers
            observers.removeAll()
            observerLock.unlock()

            let center = NotificationCenter.default
            for old in oldObservers {
                center.removeObserver(old)
            }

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

            // Short-circuit immediately when muted, interrupted, stopped, or jitter queue is full.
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
            let currentInterrupted = gate.isInterrupted
            let activeVolume = volume
            stateLock.unlock()
            guard !currentMuted, !currentInterrupted else { return }

            if engine == nil || currentSampleRate != pkt.sampleRate || currentChannels != pkt.channels {
                guard configureEngineLocked(
                    sampleRate: pkt.sampleRate,
                    channels: pkt.channels,
                    muted: currentMuted,
                    volume: activeVolume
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
            muted: Bool,
            volume: Float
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
            newPlayer.volume = muted ? 0.0 : volume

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

        private func handleInterruptionNotification(typeRaw: UInt?) {
            guard isRunning,
                  let typeRaw,
                  let type = AVAudioSession.InterruptionType(rawValue: typeRaw) else {
                return
            }

            switch type {
            case .began:
                stateLock.lock()
                gate.beginInterruption()
                stateLock.unlock()
                recoveryQueue.async { [weak self] in
                    guard let self else { return }
                    self.engineLock.lock()
                    self.playerNode?.pause()
                    self.engine?.pause()
                    self.engineLock.unlock()
                }

            case .ended:
                recoveryQueue.async { [weak self] in
                    guard let self, self.isRunning else { return }
                    TetherlyAudioSessionCoordinator.reactivateIfNeeded(
                        client: TetherlyAudioSessionCoordinator.remoteDesktopClientID
                    ) { [weak self] in
                        guard let self, self.isRunning else { return }
                        self.stateLock.lock()
                        self.gate.endInterruption()
                        self.stateLock.unlock()
                        self.resumeEngineOrTeardownOnFailure()
                    }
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
                resumeEngineOrTeardownOnFailure()
            }
        }

        private func handleEngineConfigurationChange(sourceEngine: AVAudioEngine?) {
            engineLock.lock()
            defer { engineLock.unlock() }
            guard isRunning,
                  let activeEngine = engine,
                  sourceEngine == nil || sourceEngine === activeEngine else {
                return
            }
            teardownEngineLocked()
        }

        private func handleMediaServicesResetNotification() {
            stateLock.lock()
            let active = gate.isRunning
            if active {
                gate.beginInterruption()
            }
            stateLock.unlock()
            guard active else { return }

            recoveryQueue.async { [weak self] in
                guard let self else { return }
                self.engineLock.lock()
                self.teardownEngineLocked()
                self.engineLock.unlock()

                guard self.isRunning else {
                    self.stateLock.lock()
                    self.gate.endInterruption()
                    self.stateLock.unlock()
                    return
                }
                TetherlyAudioSessionCoordinator.reactivateIfNeeded(
                    client: TetherlyAudioSessionCoordinator.remoteDesktopClientID
                ) { [weak self] in
                    guard let self else { return }
                    self.stateLock.lock()
                    self.gate.endInterruption()
                    self.stateLock.unlock()
                }
            }
        }

        private func resumeEngineOrTeardownOnFailure() {
            engineLock.lock()
            defer { engineLock.unlock() }
            guard isRunning, let activeEngine = engine, let activePlayer = playerNode else {
                return
            }
            stateLock.lock()
            let currentMuted = gate.isMuted
            let interrupted = gate.isInterrupted
            let activeVolume = volume
            stateLock.unlock()
            guard !interrupted else { return }

            activePlayer.volume = currentMuted ? 0.0 : activeVolume
            if !activeEngine.isRunning {
                do {
                    try activeEngine.start()
                } catch {
                    teardownEngineLocked()
                    return
                }
            }
            if !currentMuted && !activePlayer.isPlaying {
                activePlayer.play()
            }
        }
    }
}
