package app.tetherly

import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.pow
import kotlin.math.roundToInt

enum class ControlMode {
    TRACKPAD,
    DIRECT_TOUCH,
}

enum class TwoFingerGestureMode {
    UNDECIDED,
    PINCH_PAN,
    SCROLL,
}

data class GesturePoint(
    val x: Float,
    val y: Float,
)

data class ViewportTransform(
    val containerW: Float,
    val containerH: Float,
    val rectLeft: Float,
    val rectTop: Float,
    val rectW: Float,
    val rectH: Float,
)

data class GestureTimerPlan(
    val scheduleLongPress: Boolean,
    val scheduleDirectTouchCommit: Boolean,
)

data class GestureFrameResult(
    val renderChanged: Boolean = false,
    val cancelLongPress: Boolean = false,
    val cancelDirectTouchCommit: Boolean = false,
    val gestureFinished: Boolean = false,
)

/**
 * Pure-Kotlin gesture disambiguation state machine for `RemoteDesktopActivity`.
 *
 * Handles:
 * - Trackpad tap, double-tap drag, stationary long-press right-click timer,
 *   and 2/3-finger taps.
 * - Direct-touch single-finger disambiguation window (~50ms or movement > touchSlop)
 *   so multi-touch gestures never emit a spurious `BTN_LEFT` click.
 * - Two-finger mode locking (`PINCH_PAN` vs `SCROLL`) from initial span change vs
 *   centroid translation ratio, keeping 2-finger wheel usable even when zoomed in.
 */
class RdGestureStateMachine(
    private val controller: TouchTrackpadController,
    private val touchSlopPx: Float,
    private val doubleTapTimeoutMs: Long,
    val longPressTimeoutMs: Long = 400L,
    val directTouchDisambiguationMs: Long = DEFAULT_DIRECT_TOUCH_DISAMBIGUATION_MS,
) {
    var dragVisualActive: Boolean = false
        private set

    var twoFingerMode: TwoFingerGestureMode = TwoFingerGestureMode.UNDECIDED
        private set

    private var lastTapUpTimeMs: Long = 0L
    private var activeGesture: Boolean = false
    private var gestureMode: ControlMode = ControlMode.TRACKPAD
    private var downTimeMs: Long = 0L
    private var lastMoveTimeMs: Long = 0L
    private var maxPointers: Int = 0
    private var totalTravelPx: Float = 0f
    private var longPressTriggered: Boolean = false
    private var dragStarted: Boolean = false
    private var isDoubleTapCandidate: Boolean = false
    private var lastSinglePos: GesturePoint = GesturePoint(0f, 0f)

    private var directTouchPending: Boolean = false
    private var directTouchCommitted: Boolean = false
    private var directTouchDownPos: GesturePoint = GesturePoint(0f, 0f)

    private var anchorCentroid: GesturePoint = GesturePoint(0f, 0f)
    private var anchorSpan: Float = 0f
    private var prevCentroid: GesturePoint = GesturePoint(0f, 0f)
    private var lastTravelCentroid: GesturePoint = GesturePoint(0f, 0f)
    private var prevSpan: Float = 0f

    fun onDown(
        pos: GesturePoint,
        nowMs: Long,
        controlMode: ControlMode,
    ): GestureTimerPlan {
        activeGesture = true
        gestureMode = controlMode
        downTimeMs = nowMs
        lastMoveTimeMs = nowMs
        maxPointers = 1
        totalTravelPx = 0f
        longPressTriggered = false
        dragStarted = false
        dragVisualActive = false
        isDoubleTapCandidate = controlMode == ControlMode.TRACKPAD &&
            lastTapUpTimeMs > 0L &&
            (nowMs - lastTapUpTimeMs) in 0L..doubleTapTimeoutMs

        lastSinglePos = pos
        anchorCentroid = pos
        prevCentroid = pos
        lastTravelCentroid = pos
        anchorSpan = 0f
        prevSpan = 0f
        twoFingerMode = TwoFingerGestureMode.UNDECIDED

        if (controlMode == ControlMode.DIRECT_TOUCH) {
            directTouchPending = true
            directTouchCommitted = false
            directTouchDownPos = pos
            return GestureTimerPlan(
                scheduleLongPress = false,
                scheduleDirectTouchCommit = true,
            )
        }
        directTouchPending = false
        directTouchCommitted = false
        return GestureTimerPlan(
            scheduleLongPress = true,
            scheduleDirectTouchCommit = false,
        )
    }

    fun onLongPressTimeout(nowMs: Long): Boolean {
        if (!activeGesture || gestureMode != ControlMode.TRACKPAD) return false
        if (maxPointers != 1 || longPressTriggered || dragStarted) return false
        if (totalTravelPx >= touchSlopPx) return false
        if ((nowMs - downTimeMs) < 0L) return false
        longPressTriggered = true
        controller.onLongPress()
        return true
    }

    fun onDirectTouchCommitTimeout(viewport: ViewportTransform): Boolean {
        if (!activeGesture || gestureMode != ControlMode.DIRECT_TOUCH) return false
        if (maxPointers != 1 || !directTouchPending) return false
        commitPendingDirectTouch(viewport)
        return true
    }

    fun onPointerFrame(
        pressed: List<GesturePoint>,
        nowMs: Long,
        viewport: ViewportTransform,
        touchpadSensitivity: Float = 1.0f,
        scrollSensitivity: Float = 1.0f,
        naturalScroll: Boolean = false,
    ): GestureFrameResult {
        if (!activeGesture) return GestureFrameResult(gestureFinished = pressed.isEmpty())

        if (pressed.isEmpty()) {
            return finishGestureOnLift(nowMs, viewport)
        }

        var renderChanged = false
        var cancelLongPress = false
        var cancelDirectTouchCommit = false

        if (pressed.size > maxPointers) {
            maxPointers = pressed.size
            if (pressed.size >= 2) {
                cancelLongPress = true
                if (gestureMode == ControlMode.DIRECT_TOUCH) {
                    if (directTouchPending) {
                        directTouchPending = false
                        cancelDirectTouchCommit = true
                    }
                    if (controller.directTouchButtonDown) {
                        controller.cancelDirectTouch()
                        renderChanged = true
                    }
                }
                if (dragStarted) {
                    controller.setDragActive(false)
                    dragStarted = false
                    dragVisualActive = false
                    renderChanged = true
                }
                val c = centroidOf(pressed)
                anchorCentroid = c
                prevCentroid = c
                lastTravelCentroid = c
                twoFingerMode = TwoFingerGestureMode.UNDECIDED
                val s = spanOf(pressed[0], pressed[1])
                anchorSpan = s
                prevSpan = s
            }
        }

        val dtMs = (nowMs - lastMoveTimeMs).coerceAtLeast(1L)

        if (pressed.size == 1 && maxPointers == 1) {
            val p = pressed[0]
            val dx = p.x - lastSinglePos.x
            val dy = p.y - lastSinglePos.y
            val stepDist = hypot(dx, dy)
            totalTravelPx += stepDist
            lastSinglePos = p

            if (totalTravelPx >= touchSlopPx) {
                cancelLongPress = true
            }

            if (gestureMode == ControlMode.DIRECT_TOUCH) {
                if (directTouchPending && totalTravelPx > touchSlopPx) {
                    commitPendingDirectTouch(viewport)
                    cancelDirectTouchCommit = true
                    renderChanged = true
                }
                if (directTouchCommitted && stepDist > MIN_POINTER_STEP_PX) {
                    val (nx, ny) = toNormalizedVideoCoords(p, viewport)
                    controller.onDirectTouch(nx, ny, down = false, move = true)
                    renderChanged = true
                }
            } else {
                if (isDoubleTapCandidate && !longPressTriggered && !dragStarted && totalTravelPx >= touchSlopPx) {
                    dragStarted = true
                    dragVisualActive = true
                    cancelLongPress = true
                    controller.setDragActive(true)
                    renderChanged = true
                }
                if (!longPressTriggered && !dragStarted &&
                    totalTravelPx < touchSlopPx &&
                    (nowMs - downTimeMs) >= longPressTimeoutMs
                ) {
                    longPressTriggered = true
                    cancelLongPress = true
                    controller.onLongPress()
                    renderChanged = true
                }
                if (stepDist > MIN_POINTER_STEP_PX) {
                    controller.onPointerDelta(dx, dy, dtMs, touchpadSensitivity)
                    renderChanged = true
                }
            }
        } else if (pressed.size == 2 && maxPointers == 2) {
            val centroid = centroidOf(pressed)
            totalTravelPx += hypot(
                centroid.x - lastTravelCentroid.x,
                centroid.y - lastTravelCentroid.y,
            )
            lastTravelCentroid = centroid

            val span = spanOf(pressed[0], pressed[1])
            if (twoFingerMode == TwoFingerGestureMode.UNDECIDED) {
                if (anchorSpan <= MIN_SPAN_PX && span > MIN_SPAN_PX) {
                    anchorSpan = span
                    prevSpan = span
                }
                twoFingerMode = evaluateTwoFingerMode(
                    cumCentroidDist = hypot(centroid.x - anchorCentroid.x, centroid.y - anchorCentroid.y),
                    cumSpanDelta = if (anchorSpan > MIN_SPAN_PX && span > MIN_SPAN_PX) {
                        abs(span - anchorSpan)
                    } else {
                        0f
                    },
                    canPinch = anchorSpan > MIN_SPAN_PX && span > MIN_SPAN_PX,
                )
            }

            val cdx = centroid.x - prevCentroid.x
            val cdy = centroid.y - prevCentroid.y
            when (twoFingerMode) {
                TwoFingerGestureMode.UNDECIDED -> Unit
                TwoFingerGestureMode.PINCH_PAN -> {
                    if (prevSpan > MIN_SPAN_PX && span > MIN_SPAN_PX) {
                        val zoomFactor = span / prevSpan
                        if (abs(zoomFactor - 1f) > PINCH_STEP_THRESHOLD) {
                            controller.onPinchZoomAt(
                                zoomFactor = zoomFactor,
                                focalX = centroid.x,
                                focalY = centroid.y,
                                prevFocalX = prevCentroid.x,
                                prevFocalY = prevCentroid.y,
                                containerW = viewport.containerW,
                                containerH = viewport.containerH,
                                rectW = viewport.rectW,
                                rectH = viewport.rectH,
                            )
                            prevSpan = span
                            renderChanged = true
                        } else if (controller.zoomScale > 1.01f && hypot(cdx, cdy) > MIN_TWO_FINGER_STEP_PX) {
                            val (maxX, maxY) = controller.computeMaxPan(
                                viewport.containerW,
                                viewport.containerH,
                                viewport.rectW,
                                viewport.rectH,
                            )
                            controller.updatePan(cdx, cdy, maxX, maxY)
                            renderChanged = true
                        }
                    } else if (prevSpan <= MIN_SPAN_PX && span > MIN_SPAN_PX) {
                        prevSpan = span
                    }
                    prevCentroid = centroid
                }
                TwoFingerGestureMode.SCROLL -> {
                    if (hypot(cdx, cdy) > MIN_TWO_FINGER_STEP_PX) {
                        controller.onTwoFingerScroll(
                            dxPx = cdx,
                            dyPx = cdy,
                            sensitivity = scrollSensitivity,
                            naturalScroll = naturalScroll,
                        )
                        prevCentroid = centroid
                        renderChanged = true
                    }
                }
            }
        } else if (pressed.size >= 3) {
            val centroid = centroidOf(pressed)
            totalTravelPx += hypot(
                centroid.x - lastTravelCentroid.x,
                centroid.y - lastTravelCentroid.y,
            )
            lastTravelCentroid = centroid
        }

        lastMoveTimeMs = nowMs
        return GestureFrameResult(
            renderChanged = renderChanged,
            cancelLongPress = cancelLongPress,
            cancelDirectTouchCommit = cancelDirectTouchCommit,
            gestureFinished = false,
        )
    }

    fun cancelActiveGesture(): Boolean {
        if (!activeGesture) return false
        activeGesture = false
        directTouchPending = false
        var changed = false
        if (controller.directTouchButtonDown) {
            controller.cancelDirectTouch()
            changed = true
        }
        if (dragStarted) {
            controller.setDragActive(false)
            dragStarted = false
            dragVisualActive = false
            changed = true
        }
        return changed
    }

    private fun finishGestureOnLift(
        upTimeMs: Long,
        viewport: ViewportTransform,
    ): GestureFrameResult {
        val elapsed = (upTimeMs - downTimeMs).coerceAtLeast(0L)
        var renderChanged = false

        if (gestureMode == ControlMode.DIRECT_TOUCH && maxPointers == 1) {
            if (directTouchPending) {
                commitPendingDirectTouch(viewport)
                renderChanged = true
            }
            if (directTouchCommitted) {
                val (nx, ny) = toNormalizedVideoCoords(lastSinglePos, viewport)
                controller.onDirectTouch(nx, ny, down = false, move = false)
                renderChanged = true
            }
        } else {
            if (controller.directTouchButtonDown) {
                controller.cancelDirectTouch()
                renderChanged = true
            }
            if (dragStarted) {
                controller.setDragActive(false)
                dragStarted = false
                dragVisualActive = false
                renderChanged = true
            } else if (!longPressTriggered &&
                !directTouchCommitted &&
                twoFingerMode == TwoFingerGestureMode.UNDECIDED &&
                totalTravelPx < touchSlopPx &&
                elapsed < TAP_TIMEOUT_MS
            ) {
                when (maxPointers) {
                    1 -> {
                        controller.onTap()
                        lastTapUpTimeMs = upTimeMs
                    }
                    2 -> controller.onTwoFingerTap()
                    3 -> controller.onThreeFingerTap()
                }
                renderChanged = true
            }
        }

        activeGesture = false
        directTouchPending = false
        directTouchCommitted = false
        return GestureFrameResult(
            renderChanged = renderChanged,
            cancelLongPress = true,
            cancelDirectTouchCommit = true,
            gestureFinished = true,
        )
    }

    private fun commitPendingDirectTouch(viewport: ViewportTransform) {
        directTouchPending = false
        directTouchCommitted = true
        val (nx, ny) = toNormalizedVideoCoords(directTouchDownPos, viewport)
        controller.onDirectTouch(nx, ny, down = true, move = false)
    }

    private fun evaluateTwoFingerMode(
        cumCentroidDist: Float,
        cumSpanDelta: Float,
        canPinch: Boolean,
    ): TwoFingerGestureMode {
        val minScrollTravelPx = maxOf(touchSlopPx * 0.65f, 10f)
        val minPinchSpanDeltaPx = maxOf(touchSlopPx * 0.85f, 16f)
        if (canPinch && cumSpanDelta >= minPinchSpanDeltaPx && cumSpanDelta >= cumCentroidDist * 0.85f) {
            return TwoFingerGestureMode.PINCH_PAN
        }
        if (cumCentroidDist >= minScrollTravelPx && cumSpanDelta <= cumCentroidDist * 0.55f) {
            return TwoFingerGestureMode.SCROLL
        }
        if (cumCentroidDist >= minScrollTravelPx * 2.2f) {
            return if (canPinch && cumSpanDelta >= minPinchSpanDeltaPx && cumSpanDelta >= cumCentroidDist * 0.75f) {
                TwoFingerGestureMode.PINCH_PAN
            } else {
                TwoFingerGestureMode.SCROLL
            }
        }
        return TwoFingerGestureMode.UNDECIDED
    }

    private fun toNormalizedVideoCoords(
        pos: GesturePoint,
        viewport: ViewportTransform,
    ): Pair<Int, Int> {
        val zoom = controller.zoomScale.coerceAtLeast(1f)
        val unscaledX = (pos.x - viewport.containerW / 2f - controller.panX) / zoom + viewport.containerW / 2f
        val unscaledY = (pos.y - viewport.containerH / 2f - controller.panY) / zoom + viewport.containerH / 2f
        val safeW = viewport.rectW.coerceAtLeast(1f)
        val safeH = viewport.rectH.coerceAtLeast(1f)
        val nx = ((unscaledX - viewport.rectLeft) / safeW).coerceIn(0f, 1f)
        val ny = ((unscaledY - viewport.rectTop) / safeH).coerceIn(0f, 1f)
        val ux = (nx * TouchTrackpadController.COORD_MAX).roundToInt().coerceIn(0, TouchTrackpadController.COORD_MAX)
        val uy = (ny * TouchTrackpadController.COORD_MAX).roundToInt().coerceIn(0, TouchTrackpadController.COORD_MAX)
        return ux to uy
    }

    private fun centroidOf(points: List<GesturePoint>): GesturePoint {
        var sx = 0f
        var sy = 0f
        for (p in points) {
            sx += p.x
            sy += p.y
        }
        return GesturePoint(sx / points.size, sy / points.size)
    }

    private fun spanOf(a: GesturePoint, b: GesturePoint): Float = hypot(a.x - b.x, a.y - b.y)

    companion object {
        const val DEFAULT_DIRECT_TOUCH_DISAMBIGUATION_MS = 50L
        private const val TAP_TIMEOUT_MS = 320L
        private const val MIN_SPAN_PX = 16f
        private const val MIN_POINTER_STEP_PX = 0.25f
        private const val MIN_TWO_FINGER_STEP_PX = 0.5f
        private const val PINCH_STEP_THRESHOLD = 0.004f
    }
}

/**
 * Pure-Kotlin pointer, touch, scroll, and zoom state machine for remote
 * desktop control. Coordinates operate in normalized `0..=10000` units
 * matching `tetherly-core::input::SCREEN_UNITS`.
 */
class TouchTrackpadController(
    private val emitter: InputEmitter,
) {
    interface InputEmitter {
        fun sendMove(x: Int, y: Int)
        fun sendButton(mask: Int, down: Boolean)
        fun sendWheel(dx: Int, dy: Int)
        fun onToggleKeyboard()
    }

    var cursorX: Int = COORD_MAX / 2
        private set
    var cursorY: Int = COORD_MAX / 2
        private set
    var mode: ControlMode = ControlMode.TRACKPAD
    var zoomScale: Float = 1.0f
        private set
    var panX: Float = 0.0f
        private set
    var panY: Float = 0.0f
        private set
    var dragActive: Boolean = false
        private set
    var directTouchButtonDown: Boolean = false
        private set

    private var fracX: Float = 0.0f
    private var fracY: Float = 0.0f
    private var scrollFracX: Float = 0.0f
    private var scrollFracY: Float = 0.0f

    fun setCursor(x: Int, y: Int) {
        cursorX = x.coerceIn(0, COORD_MAX)
        cursorY = y.coerceIn(0, COORD_MAX)
        fracX = 0.0f
        fracY = 0.0f
    }

    fun setCursorPosition(x: Int, y: Int) {
        setCursor(x, y)
    }

    /**
     * Applies relative pointer motion with a smooth velocity-based acceleration
     * curve so small edits remain pixel-precise while fast swipes cross high-DPI
     * screens comfortably.
     */
    fun onPointerDelta(
        dxPx: Float,
        dyPx: Float,
        dtMs: Long,
        sensitivity: Float = 1.0f,
    ) {
        val dist = hypot(dxPx.toDouble(), dyPx.toDouble()).toFloat()
        if (dist <= 0.0f || sensitivity <= 0.0f) return

        val safeDt = dtMs.coerceIn(1L, 100L).toFloat()
        val velocityPxPerMs = dist / safeDt
        // Smooth sub-linear acceleration curve: ~0.75x at micro-edits, ramping up to ~4.5x on fast flicks.
        val accelGain = (0.75f + 1.85f * velocityPxPerMs.pow(0.65f)).coerceIn(0.65f, 4.5f)
        val scale = BASE_UNITS_PER_PX * accelGain * sensitivity

        fracX += dxPx * scale
        fracY += dyPx * scale

        val stepX = fracX.toInt()
        val stepY = fracY.toInt()
        if (stepX == 0 && stepY == 0) return

        fracX -= stepX
        fracY -= stepY

        val nextX = (cursorX + stepX).coerceIn(0, COORD_MAX)
        val nextY = (cursorY + stepY).coerceIn(0, COORD_MAX)
        if (nextX == 0 || nextX == COORD_MAX) fracX = 0.0f
        if (nextY == 0 || nextY == COORD_MAX) fracY = 0.0f

        if (nextX != cursorX || nextY != cursorY) {
            cursorX = nextX
            cursorY = nextY
            emitter.sendMove(cursorX, cursorY)
        }
    }

    fun onDirectTouch(normX: Int, normY: Int, down: Boolean, move: Boolean) {
        val cx = normX.coerceIn(0, COORD_MAX)
        val cy = normY.coerceIn(0, COORD_MAX)
        cursorX = cx
        cursorY = cy
        fracX = 0.0f
        fracY = 0.0f

        when {
            down -> {
                emitter.sendMove(cx, cy)
                if (!directTouchButtonDown) {
                    directTouchButtonDown = true
                    emitter.sendButton(BTN_LEFT, true)
                }
            }
            move -> {
                emitter.sendMove(cx, cy)
            }
            else -> {
                emitter.sendMove(cx, cy)
                if (directTouchButtonDown) {
                    directTouchButtonDown = false
                    emitter.sendButton(BTN_LEFT, false)
                }
            }
        }
    }

    fun cancelDirectTouch() {
        if (directTouchButtonDown) {
            directTouchButtonDown = false
            emitter.sendButton(BTN_LEFT, false)
        }
    }

    fun onTap() {
        if (dragActive) {
            setDragActive(false)
            return
        }
        emitter.sendButton(BTN_LEFT, true)
        emitter.sendButton(BTN_LEFT, false)
    }

    fun onTwoFingerTap() {
        emitter.sendButton(BTN_RIGHT, true)
        emitter.sendButton(BTN_RIGHT, false)
    }

    fun onThreeFingerTap() {
        emitter.onToggleKeyboard()
    }

    fun onLongPress() {
        emitter.sendButton(BTN_RIGHT, true)
        emitter.sendButton(BTN_RIGHT, false)
    }

    fun onTwoFingerScroll(
        dxPx: Float,
        dyPx: Float,
        sensitivity: Float = 1.0f,
        naturalScroll: Boolean = false,
    ) {
        val safeSens = if (sensitivity.isNaN() || sensitivity.isInfinite()) {
            1.0f
        } else {
            sensitivity.coerceIn(0.4f, 2.5f)
        }
        val sign = if (naturalScroll) -1.0f else 1.0f
        val scale = safeSens * sign
        scrollFracX += (dxPx * scale) / SCROLL_PX_PER_UNIT
        scrollFracY += (dyPx * scale) / SCROLL_PX_PER_UNIT

        val wx = scrollFracX.toInt()
        val wy = scrollFracY.toInt()
        if (wx == 0 && wy == 0) return

        scrollFracX -= wx
        scrollFracY -= wy
        emitter.sendWheel(wx, wy)
    }

    fun computeMaxPan(
        containerW: Float,
        containerH: Float,
        rectW: Float,
        rectH: Float,
    ): Pair<Float, Float> {
        if (zoomScale <= 1.0f) return 0.0f to 0.0f
        val maxX = ((rectW * zoomScale - containerW) * 0.5f).coerceAtLeast(0.0f)
        val maxY = ((rectH * zoomScale - containerH) * 0.5f).coerceAtLeast(0.0f)
        return maxX to maxY
    }

    fun onPinchZoomAt(
        zoomFactor: Float,
        focalX: Float,
        focalY: Float,
        prevFocalX: Float,
        prevFocalY: Float,
        containerW: Float,
        containerH: Float,
        rectW: Float,
        rectH: Float,
    ) {
        val oldZoom = zoomScale
        val oldPanX = panX
        val oldPanY = panY
        onPinchZoom(zoomFactor)
        val newZoom = zoomScale
        if (newZoom <= 1.0f) return
        val ratio = newZoom / oldZoom
        val cx = containerW * 0.5f
        val cy = containerH * 0.5f
        val targetPanX = (focalX - cx) - (prevFocalX - cx - oldPanX) * ratio
        val targetPanY = (focalY - cy) - (prevFocalY - cy - oldPanY) * ratio
        val (maxX, maxY) = computeMaxPan(containerW, containerH, rectW, rectH)
        updatePan(targetPanX - oldPanX, targetPanY - oldPanY, maxX, maxY)
    }

    fun onPinchZoom(zoomFactor: Float) {
        if (zoomFactor <= 0.0f || zoomFactor.isNaN() || zoomFactor.isInfinite()) return
        val next = (zoomScale * zoomFactor).coerceIn(MIN_ZOOM, MAX_ZOOM)
        zoomScale = if (next <= 1.001f) {
            panX = 0.0f
            panY = 0.0f
            1.0f
        } else {
            next
        }
    }

    fun updatePan(dxPx: Float, dyPx: Float, maxPanX: Float = Float.MAX_VALUE, maxPanY: Float = Float.MAX_VALUE) {
        if (zoomScale <= 1.0f) {
            panX = 0.0f
            panY = 0.0f
            return
        }
        val limitX = maxPanX.coerceAtLeast(0.0f)
        val limitY = maxPanY.coerceAtLeast(0.0f)
        panX = (panX + dxPx).coerceIn(-limitX, limitX)
        panY = (panY + dyPx).coerceIn(-limitY, limitY)
    }

    fun resetZoom() {
        zoomScale = 1.0f
        panX = 0.0f
        panY = 0.0f
    }

    fun setDragActive(active: Boolean) {
        if (dragActive == active) return
        dragActive = active
        emitter.sendButton(BTN_LEFT, active)
    }

    companion object {
        const val COORD_MAX = 10_000
        const val BTN_LEFT = 1
        const val BTN_RIGHT = 2
        const val BTN_MIDDLE = 4
        const val BTN_X1 = 8
        const val BTN_X2 = 16
        private const val BASE_UNITS_PER_PX = 4.5f
        private const val SCROLL_PX_PER_UNIT = 12.0f
        private const val MIN_ZOOM = 1.0f
        private const val MAX_ZOOM = 4.0f
    }
}
