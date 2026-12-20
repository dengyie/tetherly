package app.tetherly

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.content.Intent
import android.graphics.Path
import android.hardware.display.DisplayManager
import android.media.AudioManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.text.InputType
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.EditorInfo
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.ArrayDeque
import kotlin.math.hypot

internal enum class LiveDragLeavePlan {
    NONE,
    CLOSE_NOW,
    CLOSE_AFTER_CURRENT_GESTURE,
}

internal fun planLiveDragLeave(hasLiveStroke: Boolean, gestureInFlight: Boolean): LiveDragLeavePlan =
    when {
        !hasLiveStroke -> LiveDragLeavePlan.NONE
        gestureInFlight -> LiveDragLeavePlan.CLOSE_AFTER_CURRENT_GESTURE
        else -> LiveDragLeavePlan.CLOSE_NOW
    }

internal fun resolveLeaveCloseCoordinates(
    touchActive: Boolean,
    dragLastX: Float,
    dragLastY: Float,
    cursorX: Float,
    cursorY: Float,
): Pair<Float, Float> =
    if (touchActive) dragLastX to dragLastY else cursorX to cursorY

internal fun shouldDeferWheelGesture(
    gestureInFlight: Boolean,
    hasLiveDragStroke: Boolean,
    hasQueuedGestures: Boolean,
): Boolean = gestureInFlight || hasLiveDragStroke || hasQueuedGestures

internal data class TextEditPlan(
    val newText: String,
    val newSelectionStart: Int,
    val newSelectionEnd: Int,
)

internal data class SelectionPlan(
    val selectionStart: Int,
    val selectionEnd: Int,
)

/**
 * Pure-Kotlin cursor-aware text edit & navigation planner for `TetherlyInputService`
 * fallback injection. Never overwrites password fields (`isPassword == true`) where
 * `AccessibilityNodeInfo.text` holds masked bullet characters (`••••`).
 */
internal object TetherlyInputTextPolicy {
    private const val VK_END = 0x23
    private const val VK_HOME = 0x24
    private const val VK_LEFT = 0x25
    private const val VK_UP = 0x26
    private const val VK_RIGHT = 0x27
    private const val VK_DOWN = 0x28

    fun planSelectAll(
        existingText: String?,
        isShowingHintText: Boolean,
        isEditable: Boolean,
    ): SelectionPlan? {
        if (!isEditable) return null
        if (isShowingHintText) return SelectionPlan(0, 0)
        val len = existingText.orEmpty().length
        return SelectionPlan(0, len)
    }

    fun planNavigation(
        existingText: String?,
        isShowingHintText: Boolean,
        isEditable: Boolean,
        selectionStart: Int,
        selectionEnd: Int,
        keyCode: Int,
        extendSelection: Boolean = false,
        jumpDocument: Boolean = false,
        anchorOverride: Int? = null,
    ): SelectionPlan? {
        if (!isEditable) return null
        val base = if (isShowingHintText) "" else existingText.orEmpty()
        val len = base.length
        val rawStart = if (selectionStart >= 0) selectionStart else len
        val rawEnd = if (selectionEnd >= 0) selectionEnd else rawStart
        val selMin = minOf(rawStart, rawEnd).coerceIn(0, len)
        val selMax = maxOf(rawStart, rawEnd).coerceIn(0, len)
        val hasSelection = selMin != selMax
        val cursor = if (anchorOverride != null) {
            val clampedAnchor = anchorOverride.coerceIn(0, len)
            if (clampedAnchor == selMin) selMax else selMin
        } else {
            rawEnd.coerceIn(0, len)
        }

        val nextPos = when (keyCode) {
            VK_LEFT -> when {
                hasSelection && !extendSelection -> selMin
                cursor <= 0 -> 0
                cursor >= 2 && Character.isSurrogatePair(base[cursor - 2], base[cursor - 1]) -> cursor - 2
                else -> cursor - 1
            }
            VK_RIGHT -> when {
                hasSelection && !extendSelection -> selMax
                cursor >= len -> len
                cursor + 1 < len && Character.isSurrogatePair(base[cursor], base[cursor + 1]) -> cursor + 2
                else -> cursor + 1
            }
            VK_HOME -> if (jumpDocument) 0 else lineStartIndex(base, cursor)
            VK_END -> if (jumpDocument) len else lineEndIndex(base, cursor)
            VK_UP -> moveVertically(base, cursor, deltaLine = -1)
            VK_DOWN -> moveVertically(base, cursor, deltaLine = 1)
            else -> return null
        }

        return if (extendSelection) {
            val anchor = (anchorOverride ?: rawStart).coerceIn(0, len)
            SelectionPlan(
                selectionStart = minOf(anchor, nextPos),
                selectionEnd = maxOf(anchor, nextPos),
            )
        } else {
            SelectionPlan(
                selectionStart = nextPos,
                selectionEnd = nextPos,
            )
        }
    }

    private fun lineStartIndex(text: String, pos: Int): Int {
        if (pos <= 0) return 0
        val prevNl = text.lastIndexOf('\n', pos - 1)
        return if (prevNl < 0) 0 else prevNl + 1
    }

    private fun lineEndIndex(text: String, pos: Int): Int {
        if (pos >= text.length) return text.length
        val nextNl = text.indexOf('\n', pos)
        return if (nextNl < 0) text.length else nextNl
    }

    private fun moveVertically(text: String, pos: Int, deltaLine: Int): Int {
        val curLineStart = lineStartIndex(text, pos)
        val col = pos - curLineStart
        if (deltaLine < 0) {
            if (curLineStart == 0) return 0
            val prevLineEnd = curLineStart - 1
            val prevLineStart = lineStartIndex(text, prevLineEnd)
            val prevLineLen = prevLineEnd - prevLineStart
            return prevLineStart + minOf(col, prevLineLen)
        }
        val curLineEnd = lineEndIndex(text, pos)
        if (curLineEnd >= text.length) return text.length
        val nextLineStart = curLineEnd + 1
        val nextLineEnd = lineEndIndex(text, nextLineStart)
        val nextLineLen = nextLineEnd - nextLineStart
        return nextLineStart + minOf(col, nextLineLen)
    }
    fun planInsert(
        existingText: String?,
        isShowingHintText: Boolean,
        isEditable: Boolean,
        isPassword: Boolean,
        selectionStart: Int,
        selectionEnd: Int,
        insertText: String,
    ): TextEditPlan? {
        if (!isEditable || isPassword || insertText.isEmpty()) return null
        val base = if (isShowingHintText) "" else existingText.orEmpty()
        val rawStart = if (selectionStart >= 0) selectionStart else base.length
        val rawEnd = if (selectionEnd >= 0) selectionEnd else rawStart
        val start = minOf(rawStart, rawEnd).coerceIn(0, base.length)
        val end = maxOf(rawStart, rawEnd).coerceIn(0, base.length)
        val nextText = buildString(base.length - (end - start) + insertText.length) {
            append(base, 0, start)
            append(insertText)
            append(base, end, base.length)
        }
        val nextCursor = start + insertText.length
        return TextEditPlan(
            newText = nextText,
            newSelectionStart = nextCursor,
            newSelectionEnd = nextCursor,
        )
    }

    fun planDelete(
        existingText: String?,
        isShowingHintText: Boolean,
        isEditable: Boolean,
        isPassword: Boolean,
        selectionStart: Int,
        selectionEnd: Int,
        beforeLength: Int,
        afterLength: Int,
    ): TextEditPlan? {
        if (!isEditable || isPassword || isShowingHintText) return null
        val base = existingText.orEmpty()
        if (base.isEmpty()) return null
        val rawStart = if (selectionStart >= 0) selectionStart else base.length
        val rawEnd = if (selectionEnd >= 0) selectionEnd else rawStart
        val selStart = minOf(rawStart, rawEnd).coerceIn(0, base.length)
        val selEnd = maxOf(rawStart, rawEnd).coerceIn(0, base.length)
        val deleteStart: Int
        val deleteEnd: Int
        if (selStart != selEnd) {
            deleteStart = selStart
            deleteEnd = selEnd
        } else {
            deleteStart = (selStart - beforeLength.coerceAtLeast(0)).coerceIn(0, base.length)
            deleteEnd = (selEnd + afterLength.coerceAtLeast(0)).coerceIn(deleteStart, base.length)
        }
        if (deleteStart == deleteEnd) return null
        val nextText = buildString(base.length - (deleteEnd - deleteStart)) {
            append(base, 0, deleteStart)
            append(base, deleteEnd, base.length)
        }
        return TextEditPlan(
            newText = nextText,
            newSelectionStart = deleteStart,
            newSelectionEnd = deleteStart,
        )
    }
}

/**
 * AccessibilityService providing reverse remote-control injection for
 * standard (non-ADB) phone mirroring:
 * - Atomic Tap vs Fling Swipe vs Long-Press Live Drag (fixes click-as-0px-drag)
 * - Batched multi-touch pinch & touch tracking via `TYPE_INPUT_TOUCH`
 * - Proportional screen-scaled wheel scrolling
 * - Unicode text injection via API 33+ `InputMethod` with `ACTION_SET_TEXT` fallback
 * - Android navigation & device global actions (`1..=11`)
 *
 * Security: never logs injected text or Unicode codepoints.
 */
class TetherlyInputService : AccessibilityService() {
    private val mainHandler = Handler(Looper.getMainLooper())

    private var cursorPxX: Float = 0f
    private var cursorPxY: Float = 0f

    // Left mouse button state (atomic click/swipe promotion to live drag)
    private var leftDown: Boolean = false
    private var leftDownAtMs: Long = 0L
    private var leftDownX: Float = 0f
    private var leftDownY: Float = 0f
    private val leftPoints = ArrayList<PointPx>(32)

    // Live drag state (engaged only when dragging > 350ms or holding > 450ms)
    private var liveDragStroke: GestureDescription.StrokeDescription? = null
    private var dragLastX: Float = 0f
    private var dragLastY: Float = 0f
    private var gestureInFlight: Boolean = false
    private var pendingDragPoint: Pair<Float, Float>? = null
    private var pendingDragClose: Boolean = false
    private var lastLiveStepMs: Long = 0L

    private val gestureQueue = ArrayDeque<GestureDescription>()

    // Coalesced wheel state so rapid wheel ticks merge into one smooth scroll rather than queuing a burst.
    private var pendingWheelDx: Int = 0
    private var pendingWheelDy: Int = 0
    private var pendingWheelScreenW: Int = 0
    private var pendingWheelScreenH: Int = 0

    // Buffered touch trajectories for atomic tap / swipe / multi-finger pinch
    private data class TouchTrack(
        val pointerId: Int,
        val downAtMs: Long,
        val points: MutableList<PointPx>,
    )

    private val touchTracks = LinkedHashMap<Int, TouchTrack>()
    private var touchLivePointerId: Int? = null
    private var navAnchorOffset: Int? = null
    private var navAnchorWindowId: Int = -1

    private val holdPromoteRunnable = Runnable {
        if (leftDown && liveDragStroke == null && !gestureInFlight) {
            val heldMs = SystemClock.uptimeMillis() - leftDownAtMs
            if (heldMs >= ReverseGesturePlanner.LONG_PRESS_MS) {
                promoteLeftToLiveDrag()
            }
        }
        val liveTouchId = touchLivePointerId
        if (liveTouchId == null && touchTracks.size == 1 && liveDragStroke == null && !gestureInFlight) {
            val only = touchTracks.values.first()
            val heldMs = SystemClock.uptimeMillis() - only.downAtMs
            if (heldMs >= ReverseGesturePlanner.LONG_PRESS_MS) {
                promoteTouchToLiveDrag(only)
            }
        }
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                serviceInfo = serviceInfo?.apply {
                    flags = flags or AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
                }
            } catch (_: Throwable) {
            }
        }
        val (w, h) = screenBounds()
        cursorPxX = w * 0.5f
        cursorPxY = h * 0.5f
        instance = this
        _isRunning.value = true
        Log.i(TAG, "onServiceConnected: bounds=${w}x${h}")
    }

    override fun onUnbind(intent: Intent?): Boolean {
        clearState()
        _isRunning.value = false
        if (instance === this) instance = null
        Log.i(TAG, "onUnbind")
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        clearState()
        _isRunning.value = false
        if (instance === this) instance = null
        super.onDestroy()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    override fun onInterrupt() {}

    private fun clearState() {
        mainHandler.removeCallbacks(holdPromoteRunnable)
        leftDown = false
        leftPoints.clear()
        liveDragStroke = null
        gestureInFlight = false
        pendingDragPoint = null
        pendingDragClose = false
        gestureQueue.clear()
        pendingWheelDx = 0
        pendingWheelDy = 0
        pendingWheelScreenW = 0
        pendingWheelScreenH = 0
        touchTracks.clear()
        touchLivePointerId = null
        navAnchorOffset = null
        navAnchorWindowId = -1
    }

    private fun handleEvents(events: List<RemoteInputCmd>) {
        if (events.isEmpty()) return
        val (screenW, screenH) = screenBounds()
        val closedTouchBatch = ArrayList<TouchTrack>()
        var batchWheelDx = 0
        var batchWheelDy = 0

        fun flushWheelBatch() {
            if (batchWheelDx != 0 || batchWheelDy != 0) {
                handleWheel(batchWheelDx, batchWheelDy, screenW, screenH)
                batchWheelDx = 0
                batchWheelDy = 0
            }
        }

        fun flushTouchBatchIfReady() {
            if (touchTracks.isEmpty() && closedTouchBatch.isNotEmpty()) {
                val planned = ReverseGesturePlanner.planTouchGestureBatch(
                    closedTouchBatch.map {
                        val dur = (SystemClock.uptimeMillis() - it.downAtMs).coerceAtLeast(1L)
                        TouchPointerTrajectory(it.pointerId, it.points.toList(), dur)
                    },
                )
                closedTouchBatch.clear()
                dispatchMultiTouch(planned)
            }
        }

        for (cmd in events) {
            if (cmd !is RemoteInputCmd.Wheel) {
                flushWheelBatch()
            }
            when (cmd) {
                is RemoteInputCmd.Move -> {
                    val pt = ReverseGesturePlanner.normToPx(cmd.x, cmd.y, screenW, screenH)
                    cursorPxX = pt.x
                    cursorPxY = pt.y
                    if (leftDown) {
                        onLeftButtonMove(pt.x, pt.y)
                    }
                }
                is RemoteInputCmd.Button -> {
                    handleButton(cmd.mask, cmd.down)
                }
                is RemoteInputCmd.Wheel -> {
                    val cap = ReverseGesturePlanner.WHEEL_MAX_DETENTS
                    batchWheelDx = (batchWheelDx + cmd.dx).coerceIn(-cap, cap)
                    batchWheelDy = (batchWheelDy + cmd.dy).coerceIn(-cap, cap)
                }
                is RemoteInputCmd.Touch -> {
                    handleTouch(cmd, screenW, screenH, closedTouchBatch)
                    flushTouchBatchIfReady()
                }
                is RemoteInputCmd.Unicode -> {
                    handleUnicode(cmd.codepoint)
                }
                is RemoteInputCmd.DeviceAction -> {
                    if (leftDown || liveDragStroke != null || touchTracks.isNotEmpty() || touchLivePointerId != null) {
                        handleLeave(closedTouchBatch)
                    }
                    handleDeviceAction(cmd.action)
                }
                is RemoteInputCmd.Key -> {
                    handleKey(cmd)
                }
                RemoteInputCmd.Enter -> {
                    if (leftDown || liveDragStroke != null || touchTracks.isNotEmpty() || touchLivePointerId != null) {
                        handleLeave(closedTouchBatch)
                    }
                }
                RemoteInputCmd.Leave -> {
                    handleLeave(closedTouchBatch)
                }
            }
        }
        flushWheelBatch()
        flushTouchBatchIfReady()
    }

    private fun handleLeave(closedTouchBatch: MutableList<TouchTrack>) {
        mainHandler.removeCallbacks(holdPromoteRunnable)
        pendingWheelDx = 0
        pendingWheelDy = 0
        pendingWheelScreenW = 0
        pendingWheelScreenH = 0
        closedTouchBatch.clear()

        // A disconnected peer must not turn an unfinished press into a tap or
        // swipe. A live drag is different: its continued stroke must receive a
        // final non-continuing segment so Android releases the touch pointer.
        leftDown = false
        leftPoints.clear()

        // A queued accessibility gesture represents a remote hold that has
        // already ended. Drop it instead of replaying stale touch paths after
        // the peer leaves.
        gestureQueue.clear()
        val closeCoords = resolveLeaveCloseCoordinates(
            touchActive = touchLivePointerId != null,
            dragLastX = dragLastX,
            dragLastY = dragLastY,
            cursorX = cursorPxX,
            cursorY = cursorPxY,
        )
        when (planLiveDragLeave(liveDragStroke != null, gestureInFlight)) {
            LiveDragLeavePlan.NONE -> {
                pendingDragPoint = null
                pendingDragClose = false
            }
            LiveDragLeavePlan.CLOSE_NOW -> {
                pendingDragPoint = null
                pendingDragClose = false
                finishLiveDrag(closeCoords.first, closeCoords.second)
            }
            LiveDragLeavePlan.CLOSE_AFTER_CURRENT_GESTURE -> {
                pendingDragPoint = pendingDragPoint ?: closeCoords
                pendingDragClose = true
            }
        }
        touchTracks.clear()
        touchLivePointerId = null
        navAnchorOffset = null
        navAnchorWindowId = -1
    }

    private fun handleButton(mask: Int, down: Boolean) {
        when (mask) {
            BTN_LEFT -> {
                if (down) {
                    pendingWheelDx = 0
                    pendingWheelDy = 0
                    if (!leftDown) {
                        leftDown = true
                        leftDownAtMs = SystemClock.uptimeMillis()
                        leftDownX = cursorPxX
                        leftDownY = cursorPxY
                        leftPoints.clear()
                        leftPoints.add(PointPx(cursorPxX, cursorPxY))
                        if (!(liveDragStroke != null && pendingDragClose)) {
                            pendingDragPoint = null
                            pendingDragClose = false
                        }
                        mainHandler.removeCallbacks(holdPromoteRunnable)
                        mainHandler.postDelayed(holdPromoteRunnable, ReverseGesturePlanner.LONG_PRESS_MS)
                    }
                } else if (leftDown) {
                    leftDown = false
                    mainHandler.removeCallbacks(holdPromoteRunnable)
                    val elapsedMs = SystemClock.uptimeMillis() - leftDownAtMs
                    val plan = ReverseGesturePlanner.planLeftMouseRelease(
                        downX = leftDownX,
                        downY = leftDownY,
                        endX = cursorPxX,
                        endY = cursorPxY,
                        rawPoints = leftPoints,
                        elapsedMs = elapsedMs,
                        liveDragActive = liveDragStroke != null || gestureInFlight && pendingDragPoint != null,
                    )
                    leftPoints.clear()
                    when (plan) {
                        is PlannedMouseRelease.Tap -> dispatchTap(plan.x, plan.y, plan.durationMs)
                        is PlannedMouseRelease.Swipe -> dispatchPolyline(plan.points, plan.durationMs)
                        PlannedMouseRelease.CloseLiveDrag -> finishLiveDrag(cursorPxX, cursorPxY)
                    }
                }
            }
            BTN_RIGHT, BTN_MIDDLE, BTN_X1, BTN_X2 -> {
                if (down) {
                    when (ReverseGesturePlanner.mouseButtonToDeviceAction(mask)) {
                        ReverseGesturePlanner.DEVICE_ACTION_BACK ->
                            performGlobalLogged(GLOBAL_ACTION_BACK, "btn_back")
                        ReverseGesturePlanner.DEVICE_ACTION_HOME ->
                            performGlobalLogged(GLOBAL_ACTION_HOME, "btn_home")
                        ReverseGesturePlanner.DEVICE_ACTION_RECENTS ->
                            performGlobalLogged(GLOBAL_ACTION_RECENTS, "btn_recents")
                        ReverseGesturePlanner.DEVICE_ACTION_NOTIFICATIONS ->
                            performGlobalLogged(GLOBAL_ACTION_NOTIFICATIONS, "btn_notifications")
                    }
                }
            }
        }
    }

    private fun onLeftButtonMove(px: Float, py: Float) {
        if (liveDragStroke != null) {
            stepLiveDrag(px, py)
            return
        }
        val last = leftPoints.lastOrNull()
        if (last == null || hypot(px - last.x, py - last.y) >= 2f) {
            leftPoints.add(PointPx(px, py))
        }
        val elapsedMs = SystemClock.uptimeMillis() - leftDownAtMs
        if (elapsedMs >= ReverseGesturePlanner.LIVE_DRAG_SWITCH_MS &&
            ReverseGesturePlanner.pathLength(leftPoints) > ReverseGesturePlanner.DRAG_SLOP_PX
        ) {
            promoteLeftToLiveDrag()
        }
    }

    private fun promoteLeftToLiveDrag() {
        if (liveDragStroke != null || gestureInFlight) return
        mainHandler.removeCallbacks(holdPromoteRunnable)
        val path = buildPath(leftPoints)
        val stroke = GestureDescription.StrokeDescription(
            path,
            0L,
            ReverseGesturePlanner.LIVE_STEP_MS,
            true,
        )
        val endPt = leftPoints.lastOrNull() ?: PointPx(cursorPxX, cursorPxY)
        liveDragStroke = stroke
        dragLastX = endPt.x
        dragLastY = endPt.y
        lastLiveStepMs = SystemClock.uptimeMillis()
        dispatchNextGesture(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun promoteTouchToLiveDrag(track: TouchTrack) {
        if (liveDragStroke != null || gestureInFlight) return
        touchLivePointerId = track.pointerId
        val path = buildPath(track.points)
        val stroke = GestureDescription.StrokeDescription(
            path,
            0L,
            ReverseGesturePlanner.LIVE_STEP_MS,
            true,
        )
        val endPt = track.points.lastOrNull() ?: PointPx(cursorPxX, cursorPxY)
        liveDragStroke = stroke
        dragLastX = endPt.x
        dragLastY = endPt.y
        lastLiveStepMs = SystemClock.uptimeMillis()
        dispatchNextGesture(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun stepLiveDrag(px: Float, py: Float) {
        val now = SystemClock.uptimeMillis()
        if (gestureInFlight || now - lastLiveStepMs < ReverseGesturePlanner.LIVE_STEP_MS) {
            pendingDragPoint = px to py
            return
        }
        val prev = liveDragStroke ?: return
        if (hypot(px - dragLastX, py - dragLastY) < 1f) {
            return
        }
        val path = Path().apply {
            moveTo(dragLastX, dragLastY)
            lineTo(px, py)
        }
        val next = prev.continueStroke(path, 0L, ReverseGesturePlanner.LIVE_STEP_MS, true)
        liveDragStroke = next
        dragLastX = px
        dragLastY = py
        lastLiveStepMs = now
        dispatchNextGesture(GestureDescription.Builder().addStroke(next).build())
    }

    private fun finishLiveDrag(px: Float, py: Float) {
        if (gestureInFlight) {
            pendingDragPoint = px to py
            pendingDragClose = true
            return
        }
        val stroke = liveDragStroke ?: return
        val path = Path().apply {
            moveTo(dragLastX, dragLastY)
            if (hypot(px - dragLastX, py - dragLastY) >= 1f) {
                lineTo(px, py)
            }
        }
        val closing = stroke.continueStroke(path, 0L, ReverseGesturePlanner.LIVE_STEP_MS, false)
        liveDragStroke = null
        pendingDragPoint = null
        pendingDragClose = false
        dispatchNextGesture(GestureDescription.Builder().addStroke(closing).build())
    }

    private fun dispatchTap(px: Float, py: Float, durationMs: Long = ReverseGesturePlanner.TAP_DURATION_MS) {
        val path = Path().apply { moveTo(px, py) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs.coerceAtLeast(25L), false)
        enqueueOrDispatch(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun dispatchPolyline(points: List<PointPx>, durationMs: Long) {
        if (points.isEmpty()) return
        val path = buildPath(points)
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs.coerceAtLeast(30L), false)
        enqueueOrDispatch(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun dispatchMultiTouch(trajectories: List<TouchPointerTrajectory>) {
        if (trajectories.isEmpty()) return
        val maxStrokes = GestureDescription.getMaxStrokeCount()
        val builder = GestureDescription.Builder()
        var added = 0
        for (t in trajectories.take(maxStrokes)) {
            if (t.points.isEmpty()) continue
            val path = buildPath(t.points)
            val stroke = GestureDescription.StrokeDescription(path, 0L, t.durationMs.coerceAtLeast(30L), false)
            builder.addStroke(stroke)
            added++
        }
        if (added > 0) {
            enqueueOrDispatch(builder.build())
        }
    }

    private fun buildPath(points: List<PointPx>): Path {
        val path = Path()
        val first = points.first()
        path.moveTo(first.x, first.y)
        var lastX = first.x
        var lastY = first.y
        for (i in 1 until points.size) {
            val pt = points[i]
            if (hypot(pt.x - lastX, pt.y - lastY) >= 0.5f) {
                path.lineTo(pt.x, pt.y)
                lastX = pt.x
                lastY = pt.y
            }
        }
        return path
    }

    private fun handleWheel(dx: Int, dy: Int, screenW: Int, screenH: Int) {
        if (dx == 0 && dy == 0) return
        if (shouldDeferWheelGesture(gestureInFlight, liveDragStroke != null, gestureQueue.isNotEmpty())) {
            val cap = ReverseGesturePlanner.WHEEL_MAX_DETENTS
            pendingWheelDx = (pendingWheelDx + dx).coerceIn(-cap, cap)
            pendingWheelDy = (pendingWheelDy + dy).coerceIn(-cap, cap)
            pendingWheelScreenW = screenW
            pendingWheelScreenH = screenH
            return
        }
        dispatchWheelNow(dx, dy, screenW, screenH)
    }

    private fun dispatchWheelNow(dx: Int, dy: Int, screenW: Int, screenH: Int) {
        val plan = ReverseGesturePlanner.computeWheelSwipe(
            cursorX = cursorPxX,
            cursorY = cursorPxY,
            dx = dx,
            dy = dy,
            screenW = screenW,
            screenH = screenH,
        ) ?: return
        val path = Path().apply {
            moveTo(plan.startX, plan.startY)
            lineTo(plan.endX, plan.endY)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, plan.durationMs, false)
        dispatchNextGesture(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun handleTouch(
        cmd: RemoteInputCmd.Touch,
        screenW: Int,
        screenH: Int,
        closedTouchBatch: MutableList<TouchTrack>,
    ) {
        val pt = ReverseGesturePlanner.normToPx(cmd.x, cmd.y, screenW, screenH)
        when (cmd.action) {
            TOUCH_ACTION_DOWN -> {
                pendingWheelDx = 0
                pendingWheelDy = 0
                val existing = touchTracks[cmd.pointerId]
                if (existing != null) {
                    if (touchLivePointerId == cmd.pointerId && liveDragStroke != null) {
                        stepLiveDrag(pt.x, pt.y)
                        return
                    }
                    val last = existing.points.lastOrNull()
                    if (last == null || hypot(pt.x - last.x, pt.y - last.y) >= 2f) {
                        existing.points.add(pt)
                    }
                    return
                }
                if (touchTracks.size >= GestureDescription.getMaxStrokeCount()) return
                val livePointerId = touchLivePointerId
                if (livePointerId != null || (touchTracks.isNotEmpty() && liveDragStroke != null)) {
                    // Finish any active single-finger live drag cleanly before switching to multi-touch,
                    // and remove the finished live drag pointer from touchTracks so finger 1 is not
                    // replayed as a spurious gesture on TOUCH_ACTION_UP.
                    val anchorX = dragLastX
                    val anchorY = dragLastY
                    touchLivePointerId = null
                    finishLiveDrag(anchorX, anchorY)
                    if (livePointerId != null) {
                        touchTracks.remove(livePointerId)
                    }
                }
                val track = TouchTrack(
                    pointerId = cmd.pointerId,
                    downAtMs = SystemClock.uptimeMillis(),
                    points = mutableListOf(pt),
                )
                touchTracks[cmd.pointerId] = track
                if (touchTracks.size == 1) {
                    mainHandler.removeCallbacks(holdPromoteRunnable)
                    mainHandler.postDelayed(holdPromoteRunnable, ReverseGesturePlanner.LONG_PRESS_MS)
                } else {
                    mainHandler.removeCallbacks(holdPromoteRunnable)
                }
            }
            TOUCH_ACTION_MOVE -> {
                val track = touchTracks[cmd.pointerId] ?: return
                if (touchLivePointerId == cmd.pointerId && liveDragStroke != null) {
                    stepLiveDrag(pt.x, pt.y)
                    return
                }
                val last = track.points.lastOrNull()
                if (last == null || hypot(pt.x - last.x, pt.y - last.y) >= 2f) {
                    track.points.add(pt)
                }
                if (touchTracks.size == 1 &&
                    touchLivePointerId == null &&
                    (SystemClock.uptimeMillis() - track.downAtMs) >= ReverseGesturePlanner.LIVE_DRAG_SWITCH_MS &&
                    ReverseGesturePlanner.pathLength(track.points) > ReverseGesturePlanner.DRAG_SLOP_PX
                ) {
                    mainHandler.removeCallbacks(holdPromoteRunnable)
                    promoteTouchToLiveDrag(track)
                }
            }
            TOUCH_ACTION_UP -> {
                val track = touchTracks.remove(cmd.pointerId) ?: return
                mainHandler.removeCallbacks(holdPromoteRunnable)
                if (touchLivePointerId == cmd.pointerId) {
                    touchLivePointerId = null
                    finishLiveDrag(pt.x, pt.y)
                    return
                }
                val last = track.points.lastOrNull()
                if (last == null || hypot(pt.x - last.x, pt.y - last.y) >= 1f) {
                    track.points.add(pt)
                }
                closedTouchBatch.add(track)
            }
            TOUCH_ACTION_CANCEL -> {
                touchTracks.remove(cmd.pointerId) ?: return
                mainHandler.removeCallbacks(holdPromoteRunnable)
                if (touchLivePointerId == cmd.pointerId) {
                    touchLivePointerId = null
                    finishLiveDrag(dragLastX, dragLastY)
                }
            }
        }
    }

    private fun enqueueOrDispatch(gesture: GestureDescription) {
        if (gestureInFlight) {
            if (gestureQueue.size < MAX_GESTURE_QUEUE) {
                gestureQueue.addLast(gesture)
            }
            return
        }
        dispatchNextGesture(gesture)
    }

    private fun dispatchNextGesture(gesture: GestureDescription) {
        gestureInFlight = true
        val accepted = try {
            dispatchGesture(
                gesture,
                object : GestureResultCallback() {
                    override fun onCompleted(gestureDescription: GestureDescription?) {
                        onGestureFinished(cancelled = false)
                    }

                    override fun onCancelled(gestureDescription: GestureDescription?) {
                        Log.w(TAG, "dispatchGesture onCancelled")
                        onGestureFinished(cancelled = true)
                    }
                },
                mainHandler,
            )
        } catch (t: Throwable) {
            Log.w(TAG, "dispatchGesture threw: ${t.message}")
            false
        }
        if (!accepted) {
            Log.w(TAG, "dispatchGesture returned false (rejected by framework)")
            onGestureFinished(cancelled = true)
        }
    }

    private fun onGestureFinished(cancelled: Boolean) {
        gestureInFlight = false
        if (cancelled) {
            liveDragStroke = null
            pendingDragPoint = null
            pendingDragClose = false
            pendingWheelDx = 0
            pendingWheelDy = 0
            touchLivePointerId = null
            touchTracks.clear()
        } else {
            val pendingPt = pendingDragPoint
            val shouldClose = pendingDragClose
            pendingDragPoint = null
            pendingDragClose = false
            if (shouldClose && liveDragStroke != null) {
                val target = pendingPt ?: (cursorPxX to cursorPxY)
                finishLiveDrag(target.first, target.second)
                return
            }
            if ((leftDown || touchLivePointerId != null) && pendingPt != null && liveDragStroke != null) {
                stepLiveDrag(pendingPt.first, pendingPt.second)
                return
            }
        }
        val queued = gestureQueue.pollFirst()
        if (queued != null) {
            dispatchNextGesture(queued)
        } else if (liveDragStroke == null && (pendingWheelDx != 0 || pendingWheelDy != 0)) {
            val wdx = pendingWheelDx
            val wdy = pendingWheelDy
            pendingWheelDx = 0
            pendingWheelDy = 0
            if (pendingWheelScreenW > 0 && pendingWheelScreenH > 0) {
                dispatchWheelNow(wdx, wdy, pendingWheelScreenW, pendingWheelScreenH)
            }
        }
    }

    private fun handleUnicode(codepoint: Int) {
        if (!Character.isValidCodePoint(codepoint) || codepoint == 0) return
        val text = String(Character.toChars(codepoint))

        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.commitText(text, 1, null)
                    return
                }
            } catch (_: Throwable) {
            }
        }

        val root = rootInActiveWindow ?: return
        val focus = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        val plan = TetherlyInputTextPolicy.planInsert(
            existingText = focus.text?.toString(),
            isShowingHintText = focus.isShowingHintText,
            isEditable = focus.isEditable,
            isPassword = focus.isPassword,
            selectionStart = focus.textSelectionStart,
            selectionEnd = focus.textSelectionEnd,
            insertText = text,
        ) ?: return
        applyTextEditPlan(focus, plan)
    }

    private fun handleKey(cmd: RemoteInputCmd.Key) {
        if (!cmd.down) return
        val ctrlOnly = (cmd.mods and MOD_CTRL) != 0 && (cmd.mods and (MOD_ALT or MOD_WIN)) == 0
        if (ctrlOnly) {
            when (cmd.code) {
                VK_A -> {
                    performSelectAll()
                    return
                }
                VK_C -> {
                    performClipboardAction(AccessibilityNodeInfo.ACTION_COPY, android.R.id.copy, requireEditable = false)
                    return
                }
                VK_V -> {
                    performClipboardAction(AccessibilityNodeInfo.ACTION_PASTE, android.R.id.paste, requireEditable = true)
                    return
                }
                VK_X -> {
                    performClipboardAction(AccessibilityNodeInfo.ACTION_CUT, android.R.id.cut, requireEditable = true)
                    return
                }
                VK_HOME, VK_END, VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN -> {
                    performNavigationKey(
                        vkCode = cmd.code,
                        extendSelection = (cmd.mods and MOD_SHIFT) != 0,
                        jumpDocument = true,
                    )
                    return
                }
            }
        }
        when (cmd.code) {
            VK_BACK -> {
                navAnchorOffset = null
                deleteAroundCursor(before = 1, after = 0)
            }
            VK_DELETE -> {
                navAnchorOffset = null
                deleteAroundCursor(before = 0, after = 1)
            }
            VK_RETURN -> {
                navAnchorOffset = null
                handleReturnKey()
            }
            VK_ESCAPE -> {
                navAnchorOffset = null
                performGlobalLogged(GLOBAL_ACTION_BACK, "key_escape_back")
            }
            VK_HOME -> {
                val handled = performNavigationKey(
                    vkCode = VK_HOME,
                    extendSelection = (cmd.mods and MOD_SHIFT) != 0,
                    jumpDocument = false,
                )
                if (!handled && (cmd.mods and (MOD_SHIFT or MOD_CTRL or MOD_ALT or MOD_WIN)) == 0) {
                    performGlobalLogged(GLOBAL_ACTION_HOME, "key_home")
                }
            }
            VK_END, VK_LEFT, VK_UP, VK_RIGHT, VK_DOWN -> {
                if ((cmd.mods and (MOD_ALT or MOD_WIN)) == 0) {
                    performNavigationKey(
                        vkCode = cmd.code,
                        extendSelection = (cmd.mods and MOD_SHIFT) != 0,
                        jumpDocument = false,
                    )
                }
            }
            VK_TAB -> {
                navAnchorOffset = null
                handleUnicode('\t'.code)
            }
            else -> {
                if ((cmd.mods and (MOD_CTRL or MOD_ALT or MOD_WIN)) == 0) {
                    vkToPrintableChar(cmd.code, (cmd.mods and MOD_SHIFT) != 0)?.let { ch ->
                        navAnchorOffset = null
                        handleUnicode(ch.code)
                    }
                }
            }
        }
    }

    private fun performSelectAll(): Boolean {
        navAnchorOffset = null
        val focus = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (focus != null) {
            val plan = TetherlyInputTextPolicy.planSelectAll(
                existingText = focus.text?.toString(),
                isShowingHintText = focus.isShowingHintText,
                isEditable = focus.isEditable,
            )
            if (plan != null) {
                val args = Bundle().apply {
                    putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, plan.selectionStart)
                    putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, plan.selectionEnd)
                }
                if (focus.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, args)) {
                    return true
                }
            }
        }
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.performContextMenuAction(android.R.id.selectAll)
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        return false
    }

    private fun performClipboardAction(
        a11yAction: Int,
        contextMenuId: Int,
        requireEditable: Boolean,
    ): Boolean {
        navAnchorOffset = null
        val focus = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (focus != null && (!requireEditable || focus.isEditable)) {
            if (focus.performAction(a11yAction)) {
                return true
            }
        }
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.performContextMenuAction(contextMenuId)
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        return false
    }

    private fun performNavigationKey(
        vkCode: Int,
        extendSelection: Boolean,
        jumpDocument: Boolean,
    ): Boolean {
        val focus = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (focus != null && focus.isEditable) {
            val winId = focus.windowId
            if (navAnchorWindowId != winId) {
                navAnchorOffset = null
                navAnchorWindowId = winId
            }
            val currentStart = focus.textSelectionStart
            val currentEnd = focus.textSelectionEnd
            val baseLen = if (focus.isShowingHintText) 0 else focus.text?.length ?: 0
            val activeAnchor = if (extendSelection) {
                navAnchorOffset ?: (if (currentStart >= 0) currentStart else baseLen).coerceIn(0, baseLen).also {
                    navAnchorOffset = it
                }
            } else {
                navAnchorOffset = null
                null
            }
            val plan = TetherlyInputTextPolicy.planNavigation(
                existingText = focus.text?.toString(),
                isShowingHintText = focus.isShowingHintText,
                isEditable = focus.isEditable,
                selectionStart = currentStart,
                selectionEnd = currentEnd,
                keyCode = vkCode,
                extendSelection = extendSelection,
                jumpDocument = jumpDocument,
                anchorOverride = activeAnchor,
            )
            if (plan != null) {
                val args = Bundle().apply {
                    putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, plan.selectionStart)
                    putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, plan.selectionEnd)
                }
                if (focus.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, args)) {
                    return true
                }
            }
        } else {
            navAnchorOffset = null
        }

        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                val androidKey = vkToAndroidNavKeyCode(vkCode)
                if (ic != null && androidKey != null) {
                    val now = SystemClock.uptimeMillis()
                    val meta = if (extendSelection) {
                        android.view.KeyEvent.META_SHIFT_ON or android.view.KeyEvent.META_SHIFT_LEFT_ON
                    } else {
                        0
                    }
                    ic.sendKeyEvent(
                        android.view.KeyEvent(
                            now,
                            now,
                            android.view.KeyEvent.ACTION_DOWN,
                            androidKey,
                            0,
                            meta,
                        ),
                    )
                    ic.sendKeyEvent(
                        android.view.KeyEvent(
                            now,
                            now,
                            android.view.KeyEvent.ACTION_UP,
                            androidKey,
                            0,
                            meta,
                        ),
                    )
                    return true
                }
            } catch (_: Throwable) {
            }
        }
        return false
    }

    private fun vkToAndroidNavKeyCode(vkCode: Int): Int? = when (vkCode) {
        VK_LEFT -> android.view.KeyEvent.KEYCODE_DPAD_LEFT
        VK_UP -> android.view.KeyEvent.KEYCODE_DPAD_UP
        VK_RIGHT -> android.view.KeyEvent.KEYCODE_DPAD_RIGHT
        VK_DOWN -> android.view.KeyEvent.KEYCODE_DPAD_DOWN
        VK_HOME -> android.view.KeyEvent.KEYCODE_MOVE_HOME
        VK_END -> android.view.KeyEvent.KEYCODE_MOVE_END
        else -> null
    }

    private fun deleteAroundCursor(before: Int, after: Int) {
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.deleteSurroundingText(before, after)
                    return
                }
            } catch (_: Throwable) {
            }
        }
        val root = rootInActiveWindow ?: return
        val focus = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        val plan = TetherlyInputTextPolicy.planDelete(
            existingText = focus.text?.toString(),
            isShowingHintText = focus.isShowingHintText,
            isEditable = focus.isEditable,
            isPassword = focus.isPassword,
            selectionStart = focus.textSelectionStart,
            selectionEnd = focus.textSelectionEnd,
            beforeLength = before,
            afterLength = after,
        ) ?: return
        applyTextEditPlan(focus, plan)
    }

    private fun applyTextEditPlan(focus: AccessibilityNodeInfo, plan: TextEditPlan) {
        val setTextArgs = Bundle().apply {
            putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                plan.newText,
            )
        }
        if (focus.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, setTextArgs)) {
            val selArgs = Bundle().apply {
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, plan.newSelectionStart)
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, plan.newSelectionEnd)
            }
            focus.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, selArgs)
        }
    }

    private fun handleReturnKey() {
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val im = inputMethod
                val ic = im?.currentInputConnection
                if (ic != null) {
                    val info = im.currentInputEditorInfo
                    val inputType = info?.inputType ?: 0
                    val isMultiLine = (inputType and InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0
                    val imeAction = (info?.imeOptions ?: 0) and EditorInfo.IME_MASK_ACTION
                    if (!isMultiLine &&
                        imeAction != EditorInfo.IME_ACTION_NONE &&
                        imeAction != EditorInfo.IME_ACTION_UNSPECIFIED
                    ) {
                        ic.performEditorAction(imeAction)
                    } else {
                        ic.commitText("\n", 1, null)
                    }
                    return
                }
            } catch (_: Throwable) {
            }
        }
        handleUnicode('\n'.code)
    }

    private fun vkToPrintableChar(code: Int, shift: Boolean): Char? = when (code) {
        VK_SPACE -> ' '
        in 0x30..0x39 -> if (shift) ")!@#$%^&*("[code - 0x30] else ('0'.code + (code - 0x30)).toChar()
        in 0x41..0x5A -> {
            val base = if (shift) 'A'.code else 'a'.code
            (base + (code - 0x41)).toChar()
        }
        0xBA -> if (shift) ':' else ';'
        0xBB -> if (shift) '+' else '='
        0xBC -> if (shift) '<' else ','
        0xBD -> if (shift) '_' else '-'
        0xBE -> if (shift) '>' else '.'
        0xBF -> if (shift) '?' else '/'
        0xC0 -> if (shift) '~' else '`'
        0xDB -> if (shift) '{' else '['
        0xDC -> if (shift) '|' else '\\'
        0xDD -> if (shift) '}' else ']'
        0xDE -> if (shift) '"' else '\''
        else -> null
    }

    private fun performGlobalLogged(action: Int, name: String) {
        val ok = try {
            performGlobalAction(action)
        } catch (t: Throwable) {
            Log.w(TAG, "performGlobalAction($name) threw: ${t.message}")
            false
        }
        if (!ok) {
            Log.w(TAG, "performGlobalAction($name) returned false")
        }
    }

    private fun handleDeviceAction(action: Int) {
        when (action) {
            DEVICE_ACTION_BACK -> performGlobalLogged(GLOBAL_ACTION_BACK, "back")
            DEVICE_ACTION_HOME -> performGlobalLogged(GLOBAL_ACTION_HOME, "home")
            DEVICE_ACTION_RECENTS, DEVICE_ACTION_APP_SWITCH ->
                performGlobalLogged(GLOBAL_ACTION_RECENTS, "recents")
            DEVICE_ACTION_NOTIFICATIONS ->
                performGlobalLogged(GLOBAL_ACTION_NOTIFICATIONS, "notifications")
            DEVICE_ACTION_QUICK_SETTINGS ->
                performGlobalLogged(GLOBAL_ACTION_QUICK_SETTINGS, "quick_settings")
            DEVICE_ACTION_POWER -> performGlobalLogged(GLOBAL_ACTION_POWER_DIALOG, "power")
            DEVICE_ACTION_VOLUME_UP -> adjustMusicVolume(this, AudioManager.ADJUST_RAISE)
            DEVICE_ACTION_VOLUME_DOWN -> adjustMusicVolume(this, AudioManager.ADJUST_LOWER)
            DEVICE_ACTION_ROTATE -> toggleRotationIfPermitted(this)
            DEVICE_ACTION_LOCK_SCREEN -> {
                if (Build.VERSION.SDK_INT >= 28) {
                    performGlobalLogged(GLOBAL_ACTION_LOCK_SCREEN, "lock_screen")
                }
            }
        }
    }

    private fun screenBounds(): Pair<Int, Int> {
        val dm = getSystemService(DisplayManager::class.java)
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val wm = getSystemService(WindowManager::class.java)
        val dpi = resources.configuration.densityDpi.coerceAtLeast(DisplayMetricsPolicy.MIN_DPI)

        var logicalW = 0
        var logicalH = 0
        if (Build.VERSION.SDK_INT >= 30 && wm != null) {
            try {
                val b = wm.maximumWindowMetrics.bounds
                logicalW = b.width()
                logicalH = b.height()
            } catch (_: Throwable) {
            }
        }
        if (logicalW < DisplayMetricsPolicy.MIN_VALID_DIM || logicalH < DisplayMetricsPolicy.MIN_VALID_DIM) {
            val targetDisplay = display ?: @Suppress("DEPRECATION") wm?.defaultDisplay
            if (targetDisplay != null) {
                try {
                    val metrics = DisplayMetrics()
                    @Suppress("DEPRECATION")
                    targetDisplay.getRealMetrics(metrics)
                    logicalW = metrics.widthPixels
                    logicalH = metrics.heightPixels
                } catch (_: Throwable) {
                }
            }
        }
        val mode = display?.mode
        val resolved = DisplayMetricsPolicy.resolveLogicalDimensions(
            logicalWidth = logicalW,
            logicalHeight = logicalH,
            physicalWidth = mode?.physicalWidth ?: 0,
            physicalHeight = mode?.physicalHeight ?: 0,
            rotation = display?.rotation ?: Surface.ROTATION_0,
            dpi = dpi,
        )
        return resolved.width to resolved.height
    }

    companion object {
        private const val TAG = "TetherlyInput"

        private val _isRunning = MutableStateFlow(false)
        val isRunning: StateFlow<Boolean> = _isRunning.asStateFlow()

        @Volatile
        private var instance: TetherlyInputService? = null

        fun dispatch(events: List<RemoteInputCmd>) {
            val svc = instance ?: return
            if (events.isEmpty()) return
            val copy = events.toList()
            svc.mainHandler.post { svc.handleEvents(copy) }
        }

        /**
         * Executes hardware-only actions (`VOLUME_UP`, `VOLUME_DOWN`, `ROTATE` with WRITE_SETTINGS)
         * even while AccessibilityService is disabled. Returns `true` if any remaining command
         * required the AccessibilityService (tap/swipe/nav/key).
         */
        fun handleFallbackWithoutAccessibility(ctx: Context, events: List<RemoteInputCmd>): Boolean {
            var neededAccessibility = false
            for (cmd in events) {
                when (cmd) {
                    is RemoteInputCmd.DeviceAction -> when (cmd.action) {
                        DEVICE_ACTION_VOLUME_UP -> adjustMusicVolume(ctx, AudioManager.ADJUST_RAISE)
                        DEVICE_ACTION_VOLUME_DOWN -> adjustMusicVolume(ctx, AudioManager.ADJUST_LOWER)
                        DEVICE_ACTION_ROTATE -> {
                            if (!toggleRotationIfPermitted(ctx)) neededAccessibility = true
                        }
                        else -> neededAccessibility = true
                    }
                    is RemoteInputCmd.Button,
                    is RemoteInputCmd.Touch,
                    is RemoteInputCmd.Wheel,
                    is RemoteInputCmd.Key,
                    is RemoteInputCmd.Unicode -> neededAccessibility = true
                    else -> {}
                }
            }
            return neededAccessibility
        }

        private fun adjustMusicVolume(ctx: Context, direction: Int) {
            try {
                val am = ctx.getSystemService(AudioManager::class.java)
                am?.adjustStreamVolume(AudioManager.STREAM_MUSIC, direction, AudioManager.FLAG_SHOW_UI)
            } catch (_: Throwable) {
            }
        }

        private fun toggleRotationIfPermitted(ctx: Context): Boolean {
            return try {
                if (!Settings.System.canWrite(ctx)) return false
                val cr = ctx.contentResolver
                val current = Settings.System.getInt(cr, Settings.System.USER_ROTATION, Surface.ROTATION_0)
                val next = if (current == Surface.ROTATION_0) Surface.ROTATION_90 else Surface.ROTATION_0
                Settings.System.putInt(cr, Settings.System.ACCELEROMETER_ROTATION, 0)
                Settings.System.putInt(cr, Settings.System.USER_ROTATION, next)
                true
            } catch (_: Throwable) {
                false
            }
        }

        private const val BTN_LEFT = 1
        private const val BTN_RIGHT = 2
        private const val BTN_MIDDLE = 4
        private const val BTN_X1 = 8
        private const val BTN_X2 = 16

        private const val TOUCH_ACTION_DOWN = 0
        private const val TOUCH_ACTION_MOVE = 1
        private const val TOUCH_ACTION_UP = 2
        private const val TOUCH_ACTION_CANCEL = 3

        private const val DEVICE_ACTION_BACK = 1
        private const val DEVICE_ACTION_HOME = 2
        private const val DEVICE_ACTION_RECENTS = 3
        private const val DEVICE_ACTION_NOTIFICATIONS = 4
        private const val DEVICE_ACTION_QUICK_SETTINGS = 5
        private const val DEVICE_ACTION_POWER = 6
        private const val DEVICE_ACTION_VOLUME_UP = 7
        private const val DEVICE_ACTION_VOLUME_DOWN = 8
        private const val DEVICE_ACTION_ROTATE = 9
        private const val DEVICE_ACTION_LOCK_SCREEN = 10
        private const val DEVICE_ACTION_APP_SWITCH = 11

        private const val VK_BACK = 0x08
        private const val VK_TAB = 0x09
        private const val VK_RETURN = 0x0D
        private const val VK_ESCAPE = 0x1B
        private const val VK_SPACE = 0x20
        private const val VK_END = 0x23
        private const val VK_HOME = 0x24
        private const val VK_LEFT = 0x25
        private const val VK_UP = 0x26
        private const val VK_RIGHT = 0x27
        private const val VK_DOWN = 0x28
        private const val VK_DELETE = 0x2E
        private const val VK_A = 0x41
        private const val VK_C = 0x43
        private const val VK_V = 0x56
        private const val VK_X = 0x58

        private const val MOD_SHIFT = 1
        private const val MOD_CTRL = 2
        private const val MOD_ALT = 4
        private const val MOD_WIN = 8

        private const val MAX_GESTURE_QUEUE = 64
    }
}
