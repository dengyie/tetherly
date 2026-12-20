package app.tetherly

/**
 * Resolved logical display metrics (`width x height x dpi`) used consistently by
 * screen capture (`ProjectionService`) and reverse input injection (`TetherlyInputService`).
 */
data class DisplayDimensions(
    val width: Int,
    val height: Int,
    val dpi: Int,
)

/**
 * Pure-Kotlin display metrics resolution policy.
 *
 * Prefers logical window/display metrics (`WindowManager.maximumWindowMetrics.bounds` on API 30+,
 * `Display.getRealMetrics` on API < 30) over raw `Display.Mode` physical panel dimensions so
 * FHD+-scaled QHD+ phones and foldables report the exact coordinate space used by InputManager.
 */
object DisplayMetricsPolicy {
    const val MIN_VALID_DIM = 64
    const val DEFAULT_WIDTH = 1080
    const val DEFAULT_HEIGHT = 2400
    const val MIN_DPI = 120

    private const val ROTATION_90 = 1
    private const val ROTATION_270 = 3

    fun resolveLogicalDimensions(
        logicalWidth: Int,
        logicalHeight: Int,
        physicalWidth: Int,
        physicalHeight: Int,
        rotation: Int,
        dpi: Int,
    ): DisplayDimensions {
        val safeDpi = dpi.coerceAtLeast(MIN_DPI)
        if (logicalWidth >= MIN_VALID_DIM && logicalHeight >= MIN_VALID_DIM) {
            return DisplayDimensions(logicalWidth, logicalHeight, safeDpi)
        }
        if (physicalWidth >= MIN_VALID_DIM && physicalHeight >= MIN_VALID_DIM) {
            val shortSide = minOf(physicalWidth, physicalHeight).coerceAtLeast(MIN_VALID_DIM)
            val longSide = maxOf(physicalWidth, physicalHeight).coerceAtLeast(MIN_VALID_DIM)
            val isLandscape = rotation == ROTATION_90 || rotation == ROTATION_270
            return if (isLandscape) {
                DisplayDimensions(longSide, shortSide, safeDpi)
            } else {
                DisplayDimensions(shortSide, longSide, safeDpi)
            }
        }
        return DisplayDimensions(DEFAULT_WIDTH, DEFAULT_HEIGHT, safeDpi)
    }

    fun applyOrientationOverride(
        width: Int,
        height: Int,
        orientation: String,
    ): Pair<Int, Int> {
        val w = width.coerceAtLeast(MIN_VALID_DIM)
        val h = height.coerceAtLeast(MIN_VALID_DIM)
        return when (orientation.trim().lowercase()) {
            "portrait" -> minOf(w, h) to maxOf(w, h)
            "landscape" -> maxOf(w, h) to minOf(w, h)
            else -> w to h
        }
    }
}

data class FgsStartPlan(
    val primaryFgsTypes: Int,
    val fallbackFgsTypes: Int?,
    val allowAudioCapture: Boolean,
)

data class FgsStartResolution(
    val started: Boolean,
    val effectiveFgsTypes: Int,
    val effectiveHasRecordAudio: Boolean,
    val microphoneFallbackTriggered: Boolean,
    val errorMessage: String? = null,
)

/**
 * Pure-Kotlin API 34+ foreground service type planner and `SecurityException` /
 * `IllegalStateException` (covering `ForegroundServiceStartNotAllowedException` on
 * Android 12-16) fallback policy.
 *
 * When Android 14+ rejects `MEDIA_PROJECTION | MICROPHONE` due to background FGS eligibility
 * restrictions, falls back cleanly to `MEDIA_PROJECTION` alone and downgrades audio capture.
 */
object FgsFallbackPolicy {
    const val TYPE_DATA_SYNC = 1
    const val TYPE_MEDIA_PROJECTION = 32
    const val TYPE_MICROPHONE = 128

    fun plan(
        sdkInt: Int,
        virtualDisplayMode: Boolean,
        hasRecordAudio: Boolean,
        dataSyncType: Int = TYPE_DATA_SYNC,
        mediaProjectionType: Int = TYPE_MEDIA_PROJECTION,
        microphoneType: Int = TYPE_MICROPHONE,
    ): FgsStartPlan {
        if (sdkInt >= 34) {
            return when {
                virtualDisplayMode -> FgsStartPlan(
                    primaryFgsTypes = dataSyncType,
                    fallbackFgsTypes = null,
                    allowAudioCapture = false,
                )
                hasRecordAudio -> FgsStartPlan(
                    primaryFgsTypes = mediaProjectionType or microphoneType,
                    fallbackFgsTypes = mediaProjectionType,
                    allowAudioCapture = true,
                )
                else -> FgsStartPlan(
                    primaryFgsTypes = mediaProjectionType,
                    fallbackFgsTypes = null,
                    allowAudioCapture = false,
                )
            }
        }
        if (sdkInt >= 29) {
            return FgsStartPlan(
                primaryFgsTypes = if (virtualDisplayMode) dataSyncType else mediaProjectionType,
                fallbackFgsTypes = null,
                allowAudioCapture = !virtualDisplayMode && hasRecordAudio,
            )
        }
        return FgsStartPlan(
            primaryFgsTypes = 0,
            fallbackFgsTypes = null,
            allowAudioCapture = false,
        )
    }

    fun executeStart(
        sdkInt: Int,
        virtualDisplayMode: Boolean,
        hasRecordAudio: Boolean,
        dataSyncType: Int = TYPE_DATA_SYNC,
        mediaProjectionType: Int = TYPE_MEDIA_PROJECTION,
        microphoneType: Int = TYPE_MICROPHONE,
        starter: (fgsTypes: Int) -> Unit,
    ): FgsStartResolution {
        val p = plan(
            sdkInt = sdkInt,
            virtualDisplayMode = virtualDisplayMode,
            hasRecordAudio = hasRecordAudio,
            dataSyncType = dataSyncType,
            mediaProjectionType = mediaProjectionType,
            microphoneType = microphoneType,
        )
        return try {
            starter(p.primaryFgsTypes)
            FgsStartResolution(
                started = true,
                effectiveFgsTypes = p.primaryFgsTypes,
                effectiveHasRecordAudio = p.allowAudioCapture,
                microphoneFallbackTriggered = false,
            )
        } catch (e: Throwable) {
            val fallbackTypes = p.fallbackFgsTypes
            val retryable = e is SecurityException || e is IllegalStateException
            if (retryable && fallbackTypes != null) {
                try {
                    starter(fallbackTypes)
                    FgsStartResolution(
                        started = true,
                        effectiveFgsTypes = fallbackTypes,
                        effectiveHasRecordAudio = false,
                        microphoneFallbackTriggered = true,
                    )
                } catch (t: Throwable) {
                    FgsStartResolution(
                        started = false,
                        effectiveFgsTypes = 0,
                        effectiveHasRecordAudio = false,
                        microphoneFallbackTriggered = true,
                        errorMessage = t.message ?: e.message ?: e.javaClass.simpleName,
                    )
                }
            } else {
                FgsStartResolution(
                    started = false,
                    effectiveFgsTypes = 0,
                    effectiveHasRecordAudio = false,
                    microphoneFallbackTriggered = false,
                    errorMessage = e.message ?: e.javaClass.simpleName,
                )
            }
        }
    }
}

/**
 * Pure-Kotlin pre-start eligibility guard for calling `Context.startForegroundService()`
 * from Android 12-16 (API 31+) without triggering `ForegroundServiceStartNotAllowedException`.
 */
object FgsStartGuardPolicy {
    fun canStartForegroundService(
        sdkInt: Int,
        isUiForeground: Boolean,
        isServiceAlreadyRunning: Boolean,
        hasMediaProjectionConsent: Boolean = false,
    ): Boolean {
        if (sdkInt < 31) return true
        if (isServiceAlreadyRunning) return true
        if (hasMediaProjectionConsent) return true
        return isUiForeground
    }
}

enum class MirrorWatchdogAction {
    NONE,
    STREAMING_STARTED,
    STOP_MIRROR,
}

/**
 * Tracks native `mirrorState()` transitions so `ScreenEncoder` detects `MIRROR_STREAMING` (2),
 * `MIRROR_ERROR` (3), and unexpected drops back to `MIRROR_IDLE` (0) after streaming.
 */
internal class MirrorStateWatchdog {
    companion object {
        const val MIRROR_IDLE = 0
        const val MIRROR_CONNECTING = 1
        const val MIRROR_STREAMING = 2
        const val MIRROR_ERROR = 3
    }

    var sawStreaming: Boolean = false
        private set

    fun onMirrorState(state: Int): MirrorWatchdogAction {
        return when (state) {
            MIRROR_STREAMING -> {
                if (!sawStreaming) {
                    sawStreaming = true
                    MirrorWatchdogAction.STREAMING_STARTED
                } else {
                    MirrorWatchdogAction.NONE
                }
            }
            MIRROR_ERROR -> MirrorWatchdogAction.STOP_MIRROR
            MIRROR_IDLE -> if (sawStreaming) MirrorWatchdogAction.STOP_MIRROR else MirrorWatchdogAction.NONE
            else -> MirrorWatchdogAction.NONE
        }
    }

    fun reset() {
        sawStreaming = false
    }
}

data class MirrorEncoderUpdate(
    val bitrateKbps: Int?,
    val fps: Int?,
    val maxLongSide: Int?,
) {
    val hasAnyChange: Boolean
        get() = bitrateKbps != null || fps != null || maxLongSide != null
}

/**
 * Pure-Kotlin clamping and sanitization policy for live mirror encoder updates
 * dispatched via `ProjectionService.ACTION_UPDATE_ENCODER`.
 */
object MirrorEncoderPolicy {
    const val MIN_BITRATE_KBPS = 200
    const val MAX_BITRATE_KBPS = 30_000
    const val MIN_FPS = 5
    const val MAX_FPS = 60
    const val MIN_MAX_LONG_SIDE = 320
    const val MAX_MAX_LONG_SIDE = 4096

    fun clampBitrateKbps(bitrateKbps: Int): Int =
        bitrateKbps.coerceIn(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS)

    fun clampFps(fps: Int): Int =
        fps.coerceIn(MIN_FPS, MAX_FPS)

    fun clampMaxLongSide(maxLongSide: Int): Int =
        maxLongSide.coerceIn(MIN_MAX_LONG_SIDE, MAX_MAX_LONG_SIDE)

    fun sanitizeUpdate(
        bitrateKbps: Int?,
        fps: Int?,
        maxLongSide: Int?,
    ): MirrorEncoderUpdate = MirrorEncoderUpdate(
        bitrateKbps = bitrateKbps?.let(::clampBitrateKbps),
        fps = fps?.let(::clampFps),
        maxLongSide = maxLongSide?.let(::clampMaxLongSide),
    )
}
