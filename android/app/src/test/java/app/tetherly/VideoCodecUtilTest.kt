package app.tetherly

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class VideoCodecUtilTest {
    @Test
    fun align16RoundsAndClampsMin64() {
        assertEquals(64, VideoCodecUtil.align16(0))
        assertEquals(64, VideoCodecUtil.align16(50))
        assertEquals(64, VideoCodecUtil.align16(71))
        assertEquals(80, VideoCodecUtil.align16(72))
        assertEquals(1088, VideoCodecUtil.align16(1080))
        assertEquals(1920, VideoCodecUtil.align16(1920))
    }

    @Test
    fun scaleToMaxSidePreservesAspectAndAligns16() {
        assertEquals(1600 to 896, VideoCodecUtil.scaleToMaxSide(1920, 1080, 1600))
        assertEquals(720 to 1600, VideoCodecUtil.scaleToMaxSide(1080, 2400, 1600))
        assertEquals(1280 to 720, VideoCodecUtil.scaleToMaxSide(1280, 720, 1600))
        assertEquals(1920 to 1088, VideoCodecUtil.scaleToMaxSide(1920, 1080, 0))
    }

    @Test
    fun isAnnexBIdrDetects3And4ByteStartCodes() {
        val idr4 = byteArrayOf(0, 0, 0, 1, 0x65, 0x88.toByte())
        val sps3 = byteArrayOf(0, 0, 1, 0x67, 0x42, 0x00, 0x1E)
        val pFrame = byteArrayOf(0, 0, 0, 1, 0x41, 0x9A.toByte(), 0x00)
        val shortBuf = byteArrayOf(0, 0, 1)

        assertTrue(VideoCodecUtil.isAnnexBIdr(idr4))
        assertTrue(VideoCodecUtil.isAnnexBIdr(sps3))
        assertFalse(VideoCodecUtil.isAnnexBIdr(pFrame))
        assertFalse(VideoCodecUtil.isAnnexBIdr(shortBuf))
    }

    @Test
    fun prependSpsPpsIfNeededPrependsOnlyWhenNeeded() {
        val spsPps = byteArrayOf(0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE.toByte())
        val bareIdr = byteArrayOf(0, 0, 0, 1, 0x65, 0x88.toByte())
        val combined = VideoCodecUtil.prependSpsPpsIfNeeded(spsPps, bareIdr, isIdr = true)
        assertArrayEquals(spsPps + bareIdr, combined)

        // Already contains SPS -> do not duplicate
        val alreadyWithSps = VideoCodecUtil.prependSpsPpsIfNeeded(spsPps, combined, isIdr = true)
        assertArrayEquals(combined, alreadyWithSps)

        // Non-IDR frame -> untouched
        val pFrame = byteArrayOf(0, 0, 0, 1, 0x41, 0x10)
        assertArrayEquals(pFrame, VideoCodecUtil.prependSpsPpsIfNeeded(spsPps, pFrame, isIdr = false))
    }

    @Test
    fun parseH264PacketDecodes28ByteLittleEndianHeader() {
        assertNull(VideoCodecUtil.parseH264Packet(ByteArray(27)))

        val payload = byteArrayOf(0, 0, 0, 1, 0x65, 0x01, 0x02)
        val raw = ByteBuffer.allocate(28 + payload.size).order(ByteOrder.LITTLE_ENDIAN).apply {
            putLong(12L) // gen
            putLong(99L) // seq
            putInt(1920) // width
            putInt(1080) // height
            putInt(0x1 or 0x2 or 0x4) // is_idr | is_h264 | discontinuity
            put(payload)
        }.array()

        val pkt = VideoCodecUtil.parseH264Packet(raw)
        assertNotNull(pkt)
        pkt!!
        assertEquals(12L, pkt.gen)
        assertEquals(99L, pkt.seq)
        assertEquals(1920, pkt.width)
        assertEquals(1080, pkt.height)
        assertTrue(pkt.isIdr)
        assertTrue(pkt.isH264)
        assertTrue(pkt.discontinuity)
        assertArrayEquals(payload, pkt.annexB)
    }

    @Test
    fun computeContainRectAndMapPointToRemote() {
        // 16:9 content inside 1000x1000 square container -> letterboxed vertically
        val rect = VideoCodecUtil.computeContainRect(1000f, 1000f, 1920, 1080)
        assertEquals(0f, rect[0], 0.5f)
        assertEquals(218.75f, rect[1], 0.5f)
        assertEquals(1000f, rect[2], 0.5f)
        assertEquals(781.25f, rect[3], 0.5f)

        // Outside letterbox -> null
        assertNull(VideoCodecUtil.mapPointToRemote(500f, 100f, rect))
        assertNull(VideoCodecUtil.mapPointToRemote(500f, 900f, rect))

        // Center -> (5000, 5000)
        assertEquals(5000 to 5000, VideoCodecUtil.mapPointToRemote(500f, 500f, rect))
        // Top-left -> (0, 0), Bottom-right -> (10000, 10000)
        assertEquals(0 to 0, VideoCodecUtil.mapPointToRemote(rect[0], rect[1], rect))
        assertEquals(10_000 to 10_000, VideoCodecUtil.mapPointToRemote(rect[2], rect[3], rect))
    }
}
