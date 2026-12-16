package app.tetherly

import kotlin.math.hypot
import kotlin.math.roundToLong

data class PointPx(
    val x: Float,
    val y: Float,
)

sealed interface PlannedMouseRelease {
    data class Tap(val x: Float, val y: Float, val durationMs: Long) : PlannedMouseRelease
    data class Swipe(val points: List<PointPx>, val durationMs: Long) : PlannedMouseRelease
    data object CloseLiveDrag : PlannedMouseRelease
}

data class WheelSwipePlan(
    val startX: Float,
    val startY: Float,
    val endX: Float,
    val endY: Float,
    val durationMs: Long,
)

data class TouchPointerTrajectory(
    val pointerId: Int,
    val points: List<PointPx>,
    val durationMs: Long,
)

/**
 * Pure-Kotlin gesture planner for `TetherlyInputService` (JVM unit-testable).
 *
 * Fixes three critical Accessibility gesture failure modes on Android / ColorOS:
 * 1. Click releases carrying a trailing identical `Move(x, y)` no longer collapse
 *    into a 0-pixel `willContinue=true` drag — travel <= `DRAG_SLOP_PX` always
 *    dispatches a clean atomic `Tap`.
 * 2. Quick swipes (`<= LIVE_DRAG_SWITCH_MS`) dispatch as a single atomic polyline
 *    `GestureDescription` rather than 16ms `continueStroke` IPC segments,
 *    preserving natural Android fling velocity and eliminating mid-swipe drops.
 * 3. Multi-touch pinch batches are grouped into parallel strokes in ONE
 *    `GestureDescription`.
 */
object ReverseGesturePlanner {
    const val COORD_MAX = 10_000
    const val DRAG_SLOP_PX = 16f
    const val TAP_DURATION_MS = 55L
    const val SWIPE_MIN_MS = 130L
    const val SWIPE_MAX_MS = 480L
    const val LIVE_DRAG_SWITCH_MS = 350L
    const val LONG_PRESS_MS = 450L
    const val LIVE_STEP_MS = 40L
    const val WHEEL_DURATION_MS = 220L
    const val WHEEL_MAX_DURATION_MS = 380L
    const val WHEEL_MAX_DETENTS = 12
    const val MAX_STROKE_POINTS = 24

    const val DEVICE_ACTION_BACK = 1
    const val DEVICE_ACTION_HOME = 2
    const val DEVICE_ACTION_RECENTS = 3
    const val DEVICE_ACTION_NOTIFICATIONS = 4

    /**
     * Canonical mapping from remote mouse button bitmask (`2=Right, 4=Middle, 8=X1, 16=X2`)
     * to Android device navigation action, shared between Accessibility and Pro dispatchers.
     */
    fun mouseButtonToDeviceAction(mask: Int): Int? = when (mask) {
        2 -> DEVICE_ACTION_BACK
        4 -> DEVICE_ACTION_HOME
        8 -> DEVICE_ACTION_RECENTS
        16 -> DEVICE_ACTION_NOTIFICATIONS
        else -> null
    }

    fun normToPx(nx: Int, ny: Int, width: Int, height: Int): PointPx {
        val maxX = (width - 1).coerceAtLeast(1).toFloat()
        val maxY = (height - 1).coerceAtLeast(1).toFloat()
        val px = (nx.coerceIn(0, COORD_MAX) / COORD_MAX.toFloat() * maxX).coerceIn(0f, maxX)
        val py = (ny.coerceIn(0, COORD_MAX) / COORD_MAX.toFloat() * maxY).coerceIn(0f, maxY)
        return PointPx(px, py)
    }

    fun downsamplePoints(points: List<PointPx>, maxPoints: Int = MAX_STROKE_POINTS): List<PointPx> {
        if (points.size <= maxPoints) return points
        if (maxPoints <= 2) return listOf(points.first(), points.last())
        val out = ArrayList<PointPx>(maxPoints)
        val lastIdx = points.lastIndex
        for (i in 0 until maxPoints) {
            val mappedIdx = ((i.toFloat() / (maxPoints - 1)) * lastIdx).roundToLong().toInt()
                .coerceIn(0, lastIdx)
            out.add(points[mappedIdx])
        }
        return out
    }

    fun pathLength(points: List<PointPx>): Float {
        if (points.size < 2) return 0f
        var total = 0f
        for (i in 1 until points.size) {
            total += hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y)
        }
        return total
    }

    fun planLeftMouseRelease(
        downX: Float,
        downY: Float,
        endX: Float,
        endY: Float,
        rawPoints: List<PointPx>,
        elapsedMs: Long,
        liveDragActive: Boolean,
    ): PlannedMouseRelease {
        if (liveDragActive) {
            return PlannedMouseRelease.CloseLiveDrag
        }
        val pts = buildList {
            if (rawPoints.isEmpty()) {
                add(PointPx(downX, downY))
            } else {
                addAll(rawPoints)
            }
            val tail = last()
            if (hypot(endX - tail.x, endY - tail.y) > 0.5f) {
                add(PointPx(endX, endY))
            }
        }
        val maxDisp = pts.maxOf { hypot(it.x - downX, it.y - downY) }
        val totalLen = pathLength(pts)
        if (maxDisp <= DRAG_SLOP_PX && totalLen <= DRAG_SLOP_PX * 1.5f) {
            val tapX = (downX + endX) * 0.5f
            val tapY = (downY + endY) * 0.5f
            return PlannedMouseRelease.Tap(tapX, tapY, TAP_DURATION_MS)
        }
        val sampled = downsamplePoints(pts)
        val dur = elapsedMs.coerceIn(SWIPE_MIN_MS, SWIPE_MAX_MS)
        return PlannedMouseRelease.Swipe(sampled, dur)
    }

    fun computeWheelSwipe(
        cursorX: Float,
        cursorY: Float,
        dx: Int,
        dy: Int,
        screenW: Int,
        screenH: Int,
    ): WheelSwipePlan? {
        if (dx == 0 && dy == 0) return null
        val safeW = screenW.coerceAtLeast(100)
        val safeH = screenH.coerceAtLeast(100)
        val stepPx = (safeH * 0.045f).coerceIn(48f, 130f)
        val maxDeltaX = safeW * 0.55f
        val maxDeltaY = safeH * 0.55f

        val deltaX = (dx.coerceIn(-WHEEL_MAX_DETENTS, WHEEL_MAX_DETENTS) * stepPx).coerceIn(-maxDeltaX, maxDeltaX)
        val deltaY = (dy.coerceIn(-WHEEL_MAX_DETENTS, WHEEL_MAX_DETENTS) * stepPx).coerceIn(-maxDeltaY, maxDeltaY)

        val marginX = (safeW * 0.05f).coerceAtLeast(24f)
        val marginY = (safeH * 0.08f).coerceAtLeast(32f)
        val startX = cursorX.coerceIn(marginX, (safeW - marginX).coerceAtLeast(marginX))
        val startY = cursorY.coerceIn(marginY, (safeH - marginY).coerceAtLeast(marginY))

        val endX = (startX + deltaX).coerceIn(4f, (safeW - 4).toFloat())
        val endY = (startY + deltaY).coerceAtInBounds(safeH)
        val dist = hypot(endX - startX, endY - startY)
        if (dist < 4f) return null

        val durationMs = (WHEEL_DURATION_MS + (dist * 0.16f).roundToLong())
            .coerceIn(WHEEL_DURATION_MS, WHEEL_MAX_DURATION_MS)
        return WheelSwipePlan(
            startX = startX,
            startY = startY,
            endX = endX,
            endY = endY,
            durationMs = durationMs,
        )
    }

    private fun Float.coerceAtInBounds(limit: Int): Float = coerceIn(4f, (limit - 4).toFloat())

    fun planTouchGestureBatch(
        trajectories: List<TouchPointerTrajectory>,
    ): List<TouchPointerTrajectory> {
        if (trajectories.isEmpty()) return emptyList()
        return trajectories.map { t ->
            val pts = if (t.points.isEmpty()) listOf(PointPx(0f, 0f)) else downsamplePoints(t.points)
            val dist = pathLength(pts)
            val dur = if (dist <= DRAG_SLOP_PX && t.durationMs < 200L) {
                TAP_DURATION_MS
            } else {
                t.durationMs.coerceIn(SWIPE_MIN_MS, SWIPE_MAX_MS)
            }
            TouchPointerTrajectory(pointerId = t.pointerId, points = pts, durationMs = dur)
        }
    }
}
