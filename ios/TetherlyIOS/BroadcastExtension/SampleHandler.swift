// SPDX-License-Identifier: Apache-2.0 OR MIT

import AudioToolbox
import CoreImage
import CoreMedia
import CoreVideo
import Darwin
import Foundation
import ImageIO
import os.log
import ReplayKit
import VideoToolbox

/// ReplayKit Broadcast Upload Extension architected for the strict 50 MB iOS Extension ceiling.
/// Scales & orients frames via hardware `VTPixelTransferSession` + `VTPixelRotationSession`
/// (with a lazy RGBA8 `CIContext` fallback) + `CVPixelBufferPool`, encodes H.264 via hardware
/// `VTCompressionSession`, converts AVCC to Annex-B, caches the latest IDR for static-screen refreshes,
/// captures `.audioApp` PCM S16LE chunks on a dedicated serial queue, and streams over the App Group
/// Unix domain socket (`mirror.sock`) while polling reverse 5B directives.
public final class SampleHandler: RPBroadcastSampleHandler {
    private static let logger = Logger(subsystem: "app.tetherly.ios.broadcast", category: "SampleHandler")

    private static var appGroupID: String {
        if let raw = Bundle.main.object(forInfoDictionaryKey: "TetherlyAppGroupID") as? String {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                return trimmed
            }
        }
        return "group.app.tetherly.shared"
    }

    private static let socketFileName = "mirror.sock"
    private static let defaultMaxLongSide = 1280
    private static let defaultBitrateBps = 2_500_000
    private static let defaultFps = 30
    private static let keyFrameInterval = 60
    private static let keyFrameIntervalSeconds = 2.0
    private static let maxAudioChunkBytes = 32_768
    private static let maxCachedIdrBytes = 512 * 1024
    private static let defaultScratchBufferBytes = 256 * 1024
    private static let maxScratchBufferBytes = 512 * 1024
    private static let socketUnreachableTimeoutNs: UInt64 = 6_000_000_000
    private static let connectStableGraceNs: UInt64 = 2_000_000_000
    private static let maxPendingAudioSamples = 4

    private enum VTRotationKind {
        case none
        case rotate(CFString)
    }

    private static let cmdRequestIdr: UInt8 = 1
    private static let cmdSetBitrateKbps: UInt8 = 2
    private static let cmdStop: UInt8 = 3
    private static let cmdSetFps: UInt8 = 4
    private static let cmdSetScalePct: UInt8 = 5

    // Hardware pixel transfer/rotation sessions; lazy 32BGRA + RGBA8 CIContext kept strictly as fallback.
    private var transferSession: VTPixelTransferSession?
    private var rotationSession: VTPixelRotationSession?
    private var configuredRotation: CGImagePropertyOrientation?
    private var preRotatePixelBufferPool: CVPixelBufferPool?
    private var preRotateWidth: Int32 = 0
    private var preRotateHeight: Int32 = 0
    private var fallbackBGRAPixelBuffer: CVPixelBuffer?
    private var fallbackBGRAWidth: Int = 0
    private var fallbackBGRAHeight: Int = 0
    private lazy var fallbackCIContext = CIContext(options: [
        .workingFormat: CIFormat.RGBA8,
        .workingColorSpace: NSNull(),
        .cacheIntermediates: false,
        .useSoftwareRenderer: false
    ])
    private lazy var fallbackColorSpace: CGColorSpace = CGColorSpaceCreateDeviceRGB()

    private let encodeQueue = DispatchQueue(
        label: "app.tetherly.ios.broadcast-encode",
        qos: .userInteractive
    )
    private let audioQueue = DispatchQueue(
        label: "app.tetherly.ios.broadcast-audio",
        qos: .userInteractive
    )
    private let busyLock = NSLock()
    private var isEncodingFrame = false
    private var isStopping = false

    private let audioBusyLock = NSLock()
    private var pendingAudioCount = 0

    // Lock order: socketWriteLock -> socketStateLock (never acquire socketWriteLock while holding socketStateLock).
    private let socketWriteLock = NSLock()
    private let socketStateLock = NSLock()

    private var compressionSession: VTCompressionSession?
    private var pixelBufferPool: CVPixelBufferPool?
    private var encodedWidth: Int32 = 0
    private var encodedHeight: Int32 = 0

    private var activeMaxLongSide: Int = defaultMaxLongSide
    private var activeBitrateBps: Int = defaultBitrateBps
    private var activeFps: Int = defaultFps
    private var minFrameIntervalNs: UInt64 = UInt64(1_000_000_000 / defaultFps)
    private var lastEncodedFrameNs: UInt64 = 0
    private var forceNextKeyframe = false

    private var socketFd: Int32 = -1
    private var readSource: DispatchSourceRead?
    private var lastConnectAttemptNs: UInt64 = 0
    private var firstConnectFailureNs: UInt64 = 0
    private var socketConnectedAtNs: UInt64 = 0
    private var reconnectCheckScheduled = false
    private var directiveBuf = [UInt8](repeating: 0, count: 5)
    private var directiveBufLen = 0

    private var lastEncodedIdrAnnexB: Data?
    private var lastEncodedIdrWidth: UInt16 = 0
    private var lastEncodedIdrHeight: UInt16 = 0

    private var annexBScratch = Data(capacity: 256 * 1024)
    private var framePacketScratch = Data(capacity: 256 * 1024)
    private var pcmScratch = Data(capacity: 32 * 1024)
    private var audioPacketScratch = Data(capacity: 32 * 1024)
    private var audioBufferListScratch: UnsafeMutableRawPointer?
    private var audioBufferListScratchCapacity = 0

    deinit {
        tearDownTransferAndRotation()
        audioBufferListScratch?.deallocate()
        audioBufferListScratch = nil
    }

    public override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        Darwin.signal(SIGPIPE, SIG_IGN)
        busyLock.lock()
        isStopping = false
        isEncodingFrame = false
        busyLock.unlock()

        encodeQueue.async { [weak self] in
            guard let self else { return }
            self.activeMaxLongSide = Self.defaultMaxLongSide
            self.activeBitrateBps = Self.defaultBitrateBps
            self.activeFps = Self.defaultFps
            self.minFrameIntervalNs = UInt64(1_000_000_000 / Self.defaultFps)
            self.lastEncodedFrameNs = 0
            self.lastConnectAttemptNs = 0
            self.firstConnectFailureNs = 0
            self.socketStateLock.lock()
            self.socketConnectedAtNs = 0
            self.socketStateLock.unlock()
            self.reconnectCheckScheduled = false
            self.clearCachedIdr()
            _ = self.ensureSocketConnected()
        }
    }

    public override func broadcastPaused() {
        // Nothing queued; ReplayKit stops delivering video samples while paused.
    }

    public override func broadcastResumed() {
        encodeQueue.async { [weak self] in
            _ = self?.ensureSocketConnected()
        }
    }

    public override func broadcastFinished() {
        busyLock.lock()
        isEncodingFrame = false
        isStopping = true
        busyLock.unlock()

        // Unblock any socket send waiting in SO_SNDTIMEO before draining audioQueue.
        closeSocket()
        audioQueue.sync {}
        encodeQueue.sync {
            tearDownEncoder()
            closeSocket()
        }
    }

    public override func processSampleBuffer(
        _ sampleBuffer: CMSampleBuffer,
        with sampleBufferType: RPSampleBufferType
    ) {
        busyLock.lock()
        let stopping = isStopping
        busyLock.unlock()
        guard !stopping else { return }

        switch sampleBufferType {
        case .video:
            guard let srcPixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

            busyLock.lock()
            if isEncodingFrame || isStopping {
                busyLock.unlock()
                return
            }
            isEncodingFrame = true
            busyLock.unlock()

            let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
            let orientation = Self.videoOrientation(from: sampleBuffer)

            // Retain the pixel buffer across async dispatch; `autoreleasepool` releases CI/VT temporaries immediately.
            encodeQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.busyLock.lock()
                    self.isEncodingFrame = false
                    self.busyLock.unlock()
                }
                autoreleasepool {
                    self.encodeAndStreamFrame(srcPixelBuffer, pts: pts, orientation: orientation)
                }
            }

        case .audioApp:
            audioBusyLock.lock()
            if pendingAudioCount >= Self.maxPendingAudioSamples {
                audioBusyLock.unlock()
                return
            }
            pendingAudioCount += 1
            audioBusyLock.unlock()

            audioQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.audioBusyLock.lock()
                    self.pendingAudioCount = max(0, self.pendingAudioCount - 1)
                    self.audioBusyLock.unlock()
                }
                autoreleasepool {
                    self.handleAudioSampleBuffer(sampleBuffer)
                }
            }

        case .audioMic:
            break

        @unknown default:
            break
        }
    }

    // MARK: - Video Encode & Stream Pipeline

    private func encodeAndStreamFrame(
        _ srcPixelBuffer: CVPixelBuffer,
        pts: CMTime,
        orientation: CGImagePropertyOrientation
    ) {
        guard ensureSocketConnected() else { return }
        pollDirectives()
        guard currentSocketFd() >= 0 else { return }

        let nowNs = DispatchTime.now().uptimeNanoseconds
        markConnectionStableIfEligible(nowNs: nowNs)
        if !forceNextKeyframe,
           minFrameIntervalNs > 0,
           lastEncodedFrameNs > 0,
           (nowNs &- lastEncodedFrameNs) < minFrameIntervalNs {
            return
        }

        let rawW = CVPixelBufferGetWidth(srcPixelBuffer)
        let rawH = CVPixelBufferGetHeight(srcPixelBuffer)
        guard rawW > 0, rawH > 0 else { return }

        let swapAxes = Self.isQuarterTurn(orientation)
        let srcW = swapAxes ? rawH : rawW
        let srcH = swapAxes ? rawW : rawH

        let (dstW, dstH) = Self.scaledEvenDimensions(
            width: srcW,
            height: srcH,
            maxLongSide: activeMaxLongSide
        )

        if compressionSession == nil || dstW != encodedWidth || dstH != encodedHeight {
            tearDownEncoder()
            guard configureEncoder(width: dstW, height: dstH) else { return }
        }

        guard let session = compressionSession else { return }

        let bufferToEncode: CVPixelBuffer
        if orientation == .up && srcW == Int(dstW) && srcH == Int(dstH) {
            // Exact upright match: zero-copy straight into VideoToolbox.
            bufferToEncode = srcPixelBuffer
        } else {
            guard let scaled = scalePixelBuffer(
                srcPixelBuffer,
                orientation: orientation,
                targetWidth: Int(dstW),
                targetHeight: Int(dstH)
            ) else {
                return
            }
            bufferToEncode = scaled
        }

        var frameProperties: CFDictionary?
        if forceNextKeyframe {
            forceNextKeyframe = false
            frameProperties = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
        }

        lastEncodedFrameNs = nowNs

        var flags = VTEncodeInfoFlags()
        let status = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: bufferToEncode,
            presentationTimeStamp: pts,
            duration: .invalid,
            frameProperties: frameProperties,
            sourceFrameRefcon: nil,
            infoFlagsOut: &flags
        )
        if status != noErr {
            tearDownEncoder()
        }
    }

    private func configureEncoder(width: Int32, height: Int32) -> Bool {
        var sessionOut: VTCompressionSession?
        let refcon = Unmanaged.passUnretained(self).toOpaque()

        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: Self.compressionOutputCallback,
            refcon: refcon,
            compressionSessionOut: &sessionOut
        )

        guard createStatus == noErr, let session = sessionOut else {
            return false
        }

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ProfileLevel,
            value: kVTProfileLevel_H264_Baseline_AutoLevel
        )
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
            value: NSNumber(value: Self.keyFrameInterval)
        )
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            value: NSNumber(value: Self.keyFrameIntervalSeconds)
        )
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_AverageBitRate,
            value: NSNumber(value: activeBitrateBps)
        )
        applyDataRateLimits(to: session, bitrateBps: activeBitrateBps)
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: activeFps)
        )

        VTCompressionSessionPrepareToEncodeFrames(session)

        compressionSession = session
        encodedWidth = width
        encodedHeight = height
        pixelBufferPool = Self.createPixelBufferPool(width: Int(width), height: Int(height))
        return true
    }

    private func applyDataRateLimits(to session: VTCompressionSession, bitrateBps: Int) {
        let limitBytesPerSec = max(32_768, (bitrateBps / 8) * 3 / 2)
        let limits: [NSNumber] = [NSNumber(value: limitBytesPerSec), NSNumber(value: 1)]
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_DataRateLimits,
            value: limits as CFArray
        )
    }

    private func tearDownEncoder() {
        if let session = compressionSession {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
            compressionSession = nil
        }
        pixelBufferPool = nil
        tearDownTransferAndRotation()
        encodedWidth = 0
        encodedHeight = 0
        clearCachedIdr()
        annexBScratch = Data(capacity: Self.defaultScratchBufferBytes)
        framePacketScratch = Data(capacity: Self.defaultScratchBufferBytes)
    }

    private func tearDownTransferAndRotation() {
        if let transfer = transferSession {
            VTPixelTransferSessionInvalidate(transfer)
            transferSession = nil
        }
        if let rotation = rotationSession {
            VTPixelRotationSessionInvalidate(rotation)
            rotationSession = nil
        }
        configuredRotation = nil
        preRotatePixelBufferPool = nil
        preRotateWidth = 0
        preRotateHeight = 0
        fallbackBGRAPixelBuffer = nil
        fallbackBGRAWidth = 0
        fallbackBGRAHeight = 0
    }

    private func clearCachedIdr() {
        lastEncodedIdrAnnexB = nil
        lastEncodedIdrWidth = 0
        lastEncodedIdrHeight = 0
    }

    private func ensureTransferSession() -> VTPixelTransferSession? {
        if let existing = transferSession {
            return existing
        }
        var out: VTPixelTransferSession?
        let status = VTPixelTransferSessionCreate(
            allocator: kCFAllocatorDefault,
            pixelTransferSessionOut: &out
        )
        guard status == noErr, let session = out else {
            return nil
        }
        VTSessionSetProperty(
            session,
            key: kVTPixelTransferPropertyKey_ScalingMode,
            value: kVTScalingMode_Normal
        )
        transferSession = session
        return session
    }

    private func ensureRotationSession(angle: CFString, orientation: CGImagePropertyOrientation) -> VTPixelRotationSession? {
        let session: VTPixelRotationSession
        if let existing = rotationSession {
            session = existing
        } else {
            var out: VTPixelRotationSession?
            let status = VTPixelRotationSessionCreate(kCFAllocatorDefault, &out)
            guard status == noErr, let created = out else {
                return nil
            }
            rotationSession = created
            session = created
            configuredRotation = nil
        }
        if configuredRotation != orientation {
            let status = VTSessionSetProperty(
                session,
                key: kVTPixelRotationPropertyKey_Rotation,
                value: angle
            )
            if status != noErr {
                return nil
            }
            VTSessionSetProperty(
                session,
                key: kVTPixelRotationPropertyKey_FlipHorizontalOrientation,
                value: kCFBooleanFalse
            )
            VTSessionSetProperty(
                session,
                key: kVTPixelRotationPropertyKey_FlipVerticalOrientation,
                value: kCFBooleanFalse
            )
            configuredRotation = orientation
        }
        return session
    }

    private func ensurePreRotatePixelBufferPool(width: Int32, height: Int32) -> CVPixelBufferPool? {
        if let existing = preRotatePixelBufferPool,
           preRotateWidth == width,
           preRotateHeight == height {
            return existing
        }
        let created = Self.createPixelBufferPool(width: Int(width), height: Int(height), minimumBufferCount: 1)
        preRotatePixelBufferPool = created
        preRotateWidth = created != nil ? width : 0
        preRotateHeight = created != nil ? height : 0
        return created
    }

    private static func vtRotationKind(for orientation: CGImagePropertyOrientation) -> VTRotationKind? {
        switch orientation {
        case .up:
            return .none
        case .down:
            return .rotate(kVTRotation_180)
        case .right:
            return .rotate(kVTRotation_CW90)
        case .left:
            return .rotate(kVTRotation_CCW90)
        case .upMirrored, .downMirrored, .leftMirrored, .rightMirrored:
            return nil
        }
    }

    private func scalePixelBuffer(
        _ src: CVPixelBuffer,
        orientation: CGImagePropertyOrientation,
        targetWidth: Int,
        targetHeight: Int
    ) -> CVPixelBuffer? {
        guard let pool = pixelBufferPool else { return nil }
        var dstOut: CVPixelBuffer?
        let poolStatus = CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &dstOut)
        guard poolStatus == kCVReturnSuccess, let dst = dstOut else {
            return nil
        }

        if let rotationKind = Self.vtRotationKind(for: orientation) {
            switch rotationKind {
            case .none:
                if let transfer = ensureTransferSession(),
                   VTPixelTransferSessionTransferImage(transfer, from: src, to: dst) == noErr {
                    return dst
                }

            case .rotate(let angle):
                let rawW = CVPixelBufferGetWidth(src)
                let rawH = CVPixelBufferGetHeight(src)
                let swapAxes = Self.isQuarterTurn(orientation)
                let preRotateW = swapAxes ? targetHeight : targetWidth
                let preRotateH = swapAxes ? targetWidth : targetHeight

                if rawW == preRotateW && rawH == preRotateH {
                    if let rotation = ensureRotationSession(angle: angle, orientation: orientation),
                       VTPixelRotationSessionRotateImage(rotation, src, dst) == noErr {
                        return dst
                    }
                } else if let transfer = ensureTransferSession(),
                          let intermediatePool = ensurePreRotatePixelBufferPool(
                              width: Int32(preRotateW),
                              height: Int32(preRotateH)
                          ) {
                    var midOut: CVPixelBuffer?
                    let midStatus = CVPixelBufferPoolCreatePixelBuffer(
                        kCFAllocatorDefault,
                        intermediatePool,
                        &midOut
                    )
                    if midStatus == kCVReturnSuccess,
                       let mid = midOut,
                       VTPixelTransferSessionTransferImage(transfer, from: src, to: mid) == noErr,
                       let rotation = ensureRotationSession(angle: angle, orientation: orientation),
                       VTPixelRotationSessionRotateImage(rotation, mid, dst) == noErr {
                        return dst
                    }
                }
            }
        }

        return renderWithFallbackCIContext(
            src,
            into: dst,
            orientation: orientation,
            targetWidth: targetWidth,
            targetHeight: targetHeight
        )
    }

    private func ensureFallbackBGRAPixelBuffer(width: Int, height: Int) -> CVPixelBuffer? {
        if let existing = fallbackBGRAPixelBuffer,
           fallbackBGRAWidth == width,
           fallbackBGRAHeight == height {
            return existing
        }
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey: width,
            kCVPixelBufferHeightKey: height,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        var bufferOut: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            attrs as CFDictionary,
            &bufferOut
        )
        guard status == kCVReturnSuccess, let buffer = bufferOut else {
            fallbackBGRAPixelBuffer = nil
            fallbackBGRAWidth = 0
            fallbackBGRAHeight = 0
            return nil
        }
        fallbackBGRAPixelBuffer = buffer
        fallbackBGRAWidth = width
        fallbackBGRAHeight = height
        return buffer
    }

    private func renderWithFallbackCIContext(
        _ src: CVPixelBuffer,
        into dst: CVPixelBuffer,
        orientation: CGImagePropertyOrientation,
        targetWidth: Int,
        targetHeight: Int
    ) -> CVPixelBuffer? {
        guard let bgraScratch = ensureFallbackBGRAPixelBuffer(width: targetWidth, height: targetHeight),
              let transfer = ensureTransferSession() else {
            return nil
        }
        var ciImage = CIImage(cvPixelBuffer: src)
        if orientation != .up {
            ciImage = ciImage.oriented(orientation)
        }
        let extent = ciImage.extent
        guard extent.width > 0, extent.height > 0 else { return nil }

        if extent.origin.x != 0 || extent.origin.y != 0 {
            ciImage = ciImage.transformed(
                by: CGAffineTransform(translationX: -extent.origin.x, y: -extent.origin.y)
            )
        }
        let sx = CGFloat(targetWidth) / extent.width
        let sy = CGFloat(targetHeight) / extent.height
        if abs(sx - 1.0) > 0.0001 || abs(sy - 1.0) > 0.0001 {
            ciImage = ciImage.transformed(by: CGAffineTransform(scaleX: sx, y: sy))
        }

        fallbackCIContext.render(
            ciImage,
            to: bgraScratch,
            bounds: CGRect(x: 0, y: 0, width: targetWidth, height: targetHeight),
            colorSpace: fallbackColorSpace
        )
        guard VTPixelTransferSessionTransferImage(transfer, from: bgraScratch, to: dst) == noErr else {
            return nil
        }
        return dst
    }

    private static func videoOrientation(from sampleBuffer: CMSampleBuffer) -> CGImagePropertyOrientation {
        guard let raw = CMGetAttachment(
            sampleBuffer,
            key: RPVideoSampleOrientationKey as CFString,
            attachmentModeOut: nil
        ) as? NSNumber else {
            return .up
        }
        return CGImagePropertyOrientation(rawValue: raw.uint32Value) ?? .up
    }

    private static func isQuarterTurn(_ orientation: CGImagePropertyOrientation) -> Bool {
        switch orientation {
        case .left, .right, .leftMirrored, .rightMirrored:
            return true
        default:
            return false
        }
    }

    private static func createPixelBufferPool(
        width: Int,
        height: Int,
        minimumBufferCount: Int = 3
    ) -> CVPixelBufferPool? {
        let poolAttrs: [CFString: Any] = [
            kCVPixelBufferPoolMinimumBufferCountKey: minimumBufferCount
        ]
        let pixelAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelBufferWidthKey: width,
            kCVPixelBufferHeightKey: height,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        var poolOut: CVPixelBufferPool?
        let status = CVPixelBufferPoolCreate(
            kCFAllocatorDefault,
            poolAttrs as CFDictionary,
            pixelAttrs as CFDictionary,
            &poolOut
        )
        return status == kCVReturnSuccess ? poolOut : nil
    }

    private static func scaledEvenDimensions(
        width: Int,
        height: Int,
        maxLongSide: Int
    ) -> (Int32, Int32) {
        let longSide = max(width, height)
        let scale = longSide > maxLongSide ? (Double(maxLongSide) / Double(longSide)) : 1.0
        let w = max(2, (Int((Double(width) * scale).rounded()) & ~1))
        let h = max(2, (Int((Double(height) * scale).rounded()) & ~1))
        return (Int32(w), Int32(h))
    }

    // MARK: - VTCompressionOutputCallback (AVCC -> Annex-B -> Unix Socket)

    private static let compressionOutputCallback: VTCompressionOutputCallback = {
        outputCallbackRefCon,
        _,
        status,
        infoFlags,
        sampleBuffer in
        guard status == noErr,
              !infoFlags.contains(.frameDropped),
              let refcon = outputCallbackRefCon,
              let sampleBuffer,
              CMSampleBufferDataIsReady(sampleBuffer) else {
            return
        }
        let handler = Unmanaged<SampleHandler>.fromOpaque(refcon).takeUnretainedValue()
        handler.encodeQueue.async {
            autoreleasepool {
                handler.handleEncodedSampleBuffer(sampleBuffer)
            }
        }
    }

    private static func resetScratchData(_ data: inout Data, defaultCapacity: Int) {
        if data.count > maxScratchBufferBytes {
            data = Data(capacity: defaultCapacity)
        } else {
            data.removeAll(keepingCapacity: true)
        }
    }

    private func handleEncodedSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard currentSocketFd() >= 0 else { return }

        let isIDR = Self.isKeyFrame(sampleBuffer)
        annexBScratch.removeAll(keepingCapacity: true)
        defer {
            Self.resetScratchData(&annexBScratch, defaultCapacity: Self.defaultScratchBufferBytes)
        }

        var outWidth = max(0, encodedWidth)
        var outHeight = max(0, encodedHeight)
        if let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            let dims = CMVideoFormatDescriptionGetDimensions(formatDesc)
            if dims.width > 0 && dims.height > 0 {
                outWidth = dims.width
                outHeight = dims.height
            }
            if isIDR {
                appendH264ParameterSets(from: formatDesc, into: &annexBScratch)
            }
        }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        guard appendAVCCAsAnnexB(from: blockBuffer, into: &annexBScratch), !annexBScratch.isEmpty else {
            return
        }

        let w = UInt16(clamping: outWidth)
        let h = UInt16(clamping: outHeight)
        guard w > 0, h > 0 else { return }

        if isIDR {
            if annexBScratch.count <= Self.maxCachedIdrBytes {
                lastEncodedIdrAnnexB = Data(annexBScratch)
                lastEncodedIdrWidth = w
                lastEncodedIdrHeight = h
            } else {
                clearCachedIdr()
            }
        }

        writeFramePacket(isIDR: isIDR, width: w, height: h, annexB: annexBScratch)
    }

    private static func isKeyFrame(_ sampleBuffer: CMSampleBuffer) -> Bool {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(
            sampleBuffer,
            createIfNecessary: false
        ) as? [[CFString: Any]], let first = attachments.first else {
            return true
        }
        let notSync = (first[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        return !notSync
    }

    private func appendH264ParameterSets(from formatDesc: CMFormatDescription, into out: inout Data) {
        var paramCount = 0
        let countStatus = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            formatDesc,
            parameterSetIndex: 0,
            parameterSetPointerOut: nil,
            parameterSetSizeOut: nil,
            parameterSetCountOut: &paramCount,
            nalUnitHeaderLengthOut: nil
        )
        guard countStatus == noErr, paramCount > 0 else { return }

        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        for idx in 0..<paramCount {
            var ptr: UnsafePointer<UInt8>?
            var size = 0
            let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                formatDesc,
                parameterSetIndex: idx,
                parameterSetPointerOut: &ptr,
                parameterSetSizeOut: &size,
                parameterSetCountOut: nil,
                nalUnitHeaderLengthOut: nil
            )
            if status == noErr, let ptr, size > 0 {
                out.append(contentsOf: startCode)
                out.append(ptr, count: size)
            }
        }
    }

    private func appendAVCCAsAnnexB(from blockBuffer: CMBlockBuffer, into out: inout Data) -> Bool {
        let totalLength = CMBlockBufferGetDataLength(blockBuffer)
        guard totalLength >= 4 else { return false }

        var lengthAtOffset = 0
        var totalCheck = 0
        var rawPtr: UnsafeMutablePointer<CChar>?
        let ptrStatus = CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: &lengthAtOffset,
            totalLengthOut: &totalCheck,
            dataPointerOut: &rawPtr
        )

        if ptrStatus == kCMBlockBufferNoErr, lengthAtOffset == totalLength, let rawPtr {
            rawPtr.withMemoryRebound(to: UInt8.self, capacity: totalLength) { bytes in
                convertAVCCBytes(bytes, length: totalLength, into: &out)
            }
            return true
        }

        // Fallback for non-contiguous CMBlockBuffer
        var contiguous = [UInt8](repeating: 0, count: totalLength)
        let copyStatus = contiguous.withUnsafeMutableBytes { dst -> OSStatus in
            guard let base = dst.baseAddress else { return kCMBlockBufferBadLengthParameterErr }
            return CMBlockBufferCopyDataBytes(
                blockBuffer,
                atOffset: 0,
                dataLength: totalLength,
                destination: base
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return false }
        contiguous.withUnsafeBufferPointer { buf in
            if let base = buf.baseAddress {
                convertAVCCBytes(base, length: totalLength, into: &out)
            }
        }
        return true
    }

    private func convertAVCCBytes(_ bytes: UnsafePointer<UInt8>, length: Int, into out: inout Data) {
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        var offset = 0
        while offset + 4 <= length {
            let nalLen = (Int(bytes[offset]) << 24)
                | (Int(bytes[offset + 1]) << 16)
                | (Int(bytes[offset + 2]) << 8)
                | Int(bytes[offset + 3])
            offset += 4
            guard nalLen > 0, nalLen <= length - offset else { break }
            out.append(contentsOf: startCode)
            out.append(bytes.advanced(by: offset), count: nalLen)
            offset += nalLen
        }
    }

    // MARK: - App Audio Capture (.audioApp -> S16LE -> Unix Socket)

    private func handleAudioSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        busyLock.lock()
        let stopping = isStopping
        busyLock.unlock()
        guard !stopping, currentSocketFd() >= 0 else { return }

        guard let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc) else {
            return
        }
        let asbd = asbdPtr.pointee
        guard asbd.mFormatID == kAudioFormatLinearPCM else { return }

        let sampleRate = UInt32(asbd.mSampleRate.rounded())
        guard (8_000...192_000).contains(sampleRate) else { return }

        let srcChannels = Int(asbd.mChannelsPerFrame)
        guard srcChannels >= 1 else { return }

        let bitsPerChannel = Int(asbd.mBitsPerChannel)
        let flags = asbd.mFormatFlags
        let isFloat = (flags & kAudioFormatFlagIsFloat) != 0
        let isSignedInt = (flags & kAudioFormatFlagIsSignedInteger) != 0
        let isBigEndian = (flags & kAudioFormatFlagIsBigEndian) != 0
        let isNonInterleaved = (flags & kAudioFormatFlagIsNonInterleaved) != 0

        guard (isFloat && bitsPerChannel == 32) || (!isFloat && isSignedInt && bitsPerChannel == 16) else {
            return
        }

        var neededSize = 0
        let sizeStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: &neededSize,
            bufferListOut: nil,
            bufferListSize: 0,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: 0,
            blockBufferOut: nil
        )
        guard sizeStatus == noErr, neededSize >= MemoryLayout<AudioBufferList>.size else {
            return
        }

        if audioBufferListScratchCapacity < neededSize {
            audioBufferListScratch?.deallocate()
            audioBufferListScratch = UnsafeMutableRawPointer.allocate(
                byteCount: neededSize,
                alignment: MemoryLayout<AudioBufferList>.alignment
            )
            audioBufferListScratchCapacity = neededSize
        }
        guard let ablRaw = audioBufferListScratch else { return }
        let ablPtr = ablRaw.assumingMemoryBound(to: AudioBufferList.self)

        let outChannels = min(srcChannels, 2)
        let bytesPerSample = bitsPerChannel / 8

        var retainedBlockBuffer: CMBlockBuffer?
        let listStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: neededSize,
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &retainedBlockBuffer
        )
        guard listStatus == noErr else { return }

        let copiedAudio = withExtendedLifetime(retainedBlockBuffer) { () -> Bool in
            let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
            pcmScratch.removeAll(keepingCapacity: true)

            if !isNonInterleaved {
                guard let firstBuf = buffers.first,
                      let rawPtr = firstBuf.mData else {
                    return false
                }
                let byteCount = Int(firstBuf.mDataByteSize)
                let frameCount = byteCount / (srcChannels * bytesPerSample)
                guard frameCount > 0 else { return false }

                let srcBytes = rawPtr.assumingMemoryBound(to: UInt8.self)
                if !isFloat && !isBigEndian && srcChannels <= 2 && bitsPerChannel == 16 {
                    pcmScratch.append(srcBytes, count: frameCount * srcChannels * 2)
                } else {
                    for frame in 0..<frameCount {
                        for ch in 0..<outChannels {
                            let offset = (frame * srcChannels + ch) * bytesPerSample
                            let sample = Self.readPCMAsInt16(
                                srcBytes,
                                offset: offset,
                                isFloat: isFloat,
                                isBigEndian: isBigEndian
                            )
                            let u16 = UInt16(bitPattern: sample)
                            pcmScratch.append(UInt8(u16 & 0xFF))
                            pcmScratch.append(UInt8(u16 >> 8))
                        }
                    }
                }
            } else {
                guard buffers.count >= outChannels else { return false }
                var frameCount = Int.max
                for ch in 0..<outChannels {
                    guard buffers[ch].mData != nil else { return false }
                    let chFrames = Int(buffers[ch].mDataByteSize) / bytesPerSample
                    frameCount = min(frameCount, chFrames)
                }
                guard frameCount > 0, frameCount != Int.max else { return false }

                for frame in 0..<frameCount {
                    for ch in 0..<outChannels {
                        guard let chPtr = buffers[ch].mData else { return false }
                        let chBytes = chPtr.assumingMemoryBound(to: UInt8.self)
                        let sample = Self.readPCMAsInt16(
                            chBytes,
                            offset: frame * bytesPerSample,
                            isFloat: isFloat,
                            isBigEndian: isBigEndian
                        )
                        let u16 = UInt16(bitPattern: sample)
                        pcmScratch.append(UInt8(u16 & 0xFF))
                        pcmScratch.append(UInt8(u16 >> 8))
                    }
                }
            }

            return !pcmScratch.isEmpty
        }

        guard copiedAudio, !pcmScratch.isEmpty else { return }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let basePtsUs: UInt64
        if pts.isValid && pts.isNumeric && pts.seconds >= 0 {
            basePtsUs = UInt64((pts.seconds * 1_000_000.0).rounded())
        } else {
            basePtsUs = DispatchTime.now().uptimeNanoseconds / 1_000
        }

        let frameBytes = outChannels * 2
        let alignedMaxChunk = (Self.maxAudioChunkBytes / frameBytes) * frameBytes
        var offset = 0
        let total = pcmScratch.count
        let rateF = Double(sampleRate)

        while offset < total {
            let chunkLen = min(alignedMaxChunk, total - offset)
            let frameOffset = offset / frameBytes
            let chunkPtsUs = basePtsUs &+ UInt64((Double(frameOffset) / rateF) * 1_000_000.0)
            writeAudioPacket(
                ptsUs: chunkPtsUs,
                sampleRate: sampleRate,
                channels: UInt8(outChannels),
                pcm: pcmScratch,
                range: offset..<(offset + chunkLen)
            )
            offset += chunkLen
        }
    }

    private static func readPCMAsInt16(
        _ bytes: UnsafePointer<UInt8>,
        offset: Int,
        isFloat: Bool,
        isBigEndian: Bool
    ) -> Int16 {
        if isFloat {
            let bits: UInt32
            if isBigEndian {
                bits = (UInt32(bytes[offset]) << 24)
                    | (UInt32(bytes[offset + 1]) << 16)
                    | (UInt32(bytes[offset + 2]) << 8)
                    | UInt32(bytes[offset + 3])
            } else {
                bits = UInt32(bytes[offset])
                    | (UInt32(bytes[offset + 1]) << 8)
                    | (UInt32(bytes[offset + 2]) << 16)
                    | (UInt32(bytes[offset + 3]) << 24)
            }
            let f = Float(bitPattern: bits)
            guard f.isFinite else { return 0 }
            let clamped = min(max(f, -1.0), 1.0)
            if clamped <= -1.0 { return Int16.min }
            if clamped >= 1.0 { return Int16.max }
            return Int16((clamped * 32767.0).rounded())
        } else {
            let u16: UInt16
            if isBigEndian {
                u16 = (UInt16(bytes[offset]) << 8) | UInt16(bytes[offset + 1])
            } else {
                u16 = UInt16(bytes[offset]) | (UInt16(bytes[offset + 1]) << 8)
            }
            return Int16(bitPattern: u16)
        }
    }

    // MARK: - App Group Unix Domain Socket Client & Reverse Directives

    private func currentSocketFd() -> Int32 {
        socketStateLock.lock()
        let fd = socketFd
        socketStateLock.unlock()
        return fd
    }

    @discardableResult
    private func ensureSocketConnected() -> Bool {
        if currentSocketFd() >= 0 { return true }

        busyLock.lock()
        let stopping = isStopping
        busyLock.unlock()
        if stopping { return false }

        let nowNs = DispatchTime.now().uptimeNanoseconds
        if lastConnectAttemptNs > 0 && nowNs >= lastConnectAttemptNs && (nowNs - lastConnectAttemptNs) < 250_000_000 {
            return false
        }
        lastConnectAttemptNs = nowNs

        guard let containerURL = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: Self.appGroupID
        ) else {
            recordConnectFailureAndAbortIfTimedOut(
                nowNs: nowNs,
                reason: "未配置 App Group (\(Self.appGroupID))，无法启动投屏"
            )
            return false
        }

        let sockPath = containerURL.appendingPathComponent(Self.socketFileName).path
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            recordConnectFailureAndAbortIfTimedOut(
                nowNs: nowNs,
                reason: "无法创建投屏本地通信套接字"
            )
            return false
        }

        var noSigPipe: Int32 = 1
        Darwin.setsockopt(
            fd,
            SOL_SOCKET,
            SO_NOSIGPIPE,
            &noSigPipe,
            socklen_t(MemoryLayout<Int32>.size)
        )
        var sndTimeout = timeval(tv_sec: 2, tv_usec: 0)
        Darwin.setsockopt(
            fd,
            SOL_SOCKET,
            SO_SNDTIMEO,
            &sndTimeout,
            socklen_t(MemoryLayout<timeval>.size)
        )

        var addr = sockaddr_un()
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        addr.sun_family = sa_family_t(AF_UNIX)

        let pathBytes = Array(sockPath.utf8)
        let maxSunPath = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxSunPath else {
            Darwin.close(fd)
            recordConnectFailureAndAbortIfTimedOut(
                nowNs: nowNs,
                reason: "App Group socket 路径过长"
            )
            return false
        }

        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            _ = raw.initializeMemory(as: UInt8.self, repeating: 0)
            for (idx, b) in pathBytes.enumerated() {
                raw[idx] = b
            }
        }

        let res = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                Darwin.connect(fd, sockPtr, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard res == 0 else {
            Darwin.close(fd)
            recordConnectFailureAndAbortIfTimedOut(
                nowNs: nowNs,
                reason: "无法连接 Tetherly 主应用投屏通道，请确认主应用已打开并连接电脑"
            )
            return false
        }

        let src = DispatchSource.makeReadSource(fileDescriptor: fd, queue: encodeQueue)
        src.setEventHandler { [weak self] in
            self?.pollDirectives()
        }
        src.setCancelHandler {
            Darwin.close(fd)
        }
        socketStateLock.lock()
        socketConnectedAtNs = nowNs
        reconnectCheckScheduled = false
        socketFd = fd
        directiveBufLen = 0
        readSource = src
        socketStateLock.unlock()
        src.resume()
        return true
    }

    private func markConnectionStableIfEligible(nowNs: UInt64) {
        socketStateLock.lock()
        let connectedAt = socketConnectedAtNs
        socketStateLock.unlock()
        guard firstConnectFailureNs != 0,
              connectedAt > 0,
              nowNs >= connectedAt,
              (nowNs - connectedAt) >= Self.connectStableGraceNs else {
            return
        }
        firstConnectFailureNs = 0
    }

    private func recordConnectFailureAndAbortIfTimedOut(nowNs: UInt64, reason: String) {
        busyLock.lock()
        let stopping = isStopping
        busyLock.unlock()
        if stopping { return }

        if firstConnectFailureNs == 0 {
            firstConnectFailureNs = nowNs
        }
        if (nowNs &- firstConnectFailureNs) >= Self.socketUnreachableTimeoutNs {
            abortBroadcast(code: 1, message: reason)
            return
        }
        guard !reconnectCheckScheduled else { return }
        reconnectCheckScheduled = true
        encodeQueue.asyncAfter(deadline: .now() + .milliseconds(350)) { [weak self] in
            guard let self else { return }
            self.reconnectCheckScheduled = false
            _ = self.ensureSocketConnected()
        }
    }

    private func abortBroadcast(code: Int, message: String) {
        busyLock.lock()
        let alreadyStopping = isStopping
        isStopping = true
        isEncodingFrame = false
        busyLock.unlock()
        guard !alreadyStopping else { return }

        tearDownEncoder()
        closeSocket()
        finishBroadcastWithError(
            NSError(
                domain: "app.tetherly.ios.broadcast",
                code: code,
                userInfo: [NSLocalizedDescriptionKey: message]
            )
        )
    }

    private func pollDirectives() {
        while true {
            let fd = currentSocketFd()
            guard fd >= 0 else { break }
            let remaining = directiveBuf.count - directiveBufLen
            let n = directiveBuf.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return -1 }
                return Darwin.recv(
                    fd,
                    base.advanced(by: directiveBufLen),
                    remaining,
                    MSG_DONTWAIT
                )
            }
            if n > 0 {
                directiveBufLen += n
                if directiveBufLen == 5 {
                    let cmd = directiveBuf[0]
                    let arg = UInt32(directiveBuf[1])
                        | (UInt32(directiveBuf[2]) << 8)
                        | (UInt32(directiveBuf[3]) << 16)
                        | (UInt32(directiveBuf[4]) << 24)
                    directiveBufLen = 0
                    applyDirective(cmd: cmd, arg: arg)
                }
            } else if n == 0 {
                let nowNs = DispatchTime.now().uptimeNanoseconds
                Self.logger.warning("Broadcast socket closed unexpectedly (EOF)")
                markConnectionStableIfEligible(nowNs: nowNs)
                closeSocket(expectedFd: fd)
                recordConnectFailureAndAbortIfTimedOut(
                    nowNs: nowNs,
                    reason: "主应用投屏连接已断开，屏幕广播已自动停止"
                )
                return
            } else {
                if errno == EINTR { continue }
                if errno == EAGAIN || errno == EWOULDBLOCK { break }
                let errCode = errno
                let nowNs = DispatchTime.now().uptimeNanoseconds
                Self.logger.warning("Broadcast socket recv error: \(errCode)")
                markConnectionStableIfEligible(nowNs: nowNs)
                closeSocket(expectedFd: fd)
                recordConnectFailureAndAbortIfTimedOut(
                    nowNs: nowNs,
                    reason: "主应用投屏通道异常断开，屏幕广播已自动停止"
                )
                return
            }
        }
    }

    private func applyDirective(cmd: UInt8, arg: UInt32) {
        switch cmd {
        case Self.cmdRequestIdr:
            forceNextKeyframe = true
            if currentSocketFd() >= 0,
               let cachedIdr = lastEncodedIdrAnnexB,
               !cachedIdr.isEmpty,
               lastEncodedIdrWidth > 0,
               lastEncodedIdrHeight > 0 {
                writeFramePacket(
                    isIDR: true,
                    width: lastEncodedIdrWidth,
                    height: lastEncodedIdrHeight,
                    annexB: cachedIdr
                )
            }

        case Self.cmdSetBitrateKbps:
            let clampedKbps = min(max(Int(arg), 300), 16_000)
            activeBitrateBps = clampedKbps * 1000
            if let session = compressionSession {
                VTSessionSetProperty(
                    session,
                    key: kVTCompressionPropertyKey_AverageBitRate,
                    value: NSNumber(value: activeBitrateBps)
                )
                applyDataRateLimits(to: session, bitrateBps: activeBitrateBps)
            }

        case Self.cmdStop:
            abortBroadcast(code: 0, message: "已停止屏幕广播投屏")

        case Self.cmdSetFps:
            let clampedFps = min(max(Int(arg), 5), 60)
            activeFps = clampedFps
            minFrameIntervalNs = UInt64(1_000_000_000 / clampedFps)
            if let session = compressionSession {
                VTSessionSetProperty(
                    session,
                    key: kVTCompressionPropertyKey_ExpectedFrameRate,
                    value: NSNumber(value: activeFps)
                )
            }

        case Self.cmdSetScalePct:
            let clampedPct = min(max(Int(arg), 25), 100)
            activeMaxLongSide = max(320, (Self.defaultMaxLongSide * clampedPct) / 100)

        default:
            break
        }
    }

    private func writeFramePacket(isIDR: Bool, width: UInt16, height: UInt16, annexB: Data) {
        guard currentSocketFd() >= 0 else { return }

        framePacketScratch.removeAll(keepingCapacity: true)
        defer {
            Self.resetScratchData(&framePacketScratch, defaultCapacity: Self.defaultScratchBufferBytes)
        }
        var lenLE = UInt32(annexB.count).littleEndian
        var wLE = width.littleEndian
        var hLE = height.littleEndian
        let kindByte: UInt8 = isIDR ? 1 : 0

        withUnsafeBytes(of: &lenLE) { framePacketScratch.append(contentsOf: $0) }
        framePacketScratch.append(kindByte)
        withUnsafeBytes(of: &wLE) { framePacketScratch.append(contentsOf: $0) }
        withUnsafeBytes(of: &hLE) { framePacketScratch.append(contentsOf: $0) }
        framePacketScratch.append(annexB)

        if sendAll(framePacketScratch) {
            markConnectionStableIfEligible(nowNs: DispatchTime.now().uptimeNanoseconds)
        }
    }

    private func writeAudioPacket(
        ptsUs: UInt64,
        sampleRate: UInt32,
        channels: UInt8,
        pcm: Data,
        range: Range<Int>
    ) {
        guard currentSocketFd() >= 0 else { return }

        audioPacketScratch.removeAll(keepingCapacity: true)
        let payloadLen = 13 + range.count
        var lenLE = UInt32(payloadLen).littleEndian
        var zero16: UInt16 = 0
        var ptsLE = ptsUs.littleEndian
        var rateLE = sampleRate.littleEndian

        withUnsafeBytes(of: &lenLE) { audioPacketScratch.append(contentsOf: $0) }
        audioPacketScratch.append(2) // kind = audioPCM
        withUnsafeBytes(of: &zero16) { audioPacketScratch.append(contentsOf: $0) }
        withUnsafeBytes(of: &zero16) { audioPacketScratch.append(contentsOf: $0) }
        withUnsafeBytes(of: &ptsLE) { audioPacketScratch.append(contentsOf: $0) }
        withUnsafeBytes(of: &rateLE) { audioPacketScratch.append(contentsOf: $0) }
        audioPacketScratch.append(channels)
        audioPacketScratch.append(pcm[range])

        sendAll(audioPacketScratch)
    }

    @discardableResult
    private func sendAll(_ packet: Data) -> Bool {
        socketWriteLock.lock()
        let fd = currentSocketFd()
        guard fd >= 0 else {
            socketWriteLock.unlock()
            return false
        }

        let total = packet.count
        var sent = 0
        let ok = packet.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return false }
            while sent < total {
                let n = Darwin.send(fd, base.advanced(by: sent), total - sent, 0)
                if n > 0 {
                    sent += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
        socketWriteLock.unlock()

        if !ok {
            encodeQueue.async { [weak self] in
                guard let self else { return }
                if self.currentSocketFd() == fd {
                    self.pollDirectives()
                }
                self.busyLock.lock()
                let stopping = self.isStopping
                self.busyLock.unlock()
                guard !stopping else { return }
                guard self.currentSocketFd() == fd else { return }
                let nowNs = DispatchTime.now().uptimeNanoseconds
                self.markConnectionStableIfEligible(nowNs: nowNs)
                self.closeSocket(expectedFd: fd)
                self.recordConnectFailureAndAbortIfTimedOut(
                    nowNs: nowNs,
                    reason: "主应用投屏通道发送失败，屏幕广播已自动停止"
                )
            }
        }
        return ok
    }

    private func closeSocket(expectedFd: Int32? = nil) {
        socketStateLock.lock()
        let fd = socketFd
        if fd < 0 || (expectedFd != nil && fd != expectedFd) {
            socketStateLock.unlock()
            return
        }
        let src = readSource
        readSource = nil
        socketFd = -1
        socketConnectedAtNs = 0
        socketStateLock.unlock()

        // Wake any blocked send on another queue before draining socketWriteLock and closing fd.
        Darwin.shutdown(fd, SHUT_RDWR)
        socketWriteLock.lock()
        socketWriteLock.unlock()

        if let src {
            src.cancel()
        } else {
            Darwin.close(fd)
        }
    }
}
