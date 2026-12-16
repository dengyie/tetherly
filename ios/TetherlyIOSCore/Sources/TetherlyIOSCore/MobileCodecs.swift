// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

public struct TetherlySize: Equatable, Sendable {
    public let width: Double
    public let height: Double

    public init(width: Double, height: Double) {
        self.width = width
        self.height = height
    }
}

public struct TetherlyRect: Equatable, Sendable {
    public let x: Double
    public let y: Double
    public let width: Double
    public let height: Double

    public init(x: Double, y: Double, width: Double, height: Double) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }
}

public struct H264PackedFrame: Equatable, Sendable {
    public let generation: UInt64
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let isIDR: Bool
    public let isH264: Bool
    public let discontinuity: Bool
    public let annexB: Data

    public init(
        generation: UInt64,
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        isIDR: Bool,
        isH264: Bool,
        discontinuity: Bool,
        annexB: Data
    ) {
        self.generation = generation
        self.sequence = sequence
        self.width = width
        self.height = height
        self.isIDR = isIDR
        self.isH264 = isH264
        self.discontinuity = discontinuity
        self.annexB = annexB
    }
}

public enum VideoPacketCodec {
    public static let headerSize = 28

    /// Parses the 28-byte LE header `[gen:u64][seq:u64][w:u32][h:u32][flags:u32]` followed by Annex-B payload.
    public static func parseH264PackedFrame(_ data: Data) -> H264PackedFrame? {
        guard data.count > headerSize else { return nil }
        return data.withUnsafeBytes { raw -> H264PackedFrame? in
            let bytes = raw.bindMemory(to: UInt8.self)
            guard let base = bytes.baseAddress else { return nil }
            let gen = readUInt64LE(bytes, offset: 0)
            let seq = readUInt64LE(bytes, offset: 8)
            let width = readUInt32LE(bytes, offset: 16)
            let height = readUInt32LE(bytes, offset: 20)
            let flags = readUInt32LE(bytes, offset: 24)
            let annexB = Data(bytes: base.advanced(by: headerSize), count: data.count - headerSize)
            return H264PackedFrame(
                generation: gen,
                sequence: seq,
                width: width,
                height: height,
                isIDR: (flags & 1) != 0,
                isH264: (flags & 2) != 0,
                discontinuity: (flags & 4) != 0,
                annexB: annexB
            )
        }
    }
}

public struct AudioPackedPacket: Equatable, Sendable {
    public let generation: UInt64
    public let sampleRate: UInt32
    public let channels: UInt8
    public let pcmData: Data

    public init(
        generation: UInt64,
        sampleRate: UInt32,
        channels: UInt8,
        pcmData: Data
    ) {
        self.generation = generation
        self.sampleRate = sampleRate
        self.channels = channels
        self.pcmData = pcmData
    }
}

public enum AudioPacketCodec {
    public static let headerSize = 13

    /// Parses the 13-byte LE header `[gen:u64][sampleRate:u32][channels:u8]` followed by S16LE PCM payload.
    public static func parseAudioPackedPacket(_ data: Data) -> AudioPackedPacket? {
        guard data.count > headerSize else { return nil }
        return data.withUnsafeBytes { raw -> AudioPackedPacket? in
            let bytes = raw.bindMemory(to: UInt8.self)
            guard let base = bytes.baseAddress else { return nil }
            let gen = readUInt64LE(bytes, offset: 0)
            let sampleRate = readUInt32LE(bytes, offset: 8)
            let channels = bytes[12]

            guard (8_000...192_000).contains(sampleRate),
                  (1...2).contains(channels) else {
                return nil
            }

            let pcmLen = data.count - headerSize
            guard pcmLen > 0, pcmLen % (Int(channels) * 2) == 0 else {
                return nil
            }

            let pcmData = Data(bytes: base.advanced(by: headerSize), count: pcmLen)
            return AudioPackedPacket(
                generation: gen,
                sampleRate: sampleRate,
                channels: channels,
                pcmData: pcmData
            )
        }
    }
}

public struct AnnexBAccessUnit: Equatable, Sendable {
    public let sps: Data?
    public let pps: Data?
    public let sliceUnits: [Data]
    public let hasIDRSlice: Bool
    public let hasVCLSlice: Bool

    public init(
        sps: Data?,
        pps: Data?,
        sliceUnits: [Data],
        hasIDRSlice: Bool,
        hasVCLSlice: Bool
    ) {
        self.sps = sps
        self.pps = pps
        self.sliceUnits = sliceUnits
        self.hasIDRSlice = hasIDRSlice
        self.hasVCLSlice = hasVCLSlice
    }
}

public enum AnnexBParser {
    /// Extracts parameter sets (`SPS`=7, `PPS`=8) and decodable slice NAL units from an Annex-B packet.
    /// `hasIDRSlice` strictly requires an IDR VCL slice (NAL 5), and `hasVCLSlice` requires NAL 1 or 5
    /// so SEI-only (`NAL 6`) or parameter-only packets never count as rendered frames.
    public static func extractAccessUnit(_ data: Data) -> AnnexBAccessUnit {
        let nalUnits = splitNALUnits(data)
        var sps: Data?
        var pps: Data?
        var sliceUnits: [Data] = []
        var hasIDRSlice = false
        var hasVCLSlice = false

        for nal in nalUnits {
            guard let firstByte = nal.first else { continue }
            let nalType = firstByte & 0x1F
            switch nalType {
            case 7:
                sps = nal
            case 8:
                pps = nal
            case 5:
                hasIDRSlice = true
                hasVCLSlice = true
                sliceUnits.append(nal)
            case 1:
                hasVCLSlice = true
                sliceUnits.append(nal)
            case 6:
                sliceUnits.append(nal)
            default:
                break
            }
        }

        if !hasVCLSlice {
            sliceUnits.removeAll()
        }

        return AnnexBAccessUnit(
            sps: sps,
            pps: pps,
            sliceUnits: sliceUnits,
            hasIDRSlice: hasIDRSlice,
            hasVCLSlice: hasVCLSlice
        )
    }

    /// Splits an H.264 Annex-B byte stream into individual NAL units (3-byte `00 00 01` & 4-byte `00 00 00 01` start codes).
    public static func splitNALUnits(_ data: Data) -> [Data] {
        var units: [Data] = []
        data.withUnsafeBytes { rawBuf in
            let bytes = rawBuf.bindMemory(to: UInt8.self)
            let count = bytes.count
            guard count >= 4, let base = bytes.baseAddress else { return }

            var i = 0
            var currentStart: Int?

            while i < count {
                let startCodeLen: Int
                if i + 3 < count,
                   bytes[i] == 0, bytes[i + 1] == 0, bytes[i + 2] == 0, bytes[i + 3] == 1 {
                    startCodeLen = 4
                } else if i + 2 < count,
                          bytes[i] == 0, bytes[i + 1] == 0, bytes[i + 2] == 1 {
                    startCodeLen = 3
                } else {
                    i += 1
                    continue
                }

                if let start = currentStart, start < i {
                    units.append(Data(bytes: base.advanced(by: start), count: i - start))
                }
                i += startCodeLen
                currentStart = i
            }

            if let start = currentStart, start < count {
                units.append(Data(bytes: base.advanced(by: start), count: count - start))
            }
        }
        return units
    }

    /// Converts 4-byte big-endian length-prefixed AVCC data into 4-byte start-code Annex-B data.
    public static func avccToAnnexB(_ avcc: Data) -> Data {
        guard avcc.count >= 4 else { return Data() }
        var out = Data(capacity: avcc.count + 16)
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

        avcc.withUnsafeBytes { rawBuf in
            let bytes = rawBuf.bindMemory(to: UInt8.self)
            guard let base = bytes.baseAddress else { return }
            let length = bytes.count
            var offset = 0

            while offset + 4 <= length {
                let nalLen = (Int(bytes[offset]) << 24)
                    | (Int(bytes[offset + 1]) << 16)
                    | (Int(bytes[offset + 2]) << 8)
                    | Int(bytes[offset + 3])
                offset += 4
                guard nalLen > 0, nalLen <= length - offset else { break }
                out.append(contentsOf: startCode)
                out.append(base.advanced(by: offset), count: nalLen)
                offset += nalLen
            }
        }
        return out
    }
}

public enum PCMConverter {
    /// Converts interleaved S16LE PCM to non-interleaved Float32 channels normalized to `[-1.0, 1.0]`.
    public static func s16leToFloat32NonInterleaved(pcm: Data, channels: Int) -> [[Float]] {
        guard channels > 0 else { return [] }
        let frameBytes = channels * 2
        let frameCount = pcm.count / frameBytes
        guard frameCount > 0 else { return [] }

        var result = Array(repeating: [Float](repeating: 0, count: frameCount), count: channels)
        let scale: Float = 1.0 / 32768.0

        pcm.withUnsafeBytes { rawBuf in
            let bytes = rawBuf.bindMemory(to: UInt8.self)
            for frame in 0..<frameCount {
                let frameOffset = frame * frameBytes
                for ch in 0..<channels {
                    let byteOffset = frameOffset + ch * 2
                    let rawU16 = UInt16(bytes[byteOffset]) | (UInt16(bytes[byteOffset + 1]) << 8)
                    let sample = Int16(bitPattern: rawU16)
                    result[ch][frame] = Float(sample) * scale
                }
            }
        }
        return result
    }

    /// Converts PCM (S16LE/S16BE or Float32 LE/BE, interleaved or non-interleaved, downmixing >2 channels to stereo)
    /// into interleaved S16LE bytes.
    public static func convertToS16LE(
        raw: Data,
        bitsPerChannel: Int,
        isFloat: Bool,
        isBigEndian: Bool,
        isNonInterleaved: Bool,
        channels: Int
    ) -> Data {
        guard channels > 0, !raw.isEmpty else { return Data() }
        let bytesPerSample: Int
        if isFloat {
            guard bitsPerChannel == 32 else { return Data() }
            bytesPerSample = 4
        } else {
            guard bitsPerChannel == 16 else { return Data() }
            bytesPerSample = 2
        }

        let outChannels = min(channels, 2)

        if !isFloat && !isBigEndian && !isNonInterleaved && channels <= 2 {
            let frameBytes = channels * 2
            let alignedCount = (raw.count / frameBytes) * frameBytes
            guard alignedCount > 0 else { return Data() }
            return alignedCount == raw.count ? raw : Data(raw.prefix(alignedCount))
        }

        let frameCount: Int
        let planeStride: Int
        if isNonInterleaved {
            planeStride = raw.count / channels
            frameCount = planeStride / bytesPerSample
        } else {
            planeStride = 0
            frameCount = raw.count / (channels * bytesPerSample)
        }
        guard frameCount > 0 else { return Data() }

        var out = Data(capacity: frameCount * outChannels * 2)
        raw.withUnsafeBytes { rawBuf in
            let bytes = rawBuf.bindMemory(to: UInt8.self)
            for frame in 0..<frameCount {
                for ch in 0..<outChannels {
                    let offset: Int
                    if isNonInterleaved {
                        offset = ch * planeStride + frame * bytesPerSample
                    } else {
                        offset = (frame * channels + ch) * bytesPerSample
                    }
                    let sample = readSampleAsInt16(
                        bytes,
                        offset: offset,
                        isFloat: isFloat,
                        isBigEndian: isBigEndian
                    )
                    let u16 = UInt16(bitPattern: sample)
                    out.append(UInt8(u16 & 0xFF))
                    out.append(UInt8(u16 >> 8))
                }
            }
        }
        return out
    }

    public static func scaledEvenDimensions(width: Int, height: Int, maxLongSide: Int) -> (Int32, Int32) {
        TrackpadMath.scaledEvenDimensions(
            width: width,
            height: height,
            quarterTurns: 0,
            maxLongSide: maxLongSide
        )
    }

    private static func readSampleAsInt16(
        _ bytes: UnsafeBufferPointer<UInt8>,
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
                bits = readUInt32LE(bytes, offset: offset)
            }
            let f = Float(bitPattern: bits)
            guard f.isFinite else { return 0 }
            let clamped = min(max(f, -1.0), 1.0)
            if clamped <= -1.0 {
                return Int16.min
            }
            if clamped >= 1.0 {
                return Int16.max
            }
            return Int16((clamped * 32767.0).rounded())
        } else {
            let rawU16: UInt16
            if isBigEndian {
                rawU16 = (UInt16(bytes[offset]) << 8) | UInt16(bytes[offset + 1])
            } else {
                rawU16 = UInt16(bytes[offset]) | (UInt16(bytes[offset + 1]) << 8)
            }
            return Int16(bitPattern: rawU16)
        }
    }
}

public enum MirrorPacketKind: UInt8, Sendable {
    case videoPFrame = 0
    case videoIDR = 1
    case audioPCM = 2
}

public enum MirrorDirectiveCommand: UInt8, Sendable {
    case requestIdr = 1
    case setBitrateKbps = 2
    case stop = 3
    case setFps = 4
    case setScalePct = 5
}

public enum MirrorSocketCodec {
    public static let headerSize = 9
    public static let audioSubheaderSize = 13
    public static let directivePacketSize = 5
    public static let maxVideoFrameBytes = 16 * 1024 * 1024
    public static let maxAudioPayloadBytes = 64 * 1024

    public static func encodeVideoPacket(isIDR: Bool, width: UInt16, height: UInt16, annexB: Data) -> Data {
        var packet = Data(capacity: headerSize + annexB.count)
        let kind: MirrorPacketKind = isIDR ? .videoIDR : .videoPFrame
        appendUInt32LE(UInt32(annexB.count), to: &packet)
        packet.append(kind.rawValue)
        appendUInt16LE(width, to: &packet)
        appendUInt16LE(height, to: &packet)
        packet.append(annexB)
        return packet
    }

    public static func encodeAudioPacket(
        ptsUs: UInt64,
        sampleRate: UInt32,
        channels: UInt8,
        pcm: Data
    ) -> Data {
        let payloadLen = audioSubheaderSize + pcm.count
        var packet = Data(capacity: headerSize + payloadLen)
        appendUInt32LE(UInt32(payloadLen), to: &packet)
        packet.append(MirrorPacketKind.audioPCM.rawValue)
        appendUInt16LE(0, to: &packet)
        appendUInt16LE(0, to: &packet)
        appendUInt64LE(ptsUs, to: &packet)
        appendUInt32LE(sampleRate, to: &packet)
        packet.append(channels)
        packet.append(pcm)
        return packet
    }

    public static func parsePacketHeader(
        _ header: [UInt8]
    ) -> (length: Int, kind: MirrorPacketKind, width: UInt16, height: UInt16)? {
        guard header.count >= headerSize else { return nil }
        let len = Int(
            UInt32(header[0])
                | (UInt32(header[1]) << 8)
                | (UInt32(header[2]) << 16)
                | (UInt32(header[3]) << 24)
        )
        guard let kind = MirrorPacketKind(rawValue: header[4]) else { return nil }
        let width = UInt16(header[5]) | (UInt16(header[6]) << 8)
        let height = UInt16(header[7]) | (UInt16(header[8]) << 8)

        switch kind {
        case .videoPFrame, .videoIDR:
            guard len > 0, len <= maxVideoFrameBytes, width > 0, height > 0 else {
                return nil
            }
        case .audioPCM:
            guard len > audioSubheaderSize, len <= audioSubheaderSize + maxAudioPayloadBytes else {
                return nil
            }
        }
        return (len, kind, width, height)
    }

    public static func parseAudioPayload(
        _ payload: Data
    ) -> (ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, pcm: Data)? {
        guard payload.count > audioSubheaderSize else { return nil }
        return payload.withUnsafeBytes { raw -> (ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, pcm: Data)? in
            let bytes = raw.bindMemory(to: UInt8.self)
            guard let base = bytes.baseAddress else { return nil }
            let ptsUs = readUInt64LE(bytes, offset: 0)
            let sampleRate = readUInt32LE(bytes, offset: 8)
            let channels = bytes[12]

            guard (8_000...192_000).contains(sampleRate),
                  (1...2).contains(channels) else {
                return nil
            }

            let pcmLen = payload.count - audioSubheaderSize
            guard pcmLen > 0,
                  pcmLen <= maxAudioPayloadBytes,
                  pcmLen % (Int(channels) * 2) == 0 else {
                return nil
            }

            let pcm = Data(bytes: base.advanced(by: audioSubheaderSize), count: pcmLen)
            return (ptsUs, sampleRate, channels, pcm)
        }
    }

    public static func encodeDirectiveCommand(_ cmd: MirrorDirectiveCommand, arg: UInt32) -> [UInt8] {
        [
            cmd.rawValue,
            UInt8(arg & 0xFF),
            UInt8((arg >> 8) & 0xFF),
            UInt8((arg >> 16) & 0xFF),
            UInt8((arg >> 24) & 0xFF)
        ]
    }

    public static func decodeDirectiveCommand(
        _ bytes: [UInt8]
    ) -> (command: MirrorDirectiveCommand, arg: UInt32)? {
        guard bytes.count >= directivePacketSize,
              let cmd = MirrorDirectiveCommand(rawValue: bytes[0]) else {
            return nil
        }
        let arg = UInt32(bytes[1])
            | (UInt32(bytes[2]) << 8)
            | (UInt32(bytes[3]) << 16)
            | (UInt32(bytes[4]) << 24)
        return (cmd, arg)
    }
}

public enum TrackpadMath {
    public static let coordMax: Int32 = 10_000
    public static let baseUnitsPerPx: Double = 4.5
    public static let scrollPxPerUnit: Double = 12.0

    public static func pointerStep(
        dxPx: Double,
        dyPx: Double,
        dtMs: Double,
        sensitivity: Double,
        fracX: inout Double,
        fracY: inout Double,
        cursorX: Int32,
        cursorY: Int32
    ) -> (nextX: Int32, nextY: Int32, changed: Bool) {
        let dist = hypot(dxPx, dyPx)
        guard dist > 0, sensitivity > 0 else {
            return (cursorX, cursorY, false)
        }

        let safeDt = min(max(dtMs, 1.0), 100.0)
        let velocity = dist / safeDt
        let accelGain = min(max(0.75 + 1.85 * pow(velocity, 0.65), 0.65), 4.5)
        let scale = baseUnitsPerPx * accelGain * sensitivity

        fracX += dxPx * scale
        fracY += dyPx * scale

        let stepX = Int32(fracX)
        let stepY = Int32(fracY)
        guard stepX != 0 || stepY != 0 else {
            return (cursorX, cursorY, false)
        }

        fracX -= Double(stepX)
        fracY -= Double(stepY)

        let nextX = min(max(cursorX + stepX, 0), coordMax)
        let nextY = min(max(cursorY + stepY, 0), coordMax)
        if nextX == 0 || nextX == coordMax { fracX = 0 }
        if nextY == 0 || nextY == coordMax { fracY = 0 }

        return (nextX, nextY, nextX != cursorX || nextY != cursorY)
    }

    public static func wheelStep(
        dxPx: Double,
        dyPx: Double,
        fracX: inout Double,
        fracY: inout Double,
        naturalScroll: Bool = true
    ) -> (dx: Int16, dy: Int16) {
        let sign = naturalScroll ? 1.0 : -1.0
        fracX += (dxPx * sign) / scrollPxPerUnit
        fracY += (dyPx * sign) / scrollPxPerUnit

        let wx = Int16(clamping: Int(fracX))
        let wy = Int16(clamping: Int(fracY))
        guard wx != 0 || wy != 0 else {
            return (0, 0)
        }

        fracX -= Double(wx)
        fracY -= Double(wy)
        return (wx, wy)
    }

    public static func scaledEvenDimensions(
        width: Int,
        height: Int,
        quarterTurns: Int = 0,
        maxLongSide: Int
    ) -> (Int32, Int32) {
        let swapAxes = (abs(quarterTurns) % 2) == 1
        let effW = swapAxes ? height : width
        let effH = swapAxes ? width : height
        guard effW > 0, effH > 0, maxLongSide >= 2 else { return (0, 0) }
        let longSide = max(effW, effH)
        let scale = longSide > maxLongSide ? (Double(maxLongSide) / Double(longSide)) : 1.0
        let w = max(2, Int((Double(effW) * scale).rounded()) & ~1)
        let h = max(2, Int((Double(effH) * scale).rounded()) & ~1)
        return (Int32(w), Int32(h))
    }

    /// Computes scaled even `(width, height)` for an image buffer using an EXIF orientation raw value (`1...8`).
    /// Orientations `5...8` (`.leftMirrored`, `.right`, `.rightMirrored`, `.left`) swap width and height.
    public static func scaledEvenDimensions(
        width: Int,
        height: Int,
        exifOrientation: UInt32,
        maxLongSide: Int
    ) -> (Int32, Int32) {
        let turns = (5...8).contains(exifOrientation) ? 1 : 0
        return scaledEvenDimensions(
            width: width,
            height: height,
            quarterTurns: turns,
            maxLongSide: maxLongSide
        )
    }

    public static func videoRect(
        in containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> TetherlyRect {
        guard containerSize.width > 0, containerSize.height > 0 else {
            return TetherlyRect(x: 0, y: 0, width: 0, height: 0)
        }
        guard videoWidth > 0, videoHeight > 0 else {
            return TetherlyRect(x: 0, y: 0, width: containerSize.width, height: containerSize.height)
        }
        let aspect = Double(videoWidth) / Double(videoHeight)
        let containerAspect = containerSize.width / containerSize.height
        if containerAspect > aspect {
            let h = containerSize.height
            let w = h * aspect
            return TetherlyRect(x: (containerSize.width - w) / 2.0, y: 0, width: w, height: h)
        } else {
            let w = containerSize.width
            let h = w / aspect
            return TetherlyRect(x: 0, y: (containerSize.height - h) / 2.0, width: w, height: h)
        }
    }

    public static func transformedVideoRect(
        in containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32,
        zoomScale: Double,
        panX: Double,
        panY: Double
    ) -> TetherlyRect {
        let rect = videoRect(in: containerSize, videoWidth: videoWidth, videoHeight: videoHeight)
        let s = max(zoomScale, 1.0)
        let centerX = containerSize.width / 2.0
        let centerY = containerSize.height / 2.0
        return TetherlyRect(
            x: centerX + (rect.x - centerX) * s + panX,
            y: centerY + (rect.y - centerY) * s + panY,
            width: rect.width * s,
            height: rect.height * s
        )
    }

    public static func normalizedPoint(
        viewX: Double,
        viewY: Double,
        in containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32,
        zoomScale: Double,
        panX: Double,
        panY: Double
    ) -> (x: Int32, y: Int32) {
        let rect = videoRect(in: containerSize, videoWidth: videoWidth, videoHeight: videoHeight)
        guard rect.width > 0, rect.height > 0 else {
            return (coordMax / 2, coordMax / 2)
        }
        let s = max(zoomScale, 1.0)
        let centerX = containerSize.width / 2.0
        let centerY = containerSize.height / 2.0
        let unscaledX = centerX + (viewX - panX - centerX) / s
        let unscaledY = centerY + (viewY - panY - centerY) / s
        let relX = min(max((unscaledX - rect.x) / rect.width, 0.0), 1.0)
        let relY = min(max((unscaledY - rect.y) / rect.height, 0.0), 1.0)
        return (
            Int32((relX * Double(coordMax)).rounded()),
            Int32((relY * Double(coordMax)).rounded())
        )
    }

    public static func viewPoint(
        normX: Int32,
        normY: Int32,
        in containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32,
        zoomScale: Double,
        panX: Double,
        panY: Double
    ) -> (x: Double, y: Double) {
        let rect = transformedVideoRect(
            in: containerSize,
            videoWidth: videoWidth,
            videoHeight: videoHeight,
            zoomScale: zoomScale,
            panX: panX,
            panY: panY
        )
        let rx = Double(min(max(normX, 0), coordMax)) / Double(coordMax)
        let ry = Double(min(max(normY, 0), coordMax)) / Double(coordMax)
        return (rect.x + rx * rect.width, rect.y + ry * rect.height)
    }

    public struct PinchZoomResult: Equatable, Sendable {
        public let zoomScale: Double
        public let panX: Double
        public let panY: Double

        public init(zoomScale: Double, panX: Double, panY: Double) {
            self.zoomScale = zoomScale
            self.panX = panX
            self.panY = panY
        }
    }

    /// Computes symmetric pan bounds using the fitted `videoRect` inside `containerSize`
    /// so letterboxed areas cannot be panned past the edges of the video content.
    public static func computeMaxPan(
        containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32,
        zoomScale: Double
    ) -> (x: Double, y: Double) {
        guard zoomScale > 1.0, containerSize.width > 0, containerSize.height > 0 else {
            return (0, 0)
        }
        let fitted = videoRect(in: containerSize, videoWidth: videoWidth, videoHeight: videoHeight)
        let maxX = max(0.0, (fitted.width * zoomScale - containerSize.width) / 2.0)
        let maxY = max(0.0, (fitted.height * zoomScale - containerSize.height) / 2.0)
        return (maxX, maxY)
    }

    /// Updates zoom and pan anchored at `(focalX, focalY)` (e.g. `UIPinchGestureRecognizer.location(in:)`),
    /// clamping pan within `computeMaxPan(containerSize:videoWidth:videoHeight:zoomScale:)`.
    public static func pinchZoomAt(
        currentZoom: Double,
        currentPanX: Double,
        currentPanY: Double,
        zoomFactor: Double,
        focalX: Double,
        focalY: Double,
        prevFocalX: Double,
        prevFocalY: Double,
        containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32,
        minZoom: Double = 1.0,
        maxZoom: Double = 4.0
    ) -> PinchZoomResult {
        let clampedMin = max(1.0, minZoom)
        let clampedMax = max(clampedMin, maxZoom)
        let safeOldZoom = min(max(currentZoom.isFinite ? currentZoom : clampedMin, clampedMin), clampedMax)

        guard zoomFactor.isFinite, zoomFactor > 0 else {
            let reclamped = reclampPan(
                panX: currentPanX,
                panY: currentPanY,
                zoomScale: safeOldZoom,
                containerSize: containerSize,
                videoWidth: videoWidth,
                videoHeight: videoHeight
            )
            return PinchZoomResult(zoomScale: safeOldZoom, panX: reclamped.x, panY: reclamped.y)
        }

        let nextZoom = min(max(safeOldZoom * zoomFactor, clampedMin), clampedMax)
        if nextZoom <= 1.01 {
            return PinchZoomResult(zoomScale: 1.0, panX: 0.0, panY: 0.0)
        }

        let ratio = nextZoom / safeOldZoom
        let cx = containerSize.width / 2.0
        let cy = containerSize.height / 2.0
        let targetPanX = (focalX - cx) - (prevFocalX - cx - currentPanX) * ratio
        let targetPanY = (focalY - cy) - (prevFocalY - cy - currentPanY) * ratio
        let maxPan = computeMaxPan(
            containerSize: containerSize,
            videoWidth: videoWidth,
            videoHeight: videoHeight,
            zoomScale: nextZoom
        )
        return PinchZoomResult(
            zoomScale: nextZoom,
            panX: min(max(targetPanX, -maxPan.x), maxPan.x),
            panY: min(max(targetPanY, -maxPan.y), maxPan.y)
        )
    }

    public static func clampZoomPan(
        currentX: Double,
        currentY: Double,
        dx: Double,
        dy: Double,
        zoomScale: Double,
        bounds: TetherlySize
    ) -> (x: Double, y: Double) {
        guard zoomScale > 1.0, bounds.width > 0, bounds.height > 0 else {
            return (0, 0)
        }
        let maxPanX = max(0, (bounds.width * (zoomScale - 1.0)) / 2.0)
        let maxPanY = max(0, (bounds.height * (zoomScale - 1.0)) / 2.0)
        return (
            min(max(currentX + dx, -maxPanX), maxPanX),
            min(max(currentY + dy, -maxPanY), maxPanY)
        )
    }

    public static func clampZoomPan(
        currentX: Double,
        currentY: Double,
        dx: Double,
        dy: Double,
        zoomScale: Double,
        containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> (x: Double, y: Double) {
        let maxPan = computeMaxPan(
            containerSize: containerSize,
            videoWidth: videoWidth,
            videoHeight: videoHeight,
            zoomScale: zoomScale
        )
        guard zoomScale > 1.0, containerSize.width > 0, containerSize.height > 0 else {
            return (0, 0)
        }
        return (
            min(max(currentX + dx, -maxPan.x), maxPan.x),
            min(max(currentY + dy, -maxPan.y), maxPan.y)
        )
    }

    public static func reclampPan(
        panX: Double,
        panY: Double,
        zoomScale: Double,
        containerSize: TetherlySize
    ) -> (x: Double, y: Double) {
        clampZoomPan(
            currentX: panX,
            currentY: panY,
            dx: 0,
            dy: 0,
            zoomScale: zoomScale,
            bounds: containerSize
        )
    }

    public static func reclampPan(
        panX: Double,
        panY: Double,
        zoomScale: Double,
        containerSize: TetherlySize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> (x: Double, y: Double) {
        clampZoomPan(
            currentX: panX,
            currentY: panY,
            dx: 0,
            dy: 0,
            zoomScale: zoomScale,
            containerSize: containerSize,
            videoWidth: videoWidth,
            videoHeight: videoHeight
        )
    }
}

// MARK: - Little-Endian Helpers

private func readUInt32LE(_ buf: UnsafeBufferPointer<UInt8>, offset: Int) -> UInt32 {
    UInt32(buf[offset])
        | (UInt32(buf[offset + 1]) << 8)
        | (UInt32(buf[offset + 2]) << 16)
        | (UInt32(buf[offset + 3]) << 24)
}

private func readUInt64LE(_ buf: UnsafeBufferPointer<UInt8>, offset: Int) -> UInt64 {
    let lo = UInt64(readUInt32LE(buf, offset: offset))
    let hi = UInt64(readUInt32LE(buf, offset: offset + 4))
    return lo | (hi << 32)
}

private func appendUInt16LE(_ value: UInt16, to data: inout Data) {
    data.append(UInt8(value & 0xFF))
    data.append(UInt8(value >> 8))
}

private func appendUInt32LE(_ value: UInt32, to data: inout Data) {
    data.append(UInt8(value & 0xFF))
    data.append(UInt8((value >> 8) & 0xFF))
    data.append(UInt8((value >> 16) & 0xFF))
    data.append(UInt8((value >> 24) & 0xFF))
}

private func appendUInt64LE(_ value: UInt64, to data: inout Data) {
    appendUInt32LE(UInt32(truncatingIfNeeded: value & 0xFFFF_FFFF), to: &data)
    appendUInt32LE(UInt32(truncatingIfNeeded: value >> 32), to: &data)
}
