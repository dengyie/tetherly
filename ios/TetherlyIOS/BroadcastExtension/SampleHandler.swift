// SPDX-License-Identifier: Apache-2.0 OR MIT

import CoreImage
import CoreMedia
import CoreVideo
import Darwin
import Foundation
import ReplayKit
import VideoToolbox

/// ReplayKit Broadcast Upload Extension architected for the strict 50 MB iOS Extension ceiling.
/// Scales frames via a single reused `CIContext` + `CVPixelBufferPool`, encodes H.264 via hardware
/// `VTCompressionSession`, converts AVCC to Annex-B, and streams `[u32le len][u8 is_idr][u16le w][u16le h][annex_b]`
/// directly over the App Group Unix domain socket (`group.app.tetherly.shared/mirror.sock`) with zero buffering.
public final class SampleHandler: RPBroadcastSampleHandler {
    private static let appGroupID = "group.app.tetherly.shared"
    private static let socketFileName = "mirror.sock"
    private static let maxLongSide = 1280
    private static let targetBitrateBps = 2_500_000
    private static let keyFrameInterval = 60

    // Single reused CIContext with intermediate caching disabled to keep memory well under 50 MB.
    private let ciContext = CIContext(options: [
        .cacheIntermediates: false,
        .useSoftwareRenderer: false
    ])

    private let encodeQueue = DispatchQueue(
        label: "app.tetherly.ios.broadcast-encode",
        qos: .userInteractive
    )
    private let busyLock = NSLock()
    private var isEncodingFrame = false

    private var compressionSession: VTCompressionSession?
    private var pixelBufferPool: CVPixelBufferPool?
    private var encodedWidth: Int32 = 0
    private var encodedHeight: Int32 = 0

    private var socketFd: Int32 = -1
    private var lastConnectAttemptNs: UInt64 = 0
    private var annexBScratch = Data(capacity: 256 * 1024)
    private var framePacketScratch = Data(capacity: 256 * 1024)

    public override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        Darwin.signal(SIGPIPE, SIG_IGN)
        encodeQueue.async { [weak self] in
            self?.ensureSocketConnected()
        }
    }

    public override func broadcastPaused() {
        // Nothing queued; ReplayKit stops delivering video samples while paused.
    }

    public override func broadcastResumed() {
        encodeQueue.async { [weak self] in
            self?.ensureSocketConnected()
        }
    }

    public override func broadcastFinished() {
        busyLock.lock()
        isEncodingFrame = false
        busyLock.unlock()
        encodeQueue.sync {
            tearDownEncoder()
            closeSocket()
        }
    }

    public override func processSampleBuffer(
        _ sampleBuffer: CMSampleBuffer,
        with sampleBufferType: RPSampleBufferType
    ) {
        guard sampleBufferType == .video else { return }
        guard let srcPixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        busyLock.lock()
        if isEncodingFrame {
            busyLock.unlock()
            return
        }
        isEncodingFrame = true
        busyLock.unlock()

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)

        // Retain the pixel buffer across async dispatch; `autoreleasepool` releases CI/VT temporaries immediately.
        encodeQueue.async { [weak self] in
            guard let self else { return }
            defer {
                self.busyLock.lock()
                self.isEncodingFrame = false
                self.busyLock.unlock()
            }
            autoreleasepool {
                self.encodeAndStreamFrame(srcPixelBuffer, pts: pts)
            }
        }
    }

    // MARK: - Encode & Stream Pipeline

    private func encodeAndStreamFrame(_ srcPixelBuffer: CVPixelBuffer, pts: CMTime) {
        guard ensureSocketConnected() else { return }

        let srcW = CVPixelBufferGetWidth(srcPixelBuffer)
        let srcH = CVPixelBufferGetHeight(srcPixelBuffer)
        guard srcW > 0, srcH > 0 else { return }

        let (dstW, dstH) = Self.scaledEvenDimensions(width: srcW, height: srcH, maxLongSide: Self.maxLongSide)

        if compressionSession == nil || dstW != encodedWidth || dstH != encodedHeight {
            tearDownEncoder()
            guard configureEncoder(width: dstW, height: dstH) else { return }
        }

        guard let session = compressionSession else { return }

        let bufferToEncode: CVPixelBuffer
        if srcW == Int(dstW) && srcH == Int(dstH) {
            // Exact match: zero-copy straight into VideoToolbox.
            bufferToEncode = srcPixelBuffer
        } else {
            guard let scaled = scalePixelBuffer(srcPixelBuffer, targetWidth: Int(dstW), targetHeight: Int(dstH)) else {
                return
            }
            bufferToEncode = scaled
        }

        var flags = VTEncodeInfoFlags()
        let status = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: bufferToEncode,
            presentationTimeStamp: pts,
            duration: .invalid,
            frameProperties: nil,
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
            key: kVTCompressionPropertyKey_AverageBitRate,
            value: NSNumber(value: Self.targetBitrateBps)
        )
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: 30)
        )

        VTCompressionSessionPrepareToEncodeFrames(session)

        compressionSession = session
        encodedWidth = width
        encodedHeight = height
        pixelBufferPool = Self.createPixelBufferPool(width: Int(width), height: Int(height))
        return true
    }

    private func tearDownEncoder() {
        if let session = compressionSession {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
            compressionSession = nil
        }
        pixelBufferPool = nil
        encodedWidth = 0
        encodedHeight = 0
    }

    private func scalePixelBuffer(
        _ src: CVPixelBuffer,
        targetWidth: Int,
        targetHeight: Int
    ) -> CVPixelBuffer? {
        guard let pool = pixelBufferPool else { return nil }
        var dstOut: CVPixelBuffer?
        let poolStatus = CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &dstOut)
        guard poolStatus == kCVReturnSuccess, let dst = dstOut else {
            return nil
        }

        let srcW = CGFloat(CVPixelBufferGetWidth(src))
        let srcH = CGFloat(CVPixelBufferGetHeight(src))
        let sx = CGFloat(targetWidth) / srcW
        let sy = CGFloat(targetHeight) / srcH

        let ciImage = CIImage(cvPixelBuffer: src).transformed(by: CGAffineTransform(scaleX: sx, y: sy))
        ciContext.render(
            ciImage,
            to: dst,
            bounds: CGRect(x: 0, y: 0, width: targetWidth, height: targetHeight),
            colorSpace: CGColorSpaceCreateDeviceRGB()
        )
        return dst
    }

    private static func createPixelBufferPool(width: Int, height: Int) -> CVPixelBufferPool? {
        let poolAttrs: [CFString: Any] = [
            kCVPixelBufferPoolMinimumBufferCountKey: 3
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

    private func handleEncodedSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard socketFd >= 0 else { return }

        let isIDR = Self.isKeyFrame(sampleBuffer)
        annexBScratch.removeAll(keepingCapacity: true)

        if isIDR, let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            appendH264ParameterSets(from: formatDesc, into: &annexBScratch)
        }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        guard appendAVCCAsAnnexB(from: blockBuffer, into: &annexBScratch), !annexBScratch.isEmpty else {
            return
        }

        let w = UInt16(clamping: max(0, encodedWidth))
        let h = UInt16(clamping: max(0, encodedHeight))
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
            guard nalLen > 0, offset + nalLen <= length else { break }
            out.append(contentsOf: startCode)
            out.append(bytes.advanced(by: offset), count: nalLen)
            offset += nalLen
        }
    }

    // MARK: - App Group Unix Domain Socket Client

    @discardableResult
    private func ensureSocketConnected() -> Bool {
        if socketFd >= 0 { return true }

        let nowNs = DispatchTime.now().uptimeNanoseconds
        if nowNs - lastConnectAttemptNs < 250_000_000 {
            return false
        }
        lastConnectAttemptNs = nowNs

        guard let containerURL = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: Self.appGroupID
        ) else {
            return false
        }

        let sockPath = containerURL.appendingPathComponent(Self.socketFileName).path
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }

        var noSigPipe: Int32 = 1
        Darwin.setsockopt(
            fd,
            SOL_SOCKET,
            SO_NOSIGPIPE,
            &noSigPipe,
            socklen_t(MemoryLayout<Int32>.size)
        )

        var addr = sockaddr_un()
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        addr.sun_family = sa_family_t(AF_UNIX)

        let pathBytes = Array(sockPath.utf8)
        let maxSunPath = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxSunPath else {
            Darwin.close(fd)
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
            return false
        }

        socketFd = fd
        return true
    }

    private func writeFramePacket(isIDR: Bool, width: UInt16, height: UInt16, annexB: Data) {
        guard socketFd >= 0 else { return }

        framePacketScratch.removeAll(keepingCapacity: true)
        var lenLE = UInt32(annexB.count).littleEndian
        var wLE = width.littleEndian
        var hLE = height.littleEndian
        let idrByte: UInt8 = isIDR ? 1 : 0

        withUnsafeBytes(of: &lenLE) { framePacketScratch.append(contentsOf: $0) }
        framePacketScratch.append(idrByte)
        withUnsafeBytes(of: &wLE) { framePacketScratch.append(contentsOf: $0) }
        withUnsafeBytes(of: &hLE) { framePacketScratch.append(contentsOf: $0) }
        framePacketScratch.append(annexB)

        let total = framePacketScratch.count
        var sent = 0
        let ok = framePacketScratch.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return false }
            while sent < total {
                let n = Darwin.send(socketFd, base.advanced(by: sent), total - sent, 0)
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

        if !ok {
            closeSocket()
        }
    }

    private func closeSocket() {
        if socketFd >= 0 {
            Darwin.close(socketFd)
            socketFd = -1
        }
    }
}
