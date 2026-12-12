package app.tetherly

import android.content.Context
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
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
    private val maxLongSide: Int = 1600,
    private var fps: Int = 30,
    private var bitrateKbps: Int = 3000,
    private val allowControl: Boolean = true,
    private val virtualDisplayMode: Boolean = false,
    private val virtualDisplayPackage: String = "",
    private val onStopped: () -> Unit = {},
    private val onResolutionUpdated: (Int, Int) -> Unit = { _, _ -> },
    private val onAccessibilityRequired: () -> Unit = {},
) {
    private val encoderLock = Any()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private var encoderThread: HandlerThread? = null
    private var encoderHandler: Handler? = null
    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var virtualDisplay: VirtualDisplay? = null

    @Volatile
    private var proDisplayId: Int = Display.INVALID_DISPLAY

    @Volatile
    private var running = false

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
            if (running) return
            running = true

            val thread = HandlerThread("TetherlyScreenEncoder").apply { start() }
            encoderThread = thread
            val handler = Handler(thread.looper)
            encoderHandler = handler

            val (encW, encH) = computeTargetSize(rawWidth, rawHeight)
            encodedWidth = encW
            encodedHeight = encH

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
                    releaseCodecLocked()
                    running = false
                    thread.quitSafely()
                    encoderThread = null
                    encoderHandler = null
                    throw IllegalStateException("Pro 独立虚拟副屏创建失败（请先授权并启动 Shizuku Pro 引擎）")
                }
                proDisplayId = vdId
            } else {
                val proj = projection
                    ?: throw IllegalStateException("缺少 MediaProjection 实例")
                virtualDisplay = proj.createVirtualDisplay(
                    "TetherlyMirror",
                    encW,
                    encH,
                    currentDpi.coerceAtLeast(120),
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    surface,
                    null,
                    handler,
                )
            }
        }

        directiveJob = scope.launch {
            while (isActive && running) {
                val dir = NativeBridge.mirrorTakeDirective()
                if (dir != null) {
                    applyDirective(dir)
                }
                delay(DIRECTIVE_POLL_MS)
            }
        }

        if (allowControl) {
            inputJob = scope.launch {
                while (isActive && running) {
                    val cmds = NativeBridge.mirrorTakeInputs()
                    if (cmds.isNotEmpty()) {
                        val activeDisplayId = if (virtualDisplayMode && proDisplayId > 0) proDisplayId else 0
                        val targetW = if (virtualDisplayMode && encodedWidth > 0) encodedWidth else rawWidth
                        val targetH = if (virtualDisplayMode && encodedHeight > 0) encodedHeight else rawHeight
                        val handledByPro = ProEngineManager.isReady() &&
                            ProEngineManager.dispatchInputs(
                                events = cmds,
                                displayId = activeDisplayId,
                                screenWidth = targetW,
                                screenHeight = targetH,
                            )
                        if (!handledByPro) {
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
                    delay(INPUT_POLL_MS)
                }
            }
        }
    }

    fun updateResolution(newRawW: Int, newRawH: Int, newDpi: Int) {
        if (!running || newRawW <= 0 || newRawH <= 0) return
        val handler = encoderHandler ?: return
        handler.post {
            synchronized(encoderLock) {
                if (!running) return@post
                rawWidth = newRawW
                rawHeight = newRawH
                currentDpi = newDpi.coerceAtLeast(120)
                val (targetW, targetH) = computeTargetSize(rawWidth, rawHeight)
                if (targetW == encodedWidth && targetH == encodedHeight) return@post
                reconfigureEncoderLocked(targetW, targetH, currentDpi, handler)
            }
        }
    }

    fun stop() {
        synchronized(encoderLock) {
            if (!running && codec == null && virtualDisplay == null) return
            running = false
            codecGen++
            directiveJob?.cancel()
            inputJob?.cancel()
            directiveJob = null
            inputJob = null

            if (allowControl) {
                val activeDisplayId = if (virtualDisplayMode && proDisplayId > 0) proDisplayId else 0
                if (ProEngineManager.isReady()) {
                    ProEngineManager.releaseHeldInputs(activeDisplayId)
                }
                if (TetherlyInputService.isRunning.value) {
                    TetherlyInputService.dispatch(listOf(RemoteInputCmd.Leave))
                }
            }

            releaseCodecLocked()
            if (virtualDisplayMode) {
                proDisplayId = Display.INVALID_DISPLAY
                ProEngineManager.releaseVirtualDisplay()
            } else {
                try {
                    virtualDisplay?.release()
                } catch (_: Throwable) {
                }
                virtualDisplay = null
            }
            spsPps = null

            encoderThread?.quitSafely()
            encoderThread = null
            encoderHandler = null
        }
        scope.cancel()
    }

    private fun applyDirective(dir: EncoderDirective) {
        if (dir.stop) {
            onStopped()
            return
        }
        val activeCodec = synchronized(encoderLock) { codec }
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
        if (dir.bitrateKbps != null && activeCodec != null) {
            val clampedBps = dir.bitrateKbps.coerceIn(200, 30_000) * 1000
            bitrateKbps = clampedBps / 1000
            try {
                activeCodec.setParameters(
                    Bundle().apply {
                        putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clampedBps)
                    },
                )
            } catch (_: Throwable) {
            }
        }
        if (dir.fps != null) {
            val nextFps = dir.fps.coerceIn(5, 60)
            if (nextFps != fps) {
                fps = nextFps
                if (dir.bitrateKbps == null && activeCodec != null) {
                    val scaledBps = (bitrateKbps.coerceIn(200, 30_000)) * 1000
                    try {
                        activeCodec.setParameters(
                            Bundle().apply {
                                putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, scaledBps)
                            },
                        )
                    } catch (_: Throwable) {
                    }
                }
                val handler = encoderHandler
                if (handler != null && running) {
                    handler.post {
                        synchronized(encoderLock) {
                            if (!running || encodedWidth <= 0 || encodedHeight <= 0) return@post
                            reconfigureEncoderLocked(encodedWidth, encodedHeight, currentDpi, handler)
                        }
                    }
                }
            }
        }
        if (dir.scalePct != null) {
            val nextScale = dir.scalePct.coerceIn(25, 100)
            if (nextScale != scalePct) {
                scalePct = nextScale
                updateResolution(rawWidth, rawHeight, currentDpi)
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
    ) {
        if (virtualDisplayMode) {
            if (proDisplayId <= 0) return
            ProEngineManager.setVirtualDisplaySurface(null)
            codecGen++
            releaseCodecLocked()
            spsPps = null
            encodedWidth = targetW
            encodedHeight = targetH
            ProEngineManager.resizeVirtualDisplay(targetW, targetH, dpi)
            val newSurface = configureCodecLocked(targetW, targetH, handler)
            ProEngineManager.setVirtualDisplaySurface(newSurface)
            onResolutionUpdated(targetW, targetH)
            return
        }

        val vd = virtualDisplay ?: return
        if (!vd.display.isValid) return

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
        onResolutionUpdated(targetW, targetH)
    }

    private fun configureCodecLocked(width: Int, height: Int, handler: Handler): Surface {
        val myGen = ++codecGen
        val myW = width
        val myH = height
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateKbps * 1000)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            if (Build.VERSION.SDK_INT >= 29) {
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            }
            setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, REPEAT_PREVIOUS_FRAME_US)
            setInteger(
                MediaFormat.KEY_BITRATE_MODE,
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR,
            )
        }

        val mc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        mc.setCallback(
            object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {}

                override fun onOutputBufferAvailable(
                    codec: MediaCodec,
                    index: Int,
                    info: MediaCodec.BufferInfo,
                ) {
                    if (!running || myGen != codecGen) {
                        try {
                            codec.releaseOutputBuffer(index, false)
                        } catch (_: Throwable) {
                        }
                        return
                    }
                    val bytes = try {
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

                    if (bytes == null || bytes.isEmpty() || myGen != codecGen) return

                    if ((info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                        spsPps = bytes
                        return
                    }

                    val isIdr = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0 ||
                        VideoCodecUtil.isAnnexBIdr(bytes)
                    val payload = VideoCodecUtil.prependSpsPpsIfNeeded(spsPps, bytes, isIdr)
                    NativeBridge.mirrorPushH264(myW, myH, isIdr, payload)
                }

                override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                    if (running && myGen == codecGen) {
                        onStopped()
                    }
                }

                override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
            },
            handler,
        )

        mc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = mc.createInputSurface()
        mc.start()
        codec = mc
        inputSurface = surface
        return surface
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
        try {
            inputSurface?.release()
        } catch (_: Throwable) {
        }
        inputSurface = null
    }

    companion object {
        private const val REPEAT_PREVIOUS_FRAME_US = 100_000L
        private const val DIRECTIVE_POLL_MS = 30L
        private const val INPUT_POLL_MS = 8L
    }
}
