package app.tetherly

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.view.Surface

/**
 * Hardware H.264 `MediaCodec` decoder rendering zero-copy straight to a
 * `SurfaceView` [Surface] for remote desktop viewing.
 *
 * Prefers non-software codecs (`!c2.android.*` and `!OMX.google.*`), applies
 * low-latency decoder parameters, waits for the first IDR after startup or
 * stream discontinuity, and notifies callers on output format changes.
 */
class VideoDecoder(
    private val surface: Surface,
    private val onResolutionChanged: (Int, Int) -> Unit = { _, _ -> },
    private val onRequestKeyframe: () -> Unit = {},
) {
    private val lock = Any()
    private val bufferInfo = MediaCodec.BufferInfo()

    private var codec: MediaCodec? = null
    private var configuredW: Int = 0
    private var configuredH: Int = 0
    private var waitingForKeyframe: Boolean = true
    private var released: Boolean = false
    private var frameIndex: Long = 0L

    fun start(initialWidth: Int = 1280, initialHeight: Int = 720) {
        synchronized(lock) {
            if (released) return
            if (codec == null) {
                configureCodecLocked(
                    initialWidth.coerceAtLeast(64),
                    initialHeight.coerceAtLeast(64),
                )
            }
        }
    }

    fun feed(packet: H264Packet) {
        if (!packet.isH264 || packet.annexB.isEmpty()) return

        var shouldRequestKeyframe = false
        var resolutionToNotify: Pair<Int, Int>? = null

        synchronized(lock) {
            if (released) return

            if (packet.discontinuity) {
                resetLocked()
                shouldRequestKeyframe = true
            }

            val isIdr = packet.isIdr || VideoCodecUtil.isAnnexBIdr(packet.annexB)
            var readyToDecode = true
            if (waitingForKeyframe) {
                if (!isIdr) {
                    readyToDecode = false
                } else {
                    waitingForKeyframe = false
                }
            }

            if (readyToDecode) {
                val targetW = packet.width.coerceAtLeast(64)
                val targetH = packet.height.coerceAtLeast(64)
                if (codec == null) {
                    configureCodecLocked(targetW, targetH)
                } else if (isIdr && (targetW != configuredW || targetH != configuredH)) {
                    releaseCodecLocked()
                    configureCodecLocked(targetW, targetH)
                }

                val mc = codec
                if (mc != null) {
                    try {
                        val inIdx = mc.dequeueInputBuffer(INPUT_TIMEOUT_US)
                        if (inIdx >= 0) {
                            val buf = mc.getInputBuffer(inIdx)
                            if (buf != null) {
                                buf.clear()
                                if (packet.annexB.size <= buf.remaining()) {
                                    buf.put(packet.annexB)
                                    val ptsUs = frameIndex * FRAME_PTS_STEP_US
                                    frameIndex += 1
                                    val flags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                                    mc.queueInputBuffer(inIdx, 0, packet.annexB.size, ptsUs, flags)
                                } else {
                                    mc.queueInputBuffer(inIdx, 0, 0, 0L, 0)
                                }
                            }
                        }
                        resolutionToNotify = drainOutputLocked(mc)
                    } catch (_: Throwable) {
                        resetLocked()
                        shouldRequestKeyframe = true
                    }
                }
            }
        }

        resolutionToNotify?.let { (w, h) ->
            onResolutionChanged(w, h)
        }
        if (shouldRequestKeyframe) {
            onRequestKeyframe()
        }
    }

    fun reset() {
        synchronized(lock) {
            if (released) return
            resetLocked()
        }
    }

    fun release() {
        synchronized(lock) {
            if (released) return
            released = true
            releaseCodecLocked()
        }
    }

    private fun resetLocked() {
        waitingForKeyframe = true
        val mc = codec ?: return
        try {
            mc.flush()
        } catch (_: Throwable) {
            releaseCodecLocked()
        }
    }

    private fun drainOutputLocked(mc: MediaCodec): Pair<Int, Int>? {
        var newResolution: Pair<Int, Int>? = null
        while (true) {
            val outIdx = mc.dequeueOutputBuffer(bufferInfo, 0L)
            when {
                outIdx >= 0 -> {
                    val render = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) == 0 &&
                        bufferInfo.size > 0
                    mc.releaseOutputBuffer(outIdx, render)
                }
                outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val fmt = mc.outputFormat
                    val (w, h) = extractFormatSize(fmt)
                    if (w > 0 && h > 0) {
                        newResolution = w to h
                    }
                }
                else -> break
            }
        }
        return newResolution
    }

    private fun extractFormatSize(fmt: MediaFormat): Pair<Int, Int> {
        val rawW = if (fmt.containsKey(MediaFormat.KEY_WIDTH)) fmt.getInteger(MediaFormat.KEY_WIDTH) else 0
        val rawH = if (fmt.containsKey(MediaFormat.KEY_HEIGHT)) fmt.getInteger(MediaFormat.KEY_HEIGHT) else 0
        val hasCrop = fmt.containsKey("crop-left") && fmt.containsKey("crop-right") &&
            fmt.containsKey("crop-top") && fmt.containsKey("crop-bottom")
        return if (hasCrop) {
            val w = fmt.getInteger("crop-right") - fmt.getInteger("crop-left") + 1
            val h = fmt.getInteger("crop-bottom") - fmt.getInteger("crop-top") + 1
            w to h
        } else {
            rawW to rawH
        }
    }

    private fun configureCodecLocked(width: Int, height: Int) {
        val mc = createPreferredDecoder()
        val format = buildDecoderFormat(width, height, includeOptionalLatencyKeys = true)
        try {
            mc.configure(format, surface, null, 0)
        } catch (_: Throwable) {
            // Some SoC decoders reject aggressive operating-rate/low-latency hints.
            val fallbackFormat = buildDecoderFormat(width, height, includeOptionalLatencyKeys = false)
            mc.configure(fallbackFormat, surface, null, 0)
        }
        mc.start()
        codec = mc
        configuredW = width
        configuredH = height
    }

    private fun buildDecoderFormat(
        width: Int,
        height: Int,
        includeOptionalLatencyKeys: Boolean,
    ): MediaFormat {
        return MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            if (includeOptionalLatencyKeys) {
                if (Build.VERSION.SDK_INT >= 30) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
        }
    }

    private fun createPreferredDecoder(): MediaCodec {
        val hwName = findHardwareAvcDecoderName()
        if (hwName != null) {
            try {
                return MediaCodec.createByCodecName(hwName)
            } catch (_: Throwable) {
                // Fall through to system default AVC decoder.
            }
        }
        return MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
    }

    private fun findHardwareAvcDecoderName(): String? {
        val infos = try {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        } catch (_: Throwable) {
            return null
        }
        for (info in infos) {
            if (info.isEncoder) continue
            if (!supportsAvc(info)) continue
            val name = info.name
            if (!name.startsWith("c2.android.") && !name.startsWith("OMX.google.")) {
                return name
            }
        }
        return null
    }

    private fun supportsAvc(info: MediaCodecInfo): Boolean {
        return info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) }
    }

    private fun releaseCodecLocked() {
        try {
            codec?.stop()
        } catch (_: Throwable) {
        }
        try {
            codec?.release()
        } catch (_: Throwable) {
        }
        codec = null
        configuredW = 0
        configuredH = 0
    }

    companion object {
        private const val INPUT_TIMEOUT_US = 10_000L
        private const val FRAME_PTS_STEP_US = 16_666L
    }
}
