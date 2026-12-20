package app.tetherly

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Surface

/**
 * Hardware H.264 `MediaCodec` decoder rendering zero-copy straight to a
 * `TextureView` / `SurfaceView` [Surface] for remote desktop viewing.
 *
 * Prefers non-software codecs (`!c2.android.*` and `!OMX.google.*`), applies
 * low-latency decoder parameters, automatically falls back to software AVC
 * (`c2.android.avc.decoder` / `OMX.google.h264.decoder`) if the hardware
 * decoder fails, waits for the first IDR after startup or stream discontinuity,
 * and notifies callers on output format changes.
 */
class VideoDecoder(
    private val surface: Surface,
    private val onResolutionChanged: (Int, Int) -> Unit = { _, _ -> },
    private val onRequestKeyframe: () -> Unit = {},
    private val onFrameDropped: () -> Unit = {},
) {
    private val lock = Any()
    private val bufferInfo = MediaCodec.BufferInfo()
    private val recoveryBackoff = DecoderRecoveryBackoff()

    private var codec: MediaCodec? = null
    private var activeCodecName: String = ""
    private var configuredW: Int = 0
    private var configuredH: Int = 0
    private var requiredMaxInputBytes: Int = DecoderInputBufferPolicy.DEFAULT_MIN_MAX_INPUT_BYTES
    private var waitingForKeyframe: Boolean = true
    private var released: Boolean = false
    private var forceSoftwareFallback: Boolean = false
    private var frameIndex: Long = 0L
    private var renderedFrameCount: Long = 0L

    fun currentCodecName(): String = synchronized(lock) { activeCodecName }

    fun start(initialWidth: Int = 1280, initialHeight: Int = 720) {
        synchronized(lock) {
            if (released) return
            if (codec == null) {
                try {
                    configureCodecLocked(
                        initialWidth.coerceAtLeast(64),
                        initialHeight.coerceAtLeast(64),
                    )
                    recoveryBackoff.reset()
                } catch (t: Throwable) {
                    Log.w(TAG, "decoder start configure failed: ${t.message}")
                    releaseCodecLocked()
                    waitingForKeyframe = true
                    recoveryBackoff.onFailure(SystemClock.uptimeMillis())
                }
            }
        }
    }

    fun feed(packet: H264Packet) {
        if (!packet.isH264 || packet.annexB.isEmpty()) return

        var shouldRequestKeyframe = false
        var frameDropped = false
        var resolutionToNotify: Pair<Int, Int>? = null
        val nowMs = SystemClock.uptimeMillis()

        synchronized(lock) {
            if (released) return

            val isIdr = packet.isIdr || VideoCodecUtil.isAnnexBIdr(packet.annexB)
            val packetPlan = DecoderKeyframePolicy.planIncomingPacket(
                waitingForKeyframe = waitingForKeyframe,
                isIdr = isIdr,
                discontinuity = packet.discontinuity,
            )
            if (packetPlan.shouldResetBeforeDecode) {
                resetLocked()
            }
            waitingForKeyframe = packetPlan.nextWaitingForKeyframe
            if (packetPlan.shouldRequestKeyframe) {
                shouldRequestKeyframe = true
            }

            if (!packetPlan.shouldDecode) {
                frameDropped = true
            } else if (codec == null && !recoveryBackoff.canAttemptConfigure(nowMs)) {
                waitingForKeyframe = true
                frameDropped = true
            } else {
                val targetW = packet.width.coerceAtLeast(64)
                val targetH = packet.height.coerceAtLeast(64)
                try {
                    if (codec == null) {
                        configureCodecLocked(targetW, targetH)
                    } else if (isIdr && (targetW != configuredW || targetH != configuredH)) {
                        releaseCodecLocked()
                        configureCodecLocked(targetW, targetH)
                    }

                    val mc = codec
                    if (mc != null) {
                        val inIdx = mc.dequeueInputBuffer(INPUT_TIMEOUT_US)
                        if (inIdx < 0) {
                            val failPlan = DecoderKeyframePolicy.planQueueFailure(
                                dequeuedInputIndex = inIdx,
                                inputBufferNull = true,
                                payloadBytes = packet.annexB.size,
                                bufferRemainingBytes = 0,
                            )
                            if (failPlan != null) {
                                waitingForKeyframe = failPlan.nextWaitingForKeyframe
                                if (failPlan.shouldRequestKeyframe) {
                                    shouldRequestKeyframe = true
                                }
                                frameDropped = true
                            }
                        } else {
                            val buf = mc.getInputBuffer(inIdx)
                            buf?.clear()
                            val remaining = buf?.remaining() ?: 0
                            val failPlan = DecoderKeyframePolicy.planQueueFailure(
                                dequeuedInputIndex = inIdx,
                                inputBufferNull = buf == null,
                                payloadBytes = packet.annexB.size,
                                bufferRemainingBytes = remaining,
                            )
                            if (failPlan != null) {
                                mc.queueInputBuffer(inIdx, 0, 0, 0L, 0)
                                val sizePlan = if (buf != null && packet.annexB.size > remaining) {
                                    DecoderInputBufferPolicy.planOversizedPacket(
                                        payloadBytes = packet.annexB.size,
                                        bufferRemainingBytes = remaining,
                                        currentRequiredMaxInputBytes = requiredMaxInputBytes,
                                    )
                                } else {
                                    null
                                }
                                if (sizePlan != null && sizePlan.needsReconfigure) {
                                    Log.w(
                                        TAG,
                                        "H.264 packet (${packet.annexB.size}B) exceeds input buffer (${remaining}B); " +
                                            "reconfiguring decoder with KEY_MAX_INPUT_SIZE=${sizePlan.nextRequiredMaxInputBytes}",
                                    )
                                    requiredMaxInputBytes = sizePlan.nextRequiredMaxInputBytes
                                    releaseCodecLocked()
                                    if (isIdr) {
                                        configureCodecLocked(targetW, targetH)
                                        val resizedMc = codec
                                        val retryIdx = resizedMc?.dequeueInputBuffer(INPUT_TIMEOUT_US) ?: -1
                                        val retryBuf = if (retryIdx >= 0) resizedMc?.getInputBuffer(retryIdx) else null
                                        retryBuf?.clear()
                                        if (resizedMc != null &&
                                            retryIdx >= 0 &&
                                            retryBuf != null &&
                                            packet.annexB.size <= retryBuf.remaining()
                                        ) {
                                            retryBuf.put(packet.annexB)
                                            val ptsUs = frameIndex * FRAME_PTS_STEP_US
                                            frameIndex += 1
                                            resizedMc.queueInputBuffer(
                                                retryIdx,
                                                0,
                                                packet.annexB.size,
                                                ptsUs,
                                                MediaCodec.BUFFER_FLAG_KEY_FRAME,
                                            )
                                            recoveryBackoff.reset()
                                            waitingForKeyframe = false
                                        } else {
                                            if (resizedMc != null && retryIdx >= 0) {
                                                resizedMc.queueInputBuffer(retryIdx, 0, 0, 0L, 0)
                                            }
                                            waitingForKeyframe = failPlan.nextWaitingForKeyframe
                                            if (failPlan.shouldRequestKeyframe) {
                                                shouldRequestKeyframe = true
                                            }
                                            frameDropped = true
                                        }
                                    } else {
                                        waitingForKeyframe = failPlan.nextWaitingForKeyframe
                                        if (failPlan.shouldRequestKeyframe) {
                                            shouldRequestKeyframe = true
                                        }
                                        frameDropped = true
                                    }
                                } else {
                                    waitingForKeyframe = failPlan.nextWaitingForKeyframe
                                    if (failPlan.shouldRequestKeyframe) {
                                        shouldRequestKeyframe = true
                                    }
                                    frameDropped = true
                                }
                            } else {
                                buf!!.put(packet.annexB)
                                val ptsUs = frameIndex * FRAME_PTS_STEP_US
                                frameIndex += 1
                                val flags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                                mc.queueInputBuffer(inIdx, 0, packet.annexB.size, ptsUs, flags)
                                recoveryBackoff.reset()
                            }
                        }
                        codec?.let { activeMc ->
                            resolutionToNotify = drainOutputLocked(activeMc)
                        }
                    }
                } catch (t: Throwable) {
                    Log.w(TAG, "decoder feed/configure failed ($activeCodecName): ${t.message}")
                    if (!forceSoftwareFallback) {
                        forceSoftwareFallback = true
                    }
                    releaseCodecLocked()
                    waitingForKeyframe = true
                    val failurePlan = recoveryBackoff.onFailure(nowMs)
                    if (failurePlan.shouldRequestKeyframe) {
                        shouldRequestKeyframe = true
                    }
                    frameDropped = true
                }
            }
        }

        if (frameDropped) {
            onFrameDropped()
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
        var firstIteration = true
        while (true) {
            val timeoutUs = if (firstIteration) OUTPUT_FIRST_TIMEOUT_US else 0L
            firstIteration = false
            val outIdx = mc.dequeueOutputBuffer(bufferInfo, timeoutUs)
            when {
                outIdx >= 0 -> {
                    val render = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) == 0 &&
                        (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
                    mc.releaseOutputBuffer(outIdx, render)
                    if (render) {
                        renderedFrameCount += 1
                        if (renderedFrameCount == 1L) {
                            Log.i(TAG, "first H.264 output frame decoded ($activeCodecName)")
                        }
                    }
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
        try {
            val (mc, name) = createPreferredDecoder(preferSoftware = forceSoftwareFallback)
            configureAndStartLocked(mc, name, width, height)
        } catch (firstErr: Throwable) {
            if (!forceSoftwareFallback) {
                Log.w(
                    TAG,
                    "hardware decoder failed (${firstErr.message}); falling back to software AVC",
                )
                forceSoftwareFallback = true
                releaseCodecLocked()
                val (swMc, swName) = createPreferredDecoder(preferSoftware = true)
                configureAndStartLocked(swMc, swName, width, height)
            } else {
                throw firstErr
            }
        }
    }

    private fun configureAndStartLocked(
        mc: MediaCodec,
        codecName: String,
        width: Int,
        height: Int,
    ) {
        try {
            val format = buildDecoderFormat(width, height, includeOptionalLatencyKeys = true)
            DecoderInputBufferPolicy.configureWithResetFallback(
                configurePrimary = { mc.configure(format, surface, null, 0) },
                resetCodec = { mc.reset() },
                configureFallback = {
                    // Some SoC decoders reject aggressive operating-rate/low-latency hints.
                    val fallbackFormat = buildDecoderFormat(width, height, includeOptionalLatencyKeys = false)
                    mc.configure(fallbackFormat, surface, null, 0)
                },
            )
            mc.start()
            codec = mc
            activeCodecName = codecName
            configuredW = width
            configuredH = height
            Log.i(TAG, "configured H.264 decoder: $codecName (${width}x${height})")
        } catch (t: Throwable) {
            try {
                mc.release()
            } catch (_: Throwable) {
            }
            throw t
        }
    }

    private fun buildDecoderFormat(
        width: Int,
        height: Int,
        includeOptionalLatencyKeys: Boolean,
    ): MediaFormat {
        return MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(
                MediaFormat.KEY_MAX_INPUT_SIZE,
                DecoderInputBufferPolicy.effectiveMaxInputSize(requiredMaxInputBytes),
            )
            if (includeOptionalLatencyKeys) {
                if (Build.VERSION.SDK_INT >= 30) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
        }
    }

    private fun createPreferredDecoder(preferSoftware: Boolean): Pair<MediaCodec, String> {
        val candidateName = if (preferSoftware) {
            findSoftwareAvcDecoderName()
        } else {
            findHardwareAvcDecoderName()
        }
        if (candidateName != null) {
            try {
                return MediaCodec.createByCodecName(candidateName) to candidateName
            } catch (_: Throwable) {
                // Fall through to system default AVC decoder.
            }
        }
        val fallback = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        val name = try {
            fallback.name
        } catch (_: Throwable) {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        return fallback to name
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
            if (isPreferredHardwareDecoder(name)) {
                return name
            }
        }
        return null
    }

    private fun findSoftwareAvcDecoderName(): String? {
        val infos = try {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        } catch (_: Throwable) {
            return null
        }
        for (info in infos) {
            if (info.isEncoder) continue
            if (!supportsAvc(info)) continue
            val name = info.name
            if (isSoftwareAvcName(name)) {
                return name
            }
        }
        return null
    }

    private fun isSoftwareAvcName(name: String): Boolean =
        name.startsWith("c2.android.") || name.startsWith("OMX.google.")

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
        activeCodecName = ""
        configuredW = 0
        configuredH = 0
    }

    companion object {
        private const val TAG = "TetherlyVideoDecoder"
        private const val INPUT_TIMEOUT_US = 10_000L
        private const val OUTPUT_FIRST_TIMEOUT_US = 8_000L
        private const val FRAME_PTS_STEP_US = 16_666L

        internal fun isPreferredHardwareDecoder(name: String): Boolean {
            val lower = name.lowercase()
            return !lower.startsWith("c2.android.") &&
                !lower.startsWith("omx.google.") &&
                !lower.startsWith("c2.va.") &&
                !lower.startsWith("omx.va.")
        }
    }
}
