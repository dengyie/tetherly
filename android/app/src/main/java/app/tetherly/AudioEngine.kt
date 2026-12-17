package app.tetherly

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.projection.MediaProjection
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean

data class AudioPacket(
    val gen: Long,
    val sampleRate: Int,
    val channels: Int,
    val pcm: ByteArray,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is AudioPacket) return false
        return gen == other.gen &&
            sampleRate == other.sampleRate &&
            channels == other.channels &&
            pcm.contentEquals(other.pcm)
    }

    override fun hashCode(): Int {
        var result = gen.hashCode()
        result = 31 * result + sampleRate
        result = 31 * result + channels
        result = 31 * result + pcm.contentHashCode()
        return result
    }
}

object AudioPacketCodec {
    const val HEADER_LEN = 13

    /**
     * Parses `[gen: u64 LE][sample_rate: u32 LE][channels: u8][pcm...]`.
     * Returns `null` on truncated, empty, or invalid audio parameters.
     */
    fun parseAudioPacket(bytes: ByteArray): AudioPacket? {
        if (bytes.size <= HEADER_LEN) return null
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val gen = buf.long
        val sampleRate = buf.int
        val channels = buf.get().toInt() and 0xFF
        if (gen <= 0L) return null
        if (sampleRate !in 8_000..192_000) return null
        if (channels !in 1..2) return null
        val pcmLen = bytes.size - HEADER_LEN
        if (pcmLen <= 0 || pcmLen % (channels * 2) != 0) return null
        val pcm = ByteArray(pcmLen)
        buf.get(pcm)
        return AudioPacket(
            gen = gen,
            sampleRate = sampleRate,
            channels = channels,
            pcm = pcm,
        )
    }
}

fun parseAudioPacket(bytes: ByteArray): AudioPacket? = AudioPacketCodec.parseAudioPacket(bytes)

enum class AudioFocusDirective {
    PLAY_FULL,
    DUCK,
    PAUSE_TRANSIENT,
    PAUSE_PERMANENT,
}

data class AudioPlaybackState(
    val shouldPlay: Boolean,
    val effectiveVolume: Float,
)

/**
 * Pure-Kotlin audio focus & lifecycle gain resolver for [RemoteAudioPlayer].
 */
object RdAudioFocusPolicy {
    const val DUCK_VOLUME_SCALE = 0.25f

    fun onFocusChanged(focusChange: Int): AudioFocusDirective? = when (focusChange) {
        AudioManager.AUDIOFOCUS_GAIN,
        AudioManager.AUDIOFOCUS_GAIN_TRANSIENT,
        AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK -> AudioFocusDirective.PLAY_FULL
        AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> AudioFocusDirective.PAUSE_TRANSIENT
        AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> AudioFocusDirective.DUCK
        AudioManager.AUDIOFOCUS_LOSS -> AudioFocusDirective.PAUSE_PERMANENT
        else -> null
    }

    fun resolvePlaybackState(
        userMuted: Boolean,
        uiPaused: Boolean,
        focusDirective: AudioFocusDirective,
        userVolume: Float,
    ): AudioPlaybackState {
        val clampedVol = if (userVolume.isNaN() || userVolume.isInfinite()) {
            1.0f
        } else {
            userVolume.coerceIn(0f, 1f)
        }
        if (userMuted || uiPaused) {
            return AudioPlaybackState(shouldPlay = false, effectiveVolume = 0f)
        }
        return when (focusDirective) {
            AudioFocusDirective.PLAY_FULL -> AudioPlaybackState(
                shouldPlay = true,
                effectiveVolume = clampedVol,
            )
            AudioFocusDirective.DUCK -> AudioPlaybackState(
                shouldPlay = true,
                effectiveVolume = clampedVol * DUCK_VOLUME_SCALE,
            )
            AudioFocusDirective.PAUSE_TRANSIENT,
            AudioFocusDirective.PAUSE_PERMANENT -> AudioPlaybackState(
                shouldPlay = false,
                effectiveVolume = 0f,
            )
        }
    }
}

/**
 * Low-latency `AudioTrack` player for desktop -> phone remote desktop PCM S16LE audio.
 * Manages Android audio focus (`AudioFocusRequest` on API 26+) and UI pause/resume
 * cleanly, and fails gracefully on unsupported devices/hardware without throwing.
 */
class RemoteAudioPlayer(
    context: Context? = null,
) {
    private val appContext: Context? = context?.applicationContext
    private val lock = Any()
    private var track: AudioTrack? = null
    private var currentSampleRate: Int = 0
    private var currentChannels: Int = 0

    @Volatile
    private var muted: Boolean = false

    @Volatile
    private var paused: Boolean = false

    @Volatile
    private var volume: Float = 1.0f

    @Volatile
    private var focusDirective: AudioFocusDirective = AudioFocusDirective.PLAY_FULL

    @Volatile
    private var released: Boolean = false

    private var focusAttempted: Boolean = false
    private var nextFocusRetryAtMs: Long = 0L
    private var audioFocusHeld: Boolean = false
    private var focusRequestObj: Any? = null
    internal var clockMs: () -> Long = { SystemClock.uptimeMillis() }

    private val focusChangeListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        handleAudioFocusChange(focusChange)
    }

    fun setVolume(volume: Float) {
        val clamped = if (volume.isNaN() || volume.isInfinite()) 1.0f else volume.coerceIn(0f, 1f)
        this.volume = clamped
        synchronized(lock) {
            applyPlaybackStateLocked()
        }
    }

    fun currentVolume(): Float = volume

    internal fun effectiveVolume(): Float = synchronized(lock) {
        RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = muted,
            uiPaused = paused,
            focusDirective = focusDirective,
            userVolume = volume,
        ).effectiveVolume
    }

    internal fun shouldPlayNow(): Boolean = synchronized(lock) {
        !released && RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = muted,
            uiPaused = paused,
            focusDirective = focusDirective,
            userVolume = volume,
        ).shouldPlay
    }

    fun setMuted(muted: Boolean) {
        this.muted = muted
        if (muted) {
            abandonAudioFocus()
        } else if (!paused && !released) {
            val shouldRequest = synchronized(lock) {
                if (focusDirective == AudioFocusDirective.PAUSE_PERMANENT) {
                    focusDirective = AudioFocusDirective.PLAY_FULL
                }
                focusAttempted = false
                nextFocusRetryAtMs = 0L
                track != null
            }
            if (shouldRequest) {
                ensureAudioFocus()
            }
        }
        synchronized(lock) {
            applyPlaybackStateLocked()
        }
    }

    fun pause() {
        if (released) return
        paused = true
        abandonAudioFocus()
        synchronized(lock) {
            applyPlaybackStateLocked()
        }
    }

    fun resume() {
        if (released) return
        paused = false
        if (!muted) {
            val shouldRequest = synchronized(lock) {
                if (focusDirective == AudioFocusDirective.PAUSE_PERMANENT) {
                    focusDirective = AudioFocusDirective.PLAY_FULL
                }
                focusAttempted = false
                nextFocusRetryAtMs = 0L
                track != null
            }
            if (shouldRequest) {
                ensureAudioFocus()
            }
        }
        synchronized(lock) {
            applyPlaybackStateLocked()
        }
    }

    internal fun handleAudioFocusChange(focusChange: Int) {
        val nextDirective = RdAudioFocusPolicy.onFocusChanged(focusChange) ?: return
        var shouldAbandon = false
        synchronized(lock) {
            focusDirective = nextDirective
            if (nextDirective == AudioFocusDirective.PAUSE_PERMANENT) {
                audioFocusHeld = false
                shouldAbandon = true
            }
            applyPlaybackStateLocked()
        }
        if (shouldAbandon) {
            abandonAudioFocusPlatformOnly()
        }
    }

    fun writePacket(pkt: AudioPacket) {
        if (released || muted || paused || pkt.pcm.isEmpty()) return
        ensureAudioFocus()
        synchronized(lock) {
            if (released) return
            val state = RdAudioFocusPolicy.resolvePlaybackState(
                userMuted = muted,
                uiPaused = paused,
                focusDirective = focusDirective,
                userVolume = volume,
            )
            if (!state.shouldPlay) return
            val t = ensureTrackLocked(pkt.sampleRate, pkt.channels, state) ?: return
            try {
                t.write(pkt.pcm, 0, pkt.pcm.size)
            } catch (tErr: Throwable) {
                Log.w(TAG, "AudioTrack write failed: ${tErr.message}")
                releaseTrackLocked()
            }
        }
    }

    fun release() {
        synchronized(lock) {
            if (released) return
            released = true
            releaseTrackLocked()
        }
        abandonAudioFocus()
    }

    private fun ensureAudioFocus() {
        val ctx = appContext ?: return
        val nowMs = clockMs()
        if (!beginAudioFocusAttempt(nowMs)) return

        val am = try {
            ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        } catch (_: Throwable) {
            null
        }
        if (am == null) {
            recordAudioFocusFailure(nowMs)
            return
        }

        try {
            val result = if (Build.VERSION.SDK_INT >= 26) {
                val attrs = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
                val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setWillPauseWhenDucked(false)
                    .setAcceptsDelayedFocusGain(true)
                    .setOnAudioFocusChangeListener(focusChangeListener)
                    .build()
                synchronized(lock) {
                    focusRequestObj = req
                }
                am.requestAudioFocus(req)
            } else {
                @Suppress("DEPRECATION")
                am.requestAudioFocus(
                    focusChangeListener,
                    AudioManager.STREAM_MUSIC,
                    AudioManager.AUDIOFOCUS_GAIN,
                )
            }
            applyAudioFocusRequestResult(result, nowMs)
        } catch (tErr: Throwable) {
            Log.w(TAG, "requestAudioFocus failed: ${tErr.message}")
            recordAudioFocusFailure(nowMs)
        }
    }

    internal fun beginAudioFocusAttempt(nowMs: Long = clockMs()): Boolean = synchronized(lock) {
        if (released || muted || paused || audioFocusHeld || focusAttempted || nowMs < nextFocusRetryAtMs) {
            false
        } else {
            focusAttempted = true
            true
        }
    }

    internal fun applyAudioFocusRequestResult(result: Int, nowMs: Long = clockMs()) {
        synchronized(lock) {
            when (result) {
                AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> {
                    audioFocusHeld = true
                    focusDirective = AudioFocusDirective.PLAY_FULL
                    nextFocusRetryAtMs = 0L
                }
                AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> {
                    audioFocusHeld = true
                    focusDirective = AudioFocusDirective.PAUSE_TRANSIENT
                    nextFocusRetryAtMs = 0L
                }
                else -> {
                    audioFocusHeld = false
                    focusDirective = AudioFocusDirective.PAUSE_TRANSIENT
                    focusAttempted = false
                    nextFocusRetryAtMs = nowMs + FOCUS_RETRY_COOLDOWN_MS
                }
            }
            applyPlaybackStateLocked()
        }
    }

    internal fun recordAudioFocusFailure(nowMs: Long = clockMs()) {
        synchronized(lock) {
            audioFocusHeld = false
            focusDirective = AudioFocusDirective.PAUSE_TRANSIENT
            focusAttempted = false
            nextFocusRetryAtMs = nowMs + FOCUS_RETRY_COOLDOWN_MS
            applyPlaybackStateLocked()
        }
    }

    private fun abandonAudioFocus() {
        synchronized(lock) {
            focusAttempted = false
            nextFocusRetryAtMs = 0L
            audioFocusHeld = false
        }
        abandonAudioFocusPlatformOnly()
    }

    private fun abandonAudioFocusPlatformOnly() {
        val ctx = appContext ?: return
        val reqObj = synchronized(lock) {
            val r = focusRequestObj
            focusRequestObj = null
            r
        }
        val am = try {
            ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        } catch (_: Throwable) {
            null
        } ?: return
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                val req = reqObj as? AudioFocusRequest
                if (req != null) {
                    am.abandonAudioFocusRequest(req)
                }
            } else {
                @Suppress("DEPRECATION")
                am.abandonAudioFocus(focusChangeListener)
            }
        } catch (_: Throwable) {
        }
    }

    private fun applyPlaybackStateLocked() {
        val state = RdAudioFocusPolicy.resolvePlaybackState(
            userMuted = muted,
            uiPaused = paused,
            focusDirective = focusDirective,
            userVolume = volume,
        )
        val t = track ?: return
        try {
            t.setVolume(state.effectiveVolume)
            if (state.shouldPlay) {
                if (t.playState != AudioTrack.PLAYSTATE_PLAYING) {
                    t.play()
                }
            } else {
                if (t.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    t.pause()
                }
                t.flush()
            }
        } catch (_: Throwable) {
        }
    }

    private fun ensureTrackLocked(
        sampleRate: Int,
        channels: Int,
        state: AudioPlaybackState,
    ): AudioTrack? {
        if (track != null && currentSampleRate == sampleRate && currentChannels == channels) {
            return track
        }
        releaseTrackLocked()
        val channelMask = if (channels == 1) {
            AudioFormat.CHANNEL_OUT_MONO
        } else {
            AudioFormat.CHANNEL_OUT_STEREO
        }
        return try {
            val minBuf = AudioTrack.getMinBufferSize(
                sampleRate,
                channelMask,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            if (minBuf <= 0) return null
            val targetBuf = maxOf(minBuf, sampleRate * channels * 2 / 25) // ~40ms buffer floor
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build()
            val fmt = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(sampleRate)
                .setChannelMask(channelMask)
                .build()
            val builder = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(fmt)
                .setBufferSizeInBytes(targetBuf)
                .setTransferMode(AudioTrack.MODE_STREAM)
            if (Build.VERSION.SDK_INT >= 26) {
                builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            }
            val newTrack = builder.build()
            newTrack.setVolume(state.effectiveVolume)
            if (state.shouldPlay) {
                newTrack.play()
            }
            track = newTrack
            currentSampleRate = sampleRate
            currentChannels = channels
            newTrack
        } catch (tErr: Throwable) {
            Log.w(TAG, "AudioTrack creation failed: ${tErr.message}")
            null
        }
    }

    private fun releaseTrackLocked() {
        val t = track
        track = null
        currentSampleRate = 0
        currentChannels = 0
        if (t != null) {
            try {
                t.stop()
            } catch (_: Throwable) {
            }
            try {
                t.release()
            } catch (_: Throwable) {
            }
        }
    }

    companion object {
        private const val TAG = "TetherlyAudioPlayer"
        const val FOCUS_RETRY_COOLDOWN_MS = 2_000L
    }
}

object SpeakerMutePolicy {
    fun shouldMutePhoneSpeaker(
        wantMutePhone: Boolean,
        audioCaptureStarted: Boolean,
        alreadyMuted: Boolean,
    ): Boolean = wantMutePhone && audioCaptureStarted && !alreadyMuted

    fun shouldRestoreVolume(
        mutedByUs: Boolean,
        savedVolume: Int,
        currentVolume: Int,
    ): Boolean = mutedByUs && savedVolume > 0 && currentVolume == 0
}

/**
 * Optional Android 10+ (API 29+) internal playback audio capture during reverse screen mirroring.
 * Requires `RECORD_AUDIO` permission and `MediaProjection`; fails silently if unavailable.
 */
class MirrorAudioCapture(
    private val mediaProjection: MediaProjection,
    private val hasRecordAudioPermission: Boolean,
) {
    private val stopped = AtomicBoolean(false)
    private var workerThread: Thread? = null

    @Volatile
    var framesPushed: Long = 0L
        private set

    @Volatile
    private var audioRecord: AudioRecord? = null

    @SuppressLint("MissingPermission")
    fun start(): Boolean {
        if (Build.VERSION.SDK_INT < 29 || !hasRecordAudioPermission) {
            return false
        }
        return try {
            val config = AudioPlaybackCaptureConfiguration.Builder(mediaProjection)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                .build()
            val minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            if (minBuf <= 0) return false
            val fmt = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(SAMPLE_RATE)
                .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                .build()
            val record = AudioRecord.Builder()
                .setAudioFormat(fmt)
                .setAudioPlaybackCaptureConfig(config)
                .setBufferSizeInBytes(maxOf(minBuf, CHUNK_BYTES * 4))
                .build()
            if (record.state != AudioRecord.STATE_INITIALIZED) {
                record.release()
                return false
            }
            audioRecord = record
            framesPushed = 0L
            stopped.set(false)
            record.startRecording()
            Log.i(TAG, "MirrorAudioCapture started: ${SAMPLE_RATE}Hz ${CHANNELS}ch")

            val t = Thread({
                val buf = ByteArray(CHUNK_BYTES)
                while (!stopped.get()) {
                    val read = try {
                        record.read(buf, 0, buf.size, AudioRecord.READ_BLOCKING)
                    } catch (_: Throwable) {
                        break
                    }
                    if (read <= 0) {
                        if (read == AudioRecord.ERROR_INVALID_OPERATION || read == AudioRecord.ERROR_DEAD_OBJECT) {
                            break
                        }
                        continue
                    }
                    val aligned = read - (read % (CHANNELS * 2))
                    if (aligned > 0) {
                        val payload = if (aligned == buf.size) buf.copyOf() else buf.copyOf(aligned)
                        val ptsUs = SystemClock.elapsedRealtimeNanos() / 1_000L
                        if (NativeBridge.mirrorPushAudio(ptsUs, SAMPLE_RATE, CHANNELS, payload)) {
                            framesPushed += 1L
                        }
                    }
                }
            }, "TetherlyMirrorAudio").apply {
                isDaemon = true
                start()
            }
            workerThread = t
            true
        } catch (tErr: Throwable) {
            Log.w(TAG, "MirrorAudioCapture unavailable: ${tErr.message}")
            stop()
            false
        }
    }

    fun stop() {
        stopped.set(true)
        val record = audioRecord
        audioRecord = null
        val t = workerThread
        workerThread = null
        executeAudioStopSequence(
            stopRecord = { record?.stop() },
            joinWorker = { timeoutMs ->
                if (t != null && t !== Thread.currentThread()) {
                    t.join(timeoutMs)
                }
            },
            releaseRecord = { record?.release() },
            joinTimeoutMs = STOP_JOIN_TIMEOUT_MS,
        )
        Log.i(TAG, "MirrorAudioCapture stopped (pushed=$framesPushed)")
    }

    companion object {
        private const val TAG = "TetherlyMirrorAudio"
        private const val SAMPLE_RATE = 48_000
        private const val CHANNELS = 2
        private const val CHUNK_BYTES = 3840 // 20 ms at 48kHz stereo S16LE
        const val STOP_JOIN_TIMEOUT_MS = 500L

        internal fun executeAudioStopSequence(
            stopRecord: () -> Unit,
            joinWorker: (Long) -> Unit,
            releaseRecord: () -> Unit,
            joinTimeoutMs: Long = STOP_JOIN_TIMEOUT_MS,
        ) {
            try {
                stopRecord()
            } catch (_: Throwable) {
            }
            try {
                joinWorker(joinTimeoutMs)
            } catch (_: Throwable) {
            }
            try {
                releaseRecord()
            } catch (_: Throwable) {
            }
        }
    }
}
