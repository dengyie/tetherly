// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation
import XCTest
@testable import TetherlyIOSCore

final class TetherlyIOSCoreTests: XCTestCase {
    // MARK: - Helpers

    private func appendLE(_ v: UInt32, to data: inout Data) {
        data.append(UInt8(v & 0xFF))
        data.append(UInt8((v >> 8) & 0xFF))
        data.append(UInt8((v >> 16) & 0xFF))
        data.append(UInt8((v >> 24) & 0xFF))
    }

    private func appendLE(_ v: UInt64, to data: inout Data) {
        appendLE(UInt32(truncatingIfNeeded: v & 0xFFFF_FFFF), to: &data)
        appendLE(UInt32(truncatingIfNeeded: v >> 32), to: &data)
    }

    // MARK: - VideoPacketCodec

    func testParseH264PackedFrameValid() {
        var data = Data()
        appendLE(UInt64(42), to: &data)
        appendLE(UInt64(99), to: &data)
        appendLE(UInt32(1920), to: &data)
        appendLE(UInt32(1080), to: &data)
        appendLE(UInt32(0b111), to: &data)
        let payload = Data([0x00, 0x00, 0x00, 0x01, 0x65, 0x88])
        data.append(payload)

        let frame = VideoPacketCodec.parseH264PackedFrame(data)
        XCTAssertNotNil(frame)
        XCTAssertEqual(frame?.generation, 42)
        XCTAssertEqual(frame?.sequence, 99)
        XCTAssertEqual(frame?.width, 1920)
        XCTAssertEqual(frame?.height, 1080)
        XCTAssertEqual(frame?.isIDR, true)
        XCTAssertEqual(frame?.isH264, true)
        XCTAssertEqual(frame?.discontinuity, true)
        XCTAssertEqual(frame?.annexB, payload)
    }

    func testParseH264PackedFrameRejectsShortOrEmptyPayload() {
        XCTAssertNil(VideoPacketCodec.parseH264PackedFrame(Data()))
        XCTAssertNil(VideoPacketCodec.parseH264PackedFrame(Data(repeating: 0, count: 27)))
        XCTAssertNil(VideoPacketCodec.parseH264PackedFrame(Data(repeating: 0, count: 28)))
    }

    // MARK: - AudioPacketCodec

    func testParseAudioPackedPacketValid() {
        var data = Data()
        appendLE(UInt64(7), to: &data)
        appendLE(UInt32(48_000), to: &data)
        data.append(2)
        let pcm = Data([0x01, 0x02, 0x03, 0x04]) // 1 stereo S16 frame
        data.append(pcm)

        let packet = AudioPacketCodec.parseAudioPackedPacket(data)
        XCTAssertEqual(
            packet,
            AudioPackedPacket(generation: 7, sampleRate: 48_000, channels: 2, pcmData: pcm)
        )
    }

    func testParseAudioPackedPacketRejectsInvalidInputs() {
        func makeAudio(rate: UInt32, ch: UInt8, pcmLen: Int) -> Data {
            var d = Data()
            appendLE(UInt64(1), to: &d)
            appendLE(rate, to: &d)
            d.append(ch)
            d.append(Data(repeating: 0x11, count: pcmLen))
            return d
        }

        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(Data(repeating: 0, count: 13)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 4_000, ch: 2, pcmLen: 4)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 384_000, ch: 2, pcmLen: 4)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 48_000, ch: 0, pcmLen: 4)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 48_000, ch: 3, pcmLen: 6)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 48_000, ch: 2, pcmLen: 6)))
        XCTAssertNil(AudioPacketCodec.parseAudioPackedPacket(makeAudio(rate: 48_000, ch: 1, pcmLen: 3)))
    }

    // MARK: - AnnexBParser

    func testSplitNALUnitsMixedStartCodes() {
        let stream = Data([
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xE0,
            0x00, 0x00, 0x00, 0x01, 0x68, 0xCE,
            0x00, 0x00, 0x01, 0x65, 0x88, 0x84
        ])
        let nals = AnnexBParser.splitNALUnits(stream)
        XCTAssertEqual(nals.count, 3)
        XCTAssertEqual(nals[0], Data([0x67, 0x42, 0xE0]))
        XCTAssertEqual(nals[1], Data([0x68, 0xCE]))
        XCTAssertEqual(nals[2], Data([0x65, 0x88, 0x84]))
    }

    func testSplitNALUnitsEmptyAndShort() {
        XCTAssertEqual(AnnexBParser.splitNALUnits(Data()), [])
        XCTAssertEqual(AnnexBParser.splitNALUnits(Data([0x00, 0x00, 0x01])), [])
        XCTAssertEqual(AnnexBParser.splitNALUnits(Data([0x01, 0x02, 0x03, 0x04])), [])
    }

    func testAvccToAnnexBConversionAndTruncatedBounds() {
        let valid = Data([
            0x00, 0x00, 0x00, 0x02, 0x67, 0x42,
            0x00, 0x00, 0x00, 0x03, 0x65, 0x88, 0x84
        ])
        let expected = Data([
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42,
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84
        ])
        XCTAssertEqual(AnnexBParser.avccToAnnexB(valid), expected)

        var truncated = valid
        truncated.append(contentsOf: [0x00, 0x00, 0x00, 0x10, 0xAA, 0xBB])
        XCTAssertEqual(AnnexBParser.avccToAnnexB(truncated), expected)

        let zeroLength = Data([0x00, 0x00, 0x00, 0x00, 0x65])
        XCTAssertEqual(AnnexBParser.avccToAnnexB(zeroLength), Data())
    }

    // MARK: - PCMConverter

    func testS16LEToFloat32NonInterleaved() {
        let samples: [Int16] = [-32768, 32767, 16384, -16384]
        var pcm = Data()
        for s in samples {
            let u = UInt16(bitPattern: s)
            pcm.append(UInt8(u & 0xFF))
            pcm.append(UInt8(u >> 8))
        }

        let channels = PCMConverter.s16leToFloat32NonInterleaved(pcm: pcm, channels: 2)
        XCTAssertEqual(channels.count, 2)
        XCTAssertEqual(channels[0].count, 2)
        XCTAssertEqual(channels[1].count, 2)
        XCTAssertEqual(channels[0][0], -1.0, accuracy: 1e-6)
        XCTAssertEqual(channels[0][1], 0.5, accuracy: 1e-6)
        XCTAssertEqual(channels[1][0], 32767.0 / 32768.0, accuracy: 1e-6)
        XCTAssertEqual(channels[1][1], -0.5, accuracy: 1e-6)
    }

    func testConvertToS16LEPassthroughAndBigEndian() {
        let s16le = Data([0x00, 0x80, 0xFF, 0x7F]) // -32768, 32767
        XCTAssertEqual(
            PCMConverter.convertToS16LE(
                raw: s16le,
                bitsPerChannel: 16,
                isFloat: false,
                isBigEndian: false,
                isNonInterleaved: false,
                channels: 2
            ),
            s16le
        )

        let s16be = Data([0x80, 0x00, 0x7F, 0xFF]) // -32768 BE, 32767 BE
        XCTAssertEqual(
            PCMConverter.convertToS16LE(
                raw: s16be,
                bitsPerChannel: 16,
                isFloat: false,
                isBigEndian: true,
                isNonInterleaved: false,
                channels: 2
            ),
            s16le
        )
    }

    func testConvertToS16LEFloat32NonInterleavedDownmix() {
        // 4 channels, 2 frames, non-interleaved Float32 LE (ch2 & ch3 should be dropped in stereo downmix)
        let planes: [[Float]] = [
            [1.5, -1.5],     // ch0 -> clamped to +32767, -32768
            [0.5, Float.nan], // ch1 -> +16384, 0
            [0.25, 0.25],    // ch2 (ignored)
            [-0.25, -0.25]   // ch3 (ignored)
        ]
        var raw = Data()
        for plane in planes {
            for f in plane {
                appendLE(f.bitPattern, to: &raw)
            }
        }

        let converted = PCMConverter.convertToS16LE(
            raw: raw,
            bitsPerChannel: 32,
            isFloat: true,
            isBigEndian: false,
            isNonInterleaved: true,
            channels: 4
        )
        XCTAssertEqual(converted.count, 8) // 2 frames * 2 channels * 2 bytes

        let result = PCMConverter.s16leToFloat32NonInterleaved(pcm: converted, channels: 2)
        XCTAssertEqual(result[0][0], 32767.0 / 32768.0, accuracy: 1e-5)
        XCTAssertEqual(result[0][1], -1.0, accuracy: 1e-5)
        XCTAssertEqual(result[1][0], 0.5, accuracy: 1e-4)
        XCTAssertEqual(result[1][1], 0.0, accuracy: 1e-6)
    }

    func testScaledEvenDimensions() {
        let portrait = PCMConverter.scaledEvenDimensions(width: 1179, height: 2556, maxLongSide: 1280)
        XCTAssertEqual(portrait.0, 590)
        XCTAssertEqual(portrait.1, 1280)
        XCTAssertEqual(portrait.0 % 2, 0)
        XCTAssertEqual(portrait.1 % 2, 0)

        let landscape = PCMConverter.scaledEvenDimensions(width: 2556, height: 1179, maxLongSide: 1280)
        XCTAssertEqual(landscape.0, 1280)
        XCTAssertEqual(landscape.1, 590)

        let small = PCMConverter.scaledEvenDimensions(width: 641, height: 481, maxLongSide: 1280)
        XCTAssertEqual(small.0, 640)
        XCTAssertEqual(small.1, 480)
    }

    // MARK: - MirrorSocketCodec

    func testMirrorSocketCodecVideoRoundtrip() {
        let annexB = Data([0x00, 0x00, 0x00, 0x01, 0x65, 0xAA])
        let packet = MirrorSocketCodec.encodeVideoPacket(isIDR: true, width: 720, height: 1280, annexB: annexB)
        let header = Array(packet.prefix(MirrorSocketCodec.headerSize))
        let parsed = MirrorSocketCodec.parsePacketHeader(header)
        XCTAssertNotNil(parsed)
        XCTAssertEqual(parsed?.length, annexB.count)
        XCTAssertEqual(parsed?.kind, .videoIDR)
        XCTAssertEqual(parsed?.width, 720)
        XCTAssertEqual(parsed?.height, 1280)
        XCTAssertEqual(Data(packet.dropFirst(MirrorSocketCodec.headerSize)), annexB)
    }

    func testMirrorSocketCodecAudioRoundtrip() {
        let pcm = Data([0x00, 0x10, 0xFF, 0xEF, 0x10, 0x00, 0x20, 0x00])
        let packet = MirrorSocketCodec.encodeAudioPacket(
            ptsUs: 1_234_567,
            sampleRate: 44_100,
            channels: 2,
            pcm: pcm
        )
        let header = Array(packet.prefix(MirrorSocketCodec.headerSize))
        let parsedHeader = MirrorSocketCodec.parsePacketHeader(header)
        XCTAssertNotNil(parsedHeader)
        XCTAssertEqual(parsedHeader?.kind, .audioPCM)
        XCTAssertEqual(parsedHeader?.length, MirrorSocketCodec.audioSubheaderSize + pcm.count)

        let payload = Data(packet.dropFirst(MirrorSocketCodec.headerSize))
        let parsedPayload = MirrorSocketCodec.parseAudioPayload(payload)
        XCTAssertNotNil(parsedPayload)
        XCTAssertEqual(parsedPayload?.ptsUs, 1_234_567)
        XCTAssertEqual(parsedPayload?.sampleRate, 44_100)
        XCTAssertEqual(parsedPayload?.channels, 2)
        XCTAssertEqual(parsedPayload?.pcm, pcm)
    }

    func testMirrorSocketCodecRejectsInvalidHeadersAndPayloads() {
        // Unknown kind
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader([10, 0, 0, 0, 99, 100, 0, 100, 0]))
        // Zero video dimensions
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader([10, 0, 0, 0, 1, 0, 0, 100, 0]))
        // Oversized video frame
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader([0, 0, 0, 2, 0, 100, 0, 100, 0]))
        // Audio header with length <= 13
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader([13, 0, 0, 0, 2, 0, 0, 0, 0]))
        // Audio payload with invalid sample rate
        var badPayload = Data()
        appendLE(UInt64(0), to: &badPayload)
        appendLE(UInt32(1_000), to: &badPayload)
        badPayload.append(2)
        badPayload.append(contentsOf: [0, 0, 0, 0])
        XCTAssertNil(MirrorSocketCodec.parseAudioPayload(badPayload))
    }

    func testMirrorDirectiveCommandRoundtripAndInvalid() {
        let cases: [(MirrorDirectiveCommand, UInt32)] = [
            (.requestIdr, 1),
            (.setBitrateKbps, 4_500),
            (.stop, 0),
            (.setFps, 60),
            (.setScalePct, 75)
        ]
        for (cmd, arg) in cases {
            let encoded = MirrorSocketCodec.encodeDirectiveCommand(cmd, arg: arg)
            XCTAssertEqual(encoded.count, MirrorSocketCodec.directivePacketSize)
            let decoded = MirrorSocketCodec.decodeDirectiveCommand(encoded)
            XCTAssertEqual(decoded?.command, cmd)
            XCTAssertEqual(decoded?.arg, arg)
        }

        XCTAssertNil(MirrorSocketCodec.decodeDirectiveCommand([1, 2, 3, 4]))
        XCTAssertNil(MirrorSocketCodec.decodeDirectiveCommand([99, 0, 0, 0, 0]))
    }

    // MARK: - TrackpadMath

    func testTrackpadMathPointerStepAccelerationAndClamping() {
        var fracX = 0.0
        var fracY = 0.0

        // Slow step vs fast step -> fast step moves further per pixel due to acceleration gain
        let slow = TrackpadMath.pointerStep(
            dxPx: 4.0,
            dyPx: 0.0,
            dtMs: 100.0,
            sensitivity: 1.0,
            fracX: &fracX,
            fracY: &fracY,
            cursorX: 5_000,
            cursorY: 5_000
        )
        XCTAssertTrue(slow.changed)
        let slowDelta = slow.nextX - 5_000

        var fastFracX = 0.0
        var fastFracY = 0.0
        let fast = TrackpadMath.pointerStep(
            dxPx: 4.0,
            dyPx: 0.0,
            dtMs: 1.0,
            sensitivity: 1.0,
            fracX: &fastFracX,
            fracY: &fastFracY,
            cursorX: 5_000,
            cursorY: 5_000
        )
        XCTAssertTrue(fast.changed)
        let fastDelta = fast.nextX - 5_000
        XCTAssertGreaterThan(fastDelta, slowDelta)

        // Clamp at 0 and 10_000 and verify frac clears at boundary
        var edgeFracX = 0.5
        var edgeFracY = 0.5
        let upper = TrackpadMath.pointerStep(
            dxPx: 500.0,
            dyPx: 500.0,
            dtMs: 10.0,
            sensitivity: 1.0,
            fracX: &edgeFracX,
            fracY: &edgeFracY,
            cursorX: 9_990,
            cursorY: 9_990
        )
        XCTAssertEqual(upper.nextX, TrackpadMath.coordMax)
        XCTAssertEqual(upper.nextY, TrackpadMath.coordMax)
        XCTAssertEqual(edgeFracX, 0.0)
        XCTAssertEqual(edgeFracY, 0.0)

        edgeFracX = -0.5
        edgeFracY = -0.5
        let lower = TrackpadMath.pointerStep(
            dxPx: -500.0,
            dyPx: -500.0,
            dtMs: 10.0,
            sensitivity: 1.0,
            fracX: &edgeFracX,
            fracY: &edgeFracY,
            cursorX: 10,
            cursorY: 10
        )
        XCTAssertEqual(lower.nextX, 0)
        XCTAssertEqual(lower.nextY, 0)
        XCTAssertEqual(edgeFracX, 0.0)
        XCTAssertEqual(edgeFracY, 0.0)
    }

    func testTrackpadMathPointerStepZeroDeltaAndSubUnitAccumulation() {
        var fracX = 0.0
        var fracY = 0.0
        let zero = TrackpadMath.pointerStep(
            dxPx: 0.0,
            dyPx: 0.0,
            dtMs: 16.0,
            sensitivity: 1.0,
            fracX: &fracX,
            fracY: &fracY,
            cursorX: 1_000,
            cursorY: 1_000
        )
        XCTAssertFalse(zero.changed)
        XCTAssertEqual(zero.nextX, 1_000)

        let zeroSens = TrackpadMath.pointerStep(
            dxPx: 10.0,
            dyPx: 0.0,
            dtMs: 16.0,
            sensitivity: 0.0,
            fracX: &fracX,
            fracY: &fracY,
            cursorX: 1_000,
            cursorY: 1_000
        )
        XCTAssertFalse(zeroSens.changed)
    }

    func testTrackpadMathWheelStepAccumulation() {
        var fx = 0.0
        var fy = 0.0

        // 5px < 12px/unit -> accumulates without emitting yet
        let first = TrackpadMath.wheelStep(dxPx: 5.0, dyPx: -5.0, fracX: &fx, fracY: &fy)
        XCTAssertEqual(first.dx, 0)
        XCTAssertEqual(first.dy, 0)

        // +8px -> total 13px -> emits (1, -1) with residual ~1/12
        let second = TrackpadMath.wheelStep(dxPx: 8.0, dyPx: -8.0, fracX: &fx, fracY: &fy)
        XCTAssertEqual(second.dx, 1)
        XCTAssertEqual(second.dy, -1)
        XCTAssertEqual(fx, 1.0 / 12.0, accuracy: 1e-6)
        XCTAssertEqual(fy, -1.0 / 12.0, accuracy: 1e-6)
    }

    func testTrackpadMathVideoRectPortraitAndLandscape() {
        // 16:9 video inside tall 400x800 portrait container -> pillar/letterbox width-fit
        let portrait = TrackpadMath.videoRect(
            in: TetherlySize(width: 400, height: 800),
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(portrait.x, 0, accuracy: 1e-6)
        XCTAssertEqual(portrait.width, 400, accuracy: 1e-6)
        XCTAssertEqual(portrait.height, 225, accuracy: 1e-6)
        XCTAssertEqual(portrait.y, 287.5, accuracy: 1e-6)

        // 9:16 video inside wide 800x400 landscape container -> height-fit
        let landscape = TrackpadMath.videoRect(
            in: TetherlySize(width: 800, height: 400),
            videoWidth: 1080,
            videoHeight: 1920
        )
        XCTAssertEqual(landscape.y, 0, accuracy: 1e-6)
        XCTAssertEqual(landscape.height, 400, accuracy: 1e-6)
        XCTAssertEqual(landscape.width, 225, accuracy: 1e-6)
        XCTAssertEqual(landscape.x, 287.5, accuracy: 1e-6)

        // Zero container
        let empty = TrackpadMath.videoRect(
            in: TetherlySize(width: 0, height: 400),
            videoWidth: 1920,
            videoHeight: 1080
        )
        XCTAssertEqual(empty, TetherlyRect(x: 0, y: 0, width: 0, height: 0))
    }

    func testTrackpadMathClampZoomPan() {
        let bounds = TetherlySize(width: 400, height: 800)

        let noZoom = TrackpadMath.clampZoomPan(
            currentX: 50,
            currentY: 50,
            dx: 20,
            dy: 20,
            zoomScale: 1.0,
            bounds: bounds
        )
        XCTAssertEqual(noZoom.x, 0)
        XCTAssertEqual(noZoom.y, 0)

        // At zoom 2.5, maxPanX = 400 * 1.5 / 2 = 300, maxPanY = 800 * 1.5 / 2 = 600
        let clamped = TrackpadMath.clampZoomPan(
            currentX: 250,
            currentY: -500,
            dx: 100,
            dy: -200,
            zoomScale: 2.5,
            bounds: bounds
        )
        XCTAssertEqual(clamped.x, 300, accuracy: 1e-6)
        XCTAssertEqual(clamped.y, -600, accuracy: 1e-6)
    }

    func testTrackpadMathOrientationScalingZoomRoundtripReclampAndReverseScroll() {
        // Orientation 90°/270° (quarterTurns=1 or EXIF 5..8) swaps width & height before scaling.
        let rotated = TrackpadMath.scaledEvenDimensions(
            width: 1179,
            height: 2556,
            quarterTurns: 1,
            maxLongSide: 1280
        )
        XCTAssertEqual(rotated.0, 1280)
        XCTAssertEqual(rotated.1, 590)

        let exifRight = TrackpadMath.scaledEvenDimensions(
            width: 1179,
            height: 2556,
            exifOrientation: 6,
            maxLongSide: 1280
        )
        XCTAssertEqual(exifRight.0, 1280)
        XCTAssertEqual(exifRight.1, 590)

        let exifDown = TrackpadMath.scaledEvenDimensions(
            width: 1179,
            height: 2556,
            exifOrientation: 3,
            maxLongSide: 1280
        )
        XCTAssertEqual(exifDown.0, 590)
        XCTAssertEqual(exifDown.1, 1280)

        // Zoomed normalizedPoint <-> viewPoint roundtrip
        let container = TetherlySize(width: 400, height: 800)
        let normTarget: (x: Int32, y: Int32) = (7_500, 2_500)
        let viewPt = TrackpadMath.viewPoint(
            normX: normTarget.x,
            normY: normTarget.y,
            in: container,
            videoWidth: 1920,
            videoHeight: 1080,
            zoomScale: 2.0,
            panX: 40,
            panY: -80
        )
        let roundtrip = TrackpadMath.normalizedPoint(
            viewX: viewPt.x,
            viewY: viewPt.y,
            in: container,
            videoWidth: 1920,
            videoHeight: 1080,
            zoomScale: 2.0,
            panX: 40,
            panY: -80
        )
        XCTAssertLessThanOrEqual(abs(roundtrip.x - normTarget.x), 1)
        XCTAssertLessThanOrEqual(abs(roundtrip.y - normTarget.y), 1)

        // Portrait -> landscape pan re-clamping shrinks Y pan bounds
        let landscapeReclamp = TrackpadMath.reclampPan(
            panX: 500,
            panY: 600,
            zoomScale: 2.0,
            containerSize: TetherlySize(width: 800, height: 400)
        )
        XCTAssertEqual(landscapeReclamp.x, 400, accuracy: 1e-6)
        XCTAssertEqual(landscapeReclamp.y, 200, accuracy: 1e-6)

        // Natural vs reverse scroll sign
        var nfx = 0.0
        var nfy = 0.0
        let natural = TrackpadMath.wheelStep(dxPx: 24, dyPx: -36, fracX: &nfx, fracY: &nfy, naturalScroll: true)
        XCTAssertEqual(natural.dx, 2)
        XCTAssertEqual(natural.dy, -3)

        var rfx = 0.0
        var rfy = 0.0
        let reverse = TrackpadMath.wheelStep(dxPx: 24, dyPx: -36, fracX: &rfx, fracY: &rfy, naturalScroll: false)
        XCTAssertEqual(reverse.dx, -2)
        XCTAssertEqual(reverse.dy, 3)
    }

    // MARK: - Codec Edge Cases

    func testAnnexBParserConsecutiveStartCodesAndOneByteNAL() {
        let consecutive = Data([
            0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x01,
            0x65
        ])
        let nals = AnnexBParser.splitNALUnits(consecutive)
        XCTAssertEqual(nals, [Data([0x65])])

        let threeByteOneByte = Data([0x00, 0x00, 0x01, 0x41])
        XCTAssertEqual(AnnexBParser.splitNALUnits(threeByteOneByte), [Data([0x41])])
    }

    func testPCMConverterBigEndianFloat32InfNaNAndUnalignedBytes() {
        var raw = Data()
        let floats: [Float] = [1.25, -1.5, Float.nan, Float.infinity, -Float.infinity, 0.5]
        for f in floats {
            var be = f.bitPattern.bigEndian
            withUnsafeBytes(of: &be) { raw.append(contentsOf: $0) }
        }
        // Append 3 unaligned trailing bytes that do not form a full Float32 sample
        raw.append(contentsOf: [0xAA, 0xBB, 0xCC])

        let converted = PCMConverter.convertToS16LE(
            raw: raw,
            bitsPerChannel: 32,
            isFloat: true,
            isBigEndian: true,
            isNonInterleaved: false,
            channels: 2
        )
        // 3 complete stereo frames * 2 channels * 2 bytes = 12 bytes
        XCTAssertEqual(converted.count, 12)
        let planes = PCMConverter.s16leToFloat32NonInterleaved(pcm: converted, channels: 2)
        XCTAssertEqual(planes[0][0], 32767.0 / 32768.0, accuracy: 1e-5)
        XCTAssertEqual(planes[1][0], -1.0, accuracy: 1e-5)
        XCTAssertEqual(planes[0][1], 0.0, accuracy: 1e-6) // NaN -> 0
        XCTAssertEqual(planes[1][1], 0.0, accuracy: 1e-6) // +Inf -> 0
        XCTAssertEqual(planes[0][2], 0.0, accuracy: 1e-6) // -Inf -> 0
        XCTAssertEqual(planes[1][2], 0.5, accuracy: 1e-4)

        // Too short for even one sample -> empty
        XCTAssertEqual(
            PCMConverter.convertToS16LE(
                raw: Data([0x01, 0x02, 0x03]),
                bitsPerChannel: 32,
                isFloat: true,
                isBigEndian: true,
                isNonInterleaved: false,
                channels: 1
            ),
            Data()
        )
    }

    func testMirrorSocketCodecMaxSizePlusOneAndUnalignedAudio() {
        let overVideoLen = UInt32(MirrorSocketCodec.maxVideoFrameBytes + 1)
        var videoHdr: [UInt8] = [
            UInt8(overVideoLen & 0xFF),
            UInt8((overVideoLen >> 8) & 0xFF),
            UInt8((overVideoLen >> 16) & 0xFF),
            UInt8((overVideoLen >> 24) & 0xFF),
            MirrorPacketKind.videoIDR.rawValue,
            100, 0, 100, 0
        ]
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader(videoHdr))

        // Exact max video size is accepted
        let exactVideoLen = UInt32(MirrorSocketCodec.maxVideoFrameBytes)
        videoHdr[0] = UInt8(exactVideoLen & 0xFF)
        videoHdr[1] = UInt8((exactVideoLen >> 8) & 0xFF)
        videoHdr[2] = UInt8((exactVideoLen >> 16) & 0xFF)
        videoHdr[3] = UInt8((exactVideoLen >> 24) & 0xFF)
        XCTAssertNotNil(MirrorSocketCodec.parsePacketHeader(videoHdr))

        // Max audio payload + 1 rejected
        let overAudioLen = UInt32(MirrorSocketCodec.audioSubheaderSize + MirrorSocketCodec.maxAudioPayloadBytes + 1)
        let audioHdr: [UInt8] = [
            UInt8(overAudioLen & 0xFF),
            UInt8((overAudioLen >> 8) & 0xFF),
            UInt8((overAudioLen >> 16) & 0xFF),
            UInt8((overAudioLen >> 24) & 0xFF),
            MirrorPacketKind.audioPCM.rawValue,
            0, 0, 0, 0
        ]
        XCTAssertNil(MirrorSocketCodec.parsePacketHeader(audioHdr))

        // Unaligned stereo audio payload (5 PCM bytes -> 5 % 4 != 0) rejected
        var unaligned = Data()
        appendLE(UInt64(99), to: &unaligned)
        appendLE(UInt32(48_000), to: &unaligned)
        unaligned.append(2)
        unaligned.append(contentsOf: [1, 2, 3, 4, 5])
        XCTAssertNil(MirrorSocketCodec.parseAudioPayload(unaligned))
    }

    // MARK: - RemoteKeyboardMapper

    func testRemoteKeyboardMapperAsciiAndHIDUsage() {
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("a")?.vk, 0x41)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("a")?.needsShift, false)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("Z")?.vk, 0x5A)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("Z")?.needsShift, true)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("!")?.vk, 0x31)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("!")?.needsShift, true)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("\n")?.vk, RemoteKeyboardMapper.vkReturn)
        XCTAssertEqual(RemoteKeyboardMapper.asciiToWinVK("\r\n")?.vk, RemoteKeyboardMapper.vkReturn)
        XCTAssertNil(RemoteKeyboardMapper.asciiToWinVK("中"))

        // HID A=0x04, F12=0x45, RightArrow=0x4F, LCtrl=0xE0, RGUI=0xE7
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x04), 0x41)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x45), 0x7B)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x4F), RemoteKeyboardMapper.vkRight)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0xE0), RemoteKeyboardMapper.vkControl)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0xE7), RemoteKeyboardMapper.vkRWin)
        XCTAssertNil(RemoteKeyboardMapper.winVK(forHIDUsage: 0xFFFF))
    }

    func testRemoteKeyboardMapperModifierSequencesAndMacros() {
        let mask = RemoteKeyboardMapper.modCtrl | RemoteKeyboardMapper.modAlt | RemoteKeyboardMapper.modShift
        let press = RemoteKeyboardMapper.modifierPressSequence(mask: mask)
        XCTAssertEqual(press, [
            KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: true, mods: 2),
            KeyEventStep(vk: RemoteKeyboardMapper.vkMenu, down: true, mods: 6),
            KeyEventStep(vk: RemoteKeyboardMapper.vkShift, down: true, mods: 7)
        ])

        let release = RemoteKeyboardMapper.modifierReleaseSequence(mask: mask)
        XCTAssertEqual(release, [
            KeyEventStep(vk: RemoteKeyboardMapper.vkShift, down: false, mods: 6),
            KeyEventStep(vk: RemoteKeyboardMapper.vkMenu, down: false, mods: 2),
            KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: false, mods: 0)
        ])

        // Ctrl+Alt+Del macro with sticky Shift already held
        let macro = RemoteKeyboardMapper.macroSequence(
            vks: [RemoteKeyboardMapper.vkControl, RemoteKeyboardMapper.vkMenu, RemoteKeyboardMapper.vkDelete],
            stickyMods: RemoteKeyboardMapper.modShift,
            modifiersAlreadyHeld: true
        )
        XCTAssertEqual(macro.first, KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: true, mods: 3))
        XCTAssertEqual(macro.last?.mods, 0)
        XCTAssertTrue(macro.contains(KeyEventStep(vk: RemoteKeyboardMapper.vkDelete, down: true, mods: 7)))
        XCTAssertTrue(macro.contains(KeyEventStep(vk: RemoteKeyboardMapper.vkDelete, down: false, mods: 7)))
    }

    func testRemoteKeyboardMapperCommitTextPlanner() {
        // Single ASCII with Ctrl sticky modifier -> keyTap instead of unicode
        XCTAssertEqual(
            RemoteKeyboardMapper.commitTextPlan(text: "c", stickyMods: RemoteKeyboardMapper.modCtrl),
            [.keyTap(vk: 0x43, extraMods: 0)]
        )
        XCTAssertEqual(
            RemoteKeyboardMapper.commitTextPlan(text: "C", stickyMods: RemoteKeyboardMapper.modCtrl),
            [.keyTap(vk: 0x43, extraMods: RemoteKeyboardMapper.modShift)]
        )
        // Non-ASCII with Ctrl falls back to unicode text
        XCTAssertEqual(
            RemoteKeyboardMapper.commitTextPlan(text: "好", stickyMods: RemoteKeyboardMapper.modCtrl),
            [.unicodeText("好")]
        )
        // Newline-aware splitting (including CRLF)
        XCTAssertEqual(
            RemoteKeyboardMapper.commitTextPlan(text: "hello\r\n世界\n", stickyMods: 0),
            [
                .unicodeText("hello"),
                .keyTap(vk: RemoteKeyboardMapper.vkReturn, extraMods: 0),
                .unicodeText("世界"),
                .keyTap(vk: RemoteKeyboardMapper.vkReturn, extraMods: 0)
            ]
        )
        XCTAssertEqual(RemoteKeyboardMapper.commitTextPlan(text: "", stickyMods: 0), [])
    }

    // MARK: - StreamTelemetryTracker

    func testStreamTelemetryTrackerRollingFPSStallThrottleAndReconnectReset() {
        var tracker = StreamTelemetryTracker()
        XCTAssertFalse(tracker.hasFirstFrame)
        XCTAssertFalse(tracker.isStalled(nowMs: 10_000))

        // Record 30 frames across 1000ms (each 1_000 bytes -> 240 kbps)
        var lastSnap = StreamTelemetrySnapshot()
        for i in 0..<30 {
            lastSnap = tracker.recordFrame(
                generation: UInt64(i + 1),
                byteCount: 1_000,
                nowMs: UInt64(1_000 + i * 33)
            )
        }
        XCTAssertTrue(lastSnap.hasFirstFrame)
        XCTAssertEqual(lastSnap.fps, 30)
        XCTAssertEqual(lastSnap.kbps, 240)
        XCTAssertEqual(lastSnap.lastGeneration, 30)
        XCTAssertFalse(lastSnap.isStalled)

        // At +4001ms after last frame (1_957 + 4_001 = 5_958) -> stall watchdog triggers
        let evalBeforeStall = tracker.evaluate(nowMs: 5_957)
        XCTAssertFalse(evalBeforeStall.isStalled)
        XCTAssertEqual(evalBeforeStall.fps, 0)

        let evalStalled = tracker.evaluate(nowMs: 5_958)
        XCTAssertTrue(evalStalled.isStalled)
        XCTAssertTrue(tracker.shouldTriggerStallKeyframe(nowMs: 5_958))
        XCTAssertFalse(tracker.shouldTriggerStallKeyframe(nowMs: 6_500))

        // 500ms keyframe request throttle
        tracker.resetForReconnect(startedAtMs: 10_000)
        XCTAssertEqual(tracker.lastGeneration, 0)
        XCTAssertFalse(tracker.hasFirstFrame)
        XCTAssertTrue(tracker.tryAcquireKeyframeRequest(nowMs: 10_100))
        XCTAssertFalse(tracker.tryAcquireKeyframeRequest(nowMs: 10_599))
        XCTAssertTrue(tracker.tryAcquireKeyframeRequest(nowMs: 10_600))
    }

    // MARK: - HostMatchPolicy, AutoConnectPolicy & RelayEndpointClassifier

    func testHostMatchPolicyIPv4IPv6SharedRelayAndDedup() {
        let hostA = HostMatchEntry(id: "a", addrs: ["192.168.1.1"], port: 45717)
        let hostB = HostMatchEntry(id: "b", addrs: ["192.168.1.10"], port: 45717, deviceId: "tdev_b")
        let hostC = HostMatchEntry(id: "c", addrs: ["192.168.1.10"], port: 45718)
        let hostV6 = HostMatchEntry(id: "v6", addrs: ["::1"], port: 45717)
        let all = [hostA, hostB, hostC, hostV6]

        XCTAssertFalse(HostMatchPolicy.hostMatchesActive(host: hostA, activeAddr: "192.168.1.10:45717", activeHostId: nil, allHosts: all))
        XCTAssertTrue(HostMatchPolicy.hostMatchesActive(host: hostB, activeAddr: "192.168.1.10:45717", activeHostId: nil, allHosts: all))
        XCTAssertFalse(HostMatchPolicy.hostMatchesActive(host: hostC, activeAddr: "192.168.1.10:45717", activeHostId: nil, allHosts: all))
        XCTAssertTrue(HostMatchPolicy.hostMatchesActive(host: hostV6, activeAddr: "[::1]:45717", activeHostId: "v6", allHosts: all))

        let relayA = HostMatchEntry(id: "r-a", addrs: [], port: 45717, autoConnect: true, relayServer: "relay+tls://relay.example.com:45722")
        let relayB = HostMatchEntry(id: "r-b", addrs: [], port: 45717, autoConnect: false, relayServer: "relay+tls://relay.example.com:45722")
        XCTAssertFalse(HostMatchPolicy.hostMatchesActive(host: relayA, activeAddr: "relay+tls://relay.example.com:45722", activeHostId: "r-b", allHosts: [relayA, relayB]))
        XCTAssertTrue(HostMatchPolicy.hostMatchesActive(host: relayB, activeAddr: "relay+tls://relay.example.com:45722", activeHostId: "r-b", allHosts: [relayA, relayB]))

        XCTAssertEqual(HostMatchPolicy.pickExistingHostId(existing: all, deviceId: "tdev_b", addrs: ["10.0.0.1"], port: 45717), "b")
        XCTAssertEqual(HostMatchPolicy.pickExistingHostId(existing: all, deviceId: nil, addrs: ["[0:0:0:0:0:0:0:1]"], port: 45717), nil)
        XCTAssertEqual(HostMatchPolicy.pickExistingHostId(existing: all, deviceId: nil, addrs: ["[::1]"], port: 45717), "v6")

        let dup = HostMatchEntry(id: "b-dup", addrs: ["10.0.0.2"], port: 45717, deviceId: "tdev_b")
        let addrDup = HostMatchEntry(id: "a-dup", addrs: ["192.168.1.1"], port: 45717)
        let deduped = HostMatchPolicy.deduplicateHosts([hostA, hostB, dup, addrDup])
        XCTAssertEqual(deduped.map(\.id), ["a", "b"])
    }

    func testRelayEndpointClassifierAndAutoConnectPolicy() {
        XCTAssertEqual(
            RelayEndpointClassifier.parse("relay.example.com"),
            .success(ParsedRelayEndpoint(transport: .plaintext, host: "relay.example.com", port: 45721, normalizedAddress: "relay.example.com:45721"))
        )
        XCTAssertEqual(
            RelayEndpointClassifier.parse("relay+tls://relay.example.com"),
            .success(ParsedRelayEndpoint(transport: .tls, host: "relay.example.com", port: 45722, normalizedAddress: "relay+tls://relay.example.com:45722"))
        )
        XCTAssertEqual(
            RelayEndpointClassifier.parse("relay+tls://[2001:db8::1]:443"),
            .success(ParsedRelayEndpoint(transport: .tls, host: "2001:db8::1", port: 443, normalizedAddress: "relay+tls://[2001:db8::1]:443"))
        )
        XCTAssertEqual(RelayEndpointClassifier.parse("https://relay.example.com"), .failure(.unsupportedScheme))
        XCTAssertEqual(RelayEndpointClassifier.parse("relay+tls://relay.example.com/path"), .failure(.invalidPathOrQuery))
        XCTAssertEqual(RelayEndpointClassifier.parse("relay+tls://relay.example.com:0"), .failure(.invalidPort))
        XCTAssertTrue(RelayEndpointClassifier.isTLSEndpoint("relay+tls://relay.example.com:45722"))
        XCTAssertFalse(RelayEndpointClassifier.isTLSEndpoint("relay.example.com:45721"))

        XCTAssertEqual(
            RelayEndpointClassifier.validateHostConfiguration(addrs: [], relayServer: "relay+tls://relay.example.com:45722", deviceId: nil),
            .relayOnlyRequiresDeviceId
        )
        XCTAssertEqual(
            RelayEndpointClassifier.validateHostConfiguration(addrs: [], relayServer: "relay+tls://relay.example.com:45722", deviceId: "tdev_123"),
            .valid(transport: .tls)
        )

        let manualHost = HostMatchEntry(id: "m", addrs: ["192.168.1.2"], autoConnect: false)
        let autoHost = HostMatchEntry(id: "auto", addrs: ["192.168.1.3"], autoConnect: true)
        XCTAssertNil(AutoConnectPolicy.selectAutoConnectHost(hosts: [manualHost, autoHost], identityPersisted: false))
        XCTAssertEqual(AutoConnectPolicy.selectAutoConnectHost(hosts: [manualHost, autoHost], identityPersisted: true)?.id, "auto")
        XCTAssertTrue(AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: "peer is revoked"))
        XCTAssertTrue(AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: "wrong pin"))
        XCTAssertFalse(AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: "tcp connect timed out"))
    }

    // MARK: - PullMirrorConsentPolicy, PairUriClassifier & AudioBufferGate

    func testPullMirrorConsentPolicyLifecycle() {
        var policy = PullMirrorConsentPolicy()
        let r1 = PullMirrorCandidate(sessionId: "p1", clientDeviceId: "tdev_1", allowControl: false, timestampMs: 10)
        let r2 = PullMirrorCandidate(sessionId: "p2", clientDeviceId: "tdev_1", allowControl: false, timestampMs: 20)
        let rBlank = PullMirrorCandidate(sessionId: " ", clientDeviceId: "tdev_1", allowControl: false, timestampMs: 30)

        let d1 = policy.evaluateIncomingBatch([r1, rBlank, r2], isConnected: true, isMirrorBusy: false, activeOriginKey: "192.168.1.5:45717")
        XCTAssertEqual(d1.presentRequest, r2)
        XCTAssertEqual(d1.rejections, [PullMirrorRejection(sessionId: "p1", reason: "superseded")])
        XCTAssertTrue(policy.isRejectedOrSuperseded("p1"))
        XCTAssertFalse(policy.isRejectedOrSuperseded("p2"))

        // Accepting p2 must NOT mark p2 rejected
        XCTAssertEqual(policy.acceptPresented(id: "p2"), "p2")
        XCTAssertFalse(policy.isRejectedOrSuperseded("p2"))

        // While p2 is pending broadcast start, incoming p3 is auto-rejected as busy
        let r3 = PullMirrorCandidate(sessionId: "p3", clientDeviceId: "tdev_1", allowControl: false, timestampMs: 40)
        let dBusy = policy.evaluateIncomingBatch([r3], isConnected: true, isMirrorBusy: false, activeOriginKey: "192.168.1.5:45717")
        XCTAssertNil(dBusy.presentRequest)
        XCTAssertEqual(dBusy.rejections, [PullMirrorRejection(sessionId: "p3", reason: "busy")])

        // Switching hosts invalidates accepted p2 with superseded
        let invalidated = policy.invalidateOnConnectionChange(isConnected: true, activeOriginKey: "10.0.0.9:45717")
        XCTAssertEqual(invalidated, [PullMirrorRejection(sessionId: "p2", reason: "superseded")])
        XCTAssertNil(policy.takeAcceptedSessionForBroadcast(isConnected: true, currentOriginKey: "10.0.0.9:45717"))

        // Fresh request accepted and consumed on matching host
        let r4 = PullMirrorCandidate(sessionId: "p4", clientDeviceId: "tdev_2", allowControl: false, timestampMs: 50)
        let d4 = policy.evaluateIncomingBatch([r4], isConnected: true, isMirrorBusy: false, activeOriginKey: "10.0.0.9:45717")
        XCTAssertEqual(d4.presentRequest, r4)
        XCTAssertEqual(policy.acceptPresented(), "p4")
        XCTAssertEqual(policy.takeAcceptedSessionForBroadcast(isConnected: true, currentOriginKey: "10.0.0.9:45717"), "p4")
    }

    func testPairUriClassifierAndValidation() {
        XCTAssertEqual(
            PairUriClassifier.classifyScan("  tetherly://pair?addrs=1.2.3.4&pin=12345678 "),
            .pairUri("tetherly://pair?addrs=1.2.3.4&pin=12345678")
        )
        XCTAssertEqual(
            PairUriClassifier.classifyScan("https://example.com/pair"),
            .unsupported("https://example.com/pair")
        )
        XCTAssertEqual(
            PairUriClassifier.classifyScan("tetherly://pairfoo?x=1"),
            .unsupported("tetherly://pairfoo?x=1")
        )

        XCTAssertEqual(
            PairUriClassifier.validateUri("tetherly://pair?addrs=192.168.1.10&port=45717&pin=12345678"),
            .valid(hasDirectAddrs: true, hasRelay: false, hasPin: true)
        )
        XCTAssertEqual(
            PairUriClassifier.validateUri("tetherly://pair?relay=relay%2Btls%3A%2F%2Frelay.example.com%3A45722&pin=1234%205678"),
            .valid(hasDirectAddrs: false, hasRelay: true, hasPin: true)
        )
        if case .invalid = PairUriClassifier.validateUri("tetherly://other?addrs=1.2.3.4") {} else {
            XCTFail("Expected invalid authority")
        }
        if case .invalid = PairUriClassifier.validateUri("tetherly://pair?addrs=1.2.3.4&pin=1234") {} else {
            XCTFail("Expected invalid PIN")
        }
    }

    func testAudioBufferGateGenerationTokensAndMuteShortCircuit() {
        var gate = AudioBufferGate(maxPendingBuffers: 2)
        XCTAssertTrue(gate.beginStart())
        let gen1 = gate.engineGeneration

        let tok1 = gate.tryReserveScheduleToken()
        let tok2 = gate.tryReserveScheduleToken()
        XCTAssertEqual(tok1, gen1)
        XCTAssertEqual(tok2, gen1)
        XCTAssertEqual(gate.pendingBuffers, 2)
        // Capped at maxPendingBuffers=2
        XCTAssertNil(gate.tryReserveScheduleToken())

        // Engine reconfigure bumps generation and resets pendingBuffers
        let gen2 = gate.advanceEngineGeneration()
        XCTAssertNotEqual(gen1, gen2)
        XCTAssertEqual(gate.pendingBuffers, 0)

        let tok3 = gate.tryReserveScheduleToken()
        XCTAssertEqual(tok3, gen2)
        XCTAssertEqual(gate.pendingBuffers, 1)

        // Stale completion from gen1 MUST NOT decrement gen2's pending count
        gate.completeScheduledBuffer(token: tok1!)
        XCTAssertEqual(gate.pendingBuffers, 1)

        // Valid completion from gen2 decrements cleanly
        gate.completeScheduledBuffer(token: tok3!)
        XCTAssertEqual(gate.pendingBuffers, 0)

        // Muting short-circuits reservation
        gate.setMuted(true)
        XCTAssertFalse(gate.canDecodePacket)
        XCTAssertNil(gate.tryReserveScheduleToken())
    }

    // MARK: - FileTransferParser, RTT Formatting & NetworkPathTransitionPolicy

    func testFileTransferParserStatesErrorsAndEdgeCases() {
        XCTAssertEqual(FileTransferParser.parse(""), [])
        XCTAssertEqual(FileTransferParser.parse("   \n "), [])
        XCTAssertEqual(FileTransferParser.parse("[]"), [])
        XCTAssertEqual(FileTransferParser.parse("{not json"), [])
        XCTAssertEqual(FileTransferParser.parse("null"), [])
        XCTAssertEqual(FileTransferParser.parse("{\"transfer_id\":\"x\"}"), [])

        let json = """
        [
          {
            "transfer_id": "tx-recv",
            "file_name": "archive.zip",
            "bytes_received": 250,
            "total_bytes": 1000,
            "state": "receiving",
            "error": null
          },
          {
            "transfer_id": "tx-done",
            "file_name": "report.pdf",
            "bytes_received": 512,
            "total_bytes": 512,
            "state": "completed"
          },
          {
            "transfer_id": "tx-cancel",
            "file_name": "video.mp4",
            "bytes_received": 100,
            "total_bytes": 0,
            "state": "cancelled",
            "error": null
          },
          {
            "transfer_id": "tx-fail",
            "file_name": "installer.bin",
            "bytes_received": 1200,
            "total_bytes": 1000,
            "state": "failed",
            "error": "sha256 mismatch"
          }
        ]
        """

        let parsed = FileTransferParser.parse(json)
        XCTAssertEqual(parsed.count, 4)

        let receiving = parsed[0]
        XCTAssertEqual(receiving.id, "tx-recv")
        XCTAssertEqual(receiving.transferId, "tx-recv")
        XCTAssertEqual(receiving.fileName, "archive.zip")
        XCTAssertEqual(receiving.bytesReceived, 250)
        XCTAssertEqual(receiving.totalBytes, 1000)
        XCTAssertTrue(receiving.isActive)
        XCTAssertFalse(receiving.isCompleted)
        XCTAssertFalse(receiving.isCancelled)
        XCTAssertFalse(receiving.isFailed)
        XCTAssertNil(receiving.error)
        XCTAssertEqual(receiving.progressFraction, 0.25, accuracy: 1e-6)

        let completed = parsed[1]
        XCTAssertTrue(completed.isCompleted)
        XCTAssertFalse(completed.isActive)
        XCTAssertNil(completed.error)
        XCTAssertEqual(completed.progressFraction, 1.0, accuracy: 1e-6)

        let cancelled = parsed[2]
        XCTAssertTrue(cancelled.isCancelled)
        XCTAssertFalse(cancelled.isActive)
        XCTAssertNil(cancelled.error)
        XCTAssertEqual(cancelled.progressFraction, 0.0, accuracy: 1e-6)

        let failed = parsed[3]
        XCTAssertTrue(failed.isFailed)
        XCTAssertFalse(failed.isActive)
        XCTAssertEqual(failed.error, "sha256 mismatch")
        XCTAssertEqual(failed.progressFraction, 1.0, accuracy: 1e-6)

        let zeroTotal = FileTransferStatus(
            transferId: "tx-zero",
            fileName: "empty.txt",
            bytesReceived: 0,
            totalBytes: 0,
            state: "receiving",
            error: nil
        )
        XCTAssertEqual(zeroTotal.progressFraction, 0.0)
    }

    func testFormatRttLabel() {
        XCTAssertNil(StreamTelemetryTracker.formatRttLabel(-1))
        XCTAssertNil(StreamTelemetryTracker.formatRttLabel(-100))
        XCTAssertNil(formatRttLabel(Int.min))
        XCTAssertEqual(StreamTelemetryTracker.formatRttLabel(0), "0 ms")
        XCTAssertEqual(StreamTelemetryTracker.formatRttLabel(12), "12 ms")
        XCTAssertEqual(formatRttLabel(245), "245 ms")
    }

    func testNetworkPathTransitionPolicySuppressionAndTransitions() {
        var policy = NetworkPathTransitionPolicy()

        // Initial monitor callback is suppressed and establishes baseline.
        XCTAssertFalse(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0",
                isExpensive: false,
                isConstrained: false
            )
        )
        XCTAssertEqual(
            policy.lastSignature,
            NetworkPathSignature(
                isSatisfied: true,
                interfaceSummary: "wifi:en0",
                isExpensive: false,
                isConstrained: false
            )
        )

        // Duplicate callbacks (even with whitespace/case differences) do not fire.
        XCTAssertFalse(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "  WiFi:en0 ",
                isExpensive: false,
                isConstrained: false
            )
        )

        // Interface switch fires once and suppresses repeats.
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "cellular:pdp_ip0, wifi:en0",
                isExpensive: true,
                isConstrained: false
            )
        )
        XCTAssertFalse(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "cellular:pdp_ip0,wifi:en0",
                isExpensive: true,
                isConstrained: false
            )
        )

        // Priority order change (wifi promoted ahead of cellular) fires.
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0,cellular:pdp_ip0",
                isExpensive: true,
                isConstrained: false
            )
        )

        // Constrained / expensive flag changes fire.
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0,cellular:pdp_ip0",
                isExpensive: false,
                isConstrained: false
            )
        )
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0,cellular:pdp_ip0",
                isExpensive: false,
                isConstrained: true
            )
        )

        // Reachability drop & recovery fire once per transition.
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: false,
                interfaceSummary: "",
                isExpensive: false,
                isConstrained: false
            )
        )
        XCTAssertFalse(
            policy.recordTransition(
                isSatisfied: false,
                interfaceSummary: " , ",
                isExpensive: false,
                isConstrained: false
            )
        )
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0",
                isExpensive: false,
                isConstrained: false
            )
        )

        // Reset suppresses the next initial callback again (including initially unsatisfied paths).
        policy.reset()
        XCTAssertNil(policy.lastSignature)
        XCTAssertFalse(
            policy.recordTransition(
                isSatisfied: false,
                interfaceSummary: "",
                isExpensive: false,
                isConstrained: false
            )
        )
        XCTAssertTrue(
            policy.recordTransition(
                isSatisfied: true,
                interfaceSummary: "wifi:en0",
                isExpensive: false,
                isConstrained: false
            )
        )
    }
}
