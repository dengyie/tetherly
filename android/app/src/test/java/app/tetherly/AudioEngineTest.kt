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

class AudioEngineTest {
    @Test
    fun parseAudioPacketDecodesValid13ByteHeaderAndPcm() {
        val pcm = byteArrayOf(0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80.toByte())
        val raw = ByteBuffer.allocate(13 + pcm.size).order(ByteOrder.LITTLE_ENDIAN).apply {
            putLong(7L)
            putInt(48_000)
            put(2.toByte())
            put(pcm)
        }.array()

        val pkt = parseAudioPacket(raw)
        assertNotNull(pkt)
        pkt!!
        assertEquals(7L, pkt.gen)
        assertEquals(48_000, pkt.sampleRate)
        assertEquals(2, pkt.channels)
        assertArrayEquals(pcm, pkt.pcm)
    }

    @Test
    fun parseAudioPacketRejectsTruncatedOrInvalidHeaders() {
        assertNull(parseAudioPacket(ByteArray(0)))
        assertNull(parseAudioPacket(ByteArray(13)))

        // Invalid sample rate (0)
        val badRate = ByteBuffer.allocate(17).order(ByteOrder.LITTLE_ENDIAN).apply {
            putLong(1L)
            putInt(0)
            put(2.toByte())
            putInt(0x01020304)
        }.array()
        assertNull(parseAudioPacket(badRate))

        // Invalid channels (3)
        val badCh = ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN).apply {
            putLong(1L)
            putInt(48_000)
            put(3.toByte())
            put(ByteArray(6))
        }.array()
        assertNull(parseAudioPacket(badCh))

        // Unaligned PCM length for stereo 16-bit (3 bytes)
        val unaligned = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN).apply {
            putLong(1L)
            putInt(48_000)
            put(2.toByte())
            put(byteArrayOf(1, 2, 3))
        }.array()
        assertNull(parseAudioPacket(unaligned))
    }

    @Test
    fun cleanDeviceNameFallsBackOnlyWhenBlankOrNull() {
        assertEquals("SM-F900F", NativeBridge.cleanDeviceName("SM-F900F"))
        assertEquals("Pixel 9", NativeBridge.cleanDeviceName("  Pixel 9  "))
        assertEquals("Android", NativeBridge.cleanDeviceName(null))
        assertEquals("Android", NativeBridge.cleanDeviceName(""))
        assertEquals("Android", NativeBridge.cleanDeviceName("   "))
    }

    @Test
    fun preferredHardwareDecoderExcludesSoftwareAndVirtualVaCodecs() {
        assertTrue(VideoDecoder.isPreferredHardwareDecoder("c2.qti.avc.decoder"))
        assertTrue(VideoDecoder.isPreferredHardwareDecoder("c2.exynos.h264.decoder"))
        assertFalse(VideoDecoder.isPreferredHardwareDecoder("c2.va.avc.decoder"))
        assertFalse(VideoDecoder.isPreferredHardwareDecoder("OMX.va.h264.decoder"))
        assertFalse(VideoDecoder.isPreferredHardwareDecoder("c2.android.avc.decoder"))
        assertFalse(VideoDecoder.isPreferredHardwareDecoder("OMX.google.h264.decoder"))
    }

    @Test
    fun speakerMutePolicyMutesOnlyWhenCaptureActiveAndRestoresOnlyIfStillMuted() {
        assertTrue(SpeakerMutePolicy.shouldMutePhoneSpeaker(wantMutePhone = true, audioCaptureStarted = true, alreadyMuted = false))
        assertFalse(SpeakerMutePolicy.shouldMutePhoneSpeaker(wantMutePhone = false, audioCaptureStarted = true, alreadyMuted = false))
        assertFalse(SpeakerMutePolicy.shouldMutePhoneSpeaker(wantMutePhone = true, audioCaptureStarted = false, alreadyMuted = false))
        assertFalse(SpeakerMutePolicy.shouldMutePhoneSpeaker(wantMutePhone = true, audioCaptureStarted = true, alreadyMuted = true))

        assertTrue(SpeakerMutePolicy.shouldRestoreVolume(mutedByUs = true, savedVolume = 8, currentVolume = 0))
        assertFalse(SpeakerMutePolicy.shouldRestoreVolume(mutedByUs = false, savedVolume = 8, currentVolume = 0))
        assertFalse(SpeakerMutePolicy.shouldRestoreVolume(mutedByUs = true, savedVolume = 0, currentVolume = 0))
        assertFalse(SpeakerMutePolicy.shouldRestoreVolume(mutedByUs = true, savedVolume = 8, currentVolume = 5))
    }

    @Test
    fun remoteAudioPlayerClampsVolumeBetweenZeroAndOne() {
        val player = RemoteAudioPlayer()
        assertEquals(1.0f, player.currentVolume(), 0.001f)
        player.setVolume(0.45f)
        assertEquals(0.45f, player.currentVolume(), 0.001f)
        player.setVolume(-0.3f)
        assertEquals(0.0f, player.currentVolume(), 0.001f)
        player.setVolume(2.5f)
        assertEquals(1.0f, player.currentVolume(), 0.001f)
        player.setVolume(Float.NaN)
        assertEquals(1.0f, player.currentVolume(), 0.001f)
        player.release()
    }
}
