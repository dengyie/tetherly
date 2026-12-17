package app.tetherly

import android.media.AudioManager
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

    @Test
    fun audioFocusPolicyMapsFocusChangesAndResolvesVolumeAndPlayback() {
        assertEquals(AudioFocusDirective.PLAY_FULL, RdAudioFocusPolicy.onFocusChanged(AudioManager.AUDIOFOCUS_GAIN))
        assertEquals(
            AudioFocusDirective.PAUSE_TRANSIENT,
            RdAudioFocusPolicy.onFocusChanged(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT),
        )
        assertEquals(
            AudioFocusDirective.DUCK,
            RdAudioFocusPolicy.onFocusChanged(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK),
        )
        assertEquals(
            AudioFocusDirective.PAUSE_PERMANENT,
            RdAudioFocusPolicy.onFocusChanged(AudioManager.AUDIOFOCUS_LOSS),
        )

        val full = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = false,
            uiPaused = false,
            focusDirective = AudioFocusDirective.PLAY_FULL,
            userVolume = 0.8f,
        )
        assertTrue(full.shouldPlay)
        assertEquals(0.8f, full.effectiveVolume, 0.001f)

        val ducked = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = false,
            uiPaused = false,
            focusDirective = AudioFocusDirective.DUCK,
            userVolume = 0.8f,
        )
        assertTrue(ducked.shouldPlay)
        assertEquals(0.8f * RdAudioFocusPolicy.DUCK_VOLUME_SCALE, ducked.effectiveVolume, 0.001f)

        val pausedTransient = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = false,
            uiPaused = false,
            focusDirective = AudioFocusDirective.PAUSE_TRANSIENT,
            userVolume = 0.8f,
        )
        assertFalse(pausedTransient.shouldPlay)
        assertEquals(0f, pausedTransient.effectiveVolume, 0.001f)

        val pausedLoss = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = false,
            uiPaused = false,
            focusDirective = AudioFocusDirective.PAUSE_PERMANENT,
            userVolume = 0.8f,
        )
        assertFalse(pausedLoss.shouldPlay)
        assertEquals(0f, pausedLoss.effectiveVolume, 0.001f)

        val mutedOverridesFocus = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = true,
            uiPaused = false,
            focusDirective = AudioFocusDirective.PLAY_FULL,
            userVolume = 0.8f,
        )
        assertFalse(mutedOverridesFocus.shouldPlay)
        assertEquals(0f, mutedOverridesFocus.effectiveVolume, 0.001f)

        val uiPausedOverridesFocus = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = false,
            uiPaused = true,
            focusDirective = AudioFocusDirective.DUCK,
            userVolume = 0.8f,
        )
        assertFalse(uiPausedOverridesFocus.shouldPlay)
        assertEquals(0f, uiPausedOverridesFocus.effectiveVolume, 0.001f)
    }

    @Test
    fun remoteAudioPlayerPauseResumeAndFocusTransitionsWorkCleanly() {
        val player = RemoteAudioPlayer()
        player.setVolume(0.8f)
        assertTrue(player.shouldPlayNow())
        assertEquals(0.8f, player.effectiveVolume(), 0.001f)

        player.handleAudioFocusChange(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK)
        assertTrue(player.shouldPlayNow())
        assertEquals(0.8f * RdAudioFocusPolicy.DUCK_VOLUME_SCALE, player.effectiveVolume(), 0.001f)

        player.handleAudioFocusChange(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT)
        assertFalse(player.shouldPlayNow())
        assertEquals(0f, player.effectiveVolume(), 0.001f)

        player.handleAudioFocusChange(AudioManager.AUDIOFOCUS_GAIN)
        assertTrue(player.shouldPlayNow())
        assertEquals(0.8f, player.effectiveVolume(), 0.001f)

        player.handleAudioFocusChange(AudioManager.AUDIOFOCUS_LOSS)
        assertFalse(player.shouldPlayNow())

        // Leaving and returning to UI resumes playback cleanly when unmuted.
        player.pause()
        assertFalse(player.shouldPlayNow())
        player.resume()
        assertTrue(player.shouldPlayNow())
        assertEquals(0.8f, player.effectiveVolume(), 0.001f)

        // Muting keeps playback paused across resume().
        player.setMuted(true)
        player.pause()
        player.resume()
        assertFalse(player.shouldPlayNow())
        player.setMuted(false)
        assertTrue(player.shouldPlayNow())
        player.release()
    }

    @Test
    fun remoteAudioPlayerRetriesAudioFocusAfterCooldownAndRecoversFromFailures() {
        var now = 1_000L
        val player = RemoteAudioPlayer().apply {
            clockMs = { now }
        }

        assertTrue(player.beginAudioFocusAttempt(now))
        // Transient request failure resets focusAttempted and starts 2s cooldown.
        player.applyAudioFocusRequestResult(AudioManager.AUDIOFOCUS_REQUEST_FAILED, now)
        assertFalse(player.shouldPlayNow())

        // Inside 2s cooldown -> blocked from hammering AudioManager.
        now += 1_999L
        assertFalse(player.beginAudioFocusAttempt(now))

        // After 2s cooldown -> allowed again and granted restores playback.
        now += 1L
        assertTrue(player.beginAudioFocusAttempt(now))
        player.applyAudioFocusRequestResult(AudioManager.AUDIOFOCUS_REQUEST_GRANTED, now)
        assertTrue(player.shouldPlayNow())

        // Exception path via recordAudioFocusFailure also resets attempt and honors cooldown.
        // AUDIOFOCUS_LOSS requires an explicit resume() before re-attempting focus.
        player.handleAudioFocusChange(AudioManager.AUDIOFOCUS_LOSS)
        assertFalse(player.beginAudioFocusAttempt(now))
        player.resume()
        assertTrue(player.beginAudioFocusAttempt(now))
        player.recordAudioFocusFailure(now)
        assertFalse(player.shouldPlayNow())
        assertFalse(player.beginAudioFocusAttempt(now + 500L))
        assertTrue(player.beginAudioFocusAttempt(now + RemoteAudioPlayer.FOCUS_RETRY_COOLDOWN_MS))

        // Explicit resume() clears cooldown immediately.
        player.recordAudioFocusFailure(now + 5_000L)
        assertFalse(player.beginAudioFocusAttempt(now + 5_500L))
        player.resume()
        assertTrue(player.beginAudioFocusAttempt(now + 5_500L))
        player.release()
    }

    @Test
    fun mirrorAudioCaptureStopSequenceJoinsBeforeReleasingEvenOnErrors() {
        val log = mutableListOf<String>()
        MirrorAudioCapture.executeAudioStopSequence(
            stopRecord = {
                log += "stop"
                throw IllegalStateException("stop err")
            },
            joinWorker = { timeoutMs ->
                log += "join:$timeoutMs"
                throw InterruptedException("interrupted")
            },
            releaseRecord = {
                log += "release"
            },
        )
        assertEquals(
            listOf("stop", "join:${MirrorAudioCapture.STOP_JOIN_TIMEOUT_MS}", "release"),
            log,
        )
        assertEquals(500L, MirrorAudioCapture.STOP_JOIN_TIMEOUT_MS)
    }
}
