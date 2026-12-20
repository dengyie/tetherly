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
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x32), 0xDC)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x64), RemoteKeyboardMapper.vkOem102)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x68), RemoteKeyboardMapper.vkF13)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x6F), 0x83)
        XCTAssertEqual(RemoteKeyboardMapper.winVK(forHIDUsage: 0x73), 0x87)
        XCTAssertNil(RemoteKeyboardMapper.winVK(forHIDUsage: 0xFFFF))

        let releaseSteps = RemoteKeyboardMapper.releaseHeldKeysSequence(
            heldVKs: [
                RemoteKeyboardMapper.vkControl,
                RemoteKeyboardMapper.vkShift,
                0x43, // 'C'
                0x41  // 'A'
            ]
        )
        XCTAssertEqual(
            releaseSteps,
            [
                KeyEventStep(vk: 0x41, down: false, mods: RemoteKeyboardMapper.modCtrl | RemoteKeyboardMapper.modShift),
                KeyEventStep(vk: 0x43, down: false, mods: RemoteKeyboardMapper.modCtrl | RemoteKeyboardMapper.modShift),
                KeyEventStep(vk: RemoteKeyboardMapper.vkShift, down: false, mods: RemoteKeyboardMapper.modCtrl),
                KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: false, mods: 0)
            ]
        )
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

    // MARK: - Wave 3 Hardening & Parity Tests

    func testAudioBufferGateInterruptionGating() {
        var gate = AudioBufferGate(maxPendingBuffers: 4)
        XCTAssertTrue(gate.beginStart())
        XCTAssertTrue(gate.canDecodePacket)
        let firstToken = gate.tryReserveScheduleToken()
        XCTAssertNotNil(firstToken)
        XCTAssertEqual(gate.pendingBuffers, 1)

        // Interruption blocks decoding and new reservations without clobbering existing generation.
        gate.beginInterruption()
        XCTAssertTrue(gate.isInterrupted)
        XCTAssertFalse(gate.canDecodePacket)
        XCTAssertNil(gate.tryReserveScheduleToken())

        // Old scheduled buffer completion still releases cleanly while interrupted.
        if let token = firstToken {
            gate.completeScheduledBuffer(token: token)
        }
        XCTAssertEqual(gate.pendingBuffers, 0)

        // End interruption restores playback eligibility.
        gate.endInterruption()
        XCTAssertFalse(gate.isInterrupted)
        XCTAssertTrue(gate.canDecodePacket)
        XCTAssertNotNil(gate.tryReserveScheduleToken())

        // Stop and restart resets interruption flag cleanly.
        gate.beginInterruption()
        gate.stop()
        XCTAssertFalse(gate.isInterrupted)
        XCTAssertTrue(gate.beginStart())
        XCTAssertFalse(gate.isInterrupted)
    }

    func testRdReconnectPolicyBackoffControlOfflineAndErrors() {
        XCTAssertFalse(RdReconnectPolicy.isRetryableError("desktop rejected session"))
        XCTAssertFalse(RdReconnectPolicy.isRetryableError("Permission DENIED by peer"))
        XCTAssertTrue(RdReconnectPolicy.isRetryableError("peer busy with mirror"))
        XCTAssertTrue(RdReconnectPolicy.isRetryableError(""))

        var policy = RdReconnectPolicy()
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 0), 1_000)
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 1), 2_000)
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 2), 4_000)
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 3), 8_000)
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 4), 16_000)
        XCTAssertEqual(policy.nextBackoffMs(attemptIndex: 5), 16_000)

        // Rejected error never schedules auto-reconnect.
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "rejected by user",
                nowMs: 1_000
            )
        )
        XCTAssertFalse(policy.isPendingRetry)
        XCTAssertEqual(policy.attempts, 0)

        // Attempt 1 schedules 1s delay from t=1000 -> deadline t=2000.
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "stream timeout",
                nowMs: 1_000
            )
        )
        XCTAssertTrue(policy.isPendingRetry)
        XCTAssertEqual(policy.pendingDelayMs(nowMs: 1_250), 750)
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "stream timeout",
                nowMs: 1_999
            )
        )
        XCTAssertTrue(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "stream timeout",
                nowMs: 2_000
            )
        )
        XCTAssertEqual(policy.attempts, 1)

        // Control session offline clears pending retry without burning attempts.
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "",
                nowMs: 3_000
            )
        )
        XCTAssertTrue(policy.isPendingRetry)
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: 1, // connecting
                rdError: "",
                nowMs: 10_000
            )
        )
        XCTAssertFalse(policy.isPendingRetry)
        XCTAssertEqual(policy.attempts, 1)

        // Streaming state resets attempts back to zero.
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdStreaming,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "",
                nowMs: 11_000
            )
        )
        XCTAssertEqual(policy.attempts, 0)
        XCTAssertFalse(policy.isExhausted)

        // Exhaust after 5 attempts.
        var t: UInt64 = 20_000
        for expectedAttempt in 1...5 {
            XCTAssertFalse(
                policy.evaluate(
                    rdState: RdReconnectPolicy.rdError,
                    controlSessionState: RdReconnectPolicy.sessionConnected,
                    rdError: "busy",
                    nowMs: t
                )
            )
            let delay = policy.pendingDelayMs(nowMs: t) ?? 0
            t += delay
            XCTAssertTrue(
                policy.evaluate(
                    rdState: RdReconnectPolicy.rdError,
                    controlSessionState: RdReconnectPolicy.sessionConnected,
                    rdError: "busy",
                    nowMs: t
                )
            )
            XCTAssertEqual(policy.attempts, expectedAttempt)
        }
        XCTAssertTrue(policy.isExhausted)
        XCTAssertFalse(
            policy.evaluate(
                rdState: RdReconnectPolicy.rdError,
                controlSessionState: RdReconnectPolicy.sessionConnected,
                rdError: "busy",
                nowMs: t + 50_000
            )
        )
        XCTAssertFalse(policy.isPendingRetry)

        policy.resetForManualRetry()
        XCTAssertFalse(policy.isExhausted)
        XCTAssertEqual(policy.attempts, 0)
    }

    func testTrackpadMathComputeMaxPanAndFocalPinchZoomAt() {
        // Container 1000x1000 (square) displaying 16:9 1920x1080 -> fitted rect is 1000 x 562.5 (letterboxed top/bottom).
        let container = TetherlySize(width: 1_000, height: 1_000)
        let maxAt1x = TrackpadMath.computeMaxPan(
            containerSize: container,
            videoWidth: 1_920,
            videoHeight: 1_080,
            zoomScale: 1.0
        )
        XCTAssertEqual(maxAt1x.x, 0.0, accuracy: 0.001)
        XCTAssertEqual(maxAt1x.y, 0.0, accuracy: 0.001)

        // At 1.5x zoom, video height is 562.5 * 1.5 = 843.75 < container 1000 -> vertical max pan MUST remain 0.
        let maxAt15x = TrackpadMath.computeMaxPan(
            containerSize: container,
            videoWidth: 1_920,
            videoHeight: 1_080,
            zoomScale: 1.5
        )
        XCTAssertEqual(maxAt15x.x, 250.0, accuracy: 0.001)
        XCTAssertEqual(maxAt15x.y, 0.0, accuracy: 0.001)

        // At 2.0x zoom, video height is 562.5 * 2 = 1125 -> vertical max pan is (1125 - 1000) / 2 = 62.5.
        let maxAt2x = TrackpadMath.computeMaxPan(
            containerSize: container,
            videoWidth: 1_920,
            videoHeight: 1_080,
            zoomScale: 2.0
        )
        XCTAssertEqual(maxAt2x.x, 500.0, accuracy: 0.001)
        XCTAssertEqual(maxAt2x.y, 62.5, accuracy: 0.001)

        // Focal pinch zoom around (700, 500) on 1920x1080 full container (1000x562.5) keeps focal point anchored.
        let fullContainer = TetherlySize(width: 1_000, height: 562.5)
        let zoomed = TrackpadMath.pinchZoomAt(
            currentZoom: 1.0,
            currentPanX: 0.0,
            currentPanY: 0.0,
            zoomFactor: 2.0,
            focalX: 700.0,
            focalY: 281.25,
            prevFocalX: 700.0,
            prevFocalY: 281.25,
            containerSize: fullContainer,
            videoWidth: 1_920,
            videoHeight: 1_080
        )
        XCTAssertEqual(zoomed.zoomScale, 2.0, accuracy: 0.001)
        // centerX = 500; targetPanX = (700 - 500) - (700 - 500 - 0)*2 = -200 (clamped within +/-500).
        XCTAssertEqual(zoomed.panX, -200.0, accuracy: 0.001)
        XCTAssertEqual(zoomed.panY, 0.0, accuracy: 0.001)

        // Normalized coordinate under the focal point (700, 281.25) remains unchanged before and after focal zoom.
        let normBefore = TrackpadMath.normalizedPoint(
            viewX: 700.0,
            viewY: 281.25,
            in: fullContainer,
            videoWidth: 1_920,
            videoHeight: 1_080,
            zoomScale: 1.0,
            panX: 0.0,
            panY: 0.0
        )
        let normAfter = TrackpadMath.normalizedPoint(
            viewX: 700.0,
            viewY: 281.25,
            in: fullContainer,
            videoWidth: 1_920,
            videoHeight: 1_080,
            zoomScale: zoomed.zoomScale,
            panX: zoomed.panX,
            panY: zoomed.panY
        )
        XCTAssertEqual(normBefore.x, 7_000)
        XCTAssertEqual(normAfter.x, 7_000)

        // Snapping <= 1.01 returns exact 1.0 and zero pan.
        let snapped = TrackpadMath.pinchZoomAt(
            currentZoom: 1.2,
            currentPanX: 40.0,
            currentPanY: -20.0,
            zoomFactor: 0.84,
            focalX: 500.0,
            focalY: 281.25,
            prevFocalX: 500.0,
            prevFocalY: 281.25,
            containerSize: fullContainer,
            videoWidth: 1_920,
            videoHeight: 1_080
        )
        XCTAssertEqual(snapped.zoomScale, 1.0, accuracy: 0.0001)
        XCTAssertEqual(snapped.panX, 0.0, accuracy: 0.0001)
        XCTAssertEqual(snapped.panY, 0.0, accuracy: 0.0001)
    }

    func testAnnexBExtractAccessUnitAndTelemetryDroppedFrames() {
        let sc: [UInt8] = [0x00, 0x00, 0x00, 0x01]

        // SPS (7) + PPS (8) + P-slice (1): hasVCLSlice = true, hasIDRSlice = false!
        var spsPpsPSlice = Data()
        spsPpsPSlice.append(contentsOf: sc + [0x67, 0x42, 0x00, 0x1E])
        spsPpsPSlice.append(contentsOf: sc + [0x68, 0xCE, 0x3C, 0x80])
        spsPpsPSlice.append(contentsOf: sc + [0x41, 0x9A, 0x01])
        let pUnit = AnnexBParser.extractAccessUnit(spsPpsPSlice)
        XCTAssertNotNil(pUnit.sps)
        XCTAssertNotNil(pUnit.pps)
        XCTAssertTrue(pUnit.hasVCLSlice)
        XCTAssertFalse(pUnit.hasIDRSlice)
        XCTAssertEqual(pUnit.sliceUnits.count, 1)

        // SEI-only (6) packet: hasVCLSlice = false, hasIDRSlice = false, never triggers frame decode.
        var seiOnly = Data()
        seiOnly.append(contentsOf: sc + [0x06, 0x05, 0x02, 0xAA, 0xBB])
        let seiUnit = AnnexBParser.extractAccessUnit(seiOnly)
        XCTAssertNil(seiUnit.sps)
        XCTAssertNil(seiUnit.pps)
        XCTAssertFalse(seiUnit.hasVCLSlice)
        XCTAssertFalse(seiUnit.hasIDRSlice)

        // SPS + PPS + SEI + IDR (5): hasVCLSlice = true, hasIDRSlice = true, preserves SEI + IDR slice order.
        var idrPacket = Data()
        idrPacket.append(contentsOf: sc + [0x67, 0x64, 0x00, 0x28])
        idrPacket.append(contentsOf: sc + [0x68, 0xEE, 0x3C, 0x80])
        idrPacket.append(contentsOf: sc + [0x06, 0x01, 0x00])
        idrPacket.append(contentsOf: sc + [0x65, 0x88, 0x84, 0x21])
        let idrUnit = AnnexBParser.extractAccessUnit(idrPacket)
        XCTAssertNotNil(idrUnit.sps)
        XCTAssertNotNil(idrUnit.pps)
        XCTAssertTrue(idrUnit.hasVCLSlice)
        XCTAssertTrue(idrUnit.hasIDRSlice)
        XCTAssertEqual(idrUnit.sliceUnits.count, 2)
        XCTAssertEqual(idrUnit.sliceUnits[0].first.map { $0 & 0x1F }, 6)
        XCTAssertEqual(idrUnit.sliceUnits[1].first.map { $0 & 0x1F }, 5)

        // StreamTelemetryTracker dropped frames tracking & reconnect reset.
        var tracker = StreamTelemetryTracker()
        tracker.recordDroppedFrame()
        tracker.recordDroppedFrame(2)
        XCTAssertEqual(tracker.droppedFrames, 3)
        XCTAssertEqual(tracker.snapshot(nowMs: 1_000).droppedFrames, 3)
        tracker.resetForReconnect(startedAtMs: 2_000)
        XCTAssertEqual(tracker.droppedFrames, 0)
        XCTAssertEqual(tracker.snapshot(nowMs: 2_000).droppedFrames, 0)
    }

    func testHostMatchPolicyPreservedLastAddr() {
        // Explicit IP:port preserved when address stays in newAddrs and port matches.
        XCTAssertEqual(
            HostMatchPolicy.preservedLastAddr(
                existingLastAddr: "192.168.1.10:45717",
                newAddrs: ["192.168.1.10", "10.0.0.2"],
                newPort: 45717
            ),
            "192.168.1.10:45717"
        )

        // Dropped when port changes or IP was removed.
        XCTAssertNil(
            HostMatchPolicy.preservedLastAddr(
                existingLastAddr: "192.168.1.10:45717",
                newAddrs: ["192.168.1.10"],
                newPort: 45799
            )
        )
        XCTAssertNil(
            HostMatchPolicy.preservedLastAddr(
                existingLastAddr: "192.168.1.10:45717",
                newAddrs: ["192.168.1.25"],
                newPort: 45717
            )
        )

        // Explicit port inside candidate address overrides default port.
        XCTAssertEqual(
            HostMatchPolicy.preservedLastAddr(
                existingLastAddr: "100.64.0.5:46000",
                newAddrs: ["100.64.0.5:46000"],
                newPort: 45717
            ),
            "100.64.0.5:46000"
        )
    }

    func testClipboardSyncGateChangeCountAndEchoSuppression() {
        var gate = ClipboardSyncGate()
        gate.primeBaseline(changeCount: 12)

        // Same changeCount must NEVER trigger UIPasteboard.string read.
        XCTAssertFalse(
            gate.shouldReadLocalPasteboard(
                enabled: true,
                isConnected: true,
                changeCount: 12,
                hasStrings: true
            )
        )

        // Non-text pasteboard update records changeCount and skips reading string.
        XCTAssertFalse(
            gate.shouldReadLocalPasteboard(
                enabled: true,
                isConnected: true,
                changeCount: 13,
                hasStrings: false
            )
        )
        XCTAssertFalse(
            gate.shouldReadLocalPasteboard(
                enabled: true,
                isConnected: true,
                changeCount: 13,
                hasStrings: true
            )
        )

        // New string change reads once and filters localDeviceId.
        XCTAssertTrue(
            gate.shouldReadLocalPasteboard(
                enabled: true,
                isConnected: true,
                changeCount: 14,
                hasStrings: true
            )
        )
        XCTAssertFalse(gate.acceptOutboundText("dev-123", localDeviceId: "dev-123"))
        XCTAssertTrue(gate.acceptOutboundText("hello from phone", localDeviceId: "dev-123"))

        // Recording inbound desktop clip prevents echo-back & duplicate paste.
        gate.recordAppWrite(text: "desktop clip", newChangeCount: 15)
        XCTAssertFalse(
            gate.shouldReadLocalPasteboard(
                enabled: true,
                isConnected: true,
                changeCount: 15,
                hasStrings: true
            )
        )
        XCTAssertFalse(gate.shouldApplyInboundText("desktop clip", enabled: true))
        XCTAssertFalse(gate.shouldApplyInboundText("new desktop clip", enabled: false))
        XCTAssertTrue(gate.shouldApplyInboundText("new desktop clip", enabled: true))

        // Suppressed manual copy is ignored even if a notification fires on another changeCount.
        gate.recordSuppressedCopy(text: "secret-id", newChangeCount: 16)
        XCTAssertFalse(gate.acceptOutboundText("secret-id", localDeviceId: ""))
    }

    func testFileTransferFilterPolicyAndBonjourTXTRecordParser() {
        let completed = FileTransferStatus(
            transferId: "t1",
            fileName: "done.png",
            bytesReceived: 100,
            totalBytes: 100,
            state: "completed"
        )
        let activeOld = FileTransferStatus(
            transferId: "t2",
            fileName: "video.mp4",
            bytesReceived: 50,
            totalBytes: 100,
            state: "receiving"
        )
        let activeNew = FileTransferStatus(
            transferId: "t3",
            fileName: "doc.pdf",
            bytesReceived: 10,
            totalBytes: 100,
            state: "receiving"
        )
        let failed = FileTransferStatus(
            transferId: "t4",
            fileName: "broken.zip",
            bytesReceived: 20,
            totalBytes: 100,
            state: "failed",
            error: "timeout"
        )
        let cancelled = FileTransferStatus(
            transferId: "t5",
            fileName: "skip.bin",
            bytesReceived: 5,
            totalBytes: 100,
            state: "cancelled"
        )

        let all = [completed, activeOld, activeNew, failed, cancelled]
        let visible = FileTransferFilterPolicy.filterVisible(all)
        XCTAssertEqual(visible.map(\.transferId), ["t3", "t2", "t5", "t4"])

        let dismissFailedKey = FileTransferFilterPolicy.dismissKey(for: failed)
        XCTAssertEqual(dismissFailedKey, "t4:failed")
        let afterDismiss = FileTransferFilterPolicy.filterVisible(all, dismissedKeys: [dismissFailedKey])
        XCTAssertEqual(afterDismiss.map(\.transferId), ["t3", "t2", "t5"])

        let pruned = FileTransferFilterPolicy.pruneDismissedKeys(
            [dismissFailedKey, "stale:cancelled"],
            liveTransfers: all
        )
        XCTAssertEqual(pruned, [dismissFailedKey])

        // RFC 6763 TXT record with a valueless flag entry followed by `id=pc-abc123` and `ver=1`.
        var txt = Data()
        for entry in ["flagOnly", "id=pc-abc123", "ver=1"] {
            let bytes = Array(entry.utf8)
            txt.append(UInt8(bytes.count))
            txt.append(contentsOf: bytes)
        }
        let parsed = BonjourTXTRecordParser.parse(txt)
        XCTAssertEqual(parsed["id"], "pc-abc123")
        XCTAssertEqual(parsed["ver"], "1")
        XCTAssertEqual(BonjourTXTRecordParser.extractDeviceId(from: txt), "pc-abc123")
        XCTAssertNil(BonjourTXTRecordParser.extractDeviceId(from: Data()))
    }

    func testRemoteKeyboardMapperCommitTextDispatchReleasesModifiersBeforeUnicode() {
        // CJK / multi-char text with held sticky Ctrl MUST release Ctrl BEFORE emitting unicodeText.
        let steps = RemoteKeyboardMapper.commitTextDispatchSequence(
            text: "你好",
            stickyMods: RemoteKeyboardMapper.modCtrl,
            modifiersAlreadyHeld: true
        )
        XCTAssertEqual(
            steps,
            [
                .key(KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: false, mods: 0)),
                .unicodeText("你好")
            ]
        )

        // Single ASCII with sticky Ctrl preserves shortcut Ctrl+C combo and releases Ctrl afterwards.
        let shortcutSteps = RemoteKeyboardMapper.commitTextDispatchSequence(
            text: "c",
            stickyMods: RemoteKeyboardMapper.modCtrl,
            modifiersAlreadyHeld: true
        )
        XCTAssertEqual(
            shortcutSteps,
            [
                .key(KeyEventStep(vk: 0x43, down: true, mods: RemoteKeyboardMapper.modCtrl)),
                .key(KeyEventStep(vk: 0x43, down: false, mods: RemoteKeyboardMapper.modCtrl)),
                .key(KeyEventStep(vk: RemoteKeyboardMapper.vkControl, down: false, mods: 0))
            ]
        )
    }

    func testRemoteDesktopSettingsNormalizerAndStoreRoundTrip() {
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.normalizePreset("LOSSLESS"), "lossless")
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.normalizePreset("invalid_preset"), "auto")
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampSensitivity(0.1), 0.4, accuracy: 0.0001)
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampSensitivity(9.0), 2.5, accuracy: 0.0001)
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampSensitivity(.nan), 1.0, accuracy: 0.0001)
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampVolume(-0.2), 0.0, accuracy: 0.0001)
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampVolume(1.5), 1.0, accuracy: 0.0001)
        XCTAssertEqual(RemoteDesktopSettingsNormalizer.clampVolume(.infinity), 1.0, accuracy: 0.0001)

        let suiteName = "app.tetherly.ios.tests.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suiteName) else {
            XCTFail("Failed to allocate isolated UserDefaults suite")
            return
        }
        defer {
            defaults.removePersistentDomain(forName: suiteName)
        }

        let defaultLoaded = RemoteDesktopSettingsStore.load(from: defaults)
        XCTAssertEqual(defaultLoaded, RemoteDesktopSettings())

        RemoteDesktopSettingsStore.save(
            RemoteDesktopSettings(
                preset: "lossless",
                sensitivity: 1.75,
                naturalScroll: false,
                audioVolume: 0.35,
                autoLandscape: false
            ),
            to: defaults
        )
        let roundTripped = RemoteDesktopSettingsStore.load(from: defaults)
        XCTAssertEqual(roundTripped.preset, "lossless")
        XCTAssertEqual(roundTripped.sensitivity, 1.75, accuracy: 0.0001)
        XCTAssertFalse(roundTripped.naturalScroll)
        XCTAssertEqual(roundTripped.audioVolume, Float(0.35), accuracy: 0.0001)
        XCTAssertFalse(roundTripped.autoLandscape)

        XCTAssertTrue(RemoteDesktopSettingsStore.loadAudioEnabled(from: defaults))
        RemoteDesktopSettingsStore.saveAudioEnabled(false, to: defaults)
        XCTAssertFalse(RemoteDesktopSettingsStore.loadAudioEnabled(from: defaults))
        RemoteDesktopSettingsStore.saveAudioEnabled(true, to: defaults)
        XCTAssertTrue(RemoteDesktopSettingsStore.loadAudioEnabled(from: defaults))
    }

    // MARK: - Wave 4 Outbound File Transfer, SendFileResult, HandoffUrlValidator & MediaCommand

    func testFileTransferParserBackwardsCompatibleAndOutbound() {
        let json = """
        [
          {
            "transfer_id": "tr_legacy_in",
            "file_name": "legacy.png",
            "bytes_received": 300,
            "total_bytes": 600,
            "state": "receiving",
            "error": null
          },
          {
            "transfer_id": "tr_out_sending",
            "direction": "outbound",
            "file_name": "deck.pdf",
            "bytes_received": 0,
            "bytes_transferred": 750,
            "total_bytes": 1000,
            "state": "sending",
            "error": null
          },
          {
            "transfer_id": "tr_out_done",
            "direction": "outbound",
            "file_name": "clip.mov",
            "bytes_received": 0,
            "bytes_transferred": 2048,
            "total_bytes": 2048,
            "state": "completed",
            "error": null
          },
          {
            "transfer_id": "tr_in_done",
            "direction": "inbound",
            "file_name": "received.txt",
            "bytes_received": 128,
            "bytes_transferred": 128,
            "total_bytes": 128,
            "state": "completed",
            "error": null
          }
        ]
        """

        let parsed = FileTransferParser.parse(json)
        XCTAssertEqual(parsed.count, 4)

        let legacyIn = parsed[0]
        XCTAssertEqual(legacyIn.direction, "inbound")
        XCTAssertFalse(legacyIn.isOutbound)
        XCTAssertEqual(legacyIn.bytesReceived, 300)
        XCTAssertEqual(legacyIn.bytesTransferred, 300)
        XCTAssertEqual(legacyIn.effectiveTransferredBytes, 300)
        XCTAssertTrue(legacyIn.isActive)
        XCTAssertEqual(legacyIn.progressFraction, 0.5, accuracy: 1e-6)

        let outSending = parsed[1]
        XCTAssertEqual(outSending.direction, "outbound")
        XCTAssertTrue(outSending.isOutbound)
        XCTAssertEqual(outSending.bytesReceived, 0)
        XCTAssertEqual(outSending.bytesTransferred, 750)
        XCTAssertEqual(outSending.effectiveTransferredBytes, 750)
        XCTAssertTrue(outSending.isActive)
        XCTAssertEqual(outSending.progressFraction, 0.75, accuracy: 1e-6)

        let outDone = parsed[2]
        XCTAssertTrue(outDone.isOutbound)
        XCTAssertTrue(outDone.isCompleted)
        XCTAssertFalse(outDone.isActive)

        // Inbound completed stays hidden (lives in inbox), while outbound completed is visible and dismissible.
        let visible = FileTransferFilterPolicy.filterVisible(parsed)
        XCTAssertEqual(visible.map(\.transferId), ["tr_out_sending", "tr_legacy_in", "tr_out_done"])

        let outDoneKey = FileTransferFilterPolicy.dismissKey(for: outDone)
        let afterDismiss = FileTransferFilterPolicy.filterVisible(parsed, dismissedKeys: [outDoneKey])
        XCTAssertEqual(afterDismiss.map(\.transferId), ["tr_out_sending", "tr_legacy_in"])

        // effectiveTransferredBytes takes max(bytesTransferred, bytesReceived)
        let mixed = FileTransferStatus(
            transferId: "tr_max",
            direction: "inbound",
            fileName: "a.bin",
            bytesReceived: 900,
            bytesTransferred: 400,
            totalBytes: 1000,
            state: "receiving"
        )
        XCTAssertEqual(mixed.effectiveTransferredBytes, 900)
        XCTAssertEqual(mixed.progressFraction, 0.9, accuracy: 1e-6)
    }

    func testSendFileResultParserAndOutboundFileNameSanitizer() {
        let ok = SendFileResultParser.parse(#"{"ok":true,"transfer_id":"tr_abc123","error":""}"#)
        XCTAssertEqual(ok, SendFileResult(ok: true, transferId: "tr_abc123", error: ""))

        let err = SendFileResultParser.parse(#"{"ok":false,"transfer_id":"","error":"no active control session"}"#)
        XCTAssertEqual(err, SendFileResult(ok: false, transferId: "", error: "no active control session"))

        let nullFields = SendFileResultParser.parse(#"{"ok":false,"transfer_id":null,"error":null}"#)
        XCTAssertEqual(nullFields, SendFileResult(ok: false, transferId: "", error: ""))

        let empty = SendFileResultParser.parse("   ")
        XCTAssertFalse(empty.ok)
        XCTAssertFalse(empty.error.isEmpty)

        let malformed = SendFileResultParser.parse("{not-json")
        XCTAssertFalse(malformed.ok)
        XCTAssertFalse(malformed.error.isEmpty)

        let wrongShape = SendFileResultParser.parse("[1, 2, 3]")
        XCTAssertFalse(wrongShape.ok)

        XCTAssertEqual(
            OutboundFileNameSanitizer.sanitizeDisplayName("../folder/my:bad*file?.txt\0\n"),
            "my_bad_file_.txt"
        )
        XCTAssertEqual(OutboundFileNameSanitizer.sanitizeDisplayName(".."), "file.bin")
        XCTAssertEqual(OutboundFileNameSanitizer.sanitizeDisplayName("  .  "), "file.bin")
        XCTAssertEqual(OutboundFileNameSanitizer.sanitizeDisplayName("C:\\Temp\\report.pdf"), "report.pdf")

        let longChinese = String(repeating: "文件", count: 80) + ".pdf"
        let staged = OutboundFileNameSanitizer.makeStagingFileName(
            uuidPrefix: "12345678-1234-1234-1234-1234567890AB",
            displayName: longChinese,
            maxUTF8Bytes: 120
        )
        XCTAssertLessThanOrEqual(staged.utf8.count, 120)
        XCTAssertTrue(staged.hasPrefix("12345678-1234-1234-1234-1234567890AB_"))
        XCTAssertTrue(staged.hasSuffix(".pdf"))
    }

    func testHandoffUrlValidatorValidationAndTitleSanitization() {
        switch HandoffUrlValidator.validate("  HTTPS://Example.COM:8443/path?q=1&email=a@b.com#top  ", title: "  My\n\tPage \0 ") {
        case .success(let sanitized):
            XCTAssertEqual(sanitized.url, "https://Example.COM:8443/path?q=1&email=a@b.com#top")
            XCTAssertEqual(sanitized.title, "MyPage")
        case .failure(let err):
            XCTFail("Expected valid URL, got \(err)")
        }

        XCTAssertEqual(HandoffUrlValidator.validatedUrl("http://192.168.1.10:8080/dashboard"), "http://192.168.1.10:8080/dashboard")
        XCTAssertEqual(HandoffUrlValidator.validatedUrl("https://[::1]:8443/ok"), "https://[::1]:8443/ok")
        XCTAssertTrue(HandoffUrlValidator.isValid("https://example.com/搜索"))

        // Rejected inputs
        XCTAssertEqual(HandoffUrlValidator.validate("   "), .failure(.empty))
        XCTAssertEqual(HandoffUrlValidator.validate("example.com"), .failure(.unsupportedScheme))
        XCTAssertEqual(HandoffUrlValidator.validate("file:///etc/passwd"), .failure(.unsupportedScheme))
        XCTAssertEqual(HandoffUrlValidator.validate("javascript:alert(1)"), .failure(.unsupportedScheme))
        XCTAssertEqual(HandoffUrlValidator.validate("tetherly://pair?addrs=1.2.3.4"), .failure(.unsupportedScheme))
        XCTAssertEqual(HandoffUrlValidator.validate("https://"), .failure(.missingHost))
        XCTAssertEqual(HandoffUrlValidator.validate("https:///path"), .failure(.missingHost))
        XCTAssertEqual(HandoffUrlValidator.validate("https://[::1"), .failure(.missingHost))
        XCTAssertEqual(HandoffUrlValidator.validate("https://user:pass@example.com/"), .failure(.forbiddenCredentials))
        XCTAssertEqual(HandoffUrlValidator.validate("http://169.254.169.254/latest/meta-data/"), .failure(.forbiddenMetadataHost))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com/../secret"), .failure(.unsafePath))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com/foo bar"), .failure(.invalidCharacters))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com/\r\nSet-Cookie:x"), .failure(.invalidCharacters))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com\\path"), .failure(.invalidCharacters))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com:0/"), .failure(.invalidPort))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com:99999/"), .failure(.invalidPort))
        XCTAssertEqual(HandoffUrlValidator.validate("https://example.com:" + String(repeating: "a", count: 4100)), .failure(.tooLong))

        // Title sanitization & UTF-8 byte boundary truncation
        XCTAssertNil(HandoffUrlValidator.sanitizeTitle(nil))
        XCTAssertNil(HandoffUrlValidator.sanitizeTitle("  \n\t  "))
        let longTitle = String(repeating: "汉", count: 100) // 300 UTF-8 bytes -> truncates cleanly <= 256
        let truncatedTitle = HandoffUrlValidator.sanitizeTitle(longTitle)
        XCTAssertNotNil(truncatedTitle)
        XCTAssertLessThanOrEqual(truncatedTitle?.utf8.count ?? 999, HandoffUrlValidator.maxTitleBytes)
        XCTAssertEqual(truncatedTitle?.count, 85) // 85 * 3 = 255 bytes
    }

    func testMediaCommandWireValuesAndMapper() {
        let expected: [(MediaCommand, String)] = [
            (.play, "play"),
            (.pause, "pause"),
            (.playPause, "play_pause"),
            (.stop, "stop"),
            (.next, "next"),
            (.previous, "previous"),
            (.mute, "mute"),
            (.volumeUp, "volume_up"),
            (.volumeDown, "volume_down")
        ]
        XCTAssertEqual(MediaCommand.allCases.count, expected.count)
        for (cmd, wire) in expected {
            XCTAssertEqual(cmd.wireValue, wire)
            XCTAssertEqual(MediaCommandMapper.wireValue(for: cmd), wire)
            XCTAssertEqual(MediaCommandMapper.from(wire), cmd)
            XCTAssertEqual(MediaCommand.from("  \(wire.uppercased()) "), cmd)
        }

        XCTAssertEqual(MediaCommandMapper.from("playpause"), .playPause)
        XCTAssertEqual(MediaCommandMapper.from("play-pause"), .playPause)
        XCTAssertEqual(MediaCommandMapper.from("prev"), .previous)
        XCTAssertEqual(MediaCommandMapper.from("toggle_mute"), .mute)
        XCTAssertEqual(MediaCommandMapper.from("vol_up"), .volumeUp)
        XCTAssertEqual(MediaCommandMapper.from("vol-down"), .volumeDown)
        XCTAssertNil(MediaCommandMapper.from(""))
        XCTAssertNil(MediaCommandMapper.from("rewind"))
    }

    // MARK: - Wave 5 Reliability, Security & Keyboard Hardening Tests

    func testOutboundStagingFileNameExtensionCapAndValidator() {
        let uuidPrefix = "12345678-1234-1234-1234-1234567890AB"
        let hugeAsciiExt = "archive." + String(repeating: "x", count: 250)
        let stagedAscii = OutboundFileNameSanitizer.makeStagingFileName(
            uuidPrefix: uuidPrefix,
            displayName: hugeAsciiExt,
            maxUTF8Bytes: 200
        )
        XCTAssertLessThanOrEqual(stagedAscii.utf8.count, 200)
        XCTAssertLessThanOrEqual(stagedAscii.utf8.count, 255)
        XCTAssertTrue(stagedAscii.hasPrefix("\(uuidPrefix)_archive."))
        let asciiExt = URL(fileURLWithPath: stagedAscii).pathExtension
        XCTAssertLessThanOrEqual(("." + asciiExt).utf8.count, 32)

        let hugeUtf8 = String(repeating: "文", count: 80) + "." + String(repeating: "字", count: 80)
        let stagedUtf8 = OutboundFileNameSanitizer.makeStagingFileName(
            uuidPrefix: uuidPrefix,
            displayName: hugeUtf8,
            maxUTF8Bytes: 120
        )
        XCTAssertLessThanOrEqual(stagedUtf8.utf8.count, 120)
        let utf8Ext = URL(fileURLWithPath: stagedUtf8).pathExtension
        XCTAssertLessThanOrEqual(("." + utf8Ext).utf8.count, 32)

        XCTAssertEqual(
            OutboundFileValidator.validateFileSize(fileSizeBytes: 0, availableCapacityBytes: 1_000_000),
            .emptyFile
        )
        XCTAssertEqual(
            OutboundFileValidator.validateFileSize(
                fileSizeBytes: OutboundFileValidator.maxFileBytes + 1,
                availableCapacityBytes: 10_000_000_000
            ),
            .exceedsMaxSize(
                actualBytes: OutboundFileValidator.maxFileBytes + 1,
                maxBytes: OutboundFileValidator.maxFileBytes
            )
        )
        XCTAssertEqual(
            OutboundFileValidator.validateFileSize(
                fileSizeBytes: 10_000,
                availableCapacityBytes: 9_999
            ),
            .insufficientStorage(requiredBytes: 10_000, availableBytes: 9_999)
        )
        XCTAssertNil(
            OutboundFileValidator.validateFileSize(
                fileSizeBytes: OutboundFileValidator.maxFileBytes,
                availableCapacityBytes: OutboundFileValidator.maxFileBytes
            )
        )
        XCTAssertNil(
            OutboundFileValidator.validateFileSize(fileSizeBytes: 1_024, availableCapacityBytes: nil)
        )
    }

    func testRelayUpgradeHelperAddressSplittingAndTokenDetection() {
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint(""),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("relay.example.com"),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("relay.example.com:45721"),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("relay.example.com:8443"),
            "relay+tls://relay.example.com:8443"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("http://relay.example.com"),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("https://relay.example.com:45721"),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("https://relay.example.com:9443"),
            "relay+tls://relay.example.com:9443"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("[2001:db8::1]:45721"),
            "relay+tls://[2001:db8::1]:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("RELAY+TLS://relay.example.com:45721"),
            "relay+tls://relay.example.com:45722"
        )
        XCTAssertEqual(
            RelayEndpointClassifier.upgradeToTLSEndpoint("http://bad host"),
            "relay+tls://bad host"
        )

        XCTAssertEqual(
            PairUriClassifier.splitAddresses("192.168.1.10, 10.0.0.2; 172.16.0.5\n100.64.0.9\t[::1]"),
            ["192.168.1.10", "10.0.0.2", "172.16.0.5", "100.64.0.9", "[::1]"]
        )
        XCTAssertTrue(
            PairUriClassifier.containsRelayTokenParameter("tetherly://pair?relay=relay.example.com&relay_token=secret123")
        )
        XCTAssertFalse(
            PairUriClassifier.containsRelayTokenParameter("tetherly://pair?relay=relay.example.com&relay_token=  ")
        )
        XCTAssertFalse(
            PairUriClassifier.containsRelayTokenParameter("tetherly://pair?addrs=192.168.1.10")
        )
        XCTAssertFalse(
            AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: "host has neither direct addresses nor relay_server")
        )
        XCTAssertTrue(
            AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: "bad PIN: must be 8 digits")
        )
    }

    // MARK: - Wave 6 Desktop -> Mobile Parity (Handoff, Media State, Locate)

    func testValidatedWebURLAcceptsSafeAndRejectsUnsafeInputs() {
        let httpsUrl = validatedWebURL("  HTTPS://Example.COM:8443/docs?page=1#top  ")
        XCTAssertEqual(httpsUrl?.scheme, "https")
        XCTAssertEqual(httpsUrl?.host, "Example.COM")
        XCTAssertEqual(httpsUrl?.port, 8443)

        let httpIp = validatedWebURL("http://192.168.1.50:8080/status")
        XCTAssertEqual(httpIp?.scheme, "http")
        XCTAssertEqual(httpIp?.host, "192.168.1.50")

        let ipv6Url = validatedWebURL("https://[::1]:8443/ok")
        XCTAssertNotNil(ipv6Url)
        XCTAssertEqual(ipv6Url?.scheme, "https")

        let unicodeUrl = validatedWebURL("https://example.com/搜索?q=测试")
        XCTAssertNotNil(unicodeUrl)
        XCTAssertEqual(unicodeUrl?.scheme, "https")

        let rejected = [
            "",
            "   \n\t ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "tetherly://pair?addrs=192.168.1.10&pin=12345678",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "ftp://example.com/file.zip",
            "example.com/no-scheme",
            "https://",
            "https:///missing-host",
            "https://user:pass@example.com/secret",
            "http://169.254.169.254/latest/meta-data/",
            "https://example.com/../etc/passwd",
            "https://example.com/has space",
            "https://example.com/\r\nInjected:1",
            "https://example.com/\u{0000}nul",
            "https://example.com/\u{007F}del",
            "https://example.com\\backslash",
            "https://example.com:0/",
            "https://example.com:70000/",
            "https://example.com/" + String(repeating: "a", count: 4096)
        ]
        for raw in rejected {
            XCTAssertNil(validatedWebURL(raw), "Expected rejection for: \(raw)")
        }
    }

    func testParseReceivedHandoffsAndInboxPolicy() throws {
        XCTAssertEqual(parseReceivedHandoffs(""), [])
        XCTAssertEqual(parseReceivedHandoffs("   \n "), [])
        XCTAssertEqual(parseReceivedHandoffs("[]"), [])
        XCTAssertEqual(parseReceivedHandoffs("{not-json"), [])
        XCTAssertEqual(parseReceivedHandoffs("{\"id\":\"not-array\"}"), [])

        let mixedJson = """
        [
          {
            "id": "ho-bad-js",
            "url": "javascript:alert(1)",
            "title": "Evil JS",
            "auto_open": true,
            "received_ms": 100
          },
          {
            "id": "ho-bad-file",
            "url": "file:///etc/passwd",
            "title": "Local File",
            "auto_open": true,
            "received_ms": 101
          },
          {
            "id": "ho-bad-tetherly",
            "url": "tetherly://pair?pin=12345678",
            "title": "Internal Scheme",
            "auto_open": true,
            "received_ms": 102
          },
          {
            "id": "ho-1",
            "url": "https://example.com/article",
            "title": "  Article Title\\u0000  ",
            "auto_open": false,
            "received_ms": 1000
          },
          {
            "id": "ho-2",
            "url": "http://192.168.1.20:3000/app",
            "title": "",
            "auto_open": true,
            "received_ms": 2000
          }
        ]
        """

        let parsed = parseReceivedHandoffs(mixedJson)
        XCTAssertEqual(parsed.count, 2)
        XCTAssertEqual(parsed[0].id, "ho-1")
        XCTAssertEqual(parsed[0].title, "Article Title")
        XCTAssertFalse(parsed[0].autoOpen)
        XCTAssertEqual(parsed[0].receivedMs, 1000)
        XCTAssertNotNil(parsed[0].validatedURL)

        XCTAssertEqual(parsed[1].id, "ho-2")
        XCTAssertEqual(parsed[1].displayTitle, "192.168.1.20")
        XCTAssertTrue(parsed[1].autoOpen)

        // Codable round-trip
        let reencoded = try JSONEncoder().encode(parsed)
        let redecoded = try JSONDecoder().decode([ReceivedHandoff].self, from: reencoded)
        XCTAssertEqual(redecoded, parsed)

        // Policy: foreground auto-open once per ID, background deferral, banner dismiss
        var policy = HandoffInboxPolicy()
        let firstAutoOpen = policy.ingest(parsed, isAppActive: true)
        XCTAssertEqual(firstAutoOpen?.id, "ho-2")
        XCTAssertEqual(policy.recentHandoffs.map(\.id), ["ho-2", "ho-1"])
        XCTAssertEqual(policy.activeBanner?.id, "ho-2")

        // Re-ingesting same ho-2 ID must NOT auto-open again
        let duplicateAutoOpen = policy.ingest([parsed[1]], isAppActive: true)
        XCTAssertNil(duplicateAutoOpen)

        // Background arrival defers auto-open until active
        let bgItem = ReceivedHandoff(
            id: "ho-3",
            url: "https://example.org/bg",
            title: "Background",
            autoOpen: true,
            receivedMs: 3000
        )
        XCTAssertNil(policy.ingest([bgItem], isAppActive: false))
        XCTAssertNil(policy.takePendingAutoOpenIfActive(false))
        XCTAssertEqual(policy.takePendingAutoOpenIfActive(true)?.id, "ho-3")
        XCTAssertNil(policy.takePendingAutoOpenIfActive(true))

        policy.dismissBanner(id: "ho-3")
        XCTAssertNil(policy.activeBanner)

        policy.clearSessionState(keepAutoOpenHistory: true)
        XCTAssertTrue(policy.recentHandoffs.isEmpty)
        XCTAssertNil(policy.activeBanner)
        XCTAssertNil(policy.ingest([bgItem], isAppActive: true))
    }

    func testParseRemoteMediaStateValidEmptyMalformedAndClamping() throws {
        XCTAssertNil(parseRemoteMediaState(""))
        XCTAssertNil(parseRemoteMediaState("   \n\t "))
        XCTAssertNil(parseRemoteMediaState("null"))
        XCTAssertNil(parseRemoteMediaState("{}"))
        XCTAssertNil(parseRemoteMediaState("[]"))
        XCTAssertNil(parseRemoteMediaState("{not-json"))

        let playingJson = """
        {
          "player_id": "spotify",
          "title": "Track One",
          "artist": "The Artist",
          "album": "Greatest Hits",
          "state": "playing",
          "position_ms": 45000,
          "duration_ms": 180000,
          "volume_percent": 73,
          "muted": false,
          "can_play_pause": true,
          "can_next": true,
          "can_previous": false,
          "can_seek": true,
          "updated_ms": 555000
        }
        """
        let media = parseRemoteMediaState(playingJson)
        XCTAssertNotNil(media)
        XCTAssertEqual(media?.playerId, "spotify")
        XCTAssertEqual(media?.title, "Track One")
        XCTAssertEqual(media?.artist, "The Artist")
        XCTAssertEqual(media?.album, "Greatest Hits")
        XCTAssertEqual(media?.state, .playing)
        XCTAssertEqual(media?.positionMs, 45_000)
        XCTAssertEqual(media?.durationMs, 180_000)
        XCTAssertEqual(media?.volumePercent, 73)
        XCTAssertEqual(media?.muted, false)
        XCTAssertEqual(media?.canPlayPause, true)
        XCTAssertEqual(media?.canNext, true)
        XCTAssertEqual(media?.canPrevious, false)
        XCTAssertEqual(media?.canSeek, true)
        XCTAssertEqual(media?.updatedMs, 555_000)
        XCTAssertEqual(media?.progressFraction ?? -1, 0.25, accuracy: 1e-6)
        XCTAssertEqual(media?.subtitleSummary, "The Artist · Greatest Hits")
        XCTAssertEqual(RemoteMediaState.formatTimestampMs(45_000), "0:45")
        XCTAssertEqual(RemoteMediaState.formatTimestampMs(3_665_000), "1:01:05")

        // Codable round-trip
        let encoded = try JSONEncoder().encode(media)
        let decoded = try JSONDecoder().decode(RemoteMediaState.self, from: encoded)
        XCTAssertEqual(decoded, media)

        // Clamping & fallback handling
        let edgeJson = """
        {
          "player_id": "vlc",
          "title": "Edge\\nTrack\\u0000",
          "state": "buffering_unknown",
          "position_ms": 999999,
          "duration_ms": 120000,
          "volume_percent": 250,
          "muted": true,
          "can_play_pause": false,
          "can_next": false,
          "can_previous": false
        }
        """
        let clamped = parseRemoteMediaState(edgeJson)
        XCTAssertEqual(clamped?.title, "EdgeTrack")
        XCTAssertEqual(clamped?.state, .stopped)
        XCTAssertEqual(clamped?.positionMs, 120_000)
        XCTAssertEqual(clamped?.volumePercent, 100)
        XCTAssertEqual(clamped?.muted, true)
        XCTAssertEqual(clamped?.canPlayPause, false)
        XCTAssertEqual(clamped?.canNext, false)
        XCTAssertEqual(clamped?.canPrevious, false)

        let negativeVolPaused = """
        {
          "state": "PAUSED",
          "volume_percent": -12,
          "position_ms": 30000,
          "duration_ms": 0
        }
        """
        let paused = parseRemoteMediaState(negativeVolPaused)
        XCTAssertEqual(paused?.state, .paused)
        XCTAssertEqual(paused?.volumePercent, 0)
        XCTAssertEqual(paused?.positionMs, 30_000)
        XCTAssertEqual(paused?.progressFraction, 0.0)
    }

    func testParseLocateEventsAndAlertPolicy() throws {
        XCTAssertEqual(parseLocateEvents(""), [])
        XCTAssertEqual(parseLocateEvents("  "), [])
        XCTAssertEqual(parseLocateEvents("[]"), [])
        XCTAssertEqual(parseLocateEvents("{bad"), [])
        XCTAssertEqual(parseLocateEvents("{\"kind\":\"start\"}"), [])

        let eventsJson = """
        [
          {
            "kind": "future_unknown",
            "request_id": "ignored"
          },
          {
            "kind": "start",
            "request_id": "loc-1",
            "duration_secs": 30,
            "override_silent": true,
            "message": "Where is my iPhone?",
            "received_ms": 1001
          },
          {
            "kind": "stop",
            "request_id": "loc-1",
            "received_ms": 1002
          },
          {
            "kind": "start",
            "request_id": "loc-2",
            "duration_secs": 300,
            "override_silent": false,
            "message": "",
            "received_ms": 1003
          }
        ]
        """

        let events = parseLocateEvents(eventsJson)
        XCTAssertEqual(events.count, 3)
        XCTAssertEqual(
            events[0],
            .start(
                requestId: "loc-1",
                durationSecs: 30,
                overrideSilent: true,
                message: "Where is my iPhone?",
                receivedMs: 1001
            )
        )
        XCTAssertEqual(events[1], .stop(requestId: "loc-1", receivedMs: 1002))
        XCTAssertEqual(
            events[2],
            .start(
                requestId: "loc-2",
                durationSecs: 300,
                overrideSilent: false,
                message: "",
                receivedMs: 1003
            )
        )

        // Codable round-trip
        let encoded = try JSONEncoder().encode(events)
        let decoded = try JSONDecoder().decode([LocateEvent].self, from: encoded)
        XCTAssertEqual(decoded, events)

        // Policy evaluation & clamping
        var policy = LocateAlertPolicy()
        XCTAssertEqual(LocateAlertPolicy.clampDurationSecs(0), 1)
        XCTAssertEqual(LocateAlertPolicy.clampDurationSecs(25), 25)
        XCTAssertEqual(LocateAlertPolicy.clampDurationSecs(300), 60)

        let decision1 = policy.apply([events[0]])
        XCTAssertEqual(
            decision1,
            .start(ActiveLocateAlertState(
                requestId: "loc-1",
                durationSecs: 30,
                overrideSilent: true,
                message: "Where is my iPhone?",
                receivedMs: 1001
            ))
        )

        // Mismatched stop request ID should NOT stop loc-1
        XCTAssertEqual(policy.apply([.stop(requestId: "loc-other", receivedMs: 1005)]), .none)
        XCTAssertNotNil(policy.activeAlert)

        // Matching stop stops loc-1
        XCTAssertEqual(policy.apply([events[1]]), .stop)
        XCTAssertNil(policy.activeAlert)

        // Clamped duration (300 -> 60) & wildcard stop ("")
        let decision2 = policy.apply([events[2]])
        guard case .start(let active2) = decision2 else {
            XCTFail("Expected .start decision")
            return
        }
        XCTAssertEqual(active2.durationSecs, 60)
        XCTAssertEqual(active2.displayMessage, "桌面端正在响铃查找此设备")
        XCTAssertEqual(policy.apply([.stop(requestId: "", receivedMs: 2000)]), .stop)
        XCTAssertNil(policy.activeAlert)

        // Start followed immediately by stop in single batch from idle yields .none
        XCTAssertEqual(policy.apply([events[0], events[1]]), .none)
        XCTAssertNil(policy.activeAlert)

        // Manual stop
        _ = policy.apply([events[0]])
        XCTAssertTrue(policy.stop())
        XCTAssertFalse(policy.stop())
    }

    // MARK: - VideoDisplayLifecycleGate & BroadcastReconnectPolicy

    func testVideoDisplayLifecycleGatePausesBackgroundAndResumesOnce() {
        var gate = VideoDisplayLifecycleGate()
        XCTAssertFalse(gate.canEnqueueVideo)
        XCTAssertFalse(gate.pauseForBackground())
        XCTAssertFalse(gate.resumeFromBackground())

        gate.start()
        XCTAssertTrue(gate.canEnqueueVideo)
        // Becoming active while never paused does not trigger redundant flush/IDR.
        XCTAssertFalse(gate.resumeFromBackground())

        // willResignActive pauses and asks caller to flush once; subsequent didEnterBackground is idempotent.
        XCTAssertTrue(gate.pauseForBackground())
        XCTAssertFalse(gate.canEnqueueVideo)
        XCTAssertFalse(gate.pauseForBackground())
        XCTAssertFalse(gate.canEnqueueVideo)

        // Returning to foreground resumes and requests a single flush + IDR.
        XCTAssertTrue(gate.resumeFromBackground())
        XCTAssertTrue(gate.canEnqueueVideo)
        XCTAssertFalse(gate.resumeFromBackground())

        // Stopping clears pause/recovery state.
        XCTAssertTrue(gate.pauseForBackground())
        gate.stop()
        XCTAssertFalse(gate.canEnqueueVideo)
        XCTAssertFalse(gate.resumeFromBackground())
    }

    func testBroadcastReconnectPolicyAbortsRapidDisconnectLoopAndResetsAfterGraceWindow() {
        var policy = BroadcastReconnectPolicy(
            stableGraceNs: 2_000_000_000,
            unreachableTimeoutNs: 6_000_000_000
        )

        // Rapid 350ms connect -> immediate EOF disconnect loop must NOT reset firstFailureNs
        // and must abort once 6s elapses from the first failure.
        var nowNs: UInt64 = 10_000_000_000
        var abortedAtNs: UInt64?
        for _ in 0..<25 {
            policy.onConnected(nowNs: nowNs)
            nowNs += 50_000_000 // dies 50ms after connect (< 2s grace)
            if policy.recordFailureAndShouldAbort(nowNs: nowNs) {
                abortedAtNs = nowNs
                break
            }
            nowNs += 350_000_000
        }
        XCTAssertNotNil(abortedAtNs)
        XCTAssertGreaterThanOrEqual(abortedAtNs! - 10_050_000_000, 6_000_000_000)

        // Healthy connection surviving >= 2s clears firstFailureNs so a later disconnect gets a full 6s window.
        policy.reset()
        policy.onConnected(nowNs: 1_000_000_000)
        XCTAssertFalse(policy.recordFailureAndShouldAbort(nowNs: 1_100_000_000)) // first failure at 1.1s
        policy.onConnected(nowNs: 1_500_000_000)
        // Still under 2s grace at 3.0s -> not yet cleared.
        XCTAssertFalse(policy.markStableIfEligible(nowNs: 3_000_000_000))
        XCTAssertEqual(policy.firstFailureNs, 1_100_000_000)
        // Past 2s grace at 3.5s -> cleared.
        XCTAssertTrue(policy.markStableIfEligible(nowNs: 3_500_000_000))
        XCTAssertEqual(policy.firstFailureNs, 0)

        // Disconnecting at 10.0s starts a fresh window instead of immediately aborting.
        XCTAssertFalse(policy.recordFailureAndShouldAbort(nowNs: 10_000_000_000))
        XCTAssertEqual(policy.firstFailureNs, 10_000_000_000)
        XCTAssertFalse(policy.recordFailureAndShouldAbort(nowNs: 15_999_999_999))
        XCTAssertTrue(policy.recordFailureAndShouldAbort(nowNs: 16_000_000_000))
    }
}
