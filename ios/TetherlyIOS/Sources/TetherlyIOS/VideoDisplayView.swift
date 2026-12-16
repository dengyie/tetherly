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
        private var activeObserver: NSObjectProtocol?

        private var lastGeneration: UInt64 = 0
        private var lastWidth: UInt32 = 0
        private var lastHeight: UInt32 = 0
        private var cachedSPS: Data?
        private var cachedPPS: Data?
        private var formatDescription: CMVideoFormatDescription?
        private var awaitingIDR = true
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
            removeActiveObserver()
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
            running = true
            currentSessionNonce = sessionNonce
            runToken &+= 1
            let expectedToken = runToken
            let needsObserver = (activeObserver == nil)
            stateLock.unlock()

            if needsObserver {
                installActiveObserver()
            }

            decodeQueue.async { [weak self] in
                self?.decodeLoop(expectedToken: expectedToken)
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
            stateLock.unlock()

            removeActiveObserver()

            if wasRunning {
                flushDisplayLayer()
                decodeQueue.async { [weak self] in
                    self?.resetDecoderState(flushLayer: false)
                }
            }
        }

        private func isRunning(token expectedToken: UInt64) -> Bool {
            stateLock.lock()
            defer { stateLock.unlock() }
            return running && runToken == expectedToken
        }

        private func installActiveObserver() {
            let obs = NotificationCenter.default.addObserver(
                forName: UIApplication.didBecomeActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                self?.handleDidBecomeActive()
            }

            stateLock.lock()
            if !running {
                stateLock.unlock()
                NotificationCenter.default.removeObserver(obs)
                return
            }
            let old = activeObserver
            activeObserver = obs
            stateLock.unlock()

            if let old {
                NotificationCenter.default.removeObserver(old)
            }
        }

        private func removeActiveObserver() {
            stateLock.lock()
            let old = activeObserver
            activeObserver = nil
            stateLock.unlock()

            if let old {
                NotificationCenter.default.removeObserver(old)
            }
        }

        private func handleDidBecomeActive() {
            guard isRunning else { return }
            if let layer = displayView?.displayLayer {
                if #available(iOS 17.0, *) {
                    let renderer = layer.sampleBufferRenderer
                    if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
                        renderer.flush()
                    }
                } else {
                    if layer.status == .failed || layer.requiresFlushToResumeDecoding {
                        layer.flush()
                    }
                }
            }
            decodeQueue.async { [weak self] in
                guard let self, self.isRunning else { return }
                self.awaitingIDR = true
                if self.telemetry.tryAcquireKeyframeRequest(nowMs: Self.nowMs()) {
                    TetherlyBridge.requestKeyframe()
                }
            }
        }

        private func decodeLoop(expectedToken: UInt64) {
            resetDecoderState(flushLayer: false)
            publishTelemetry(telemetry.snapshot(nowMs: Self.nowMs()), force: true)

            while isRunning(token: expectedToken) {
                let frame = TetherlyBridge.pollH264Frame(
                    afterGen: lastGeneration,
                    timeoutMs: 33
                )
                guard isRunning(token: expectedToken) else { break }

                let nowMs = Self.nowMs()
                guard let frame else {
                    let snap = telemetry.evaluate(nowMs: nowMs)
                    if telemetry.shouldTriggerStallKeyframe(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                    publishTelemetry(snap, force: false)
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
                        self?.onVideoSizeChanged?(w, h)
                    }
                }

                if frame.discontinuity && !frame.isIDR {
                    resetDecoderState(flushLayer: true, preserveGeneration: true)
                    if telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                }

                processAnnexBFrame(frame, nowMs: nowMs)
            }
        }

        private func processAnnexBFrame(_ frame: H264PackedFrame, nowMs: UInt64) {
            let nalUnits = AnnexBParser.splitNALUnits(frame.annexB)
            guard !nalUnits.isEmpty else { return }

            var vclUnits: [Data] = []
            var sawIDR = frame.isIDR
            var paramsUpdated = false

            for nal in nalUnits {
                guard let firstByte = nal.first else { continue }
                let nalType = firstByte & 0x1F
                switch nalType {
                case 7: // SPS
                    if cachedSPS != nal {
                        cachedSPS = nal
                        paramsUpdated = true
                    }
                case 8: // PPS
                    if cachedPPS != nal {
                        cachedPPS = nal
                        paramsUpdated = true
                    }
                case 5: // IDR slice
                    sawIDR = true
                    vclUnits.append(nal)
                case 1: // Non-IDR slice
                    vclUnits.append(nal)
                case 6: // SEI
                    vclUnits.append(nal)
                default:
                    // Skip AUD (9) / filler (12) or non-essential units
                    break
                }
            }

            if paramsUpdated || formatDescription == nil {
                rebuildFormatDescription()
            }

            guard let formatDesc = formatDescription, !vclUnits.isEmpty else {
                if !sawIDR && telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                    TetherlyBridge.requestKeyframe()
                }
                return
            }

            if awaitingIDR {
                guard sawIDR else {
                    if telemetry.tryAcquireKeyframeRequest(nowMs: nowMs) {
                        TetherlyBridge.requestKeyframe()
                    }
                    return
                }
                awaitingIDR = false
            }

            enqueueAVCCSampleBuffer(vclUnits: vclUnits, formatDesc: formatDesc, isIDR: sawIDR)

            let hadFirstFrame = telemetry.hasFirstFrame
            let snap = telemetry.recordFrame(
                generation: frame.generation,
                byteCount: frame.annexB.count,
                nowMs: nowMs
            )
            publishTelemetry(snap, force: !hadFirstFrame)
        }

        private func rebuildFormatDescription() {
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

            if status == noErr, let newDesc {
                formatDescription = newDesc
            }
        }

        private func enqueueAVCCSampleBuffer(
            vclUnits: [Data],
            formatDesc: CMVideoFormatDescription,
            isIDR: Bool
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
                guard let self, self.isRunning, let layer = self.displayView?.displayLayer else { return }
                if #available(iOS 17.0, *) {
                    let renderer = layer.sampleBufferRenderer
                    if renderer.status == .failed || renderer.requiresFlushToResumeDecoding {
                        renderer.flush()
                        self.decodeQueue.async { [weak self] in
                            guard let self, self.isRunning else { return }
                            self.awaitingIDR = true
                            if self.telemetry.tryAcquireKeyframeRequest(nowMs: Self.nowMs()) {
                                TetherlyBridge.requestKeyframe()
                            }
                        }
                        return
                    }
                    renderer.enqueue(sampleBuffer)
                } else {
                    if layer.status == .failed || layer.requiresFlushToResumeDecoding {
                        layer.flush()
                        self.decodeQueue.async { [weak self] in
                            guard let self, self.isRunning else { return }
                            self.awaitingIDR = true
                            if self.telemetry.tryAcquireKeyframeRequest(nowMs: Self.nowMs()) {
                                TetherlyBridge.requestKeyframe()
                            }
                        }
                        return
                    }
                    layer.enqueue(sampleBuffer)
                }
            }
        }

        private func resetDecoderState(flushLayer: Bool, preserveGeneration: Bool = false) {
            if !preserveGeneration {
                lastGeneration = 0
                lastWidth = 0
                lastHeight = 0
                lastTelemetryEmitNs = 0
                telemetry.resetForReconnect(startedAtMs: Self.nowMs())
                publishTelemetry(telemetry.snapshot(nowMs: Self.nowMs()), force: true)
            }
            awaitingIDR = true
            formatDescription = nil
            cachedSPS = nil
            cachedPPS = nil

            guard flushLayer else { return }
            flushDisplayLayer()
        }

        private func flushDisplayLayer() {
            DispatchQueue.main.async { [weak self] in
                guard let layer = self?.displayView?.displayLayer else { return }
                if #available(iOS 17.0, *) {
                    layer.sampleBufferRenderer.flush()
                } else {
                    layer.flush()
                }
            }
        }

        private func publishTelemetry(_ snapshot: StreamTelemetrySnapshot, force: Bool) {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            if !force && lastTelemetryEmitNs > 0 && (nowNs &- lastTelemetryEmitNs) < 250_000_000 {
                return
            }
            lastTelemetryEmitNs = nowNs
            DispatchQueue.main.async { [weak self] in
                self?.onTelemetryUpdate?(snapshot)
            }
        }

        private static func nowMs() -> UInt64 {
            DispatchTime.now().uptimeNanoseconds / 1_000_000
        }
    }
}
