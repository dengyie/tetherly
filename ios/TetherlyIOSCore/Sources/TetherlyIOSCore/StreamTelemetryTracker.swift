// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

public struct StreamTelemetrySnapshot: Equatable, Sendable {
    public let hasFirstFrame: Bool
    public let fps: Int
    public let kbps: Int
    public let isStalled: Bool
    public let lastGeneration: UInt64
    public let droppedFrames: UInt64

    public init(
        hasFirstFrame: Bool = false,
        fps: Int = 0,
        kbps: Int = 0,
        isStalled: Bool = false,
        lastGeneration: UInt64 = 0,
        droppedFrames: UInt64 = 0
    ) {
        self.hasFirstFrame = hasFirstFrame
        self.fps = fps
        self.kbps = kbps
        self.isStalled = isStalled
        self.lastGeneration = lastGeneration
        self.droppedFrames = droppedFrames
    }
}

/// Pure-Swift rolling 1-second video stream telemetry, >4s stall watchdog,
/// 500ms keyframe request throttle, and reconnect `lastGen` tracker.
public struct StreamTelemetryTracker: Equatable, Sendable {
    public static let defaultWindowMs: UInt64 = 1_000
    public static let defaultStallThresholdMs: UInt64 = 4_000
    public static let defaultKeyframeThrottleMs: UInt64 = 500

    private struct Sample: Equatable, Sendable {
        let timestampMs: UInt64
        let byteCount: Int
    }

    public let windowMs: UInt64
    public let stallThresholdMs: UInt64
    public let keyframeThrottleMs: UInt64

    public private(set) var hasFirstFrame: Bool = false
    public private(set) var lastGeneration: UInt64 = 0
    public private(set) var droppedFrames: UInt64 = 0
    public private(set) var streamStartedAtMs: UInt64?
    public private(set) var lastFrameAtMs: UInt64?
    public private(set) var lastKeyframeRequestAtMs: UInt64?
    private var samples: [Sample] = []

    public init(
        windowMs: UInt64 = defaultWindowMs,
        stallThresholdMs: UInt64 = defaultStallThresholdMs,
        keyframeThrottleMs: UInt64 = defaultKeyframeThrottleMs
    ) {
        self.windowMs = max(1, windowMs)
        self.stallThresholdMs = max(1, stallThresholdMs)
        self.keyframeThrottleMs = keyframeThrottleMs
    }

    public mutating func resetForReconnect(startedAtMs: UInt64? = nil) {
        hasFirstFrame = false
        lastGeneration = 0
        droppedFrames = 0
        streamStartedAtMs = startedAtMs
        lastFrameAtMs = nil
        lastKeyframeRequestAtMs = nil
        samples.removeAll(keepingCapacity: true)
    }

    public mutating func recordDroppedFrame(_ count: UInt64 = 1) {
        guard count > 0 else { return }
        droppedFrames &+= count
    }

    public mutating func markStreamStarted(nowMs: UInt64) {
        if streamStartedAtMs == nil {
            streamStartedAtMs = nowMs
        }
    }

    public mutating func recordFrame(
        generation: UInt64,
        byteCount: Int,
        nowMs: UInt64
    ) -> StreamTelemetrySnapshot {
        hasFirstFrame = true
        lastGeneration = generation
        lastFrameAtMs = nowMs
        samples.append(Sample(timestampMs: nowMs, byteCount: max(0, byteCount)))
        pruneSamples(nowMs: nowMs)
        return snapshot(nowMs: nowMs)
    }

    public mutating func evaluate(nowMs: UInt64) -> StreamTelemetrySnapshot {
        pruneSamples(nowMs: nowMs)
        return snapshot(nowMs: nowMs)
    }

    public func isStalled(nowMs: UInt64) -> Bool {
        if let lastFrameAtMs {
            return nowMs > lastFrameAtMs && (nowMs - lastFrameAtMs) > stallThresholdMs
        }
        if let streamStartedAtMs {
            return nowMs > streamStartedAtMs && (nowMs - streamStartedAtMs) > stallThresholdMs
        }
        return false
    }

    public func canRequestKeyframe(nowMs: UInt64) -> Bool {
        guard let last = lastKeyframeRequestAtMs else { return true }
        guard nowMs >= last else { return true }
        return (nowMs - last) >= keyframeThrottleMs
    }

    /// Returns `true` and updates the throttle timestamp if a keyframe request may be emitted now.
    public mutating func tryAcquireKeyframeRequest(nowMs: UInt64) -> Bool {
        guard canRequestKeyframe(nowMs: nowMs) else { return false }
        lastKeyframeRequestAtMs = nowMs
        return true
    }

    /// Returns `true` when the stream has stalled beyond `stallThresholdMs` and the throttle permits a recovery keyframe request.
    public mutating func shouldTriggerStallKeyframe(
        nowMs: UInt64,
        cooldownMs: UInt64? = nil
    ) -> Bool {
        guard isStalled(nowMs: nowMs) else { return false }
        let minCooldown = max(keyframeThrottleMs, cooldownMs ?? stallThresholdMs)
        if let last = lastKeyframeRequestAtMs, nowMs >= last, (nowMs - last) < minCooldown {
            return false
        }
        lastKeyframeRequestAtMs = nowMs
        return true
    }

    public func snapshot(nowMs: UInt64) -> StreamTelemetrySnapshot {
        let activeSamples = samples.filter { sample in
            sample.timestampMs <= nowMs && (nowMs - sample.timestampMs) < windowMs
        }
        let fps = activeSamples.count
        let totalBytes = activeSamples.reduce(0) { $0 + $1.byteCount }
        let kbps = (totalBytes * 8) / 1_000
        return StreamTelemetrySnapshot(
            hasFirstFrame: hasFirstFrame,
            fps: fps,
            kbps: kbps,
            isStalled: isStalled(nowMs: nowMs),
            lastGeneration: lastGeneration,
            droppedFrames: droppedFrames
        )
    }

    private mutating func pruneSamples(nowMs: UInt64) {
        samples.removeAll { sample in
            sample.timestampMs > nowMs || (nowMs - sample.timestampMs) >= windowMs
        }
    }
}

extension StreamTelemetryTracker {
    /// Formats an integer round-trip time in milliseconds (e.g. `"12 ms"`), returning `nil` when `< 0`.
    public static func formatRttLabel(_ rttMs: Int) -> String? {
        guard rttMs >= 0 else { return nil }
        return "\(rttMs) ms"
    }
}

/// Pure formatter returning `"\(rttMs) ms"` when `rttMs >= 0`, or `nil` when `< 0`.
public func formatRttLabel(_ rttMs: Int) -> String? {
    StreamTelemetryTracker.formatRttLabel(rttMs)
}
