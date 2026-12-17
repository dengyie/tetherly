// SPDX-License-Identifier: Apache-2.0 OR MIT

import AudioToolbox
import AVFoundation
import Foundation
import TetherlyIOSCore
import UIKit

/// Plays an audible sonar chime via `AVAudioEngine` + `TetherlyAudioSessionCoordinator`
/// paired with UIKit/AudioToolbox haptics and a bounded auto-stop timer for Find-My-Phone alerts.
internal final class LocateAlertController: @unchecked Sendable {
    private let audioQueue = DispatchQueue(
        label: "app.tetherly.ios.locate-audio",
        qos: .userInitiated
    )

    // Lock order: always acquire `engineLock` before `stateLock`.
    private let engineLock = NSLock()
    private var engine: AVAudioEngine?
    private var playerNode: AVAudioPlayerNode?
    private var chimeBuffer: AVAudioPCMBuffer?

    private let stateLock = NSLock()
    private var sessionToken: UInt64 = 0
    private var isActive = false
    private var pulseTimer: Timer?
    private var autoStopTimer: Timer?
    private var onAutoStop: (@MainActor @Sendable () -> Void)?

    deinit {
        teardown()
    }

    @MainActor
    func start(
        durationSecs: UInt16,
        overrideSilent: Bool,
        onAutoStop: @escaping @MainActor @Sendable () -> Void
    ) {
        let clampedSecs = LocateAlertPolicy.clampDurationSecs(durationSecs)
        stopAudioAndTimers(deactivateSession: false)

        stateLock.lock()
        sessionToken &+= 1
        let token = sessionToken
        isActive = true
        self.onAutoStop = onAutoStop
        stateLock.unlock()

        triggerHaptics()

        let pulse = Timer.scheduledTimer(withTimeInterval: 1.25, repeats: true) { [weak self] _ in
            guard let self, self.isCurrentSession(token: token) else { return }
            Task { @MainActor [weak self] in
                guard let self, self.isCurrentSession(token: token) else { return }
                self.triggerHaptics()
            }
            self.audioQueue.async { [weak self] in
                self?.playChime(token: token)
            }
        }
        pulse.tolerance = 0.1

        let stopTimer = Timer.scheduledTimer(
            withTimeInterval: TimeInterval(clampedSecs),
            repeats: false
        ) { [weak self] _ in
            guard let self, self.isCurrentSession(token: token) else { return }
            Task { @MainActor [weak self] in
                guard let self, self.isCurrentSession(token: token) else { return }
                let callback = self.stopAndTakeAutoStopCallback()
                callback?()
            }
        }
        stopTimer.tolerance = 0.2

        stateLock.lock()
        guard isActive && sessionToken == token else {
            stateLock.unlock()
            pulse.invalidate()
            stopTimer.invalidate()
            return
        }
        pulseTimer = pulse
        autoStopTimer = stopTimer
        stateLock.unlock()

        TetherlyAudioSessionCoordinator.activate(
            client: TetherlyAudioSessionCoordinator.locateAlertClientID,
            requiresPlayback: overrideSilent
        ) { [weak self] in
            self?.audioQueue.async { [weak self] in
                self?.playChime(token: token)
            }
        }
    }

    @MainActor
    func stop() {
        stopAudioAndTimers(deactivateSession: true)
    }

    func teardown() {
        stopAudioAndTimers(deactivateSession: true)
    }

    private func isCurrentSession(token: UInt64) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return isActive && sessionToken == token
    }

    private func stopAndTakeAutoStopCallback() -> (@MainActor @Sendable () -> Void)? {
        stateLock.lock()
        let callback = onAutoStop
        stateLock.unlock()
        stopAudioAndTimers(deactivateSession: true)
        return callback
    }

    private func stopAudioAndTimers(deactivateSession: Bool) {
        engineLock.lock()
        stateLock.lock()
        let wasActive = isActive
        isActive = false
        sessionToken &+= 1
        let oldPulse = pulseTimer
        let oldAutoStop = autoStopTimer
        pulseTimer = nil
        autoStopTimer = nil
        onAutoStop = nil
        stateLock.unlock()

        teardownEngineLocked()
        engineLock.unlock()

        invalidateTimers(oldPulse, oldAutoStop)

        if deactivateSession && wasActive {
            TetherlyAudioSessionCoordinator.deactivate(
                client: TetherlyAudioSessionCoordinator.locateAlertClientID
            )
        }
    }

    private func invalidateTimers(_ t1: Timer?, _ t2: Timer?) {
        guard t1 != nil || t2 != nil else { return }
        if Thread.isMainThread {
            t1?.invalidate()
            t2?.invalidate()
        } else {
            DispatchQueue.main.async {
                t1?.invalidate()
                t2?.invalidate()
            }
        }
    }

    @MainActor
    private func triggerHaptics() {
        let notification = UINotificationFeedbackGenerator()
        notification.prepare()
        notification.notificationOccurred(.warning)

        let impact = UIImpactFeedbackGenerator(style: .heavy)
        impact.prepare()
        impact.impactOccurred()

        AudioServicesPlaySystemSound(kSystemSoundID_Vibrate)
    }

    private func playChime(token: UInt64) {
        guard isCurrentSession(token: token) else { return }

        engineLock.lock()
        defer { engineLock.unlock() }

        guard isCurrentSession(token: token) else { return }

        if engine == nil {
            guard configureEngineLocked() else { return }
        }

        guard let activeEngine = engine,
              let activePlayer = playerNode,
              let buffer = chimeBuffer else {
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

        activePlayer.stop()
        if !activePlayer.isPlaying {
            activePlayer.play()
        }
        activePlayer.scheduleBuffer(buffer, at: nil, options: [], completionHandler: nil)
    }

    private func configureEngineLocked() -> Bool {
        teardownEngineLocked()

        let sampleRate: Double = 44_100
        guard let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1),
              let buffer = Self.makeSonarChimeBuffer(format: format) else {
            return false
        }

        let newEngine = AVAudioEngine()
        let newPlayer = AVAudioPlayerNode()
        newEngine.attach(newPlayer)
        newEngine.connect(newPlayer, to: newEngine.mainMixerNode, format: format)
        newPlayer.volume = 1.0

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
        chimeBuffer = buffer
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
        chimeBuffer = nil
    }

    private static func makeSonarChimeBuffer(format: AVAudioFormat) -> AVAudioPCMBuffer? {
        let sampleRate = format.sampleRate
        let duration: Double = 0.56
        let frameCount = AVAudioFrameCount(sampleRate * duration)
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frameCount),
              let channelData = buffer.floatChannelData else {
            return nil
        }
        buffer.frameLength = frameCount
        let samples = channelData[0]

        let twoPi = 2.0 * Double.pi
        for idx in 0..<Int(frameCount) {
            let t = Double(idx) / sampleRate
            var sample = 0.0

            // First chime ping: C6 (1046.50 Hz) + harmonic
            if t >= 0.0 && t < 0.18 {
                let dt = t
                let attack = min(1.0, dt / 0.008)
                let decay = exp(-dt * 12.0)
                let env = attack * decay
                sample += 0.45 * env * (
                    sin(twoPi * 1046.50 * dt)
                    + 0.25 * sin(twoPi * 2093.00 * dt)
                )
            }

            // Second chime ping: E6 (1318.51 Hz) + harmonic
            if t >= 0.21 && t < 0.56 {
                let dt = t - 0.21
                let attack = min(1.0, dt / 0.008)
                let decay = exp(-dt * 8.5)
                let env = attack * decay
                sample += 0.55 * env * (
                    sin(twoPi * 1318.51 * dt)
                    + 0.25 * sin(twoPi * 2637.02 * dt)
                )
            }

            samples[idx] = Float(min(max(sample, -0.95), 0.95))
        }
        return buffer
    }
}
