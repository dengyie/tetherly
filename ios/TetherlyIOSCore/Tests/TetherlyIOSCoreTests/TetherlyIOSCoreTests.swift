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
}
