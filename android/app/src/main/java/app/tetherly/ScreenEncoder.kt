package app.tetherly

import android.content.Context
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Display
import android.view.Surface
import app.tetherly.pro.ProEngineManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Hardware H.264 `MediaCodec` encoder fed directly from a single reused
 * `VirtualDisplay` surface (`COLOR_FormatSurface`) and pushing Annex-B frames
 * to `NativeBridge.mirrorPushH264`.
 *
 * Uses `BITRATE_MODE_VBR` to avoid Exynos OMX CBR frame-stalls, `KEY_MAX_B_FRAMES = 0`
 * for zero-reordering latency, and `KEY_REPEAT_PREVIOUS_FRAME_AFTER` so static
 * screens always deliver initial/final frames.
 */
class ScreenEncoder(
    private val appContext: Context,
    private val projection: MediaProjection?,
    initialWidth: Int,
    initialHeight: Int,
    private val initialDpi: Int,
    private var maxLongSide: Int = 1600,
    private var fps: Int = 30,
    private var bitrateKbps: Int = 3000,
    private val allowControl: Boolean = true,
    private val virtualDisplayMode: Boolean = false,
    private val virtualDisplayPackage: String = "",
    private val onStopped: () -> Unit = {},
    private val onStreamingStarted: () -> Unit = {},
    private val onResolutionUpdated: (Int, Int) -> Unit = { _, _ -> },
    private val onAccessibilityRequired: () -> Unit = {},
) {
    private val encoderLock = Any()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val recoveryPolicy = EncoderRecoveryPolicy()
    private val mirrorWatchdog = MirrorStateWatchdog()

    private var encoderThread: HandlerThread? = null
    private var encoderHandler: Handler? = null
    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var virtualDisplay: VirtualDisplay? = null

    @Volatile
    private var proDisplayId: Int = Display.INVALID_DISPLAY

    @Volatile
    private var running = false

    private var stopped = false

    @Volatile
    private var spsPps: ByteArray? = null

    @Volatile
    private var codecGen: Long = 0L

    @Volatile
    private var scalePct: Int = 100

    private var rawWidth: Int = initialWidth
    private var rawHeight: Int = initialHeight
    private var currentDpi: Int = initialDpi
    var encodedWidth: Int = 0
        private set
    var encodedHeight: Int = 0
        private set

    private var directiveJob: Job? = null
    private var inputJob: Job? = null

    fun start() {
        synchronized(encoderLock) {
            if (running || stopped) return
            running = true
            try {
                val thread = HandlerThread("TetherlyScreenEncoder").apply { start() }
                encoderThread = thread
                val handler = Handler(thread.looper)
                encoderHandler = handler

                val (encW, encH) = computeTargetSize(rawWidth, rawHeight)
                encodedWidth = encW
                encodedHeight = encH

                recoveryPolicy.reset()
                mirrorWatchdog.reset()

                val surface = configureCodecLocked(encW, encH, handler)
                if (virtualDisplayMode) {
                    val vdId = ProEngineManager.createVirtualDisplay(
                        name = "TetherlyVirtualDisplay",
                        width = encW,
                        height = encH,
                        dpi = currentDpi.coerceAtLeast(120),
                        surface = surface,
                        launchPackage = virtualDisplayPackage,
                    )
                    if (vdId <= 0) {
                        throw IllegalStateException("Pro 独立虚拟副屏创建失败（请先授权并启动 Shizuku Pro 引擎）")
                    }
                    proDisplayId = vdId
                } else {
                    val proj = projection
                        ?: throw IllegalStateException("缺少 MediaProjection 实例")
                    val vd = proj.createVirtualDisplay(
                        "TetherlyMirror",
                        encW,
                        encH,
                        currentDpi.coerceAtLeast(120),
                        DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                        surface,
                        null,
                        handler,
                    ) ?: throw IllegalStateException("创建 VirtualDisplay 失败")
                    virtualDisplay = vd
                }

                directiveJob = scope.launch {
                    while (isActive && running) {
                        if (virtualDisplayMode && !ProEngineManager.isReady()) {
                            Log.w(TAG, "Pro engine became unavailable during virtual display capture; terminating")
                            val shouldStop = synchronized(encoderLock) { running }
                            if (shouldStop) {
                                onStopped()
                            }
                            break
                        }
                        when (mirrorWatchdog.onMirrorState(NativeBridge.mirrorState())) {
                            MirrorWatchdogAction.STREAMING_STARTED -> onStreamingStarted()
                            MirrorWatchdogAction.STOP_MIRROR -> {
                                val shouldStop = synchronized(encoderLock) { running }
                                if (shouldStop) {
                                    onStopped()
                                }
                                break
                            }
                            MirrorWatchdogAction.NONE -> Unit
                        }
                        val dir = NativeBridge.mirrorTakeDirective()
                        if (dir != null) {
                            applyDirective(dir)
                            if (dir.stop) break
                        }
                        delay(DIRECTIVE_POLL_MS)
                    }
                }

                if (allowControl) {
                    inputJob = scope.launch {
                        var wasHandledByPro = false
                        while (isActive && running) {
                            val cmds = NativeBridge.mirrorTakeInputs()
                            if (cmds.isNotEmpty()) {
                                val (activeDisplayId, targetW, targetH) = synchronized(encoderLock) {
                                    Triple(
                                        if (virtualDisplayMode && proDisplayId > 0) proDisplayId else 0,
                                        if (virtualDisplayMode && encodedWidth > 0) encodedWidth else rawWidth,
                                        if (virtualDisplayMode && encodedHeight > 0) encodedHeight else rawHeight,
                                    )
                                }
                                val handledByPro = ProEngineManager.isReady() &&
                                    ProEngineManager.dispatchInputs(
                                        events = cmds,
                                        displayId = activeDisplayId,
                                        screenWidth = targetW,
                                        screenHeight = targetH,
                                    )
                                if (handledByPro) {
                                    if (!wasHandledByPro && !virtualDisplayMode && TetherlyInputService.isRunning.value) {
                                        try {
                                            TetherlyInputService.dispatch(listOf(RemoteInputCmd.Leave))
                                        } catch (_: Throwable) {
                                        }
                                    }
                                    wasHandledByPro = true
                                } else {
                                    wasHandledByPro = false
                                    if (!virtualDisplayMode) {
                                        if (TetherlyInputService.isRunning.value) {
                                            TetherlyInputService.dispatch(cmds)
                                        } else {
                                            val neededA11y = TetherlyInputService.handleFallbackWithoutAccessibility(
                                                appContext,
                                                cmds,
                                            )
                                            if (neededA11y) {
                                                onAccessibilityRequired()
                                            }
                                        }
                                    }
                                }
                            }
                            delay(INPUT_POLL_MS)
                        }
                    }
                }
            } catch (t: Throwable) {
                Log.w(TAG, "ScreenEncoder start failed: ${t.message}")
                cleanupFailedEncoderLocked()
                throw t
            }
        }
    }

    fun updateResolution(newRawW: Int, newRawH: Int, newDpi: Int) {
        if (newRawW <= 0 || newRawH <= 0) return
        val handler = synchronized(encoderLock) {
            if (!running) return
            encoderHandler
        } ?: return
        handler.post {
            var updatedSize: Pair<Int, Int>? = null
            var failed = false
            synchronized(encoderLock) {
                if (!running) return@post
                rawWidth = newRawW
                rawHeight = newRawH
                currentDpi = newDpi.coerceAtLeast(120)
                val (targetW, targetH) = computeTargetSize(rawWidth, rawHeight)
                if (targetW == encodedWidth && targetH == encodedHeight) return@post
                if (reconfigureEncoderLocked(targetW, targetH, currentDpi, handler)) {
                    updatedSize = targetW to targetH
                } else {
                    failed = true
                }
            }
            updatedSize?.let { (w, h) -> onResolutionUpdated(w, h) }
            if (failed) {
                onStopped()
            }
        }
    }

    fun stop() {
        synchronized(encoderLock) {
            if (stopped) {
                return
            }
            stopped = true
            running = false
            codecGen++
            directiveJob?.cancel()
            inputJob?.cancel()
            directiveJob = null
            inputJob = null

            releaseHeldInputsLocked()

            // Always detach/release VirtualDisplay producer BEFORE releasing MediaCodec & Surface.
            releaseVirtualDisplayLocked()
            releaseCodecLocked()
            spsPps = null
            encodedWidth = 0
            encodedHeight = 0

            encoderThread?.quitSafely()
            encoderThread = null
            encoderHandler = null
        }
        scope.cancel()
    }

    fun applyDirective(dir: EncoderDirective, newMaxLongSide: Int? = null) {
        if (dir.stop) {
            val shouldStop = synchronized(encoderLock) { running }
            if (shouldStop) {
                onStopped()
            }
            return
        }
        var scheduleReconfigure = false
        var targetHandler: Handler? = null
        synchronized(encoderLock) {
            if (!running) return
            val activeCodec = codec
            if (dir.requestIdr && activeCodec != null) {
                try {
                    activeCodec.setParameters(
                        Bundle().apply {
                            putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
                        },
                    )
                } catch (_: Throwable) {
                }
            }
            if (dir.bitrateKbps != null) {
                val clampedKbps = MirrorEncoderPolicy.clampBitrateKbps(dir.bitrateKbps)
                val clampedBps = clampedKbps * 1000
                bitrateKbps = clampedKbps
                if (activeCodec != null) {
                    try {
                        activeCodec.setParameters(
                            Bundle().apply {
                                putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clampedBps)
                            },
                        )
                    } catch (_: Throwable) {
                    }
                }
            }
            if (dir.fps != null) {
                val nextFps = MirrorEncoderPolicy.clampFps(dir.fps)
                if (nextFps != fps) {
                    fps = nextFps
                    if (dir.bitrateKbps == null && activeCodec != null) {
                        val scaledBps = MirrorEncoderPolicy.clampBitrateKbps(bitrateKbps) * 1000
                        try {
                            activeCodec.setParameters(
                                Bundle().apply {
                                    putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, scaledBps)
                                },
                            )
                        } catch (_: Throwable) {
                        }
                    }
                    if (encodedWidth > 0 && encodedHeight > 0) {
                        scheduleReconfigure = true
                    }
                }
            }
            if (dir.scalePct != null) {
                val nextScale = dir.scalePct.coerceIn(25, 100)
                if (nextScale != scalePct) {
                    scalePct = nextScale
                    scheduleReconfigure = true
                }
            }
            if (newMaxLongSide != null) {
                val nextMaxLongSide = MirrorEncoderPolicy.clampMaxLongSide(newMaxLongSide)
                if (nextMaxLongSide != maxLongSide) {
                    maxLongSide = nextMaxLongSide
                    if (encodedWidth > 0 && encodedHeight > 0) {
                        scheduleReconfigure = true
                    }
                }
            }
            if (scheduleReconfigure) {
                targetHandler = encoderHandler
            }
        }
        val handler = targetHandler ?: return
        handler.post {
            var updatedSize: Pair<Int, Int>? = null
            var failed = false
            synchronized(encoderLock) {
                if (!running) return@post
                val (targetW, targetH) = computeTargetSize(rawWidth, rawHeight)
                if (targetW <= 0 || targetH <= 0) return@post
                if (reconfigureEncoderLocked(targetW, targetH, currentDpi.coerceAtLeast(120), handler)) {
                    updatedSize = targetW to targetH
                } else {
                    failed = true
                }
            }
            updatedSize?.let { (w, h) -> onResolutionUpdated(w, h) }
            if (failed) {
                onStopped()
            }
        }
    }

    private fun computeTargetSize(w: Int, h: Int): Pair<Int, Int> {
        val effectiveMax = if (maxLongSide > 0) {
            ((maxLongSide * scalePct) / 100).coerceAtLeast(320)
        } else {
            0
        }
        return VideoCodecUtil.scaleToMaxSide(w, h, effectiveMax)
    }

    private fun reconfigureEncoderLocked(
        targetW: Int,
        targetH: Int,
        dpi: Int,
        handler: Handler,
    ): Boolean {
        return try {
            if (virtualDisplayMode) {
                if (proDisplayId <= 0) {
                    cleanupFailedEncoderLocked()
                    return false
                }
                ProEngineManager.setVirtualDisplaySurface(null)
                codecGen++
                releaseCodecLocked()
                spsPps = null
                encodedWidth = targetW
                encodedHeight = targetH
                if (!ProEngineManager.resizeVirtualDisplay(targetW, targetH, dpi)) {
                    throw IllegalStateException("resizeVirtualDisplay failed")
                }
                val newSurface = configureCodecLocked(targetW, targetH, handler)
                if (!ProEngineManager.setVirtualDisplaySurface(newSurface)) {
                    throw IllegalStateException("setVirtualDisplaySurface failed")
                }
                true
            } else {
                val vd = virtualDisplay
                if (vd == null || !vd.display.isValid) {
                    cleanupFailedEncoderLocked()
                    return false
                }
                try {
                    vd.surface = null
                } catch (_: Throwable) {
                }
                codecGen++
                releaseCodecLocked()
                spsPps = null
                encodedWidth = targetW
                encodedHeight = targetH

                // Resize virtual display BEFORE attaching the replacement codec surface so
                // SurfaceFlinger never delivers old-orientation frames into the new encoder.
                vd.resize(targetW, targetH, dpi)
                val newSurface = configureCodecLocked(targetW, targetH, handler)
                vd.surface = newSurface
                true
            }
        } catch (t: Throwable) {
            Log.w(TAG, "reconfigureEncoderLocked failed: ${t.message}")
            cleanupFailedEncoderLocked()
            false
        }
    }

    private fun configureCodecLocked(width: Int, height: Int, handler: Handler): Surface {
        val tiers = recoveryPolicy.remainingTiersFromCurrent()
        var lastErr: Throwable? = null
        for (tier in tiers) {
            val includeOptionalKeys = tier == EncoderConfigTier.HARDWARE_FULL
            val preferSoftware = tier == EncoderConfigTier.SOFTWARE_FALLBACK
            try {
                val (mc, codecName) = createPreferredEncoder(preferSoftware = preferSoftware)
                val surface = startEncoderLocked(
                    mc = mc,
                    codecName = codecName,
                    width = width,
                    height = height,
                    handler = handler,
                    includeOptionalKeys = includeOptionalKeys,
                )
                recoveryPolicy.markTierSucceeded(tier)
                return surface
            } catch (t: Throwable) {
                lastErr = t
                Log.w(TAG, "configureCodecLocked tier=$tier failed: ${t.message}")
            }
        }
        throw lastErr ?: IllegalStateException("No H.264 encoder available")
    }

    private fun startEncoderLocked(
        mc: MediaCodec,
        codecName: String,
        width: Int,
        height: Int,
        handler: Handler,
        includeOptionalKeys: Boolean,
    ): Surface {
        val myGen = ++codecGen
        val myW = width
        val myH = height
        val format = buildEncoderFormat(width, height, includeOptionalKeys)

        var surface: Surface? = null
        try {
            mc.setCallback(
                object : MediaCodec.Callback() {
                    override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {}

                    override fun onOutputBufferAvailable(
                        codec: MediaCodec,
                        index: Int,
                        info: MediaCodec.BufferInfo,
                    ) {
                        var bytes: ByteArray? = null
                        var currentSpsPps: ByteArray? = null
                        var isConfig = false
                        synchronized(encoderLock) {
                            if (!running || myGen != codecGen || this@ScreenEncoder.codec !== codec) {
                                try {
                                    codec.releaseOutputBuffer(index, false)
                                } catch (_: Throwable) {
                                }
                                return
                            }
                            bytes = try {
                                val buf = codec.getOutputBuffer(index)
                                if (buf != null && info.size > 0 &&
                                    (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) == 0
                                ) {
                                    ByteArray(info.size).also { dst ->
                                        buf.position(info.offset)
                                        buf.limit(info.offset + info.size)
                                        buf.get(dst)
                                    }
                                } else {
                                    null
                                }
                            } catch (_: Throwable) {
                                null
                            } finally {
                                try {
                                    codec.releaseOutputBuffer(index, false)
                                } catch (_: Throwable) {
                                }
                            }

                            val captured = bytes
                            if (captured == null || captured.isEmpty()) return
                            if ((info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                                spsPps = captured
                                isConfig = true
                            } else {
                                currentSpsPps = spsPps
                            }
                        }

                        val frameBytes = bytes
                        if (isConfig || frameBytes == null || frameBytes.isEmpty()) return

                        val isIdr = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0 ||
                            VideoCodecUtil.isAnnexBIdr(frameBytes)
                        val payload = VideoCodecUtil.prependSpsPpsIfNeeded(currentSpsPps, frameBytes, isIdr)
                        NativeBridge.mirrorPushH264(myW, myH, isIdr, payload)
                    }

                    override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                        Log.w(TAG, "encoder onError ($codecName): ${e.message}")
                        var shouldStop = false
                        var updatedSize: Pair<Int, Int>? = null
                        synchronized(encoderLock) {
                            if (!running || myGen != codecGen || this@ScreenEncoder.codec !== codec) {
                                return
                            }
                            val action = recoveryPolicy.onCodecError()
                            if (action == EncoderRecoveryAction.GIVE_UP) {
                                shouldStop = true
                            } else {
                                val (targetW, targetH) = computeTargetSize(rawWidth, rawHeight)
                                val activeHandler = encoderHandler
                                if (targetW > 0 && targetH > 0 && activeHandler != null &&
                                    reconfigureEncoderLocked(
                                        targetW,
                                        targetH,
                                        currentDpi.coerceAtLeast(120),
                                        activeHandler,
                                    )
                                ) {
                                    updatedSize = targetW to targetH
                                } else {
                                    shouldStop = true
                                }
                            }
                        }
                        updatedSize?.let { (w, h) -> onResolutionUpdated(w, h) }
                        if (shouldStop) {
                            onStopped()
                        }
                    }

                    override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
                },
                handler,
            )

            mc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            surface = mc.createInputSurface()
            mc.start()
            codec = mc
            inputSurface = surface
            Log.i(TAG, "configured H.264 encoder: $codecName (${width}x${height}, optKeys=$includeOptionalKeys)")
            return surface
        } catch (t: Throwable) {
            try {
                surface?.release()
            } catch (_: Throwable) {
            }
            try {
                mc.release()
            } catch (_: Throwable) {
            }
            throw t
        }
    }

    private fun buildEncoderFormat(
        width: Int,
        height: Int,
        includeOptionalKeys: Boolean,
    ): MediaFormat {
        return MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateKbps * 1000)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            if (includeOptionalKeys) {
                if (Build.VERSION.SDK_INT >= 29) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, REPEAT_PREVIOUS_FRAME_US)
                setInteger(
                    MediaFormat.KEY_BITRATE_MODE,
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR,
                )
            }
        }
    }

    private fun createPreferredEncoder(preferSoftware: Boolean): Pair<MediaCodec, String> {
        val candidateName = if (preferSoftware) {
            findSoftwareAvcEncoderName()
        } else {
            findHardwareAvcEncoderName()
        }
        if (candidateName != null) {
            try {
                return MediaCodec.createByCodecName(candidateName) to candidateName
            } catch (_: Throwable) {
            }
        }
        if (preferSoftware) {
            throw IllegalStateException("No software AVC encoder available")
        }
        val fallback = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        val name = try {
            fallback.name
        } catch (_: Throwable) {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        return fallback to name
    }

    private fun findHardwareAvcEncoderName(): String? {
        val infos = try {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        } catch (_: Throwable) {
            return null
        }
        for (info in infos) {
            if (!info.isEncoder) continue
            if (!supportsAvc(info)) continue
            if (VideoDecoder.isPreferredHardwareDecoder(info.name)) {
                return info.name
            }
        }
        return null
    }

    private fun findSoftwareAvcEncoderName(): String? {
        val infos = try {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        } catch (_: Throwable) {
            return null
        }
        for (info in infos) {
            if (!info.isEncoder) continue
            if (!supportsAvc(info)) continue
            if (info.name.startsWith("c2.android.") || info.name.startsWith("OMX.google.")) {
                return info.name
            }
        }
        return null
    }

    private fun supportsAvc(info: MediaCodecInfo): Boolean =
        info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) }

    private fun releaseVirtualDisplayLocked() {
        if (virtualDisplayMode) {
            if (proDisplayId > 0) {
                proDisplayId = Display.INVALID_DISPLAY
                try {
                    ProEngineManager.setVirtualDisplaySurface(null)
                } catch (_: Throwable) {
                }
                try {
                    ProEngineManager.releaseVirtualDisplay()
                } catch (_: Throwable) {
                }
            }
        } else {
            val vd = virtualDisplay
            virtualDisplay = null
            if (vd != null) {
                try {
                    vd.surface = null
                } catch (_: Throwable) {
                }
                try {
                    vd.release()
                } catch (_: Throwable) {
                }
            }
        }
    }

    private fun releaseHeldInputsLocked() {
        if (!allowControl) return
        val activeDisplayId = if (virtualDisplayMode && proDisplayId > 0) proDisplayId else 0
        if (ProEngineManager.isReady()) {
            try {
                ProEngineManager.releaseHeldInputs(activeDisplayId)
            } catch (_: Throwable) {
            }
        }
        if (!virtualDisplayMode && TetherlyInputService.isRunning.value) {
            try {
                TetherlyInputService.dispatch(listOf(RemoteInputCmd.Leave))
            } catch (_: Throwable) {
            }
        }
    }

    private fun cleanupFailedEncoderLocked() {
        running = false
        codecGen++
        directiveJob?.cancel()
        inputJob?.cancel()
        directiveJob = null
        inputJob = null
        releaseHeldInputsLocked()
        releaseVirtualDisplayLocked()
        releaseCodecLocked()
        spsPps = null
        encodedWidth = 0
        encodedHeight = 0
        encoderThread?.quitSafely()
        encoderThread = null
        encoderHandler = null
    }

    private fun releaseCodecLocked() {
        val activeCodec = codec
        codec = null
        try {
            activeCodec?.stop()
        } catch (_: Throwable) {
        }
        try {
            activeCodec?.release()
        } catch (_: Throwable) {
        }
        val activeSurface = inputSurface
        inputSurface = null
        try {
            activeSurface?.release()
        } catch (_: Throwable) {
        }
    }

    companion object {
        private const val TAG = "TetherlyScreenEncoder"
        private const val REPEAT_PREVIOUS_FRAME_US = 100_000L
        private const val DIRECTIVE_POLL_MS = 30L
        private const val INPUT_POLL_MS = 8L
    }
}
