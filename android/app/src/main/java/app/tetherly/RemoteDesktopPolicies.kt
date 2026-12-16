package app.tetherly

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
