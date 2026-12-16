package app.tetherly

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioFormat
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

/**
 * Low-latency `AudioTrack` player for desktop -> phone remote desktop PCM S16LE audio.
 * Fails gracefully on unsupported devices/hardware without throwing.
 */
class RemoteAudioPlayer {
    private val lock = Any()
    private var track: AudioTrack? = null
    private var currentSampleRate: Int = 0
    private var currentChannels: Int = 0

    @Volatile
    private var muted: Boolean = false

    @Volatile
    private var volume: Float = 1.0f

    @Volatile
    private var released: Boolean = false

    fun setVolume(volume: Float) {
        val clamped = if (volume.isNaN() || volume.isInfinite()) 1.0f else volume.coerceIn(0f, 1f)
        this.volume = clamped
        synchronized(lock) {
            val t = track ?: return
            try {
                t.setVolume(if (muted) 0f else clamped)
            } catch (_: Throwable) {
            }
        }
    }

    fun currentVolume(): Float = volume

    fun setMuted(muted: Boolean) {
        this.muted = muted
        synchronized(lock) {
            val t = track ?: return
            try {
                t.setVolume(if (muted) 0f else volume)
                if (muted) {
                    t.pause()
                    t.flush()
                } else {
                    t.play()
                }
            } catch (_: Throwable) {
            }
        }
    }

    fun writePacket(pkt: AudioPacket) {
        if (released || muted || pkt.pcm.isEmpty()) return
        synchronized(lock) {
            if (released || muted) return
            val t = ensureTrackLocked(pkt.sampleRate, pkt.channels) ?: return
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
    }

    private fun ensureTrackLocked(sampleRate: Int, channels: Int): AudioTrack? {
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
            newTrack.setVolume(if (muted) 0f else volume)
            if (!muted) {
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
        if (record != null) {
            try {
                record.stop()
            } catch (_: Throwable) {
            }
            try {
                record.release()
            } catch (_: Throwable) {
            }
        }
        val t = workerThread
        workerThread = null
        if (t != null && t !== Thread.currentThread()) {
            try {
                t.join(250)
            } catch (_: Throwable) {
            }
        }
        Log.i(TAG, "MirrorAudioCapture stopped (pushed=$framesPushed)")
    }

    companion object {
        private const val TAG = "TetherlyMirrorAudio"
        private const val SAMPLE_RATE = 48_000
        private const val CHANNELS = 2
        private const val CHUNK_BYTES = 3840 // 20 ms at 48kHz stereo S16LE
    }
}
