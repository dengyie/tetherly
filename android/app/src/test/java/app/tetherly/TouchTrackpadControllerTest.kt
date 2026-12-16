package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TouchTrackpadControllerTest {
    private class RecordingEmitter : TouchTrackpadController.InputEmitter {
        val moves = mutableListOf<Pair<Int, Int>>()
        val buttons = mutableListOf<Pair<Int, Boolean>>()
        val wheels = mutableListOf<Pair<Int, Int>>()
        var keyboardToggles = 0

        override fun sendMove(x: Int, y: Int) {
            moves += x to y
        }

        override fun sendButton(mask: Int, down: Boolean) {
            buttons += mask to down
        }

        override fun sendWheel(dx: Int, dy: Int) {
            wheels += dx to dy
        }

        override fun onToggleKeyboard() {
            keyboardToggles += 1
        }
    }

    @Test
    fun pointerDeltaAcceleratesNonLinearlyAndClamps() {
        val emitter = RecordingEmitter()
        val ctrl = TouchTrackpadController(emitter)
        ctrl.setCursor(5000, 5000)

        // Slow precision movement (10px in 50ms -> v = 0.2 px/ms)
        ctrl.onPointerDelta(10f, 0f, 50L)
        val slowDx = ctrl.cursorX - 5000
        assertTrue("slow delta should advance cursor", slowDx > 0)

        // Reset and apply fast swipe of same distance in 2ms (v = 5.0 px/ms)
        ctrl.setCursor(5000, 5000)
        ctrl.onPointerDelta(10f, 0f, 2L)
        val fastDx = ctrl.cursorX - 5000
        assertTrue("fast swipe should accelerate more than slow move", fastDx > slowDx)

        // Clamp upper & lower bounds
        ctrl.onPointerDelta(100_000f, 100_000f, 10L)
        assertEquals(10_000, ctrl.cursorX)
        assertEquals(10_000, ctrl.cursorY)

        ctrl.onPointerDelta(-100_000f, -100_000f, 10L)
        assertEquals(0, ctrl.cursorX)
        assertEquals(0, ctrl.cursorY)
    }

    @Test
    fun tapsDragScrollAndKeyboardGesturesEmitExpectedEvents() {
        val emitter = RecordingEmitter()
        val ctrl = TouchTrackpadController(emitter)

        ctrl.onTap()
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_LEFT to true,
                TouchTrackpadController.BTN_LEFT to false,
            ),
            emitter.buttons,
        )

        emitter.buttons.clear()
        ctrl.onTwoFingerTap()
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_RIGHT to true,
                TouchTrackpadController.BTN_RIGHT to false,
            ),
            emitter.buttons,
        )

        emitter.buttons.clear()
        ctrl.setDragActive(true)
        assertTrue(ctrl.dragActive)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)
        // Tapping while dragActive drops the drag
        ctrl.onTap()
        assertFalse(ctrl.dragActive)
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_LEFT to true,
                TouchTrackpadController.BTN_LEFT to false,
            ),
            emitter.buttons,
        )

        ctrl.onThreeFingerTap()
        assertEquals(1, emitter.keyboardToggles)

        ctrl.onTwoFingerScroll(0f, 36f)
        assertEquals(listOf(0 to 3), emitter.wheels)
    }

    @Test
    fun directTouchAndPinchZoomClampProperly() {
        val emitter = RecordingEmitter()
        val ctrl = TouchTrackpadController(emitter)
        ctrl.mode = ControlMode.DIRECT_TOUCH

        ctrl.onDirectTouch(1234, 5678, down = true, move = false)
        assertEquals(1234, ctrl.cursorX)
        assertEquals(5678, ctrl.cursorY)
        assertEquals(listOf(1234 to 5678), emitter.moves)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)

        ctrl.onDirectTouch(1500, 6000, down = false, move = true)
        assertEquals(1500, ctrl.cursorX)
        assertEquals(6000, ctrl.cursorY)
        assertEquals(1, emitter.buttons.size)

        ctrl.onDirectTouch(20_000, -50, down = false, move = false)
        assertEquals(10_000, ctrl.cursorX)
        assertEquals(0, ctrl.cursorY)
        assertEquals(TouchTrackpadController.BTN_LEFT to false, emitter.buttons.last())

        ctrl.onPinchZoom(2.5f)
        assertEquals(2.5f, ctrl.zoomScale, 0.001f)
        ctrl.onPinchZoom(10.0f)
        assertEquals(4.0f, ctrl.zoomScale, 0.001f)
        ctrl.updatePan(25f, -40f, maxPanX = 100f, maxPanY = 100f)
        assertEquals(25f, ctrl.panX, 0.001f)
        assertEquals(-40f, ctrl.panY, 0.001f)
        ctrl.onPinchZoom(0.1f)
        assertEquals(1.0f, ctrl.zoomScale, 0.001f)
        assertEquals(0.0f, ctrl.panX, 0.001f)
        assertEquals(0.0f, ctrl.panY, 0.001f)
    }

    @Test
    fun cancelDirectTouchReleasesHeldLeftButtonExactlyOnce() {
        val emitter = RecordingEmitter()
        val ctrl = TouchTrackpadController(emitter)
        ctrl.mode = ControlMode.DIRECT_TOUCH

        assertFalse(ctrl.directTouchButtonDown)
        ctrl.onDirectTouch(2000, 3000, down = true, move = false)
        assertTrue(ctrl.directTouchButtonDown)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)

        // Second finger touches down or gesture cancels -> immediately emits BTN_LEFT up.
        ctrl.cancelDirectTouch()
        assertFalse(ctrl.directTouchButtonDown)
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_LEFT to true,
                TouchTrackpadController.BTN_LEFT to false,
            ),
            emitter.buttons,
        )

        // Idempotent when already released.
        ctrl.cancelDirectTouch()
        assertEquals(2, emitter.buttons.size)
    }

    @Test
    fun twoFingerScrollRespectsSensitivityAndNaturalScrollAndFocalPinchPansWithinBounds() {
        val emitter = RecordingEmitter()
        val ctrl = TouchTrackpadController(emitter)

        ctrl.onTwoFingerScroll(0f, 24f, sensitivity = 2.0f, naturalScroll = false)
        assertEquals(listOf(0 to 4), emitter.wheels)

        emitter.wheels.clear()
        ctrl.onTwoFingerScroll(0f, 24f, sensitivity = 1.0f, naturalScroll = true)
        assertEquals(listOf(0 to -2), emitter.wheels)

        // Focal pinch zoom on 1000x500 container with full-bleed 1000x500 rect at (800, 250).
        ctrl.onPinchZoomAt(
            zoomFactor = 2.0f,
            focalX = 800f,
            focalY = 250f,
            prevFocalX = 800f,
            prevFocalY = 250f,
            containerW = 1000f,
            containerH = 500f,
            rectW = 1000f,
            rectH = 500f,
        )
        assertEquals(2.0f, ctrl.zoomScale, 0.001f)
        // Focal at x=800 (cx=500 -> offset +300) shifts panX to -300, within maxPanX=500.
        assertEquals(-300f, ctrl.panX, 0.5f)
        assertEquals(0f, ctrl.panY, 0.5f)

        val (maxX, maxY) = ctrl.computeMaxPan(1000f, 500f, 1000f, 500f)
        assertEquals(500f, maxX, 0.01f)
        assertEquals(250f, maxY, 0.01f)
        ctrl.updatePan(-10_000f, 10_000f, maxX, maxY)
        assertEquals(-500f, ctrl.panX, 0.01f)
        assertEquals(250f, ctrl.panY, 0.01f)

        ctrl.resetZoom()
        assertEquals(1.0f, ctrl.zoomScale, 0.001f)
        assertEquals(0f, ctrl.panX, 0.001f)
        assertEquals(0f, ctrl.panY, 0.001f)
    }
}
