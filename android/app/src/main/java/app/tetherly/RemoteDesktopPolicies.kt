package app.tetherly

import android.view.InputDevice
import android.view.MotionEvent
import java.util.ArrayDeque
import java.util.Locale
import kotlin.math.roundToInt

/**
 * Bounded exponential-backoff auto-reconnect policy for `RemoteDesktopActivity`.
 *
 * Only schedules retries when `rdState == RD_ERROR (4)` AND the underlying control
 * session is connected (`sessionState == 2`). If the control session drops offline,
 * pending retry timers pause without consuming attempts until `sessionState == 2` recovers.
 */
class RdReconnectPolicy(
    val maxAutoAttempts: Int = DEFAULT_MAX_ATTEMPTS,
    val baseDelayMs: Long = DEFAULT_BASE_DELAY_MS,
    val maxDelayMs: Long = DEFAULT_MAX_DELAY_MS,
) {
    companion object {
        const val RD_IDLE = 0
        const val RD_CONNECTING = 1
        const val RD_STREAMING = 2
        const val RD_CONTROLLING = 3
        const val RD_ERROR = 4
        const val SESSION_CONNECTED = 2

        const val DEFAULT_MAX_ATTEMPTS = 5
        const val DEFAULT_BASE_DELAY_MS = 1_000L
        const val DEFAULT_MAX_DELAY_MS = 16_000L

        fun isRetryableError(error: String): Boolean {
            val trimmed = error.trim()
            if (trimmed.isEmpty()) return true
            if (trimmed.contains("busy", ignoreCase = true)) return true
            if (trimmed.contains("rejected", ignoreCase = true) ||
                trimmed.contains("denied", ignoreCase = true)
            ) {
                return false
            }
            return true
        }
    }

    var attempts: Int = 0
        private set

    private var scheduledRetryAtMs: Long? = null

    fun nextBackoffMs(attemptIndex: Int): Long {
        val safeIdx = attemptIndex.coerceIn(0, 10)
        val raw = baseDelayMs * (1L shl safeIdx)
        return raw.coerceAtMost(maxDelayMs)
    }

    fun onStreamingConnected() {
        attempts = 0
        scheduledRetryAtMs = null
    }

    fun resetForManualRetry() {
        attempts = 0
        scheduledRetryAtMs = null
    }

    fun isExhausted(): Boolean = attempts >= maxAutoAttempts

    fun pendingDelayMs(nowMs: Long): Long? {
        val target = scheduledRetryAtMs ?: return null
        return (target - nowMs).coerceAtLeast(0L)
    }

    /**
     * Evaluates whether a reconnect should happen at [nowMs].
     * Returns `true` only once per scheduled attempt when the backoff deadline has elapsed.
     */
    fun evaluate(
        rdState: Int,
        controlSessionState: Int,
        rdError: String,
        nowMs: Long,
    ): Boolean {
        if (rdState == RD_STREAMING || rdState == RD_CONTROLLING) {
            onStreamingConnected()
            return false
        }
        if (rdState != RD_ERROR || controlSessionState != SESSION_CONNECTED) {
            scheduledRetryAtMs = null
            return false
        }
        if (!isRetryableError(rdError) || attempts >= maxAutoAttempts) {
            scheduledRetryAtMs = null
            return false
        }
        val deadline = scheduledRetryAtMs
        if (deadline == null) {
            scheduledRetryAtMs = nowMs + nextBackoffMs(attempts)
            return false
        }
        if (nowMs < deadline) {
            return false
        }
        scheduledRetryAtMs = null
        attempts += 1
        return true
    }
}

sealed interface BackAction {
    data object CollapsePanel : BackAction
    data object CloseKeyboard : BackAction
    data object PromptExitAgain : BackAction
    data object ExitActivity : BackAction
}

/**
 * Pure-Kotlin double-back exit and overlay dismissal order for `RemoteDesktopActivity`.
 */
class RdBackPressPolicy(
    private val doublePressWindowMs: Long = 2_000L,
) {
    private var lastBackAtMs: Long = -1L

    fun onBackPressed(
        panelOpen: Boolean,
        keyboardOrImeOpen: Boolean,
        nowMs: Long,
    ): BackAction {
        if (panelOpen) {
            lastBackAtMs = -1L
            return BackAction.CollapsePanel
        }
        if (keyboardOrImeOpen) {
            lastBackAtMs = -1L
            return BackAction.CloseKeyboard
        }
        val prev = lastBackAtMs
        if (prev >= 0L && (nowMs - prev) in 0L..doublePressWindowMs) {
            lastBackAtMs = -1L
            return BackAction.ExitActivity
        }
        lastBackAtMs = nowMs
        return BackAction.PromptExitAgain
    }

    fun reset() {
        lastBackAtMs = -1L
    }
}

/**
 * Pure-Kotlin polling backoff policy for `RemoteDesktopActivity`'s H.264/audio loops.
 *
 * Prevents 100% CPU busy-spinning when `rdState` is not actively streaming (`2..3`)
 * or when native polling returns `null` immediately without blocking for the requested
 * timeout window.
 */
object RdPollBackoffPolicy {
    const val INACTIVE_DELAY_MS = 100L
    const val FAST_NULL_THRESHOLD_MS = 20L
    const val FAST_NULL_BACKOFF_MS = 50L

    fun shouldPoll(rdState: Int): Boolean =
        rdState in RdReconnectPolicy.RD_STREAMING..RdReconnectPolicy.RD_CONTROLLING

    fun nextDelayMs(
        rdState: Int,
        receivedPacket: Boolean,
        elapsedMs: Long,
    ): Long {
        if (!shouldPoll(rdState)) return INACTIVE_DELAY_MS
        if (!receivedPacket && elapsedMs < FAST_NULL_THRESHOLD_MS) {
            return FAST_NULL_BACKOFF_MS
        }
        return 0L
    }
}

data class RemoteStreamStats(
    val fps: Float,
    val kbps: Int,
    val droppedFrames: Long,
    val codecName: String,
    val isHardwareDecoder: Boolean,
    val routeKind: String,
    val width: Int,
    val height: Int,
    val rttMs: Int = -1,
)

/**
 * Pure-Kotlin formatting helpers for the remote desktop Stats HUD.
 */
object RdTelemetryFormatter {
    fun formatRttMs(rttMs: Int): String =
        if (rttMs >= 0) "$rttMs ms" else "--"

    fun formatPrimaryLine(stats: RemoteStreamStats): String {
        val routeLabel = stats.routeKind.trim().ifEmpty { "直连" }
        val fpsLabel = String.format(Locale.US, "%.1f", stats.fps)
        return "$fpsLabel FPS · ${stats.kbps} Kbps · $routeLabel"
    }

    fun formatSecondaryLine(stats: RemoteStreamStats): String =
        "${stats.width}×${stats.height} · 丢帧 ${stats.droppedFrames} · RTT ${formatRttMs(stats.rttMs)}"

    fun formatCodecLine(stats: RemoteStreamStats): String {
        val clean = stats.codecName.trim()
        if (clean.isEmpty()) return "--"
        val tag = if (stats.isHardwareDecoder) "HW" else "SW"
        return "$tag · $clean"
    }
}

/**
 * Pure-Kotlin rolling stream telemetry tracker for the remote desktop Stats HUD.
 */
class RemoteStreamStatsTracker(
    private val windowMs: Long = 2_000L,
) {
    private data class FrameSample(
        val timestampMs: Long,
        val bytes: Int,
    )

    private val lock = Any()
    private val samples = ArrayDeque<FrameSample>()
    private var totalWindowBytes: Long = 0L
    private var firstFrameAtMs: Long = -1L
    private var lastSeq: Long = 0L
    private var droppedFrames: Long = 0L

    fun reset() {
        synchronized(lock) {
            samples.clear()
            totalWindowBytes = 0L
            firstFrameAtMs = -1L
            lastSeq = 0L
            droppedFrames = 0L
        }
    }

    fun recordDroppedFrame(count: Long = 1L) {
        if (count <= 0L) return
        synchronized(lock) {
            droppedFrames += count
        }
    }

    fun recordFrame(
        timestampMs: Long,
        byteCount: Int,
        seq: Long,
        discontinuity: Boolean = false,
    ) {
        synchronized(lock) {
            if (firstFrameAtMs < 0L || timestampMs < firstFrameAtMs) {
                firstFrameAtMs = timestampMs
            }
            if (lastSeq > 0L && seq > lastSeq + 1L) {
                droppedFrames += (seq - lastSeq - 1L)
            } else if (discontinuity && lastSeq > 0L && seq <= lastSeq) {
                droppedFrames += 1L
            }
            if (seq > lastSeq) {
                lastSeq = seq
            }
            val safeBytes = byteCount.coerceAtLeast(0)
            samples.addLast(FrameSample(timestampMs, safeBytes))
            totalWindowBytes += safeBytes
            pruneLocked(timestampMs)
        }
    }

    fun snapshot(
        nowMs: Long,
        codecName: String = "",
        routeKind: String = "",
        width: Int = 0,
        height: Int = 0,
        rttMs: Int = -1,
    ): RemoteStreamStats {
        synchronized(lock) {
            pruneLocked(nowMs)
            val count = samples.size
            val fps: Float
            val kbps: Int
            if (count == 0 || firstFrameAtMs < 0L) {
                fps = 0f
                kbps = 0
            } else {
                val elapsed = (nowMs - firstFrameAtMs).coerceIn(250L, windowMs)
                fps = ((count * 1000f) / elapsed * 10f).roundToInt() / 10f
                kbps = ((totalWindowBytes * 8.0) / elapsed.toDouble()).roundToInt().coerceAtLeast(0)
            }
            val cleanCodec = codecName.trim()
            val isHw = cleanCodec.isNotEmpty() && VideoDecoder.isPreferredHardwareDecoder(cleanCodec)
            return RemoteStreamStats(
                fps = fps,
                kbps = kbps,
                droppedFrames = droppedFrames,
                codecName = cleanCodec,
                isHardwareDecoder = isHw,
                routeKind = routeKind.trim(),
                width = width,
                height = height,
                rttMs = rttMs,
            )
        }
    }

    private fun pruneLocked(nowMs: Long) {
        val cutoff = nowMs - windowMs
        while (true) {
            val head = samples.peekFirst() ?: break
            if (head.timestampMs < cutoff) {
                samples.removeFirst()
                totalWindowBytes = (totalWindowBytes - head.bytes).coerceAtLeast(0L)
            } else {
                break
            }
        }
    }
}

internal data class ExternalPointerDispatchResult(
    val consumed: Boolean,
    val moveTo: Pair<Int, Int>? = null,
    val buttonTransitions: List<Pair<Int, Boolean>> = emptyList(),
    val wheelDelta: Pair<Int, Int>? = null,
)

/**
 * Pure-Kotlin policy for external physical pointer devices (`SOURCE_MOUSE`,
 * `SOURCE_STYLUS`, `SOURCE_TRACKBALL`, `SOURCE_TOUCHPAD`).
 *
 * Android delivers `ACTION_DOWN` / `ACTION_MOVE` / `ACTION_UP` to
 * `dispatchTouchEvent` while simultaneously delivering `ACTION_BUTTON_PRESS` /
 * `ACTION_BUTTON_RELEASE` / `ACTION_HOVER_MOVE` / `ACTION_SCROLL` to
 * `dispatchGenericMotionEvent`. Tracking a single deduplicated button mask
 * prevents double-clicks and mouse-drag corruption while supporting side
 * buttons (`BUTTON_BACK` / `BUTTON_FORWARD`) and user scroll preferences.
 */
internal class ExternalPointerPolicy {
    var pressedMask: Int = 0
        private set

    private var synthesizedStylusPrimary: Boolean = false

    fun hasActivePress(): Boolean = pressedMask != 0

    fun onTouchEvent(
        actionMasked: Int,
        buttonState: Int,
        toolType: Int,
        remotePoint: Pair<Int, Int>?,
    ): ExternalPointerDispatchResult {
        return when (actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                var targetMask = mapButtonStateToMask(buttonState)
                if (targetMask == 0 && isStylusTool(toolType)) {
                    synthesizedStylusPrimary = true
                    targetMask = TouchTrackpadController.BTN_LEFT
                } else {
                    synthesizedStylusPrimary = false
                }
                val transitions = transitionMask(targetMask)
                ExternalPointerDispatchResult(
                    consumed = true,
                    moveTo = remotePoint,
                    buttonTransitions = transitions,
                )
            }
            MotionEvent.ACTION_MOVE -> {
                var targetMask = mapButtonStateToMask(buttonState)
                if (synthesizedStylusPrimary) {
                    targetMask = targetMask or TouchTrackpadController.BTN_LEFT
                }
                val transitions = transitionMask(targetMask)
                ExternalPointerDispatchResult(
                    consumed = true,
                    moveTo = remotePoint,
                    buttonTransitions = transitions,
                )
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                synthesizedStylusPrimary = false
                val targetMask = mapButtonStateToMask(buttonState)
                val transitions = transitionMask(targetMask)
                ExternalPointerDispatchResult(
                    consumed = true,
                    moveTo = remotePoint,
                    buttonTransitions = transitions,
                )
            }
            MotionEvent.ACTION_CANCEL -> {
                synthesizedStylusPrimary = false
                val transitions = transitionMask(0)
                ExternalPointerDispatchResult(
                    consumed = true,
                    moveTo = null,
                    buttonTransitions = transitions,
                )
            }
            else -> ExternalPointerDispatchResult(consumed = false)
        }
    }

    fun onGenericMotionEvent(
        actionMasked: Int,
        actionButton: Int,
        buttonState: Int,
        hScroll: Float,
        vScroll: Float,
        remotePoint: Pair<Int, Int>?,
        scrollSensitivity: Float = 1.0f,
        naturalScroll: Boolean = false,
    ): ExternalPointerDispatchResult {
        return when (actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_MOVE -> ExternalPointerDispatchResult(
                consumed = true,
                moveTo = remotePoint,
            )
            MotionEvent.ACTION_HOVER_EXIT -> ExternalPointerDispatchResult(consumed = true)
            MotionEvent.ACTION_SCROLL -> {
                val safeSens = Prefs.clampSensitivity(scrollSensitivity)
                val sign = if (naturalScroll) -1f else 1f
                val safeH = if (hScroll.isFinite()) hScroll else 0f
                val safeV = if (vScroll.isFinite()) vScroll else 0f
                val dx = (safeH * WHEEL_DELTA_UNIT * safeSens * sign).roundToInt()
                val dy = (safeV * WHEEL_DELTA_UNIT * safeSens * sign).roundToInt()
                ExternalPointerDispatchResult(
                    consumed = true,
                    wheelDelta = if (dx != 0 || dy != 0) dx to dy else null,
                )
            }
            MotionEvent.ACTION_BUTTON_PRESS -> {
                val btnBit = mapActionButtonToMask(actionButton)
                if (btnBit == 0) {
                    ExternalPointerDispatchResult(consumed = false)
                } else {
                    val targetMask = pressedMask or btnBit or mapButtonStateToMask(buttonState)
                    val transitions = transitionMask(targetMask)
                    ExternalPointerDispatchResult(
                        consumed = true,
                        moveTo = remotePoint,
                        buttonTransitions = transitions,
                    )
                }
            }
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                val btnBit = mapActionButtonToMask(actionButton)
                if (btnBit == 0) {
                    ExternalPointerDispatchResult(consumed = false)
                } else {
                    val targetMask = pressedMask and btnBit.inv()
                    val transitions = transitionMask(targetMask)
                    ExternalPointerDispatchResult(
                        consumed = true,
                        moveTo = remotePoint,
                        buttonTransitions = transitions,
                    )
                }
            }
            else -> ExternalPointerDispatchResult(consumed = false)
        }
    }

    fun releaseAll(): List<Pair<Int, Boolean>> {
        synthesizedStylusPrimary = false
        return transitionMask(0)
    }

    private fun transitionMask(targetMask: Int): List<Pair<Int, Boolean>> {
        val oldMask = pressedMask
        if (oldMask == targetMask) return emptyList()
        pressedMask = targetMask
        val out = ArrayList<Pair<Int, Boolean>>(2)
        for (bit in BUTTON_BITS) {
            val wasDown = (oldMask and bit) != 0
            val nowDown = (targetMask and bit) != 0
            if (wasDown != nowDown) {
                out.add(bit to nowDown)
            }
        }
        return out
    }

    companion object {
        private const val WHEEL_DELTA_UNIT = 120f
        private val BUTTON_BITS = intArrayOf(
            TouchTrackpadController.BTN_LEFT,
            TouchTrackpadController.BTN_RIGHT,
            TouchTrackpadController.BTN_MIDDLE,
            TouchTrackpadController.BTN_X1,
            TouchTrackpadController.BTN_X2,
        )

        val RD_QUALITY_PRESETS: List<Pair<String, String>> = listOf(
            "auto" to "自动",
            "ultra_smooth" to "超流畅",
            "smooth" to "流畅",
            "balanced" to "均衡",
            "sharp" to "高清",
            "lossless" to "无损",
        )

        fun isExternalPointerDevice(source: Int, toolType: Int = MotionEvent.TOOL_TYPE_UNKNOWN): Boolean {
            if ((source and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE ||
                (source and InputDevice.SOURCE_STYLUS) == InputDevice.SOURCE_STYLUS ||
                (source and InputDevice.SOURCE_TRACKBALL) == InputDevice.SOURCE_TRACKBALL ||
                (source and InputDevice.SOURCE_TOUCHPAD) == InputDevice.SOURCE_TOUCHPAD
            ) {
                return true
            }
            return toolType == MotionEvent.TOOL_TYPE_MOUSE ||
                toolType == MotionEvent.TOOL_TYPE_STYLUS ||
                toolType == MotionEvent.TOOL_TYPE_ERASER
        }

        fun mapActionButtonToMask(actionButton: Int): Int = when (actionButton) {
            MotionEvent.BUTTON_PRIMARY -> TouchTrackpadController.BTN_LEFT
            MotionEvent.BUTTON_SECONDARY -> TouchTrackpadController.BTN_RIGHT
            MotionEvent.BUTTON_TERTIARY -> TouchTrackpadController.BTN_MIDDLE
            MotionEvent.BUTTON_BACK -> TouchTrackpadController.BTN_X1
            MotionEvent.BUTTON_FORWARD -> TouchTrackpadController.BTN_X2
            else -> 0
        }

        fun mapButtonStateToMask(buttonState: Int): Int {
            var mask = 0
            if ((buttonState and MotionEvent.BUTTON_PRIMARY) != 0) mask = mask or TouchTrackpadController.BTN_LEFT
            if ((buttonState and MotionEvent.BUTTON_SECONDARY) != 0) mask = mask or TouchTrackpadController.BTN_RIGHT
            if ((buttonState and MotionEvent.BUTTON_TERTIARY) != 0) mask = mask or TouchTrackpadController.BTN_MIDDLE
            if ((buttonState and MotionEvent.BUTTON_BACK) != 0) mask = mask or TouchTrackpadController.BTN_X1
            if ((buttonState and MotionEvent.BUTTON_FORWARD) != 0) mask = mask or TouchTrackpadController.BTN_X2
            return mask
        }

        private fun isStylusTool(toolType: Int): Boolean =
            toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER
    }
}
