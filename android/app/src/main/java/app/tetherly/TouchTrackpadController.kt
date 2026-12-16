package app.tetherly

import kotlin.math.hypot
import kotlin.math.pow

enum class ControlMode {
    TRACKPAD,
    DIRECT_TOUCH,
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
        private const val BASE_UNITS_PER_PX = 4.5f
        private const val SCROLL_PX_PER_UNIT = 12.0f
        private const val MIN_ZOOM = 1.0f
        private const val MAX_ZOOM = 4.0f
    }
}
