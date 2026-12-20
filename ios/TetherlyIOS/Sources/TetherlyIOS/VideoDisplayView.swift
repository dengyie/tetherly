// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import SwiftUI
import TetherlyIOSCore
import UIKit

/// UIView backed directly by `AVSampleBufferDisplayLayer` for hardware-accelerated H.264 playback.
public final class SampleBufferDisplayUIView: UIView {
    public override class var layerClass: AnyClass {
        AVSampleBufferDisplayLayer.self
    }

    public var displayLayer: AVSampleBufferDisplayLayer {
        // Safe because `layerClass` returns `AVSampleBufferDisplayLayer.self`.
        layer as! AVSampleBufferDisplayLayer
    }

    public override init(frame: CGRect) {
        super.init(frame: frame)
        configureLayer()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        configureLayer()
    }

    private func configureLayer() {
        backgroundColor = .black
        isOpaque = true
        displayLayer.videoGravity = .resizeAspect
        displayLayer.backgroundColor = UIColor.black.cgColor
    }

    public override func layoutSubviews() {
        super.layoutSubviews()
        displayLayer.frame = bounds
    }
}

/// SwiftUI wrapper hosting `AVSampleBufferDisplayLayer` and running a dedicated background H.264 decode loop.
public struct VideoDisplayView: UIViewRepresentable {
    public let isActive: Bool
    public let sessionNonce: UInt64
    public let onVideoSizeChanged: ((UInt32, UInt32) -> Void)?
    public let onTelemetryUpdate: ((StreamTelemetrySnapshot) -> Void)?

    public init(
        isActive: Bool,
        sessionNonce: UInt64 = 0,
        onVideoSizeChanged: ((UInt32, UInt32) -> Void)? = nil,
        onTelemetryUpdate: ((StreamTelemetrySnapshot) -> Void)? = nil
    ) {
        self.isActive = isActive
        self.sessionNonce = sessionNonce
        self.onVideoSizeChanged = onVideoSizeChanged
        self.onTelemetryUpdate = onTelemetryUpdate
    }

    public func makeCoordinator() -> Coordinator {
        Coordinator(
            onVideoSizeChanged: onVideoSizeChanged,
            onTelemetryUpdate: onTelemetryUpdate
        )
    }

    public func makeUIView(context: Context) -> SampleBufferDisplayUIView {
        let view = SampleBufferDisplayUIView()
        context.coordinator.attach(displayView: view)
        if isActive {
            context.coordinator.start(sessionNonce: sessionNonce)
        }
        return view
    }

    public func updateUIView(_ uiView: SampleBufferDisplayUIView, context: Context) {
        context.coordinator.onVideoSizeChanged = onVideoSizeChanged
        context.coordinator.onTelemetryUpdate = onTelemetryUpdate
        context.coordinator.attach(displayView: uiView)
        if isActive {
            if context.coordinator.isRunning && context.coordinator.activeSessionNonce != sessionNonce {
                context.coordinator.restart(sessionNonce: sessionNonce)
            } else {
                context.coordinator.start(sessionNonce: sessionNonce)
            }
        } else {
            context.coordinator.stop()
        }
    }

    public static func dismantleUIView(_ uiView: SampleBufferDisplayUIView, coordinator: Coordinator) {
        coordinator.stop()
    }

    public final class Coordinator: @unchecked Sendable {
        var onVideoSizeChanged: ((UInt32, UInt32) -> Void)?
        var onTelemetryUpdate: ((StreamTelemetrySnapshot) -> Void)?

        private weak var displayView: SampleBufferDisplayUIView?
        private let decodeQueue = DispatchQueue(
            label: "app.tetherly.ios.h264-decode",
            qos: .userInteractive
        )
        private let stateLock = NSLock()
        private var running = false
        private var runToken: UInt64 = 0
        private var currentSessionNonce: UInt64 = 0
        private var lastStartedSessionNonce: UInt64?
        private var lifecycleGate = VideoDisplayLifecycleGate()
        private var lifecycleObservers: [NSObjectProtocol] = []

        private var lastGeneration: UInt64 = 0
        private var lastWidth: UInt32 = 0
        private var lastHeight: UInt32 = 0
        private var lastFormatWidth: Int32 = 0
        private var lastFormatHeight: Int32 = 0
        private var cachedSPS: Data?
        private var cachedPPS: Data?
        private var formatDescription: CMVideoFormatDescription?
        private var awaitingIDR = true
        private var mainAwaitingIDR = true
        private var telemetry = StreamTelemetryTracker()
        private var lastTelemetryEmitNs: UInt64 = 0

        init(
            onVideoSizeChanged: ((UInt32, UInt32) -> Void)?,
            onTelemetryUpdate: ((StreamTelemetrySnapshot) -> Void)?
        ) {
            self.onVideoSizeChanged = onVideoSizeChanged
            self.onTelemetryUpdate = onTelemetryUpdate
        }

        deinit {
            removeLifecycleObservers()
        }

        var isRunning: Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return running
        }

        var activeSessionNonce: UInt64 {
            stateLock.lock()
            defer { stateLock.unlock() }
            return currentSessionNonce
        }

        func attach(displayView: SampleBufferDisplayUIView) {
            self.displayView = displayView
        }

        func start(sessionNonce: UInt64 = 0) {
            stateLock.lock()
            if running && currentSessionNonce == sessionNonce {
                stateLock.unlock()
                return
            }
            let resumingSameSession = (lastStartedSessionNonce == sessionNonce)
            running = true
            currentSessionNonce = sessionNonce
            lastStartedSessionNonce = sessionNonce
            runToken &+= 1
            let expectedToken = runToken
            lifecycleGate.start()
            let needsObservers = lifecycleObservers.isEmpty
            stateLock.unlock()

            let prepareMain: () -> Void = { [weak self] in
                guard let self, self.isRunning(token: expectedToken) else { return }
                self.mainAwaitingIDR = true
                if resumingSameSession {
                    self.flushLayerOnMain()
                }
            }
            if Thread.isMainThread {
                prepareMain()
            } else {
                DispatchQueue.main.async(execute: prepareMain)
            }

            if needsObservers {
                installLifecycleObservers()
            }

            decodeQueue.async { [weak self] in
                self?.decodeLoop(expectedToken: expectedToken, requestInitialKeyframe: resumingSameSession)
            }
        }

        func restart(sessionNonce: UInt64) {
            stop()
            start(sessionNonce: sessionNonce)
        }

        func stop() {
            stateLock.lock()
            let wasRunning = running
            running = false
            runToken &+= 1
            lifecycleGate.stop()
            stateLock.unlock()

            removeLifecycleObservers()

            if wasRunning {
                flushDisplayLayer(expectedToken: nil)
                decodeQueue.async { [weak self] in
                    self?.resetDecoderState(flushLayer: false, expectedToken: nil)
                }
            }
        }

        private func isRunning(token expectedToken: UInt64) -> Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return running && runToken == expectedToken
        }

        private func canEnqueueVideo(token expectedToken: UInt64) -> Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return running && runToken == expectedToken && lifecycleGate.canEnqueueVideo
        }

        private func installLifecycleObservers() {
            let center = NotificationCenter.default
            let resignObs = center.addObserver(
                forName: UIApplication.willResignActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                self?.handleEnterBackground()
            }
            let backgroundObs = center.addObserver(
                forName: UIApplication.didEnterBackgroundNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                self?.handleEnterBackground()
            }
            let activeObs = center.addObserver(
                forName: UIApplication.didBecomeActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                self?.handleDidBecomeActive()
            }
            let newObservers = [resignObs, backgroundObs, activeObs]

            stateLock.lock()
            if !running {
                stateLock.unlock()
                for obs in newObservers {
                    center.removeObserver(obs)
                }
                return
            }
            let old = lifecycleObservers
            lifecycleObservers = newObservers
            stateLock.unlock()

            for obs in old {
                center.removeObserver(obs)
            }
        }

        private func removeLifecycleObservers() {
            stateLock.lock()
            let old = lifecycleObservers
            lifecycleObservers = []
            stateLock.unlock()

            let center = NotificationCenter.default
            for obs in old {
                center.removeObserver(obs)
            }
        }

        private func flushLayerOnMain() {
            guard let layer = displayView?.displayLayer else { return }
            if #available(iOS 17.0, *) {
                layer.sampleBufferRenderer.flush()
            } else {
                layer.flush()
            }
        }

        private func handleEnterBackground() {
            stateLock.lock()
            let active = running
            let expectedToken = runToken
            let transitioned = active ? lifecycleGate.pauseForBackground() : false
            stateLock.unlock()
            guard active else { return }

            mainAwaitingIDR = true
            if transitioned {
                flushLayerOnMain()
                decodeQueue.async { [weak self] in
                    guard let self, self.isRunning(token: expectedToken) else { return }
                    self.awaitingIDR = true
                }
            }
        }

        private func handleDidBecomeActive() {
            stateLock.lock()
            let active = running
            let expectedToken = runToken
            let resumedFromBackground = active ? lifecycleGate.resumeFromBackground() : false
            stateLock.unlock()
            guard active else { return }

            var needsFlush = resumedFromBackground
            if let layer = displayView?.displayLayer {
                if #available(iOS 17.0, *) {
                    let renderer = layer.sampleBufferRenderer
                    if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
                        needsFlush = true
                    }
                } else {
                    if layer.status == .failed || layer.requiresFlushToResumeDecoding {
                        needsFlush = true
                    }
                }
            }
            if needsFlush {
                mainAwaitingIDR = true
                flushLayerOnMain()
            }
            if needsFlush || resumedFromBackground {
                decodeQueue.async { [weak self] in
                    guard let self, self.isRunning(token: expectedToken) else { return }
                    self.awaitingIDR = true
                    if self.telemetry.tryAcquireKeyframeRequest(nowMs: Self.nowMs()) {
                        TetherlyBridge.requestKeyframe()
                    }
                }
            }
        }

        private func decodeLoop(expectedToken: UInt64, requestInitialKeyframe: Bool) {
            resetDecoderState(flushLayer: false, expectedToken: expectedToken)
            publishTelemetry(
                telemetry.snapshot(nowMs: Self.nowMs()),
                force: true,
                expectedToken: expectedToken
            )
            if requestInitialKeyframe && canEnqueueVideo(token: expectedToken) {
                if telemetry.tryAcquireKeyframeRequest(nowMs: Self.nowMs()) {
                    TetherlyBridge.requestKeyframe()
                }
            }

            while isRunning(token: expectedToken) {
                if !canEnqueueVideo(token: expectedToken) {
                    Thread.sleep(forTimeInterval: 0.05)
                    continue
                }
                let frame = TetherlyBridge.pollH264Frame(
                    afterGen: lastGeneration,
                    timeoutMs: 33
                )
                guard isRunning(token: expectedToken) else { break }
                guard canEnqueueVideo(token: expectedToken) else { continue }

                let nowMs = Self.nowMs()
                guard let frame else {
                    let snap = telemetry.evaluate(nowMs: nowMs)
                    if telemetry.shouldTriggerStallKeyframe(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                    publishTelemetry(snap, force: false, expectedToken: expectedToken)
                    continue
                }

                lastGeneration = frame.generation
                guard frame.isH264, !frame.annexB.isEmpty else {
                    continue
                }

                if frame.width > 0 && frame.height > 0 &&
                    (frame.width != lastWidth || frame.height != lastHeight) {
                    lastWidth = frame.width
                    lastHeight = frame.height
                    let w = frame.width
                    let h = frame.height
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.isRunning(token: expectedToken) else { return }
                        self.onVideoSizeChanged?(w, h)
                    }
                }

                if frame.discontinuity && !frame.isIDR {
                    resetDecoderState(
                        flushLayer: true,
                        preserveGeneration: true,
                        expectedToken: expectedToken
                    )
                    if telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                }

                processAnnexBFrame(frame, nowMs: nowMs, expectedToken: expectedToken)
            }
        }

        private func processAnnexBFrame(
            _ frame: H264PackedFrame,
            nowMs: UInt64,
            expectedToken: UInt64
        ) {
            let accessUnit = AnnexBParser.extractAccessUnit(frame.annexB)
            var paramsUpdated = false
            if let sps = accessUnit.sps, cachedSPS != sps {
                cachedSPS = sps
                paramsUpdated = true
            }
            if let pps = accessUnit.pps, cachedPPS != pps {
                cachedPPS = pps
                paramsUpdated = true
            }

            if paramsUpdated && !accessUnit.hasIDRSlice {
                awaitingIDR = true
            }

            if paramsUpdated || formatDescription == nil {
                rebuildFormatDescription(expectedToken: expectedToken)
            }

            guard let formatDesc = formatDescription else {
                awaitingIDR = true
                if telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                    TetherlyBridge.requestKeyframe()
                }
                return
            }

            guard accessUnit.hasVCLSlice,
                  !accessUnit.sliceUnits.isEmpty else {
                if !accessUnit.hasIDRSlice && telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                    TetherlyBridge.requestKeyframe()
                }
                return
            }

            let sawIDR = accessUnit.hasIDRSlice
            if awaitingIDR {
                guard sawIDR else {
                    if telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                    return
                }
                awaitingIDR = false
            }

            enqueueAVCCSampleBuffer(
                vclUnits: accessUnit.sliceUnits,
                formatDesc: formatDesc,
                isIDR: sawIDR,
                expectedToken: expectedToken,
                nowMs: nowMs
            )

            let hadFirstFrame = telemetry.hasFirstFrame
            let snap = telemetry.recordFrame(
                generation: frame.generation,
                byteCount: frame.annexB.count,
                nowMs: nowMs
            )
            publishTelemetry(snap, force: !hadFirstFrame, expectedToken: expectedToken)
        }

        private func rebuildFormatDescription(expectedToken: UInt64) {
            formatDescription = nil
            guard let sps = cachedSPS, let pps = cachedPPS else {
                return
            }

            var newDesc: CMVideoFormatDescription?
            let status: OSStatus = sps.withUnsafeBytes { spsRaw in
                pps.withUnsafeBytes { ppsRaw in
                    guard let spsPtr = spsRaw.bindMemory(to: UInt8.self).baseAddress,
                          let ppsPtr = ppsRaw.bindMemory(to: UInt8.self).baseAddress else {
                        return kCMFormatDescriptionError_InvalidParameter
                    }
                    let pointers: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                    let sizes: [Int] = [sps.count, pps.count]
                    return pointers.withUnsafeBufferPointer { ptrBuf in
                        sizes.withUnsafeBufferPointer { sizeBuf in
                            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                                allocator: kCFAllocatorDefault,
                                parameterSetCount: 2,
                                parameterSetPointers: ptrBuf.baseAddress!,
                                parameterSetSizes: sizeBuf.baseAddress!,
                                nalUnitHeaderLength: 4,
                                formatDescriptionOut: &newDesc
                            )
                        }
                    }
                }
            }

            guard status == noErr, let newDesc else {
                return
            }
            formatDescription = newDesc

            let dims = CMVideoFormatDescriptionGetDimensions(newDesc)
            let resolutionChanged = lastFormatWidth > 0 && lastFormatHeight > 0
                && (lastFormatWidth != dims.width || lastFormatHeight != dims.height)
            lastFormatWidth = dims.width
            lastFormatHeight = dims.height
            if resolutionChanged {
                flushDisplayLayer(expectedToken: expectedToken)
            }
        }

        private func enqueueAVCCSampleBuffer(
            vclUnits: [Data],
            formatDesc: CMVideoFormatDescription,
            isIDR: Bool,
            expectedToken: UInt64,
            nowMs: UInt64
        ) {
            let totalLength = vclUnits.reduce(0) { $0 + 4 + $1.count }
            guard totalLength > 0 else { return }

            var avccData = Data(capacity: totalLength)
            for nal in vclUnits {
                var bigLen = UInt32(nal.count).bigEndian
                withUnsafeBytes(of: &bigLen) { avccData.append(contentsOf: $0) }
                avccData.append(nal)
            }

            var blockBuffer: CMBlockBuffer?
            let createStatus = CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault,
                memoryBlock: nil,
                blockLength: totalLength,
                blockAllocator: kCFAllocatorDefault,
                customBlockSource: nil,
                offsetToData: 0,
                dataLength: totalLength,
                flags: kCMBlockBufferAssureMemoryNowFlag,
                blockBufferOut: &blockBuffer
            )
            guard createStatus == kCMBlockBufferNoErr, let blockBuffer else {
                return
            }

            let replaceStatus = avccData.withUnsafeBytes { rawBuf -> OSStatus in
                guard let base = rawBuf.baseAddress else {
                    return kCMBlockBufferBadLengthParameterErr
                }
                return CMBlockBufferReplaceDataBytes(
                    with: base,
                    blockBuffer: blockBuffer,
                    offsetIntoDestination: 0,
                    dataLength: totalLength
                )
            }
            guard replaceStatus == kCMBlockBufferNoErr else {
                return
            }

            let hostTime = CMClockGetTime(CMClockGetHostTimeClock())
            var timingInfo = CMSampleTimingInfo(
                duration: .invalid,
                presentationTimeStamp: hostTime,
                decodeTimeStamp: .invalid
            )
            var sampleSize = totalLength
            var sampleBuffer: CMSampleBuffer?

            let sampleStatus = CMSampleBufferCreateReady(
                allocator: kCFAllocatorDefault,
                dataBuffer: blockBuffer,
                formatDescription: formatDesc,
                sampleCount: 1,
                sampleTimingEntryCount: 1,
                sampleTimingArray: &timingInfo,
                sampleSizeEntryCount: 1,
                sampleSizeArray: &sampleSize,
                sampleBufferOut: &sampleBuffer
            )
            guard sampleStatus == noErr, let sampleBuffer else {
                return
            }

            if let attachments = CMSampleBufferGetSampleAttachmentsArray(
                sampleBuffer,
                createIfNecessary: true
            ) as? [NSMutableDictionary], let first = attachments.first {
                first[kCMSampleAttachmentKey_DisplayImmediately] = kCFBooleanTrue
                if !isIDR {
                    first[kCMSampleAttachmentKey_NotSync] = kCFBooleanTrue
                }
            }

            DispatchQueue.main.async { [weak self] in
                guard let self,
                      self.canEnqueueVideo(token: expectedToken),
                      let layer = self.displayView?.displayLayer else {
                    return
                }
                if self.mainAwaitingIDR {
                    guard isIDR else {
                        self.reportMainDrop(expectedToken: expectedToken, nowMs: nowMs, requestIDR: true)
                        return
                    }
                    self.mainAwaitingIDR = false
                }

                if #available(iOS 17.0, *) {
                    let renderer = layer.sampleBufferRenderer
                    if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
                        self.mainAwaitingIDR = true
                        renderer.flush()
                        self.reportMainDrop(expectedToken: expectedToken, nowMs: nowMs, requestIDR: true)
                        return
                    }
                    guard renderer.isReadyForMoreMediaData else {
                        self.mainAwaitingIDR = true
                        self.reportMainDrop(expectedToken: expectedToken, nowMs: nowMs, requestIDR: true)
                        return
                    }
                    renderer.enqueue(sampleBuffer)
                } else {
                    if layer.status == .failed || layer.requiresFlushToResumeDecoding {
                        self.mainAwaitingIDR = true
                        layer.flush()
                        self.reportMainDrop(expectedToken: expectedToken, nowMs: nowMs, requestIDR: true)
                        return
                    }
                    guard layer.isReadyForMoreMediaData else {
                        self.mainAwaitingIDR = true
                        self.reportMainDrop(expectedToken: expectedToken, nowMs: nowMs, requestIDR: true)
                        return
                    }
                    layer.enqueue(sampleBuffer)
                }
            }
        }

        private func reportMainDrop(expectedToken: UInt64, nowMs: UInt64, requestIDR: Bool) {
            decodeQueue.async { [weak self] in
                guard let self, self.isRunning(token: expectedToken) else { return }
                self.awaitingIDR = true
                let dropNowMs = max(nowMs, Self.nowMs())
                self.telemetry.recordDroppedFrame()
                if requestIDR && self.telemetry.tryAcquireKeyframeRequest(nowMs: dropNowMs) {
                    TetherlyBridge.requestKeyframe()
                }
                let snap = self.telemetry.snapshot(nowMs: dropNowMs)
                self.publishTelemetry(snap, force: false, expectedToken: expectedToken)
            }
        }

        private func resetDecoderState(
            flushLayer: Bool,
            preserveGeneration: Bool = false,
            expectedToken: UInt64?
        ) {
            if !preserveGeneration {
                lastGeneration = 0
                lastWidth = 0
                lastHeight = 0
                lastTelemetryEmitNs = 0
                telemetry.resetForReconnect(startedAtMs: Self.nowMs())
                if let expectedToken {
                    publishTelemetry(
                        telemetry.snapshot(nowMs: Self.nowMs()),
                        force: true,
                        expectedToken: expectedToken
                    )
                }
            }
            awaitingIDR = true
            formatDescription = nil
            lastFormatWidth = 0
            lastFormatHeight = 0
            cachedSPS = nil
            cachedPPS = nil

            guard flushLayer else { return }
            flushDisplayLayer(expectedToken: expectedToken)
        }

        private func flushDisplayLayer(expectedToken: UInt64?) {
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if let expectedToken, !self.isRunning(token: expectedToken) {
                    return
                }
                self.mainAwaitingIDR = true
                guard let layer = self.displayView?.displayLayer else { return }
                if #available(iOS 17.0, *) {
                    layer.sampleBufferRenderer.flush()
                } else {
                    layer.flush()
                }
            }
        }

        private func publishTelemetry(
            _ snapshot: StreamTelemetrySnapshot,
            force: Bool,
            expectedToken: UInt64
        ) {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            if !force && lastTelemetryEmitNs > 0 && (nowNs &- lastTelemetryEmitNs) < 250_000_000 {
                return
            }
            lastTelemetryEmitNs = nowNs
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isRunning(token: expectedToken) else { return }
                self.onTelemetryUpdate?(snapshot)
            }
        }

        private static func nowMs() -> UInt64 {
            DispatchTime.now().uptimeNanoseconds / 1_000_000
        }
    }
}
