package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RdGestureStateMachineTest {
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

    private val viewport = ViewportTransform(
        containerW = 1000f,
        containerH = 500f,
        rectLeft = 0f,
        rectTop = 0f,
        rectW = 1000f,
        rectH = 500f,
    )

    @Test
    fun stationaryLongPressFiresRightClickAndSuppressesTapOnLift() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 20f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
        )

        val plan = sm.onDown(GesturePoint(200f, 200f), nowMs = 1_000L, controlMode = ControlMode.TRACKPAD)
        assertTrue(plan.scheduleLongPress)
        assertFalse(plan.scheduleDirectTouchCommit)

        // Small sub-slop wobble must not cancel the long-press timer.
        val jitterRes = sm.onPointerFrame(listOf(GesturePoint(203f, 202f)), nowMs = 1_150L, viewport = viewport)
        assertFalse(jitterRes.cancelLongPress)

        assertTrue(sm.onLongPressTimeout(nowMs = 1_400L))
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_RIGHT to true,
                TouchTrackpadController.BTN_RIGHT to false,
            ),
            emitter.buttons,
        )

        // Lifting after long-press must NOT fire a left tap or a second right-click.
        val upRes = sm.onPointerFrame(emptyList(), nowMs = 1_600L, viewport = viewport)
        assertTrue(upRes.gestureFinished)
        assertEquals(2, emitter.buttons.size)
        assertFalse(sm.onLongPressTimeout(nowMs = 1_700L))
    }

    @Test
    fun longPressCancelsWhenMovedBeyondSlopOrSecondFingerLands() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 16f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
        )

        // 1. Movement beyond touchSlop cancels long-press.
        sm.onDown(GesturePoint(100f, 100f), nowMs = 1_000L, controlMode = ControlMode.TRACKPAD)
        val moveRes = sm.onPointerFrame(listOf(GesturePoint(125f, 100f)), nowMs = 1_100L, viewport = viewport)
        assertTrue(moveRes.cancelLongPress)
        assertFalse(sm.onLongPressTimeout(nowMs = 1_500L))
        assertTrue(emitter.buttons.isEmpty())
        sm.onPointerFrame(emptyList(), nowMs = 1_550L, viewport = viewport)
        assertTrue(emitter.buttons.isEmpty())

        // 2. Second finger landing cancels long-press.
        sm.onDown(GesturePoint(300f, 300f), nowMs = 2_000L, controlMode = ControlMode.TRACKPAD)
        val secondFingerRes = sm.onPointerFrame(
            listOf(GesturePoint(300f, 300f), GesturePoint(420f, 300f)),
            nowMs = 2_030L,
            viewport = viewport,
        )
        assertTrue(secondFingerRes.cancelLongPress)
        assertFalse(sm.onLongPressTimeout(nowMs = 2_500L))
    }

    @Test
    fun directTouchBuffersDownAndCancelsWithZeroBtnLeftOnMultiTouch() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 16f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
            directTouchDisambiguationMs = 50L,
        )

        val plan = sm.onDown(GesturePoint(400f, 250f), nowMs = 1_000L, controlMode = ControlMode.DIRECT_TOUCH)
        assertFalse(plan.scheduleLongPress)
        assertTrue(plan.scheduleDirectTouchCommit)
        assertTrue("BTN_LEFT must be buffered during disambiguation", emitter.buttons.isEmpty())
        assertFalse(controller.directTouchButtonDown)

        // Second finger lands at +20ms inside the 50ms disambiguation window -> ZERO BTN_LEFT emitted.
        val twoFingerRes = sm.onPointerFrame(
            listOf(GesturePoint(400f, 250f), GesturePoint(550f, 250f)),
            nowMs = 1_020L,
            viewport = viewport,
        )
        assertTrue(twoFingerRes.cancelDirectTouchCommit)
        assertTrue(emitter.buttons.isEmpty())
        assertFalse(sm.onDirectTouchCommitTimeout(viewport))

        // Quick 2-finger release produces right-click with zero BTN_LEFT ever emitted.
        val liftRes = sm.onPointerFrame(emptyList(), nowMs = 1_080L, viewport = viewport)
        assertTrue(liftRes.gestureFinished)
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_RIGHT to true,
                TouchTrackpadController.BTN_RIGHT to false,
            ),
            emitter.buttons,
        )
    }

    @Test
    fun directTouchCommitsOnTimeoutEarlySlopMovementOrQuickTap() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 16f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
            directTouchDisambiguationMs = 50L,
        )

        // 1. Timeout commit + move + release.
        sm.onDown(GesturePoint(500f, 250f), nowMs = 1_000L, controlMode = ControlMode.DIRECT_TOUCH)
        assertTrue(sm.onDirectTouchCommitTimeout(viewport))
        assertTrue(controller.directTouchButtonDown)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)
        sm.onPointerFrame(listOf(GesturePoint(600f, 250f)), nowMs = 1_070L, viewport = viewport)
        sm.onPointerFrame(emptyList(), nowMs = 1_120L, viewport = viewport)
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_LEFT to true,
                TouchTrackpadController.BTN_LEFT to false,
            ),
            emitter.buttons,
        )

        // 2. Movement > touchSlop commits immediately before 50ms.
        emitter.buttons.clear()
        sm.onDown(GesturePoint(100f, 100f), nowMs = 2_000L, controlMode = ControlMode.DIRECT_TOUCH)
        val dragRes = sm.onPointerFrame(listOf(GesturePoint(130f, 100f)), nowMs = 2_015L, viewport = viewport)
        assertTrue(dragRes.cancelDirectTouchCommit)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)
        sm.onPointerFrame(emptyList(), nowMs = 2_050L, viewport = viewport)
        assertEquals(TouchTrackpadController.BTN_LEFT to false, emitter.buttons.last())

        // 3. Quick single-finger tap (< 50ms) still commits and releases cleanly.
        emitter.buttons.clear()
        sm.onDown(GesturePoint(200f, 200f), nowMs = 3_000L, controlMode = ControlMode.DIRECT_TOUCH)
        sm.onPointerFrame(emptyList(), nowMs = 3_025L, viewport = viewport)
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_LEFT to true,
                TouchTrackpadController.BTN_LEFT to false,
            ),
            emitter.buttons,
        )
    }

    @Test
    fun twoFingerScrollLocksAgainstTinySpanDriftAndStaysUsableWhenZoomedIn() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 20f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
        )

        // Vertical 2-finger scroll with slight spacing drift (200 -> 206px while moving 90px down).
        sm.onDown(GesturePoint(400f, 100f), nowMs = 1_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(
            listOf(GesturePoint(400f, 100f), GesturePoint(600f, 100f)),
            nowMs = 1_010L,
            viewport = viewport,
        )
        sm.onPointerFrame(
            listOf(GesturePoint(398f, 140f), GesturePoint(604f, 140f)),
            nowMs = 1_030L,
            viewport = viewport,
        )
        assertEquals(TwoFingerGestureMode.SCROLL, sm.twoFingerMode)
        sm.onPointerFrame(
            listOf(GesturePoint(395f, 190f), GesturePoint(608f, 190f)),
            nowMs = 1_050L,
            viewport = viewport,
        )
        assertEquals(1.0f, controller.zoomScale, 0.001f)
        assertTrue("2-finger scroll should emit wheel events", emitter.wheels.isNotEmpty())
        sm.onPointerFrame(emptyList(), nowMs = 1_080L, viewport = viewport)

        // Now perform an intentional pinch-zoom gesture (span widens 200 -> 280px).
        emitter.wheels.clear()
        sm.onDown(GesturePoint(400f, 200f), nowMs = 2_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(
            listOf(GesturePoint(400f, 200f), GesturePoint(600f, 200f)),
            nowMs = 2_010L,
            viewport = viewport,
        )
        sm.onPointerFrame(
            listOf(GesturePoint(360f, 200f), GesturePoint(640f, 200f)),
            nowMs = 2_030L,
            viewport = viewport,
        )
        assertEquals(TwoFingerGestureMode.PINCH_PAN, sm.twoFingerMode)
        assertTrue("pinch should increase zoomScale", controller.zoomScale > 1.3f)
        assertTrue("pinch must not emit wheel events", emitter.wheels.isEmpty())
        sm.onPointerFrame(emptyList(), nowMs = 2_060L, viewport = viewport)

        // Start a fresh 2-finger parallel vertical scroll WHILE zoomed in -> must still scroll!
        val zoomBeforeScroll = controller.zoomScale
        sm.onDown(GesturePoint(400f, 100f), nowMs = 3_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(
            listOf(GesturePoint(400f, 100f), GesturePoint(600f, 100f)),
            nowMs = 3_010L,
            viewport = viewport,
        )
        sm.onPointerFrame(
            listOf(GesturePoint(400f, 160f), GesturePoint(602f, 160f)),
            nowMs = 3_030L,
            viewport = viewport,
        )
        assertEquals(TwoFingerGestureMode.SCROLL, sm.twoFingerMode)
        assertEquals(zoomBeforeScroll, controller.zoomScale, 0.001f)
        assertTrue("2-finger wheel must remain usable when zoomed in", emitter.wheels.isNotEmpty())
        sm.onPointerFrame(emptyList(), nowMs = 3_060L, viewport = viewport)
    }

    @Test
    fun oneFingerPinchAndDoubleTapDragAndThreeFingerTapWork() {
        val emitter = RecordingEmitter()
        val controller = TouchTrackpadController(emitter)
        val sm = RdGestureStateMachine(
            controller = controller,
            touchSlopPx = 16f,
            doubleTapTimeoutMs = 250L,
            longPressTimeoutMs = 400L,
        )

        // One-finger pinch: finger 0 stays anchored, finger 1 spreads outward by 40px.
        sm.onDown(GesturePoint(300f, 250f), nowMs = 1_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(
            listOf(GesturePoint(300f, 250f), GesturePoint(500f, 250f)),
            nowMs = 1_010L,
            viewport = viewport,
        )
        sm.onPointerFrame(
            listOf(GesturePoint(300f, 250f), GesturePoint(540f, 250f)),
            nowMs = 1_030L,
            viewport = viewport,
        )
        assertEquals(TwoFingerGestureMode.PINCH_PAN, sm.twoFingerMode)
        assertTrue(controller.zoomScale > 1.1f)
        sm.onPointerFrame(emptyList(), nowMs = 1_060L, viewport = viewport)

        // Double-tap drag in TRACKPAD.
        emitter.buttons.clear()
        sm.onDown(GesturePoint(200f, 200f), nowMs = 2_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(emptyList(), nowMs = 2_050L, viewport = viewport)
        assertEquals(2, emitter.buttons.size)
        emitter.buttons.clear()

        sm.onDown(GesturePoint(200f, 200f), nowMs = 2_120L, controlMode = ControlMode.TRACKPAD)
        val dragStartRes = sm.onPointerFrame(listOf(GesturePoint(230f, 200f)), nowMs = 2_150L, viewport = viewport)
        assertTrue(dragStartRes.cancelLongPress)
        assertTrue(sm.dragVisualActive)
        assertTrue(controller.dragActive)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), emitter.buttons)
        sm.onPointerFrame(emptyList(), nowMs = 2_250L, viewport = viewport)
        assertFalse(sm.dragVisualActive)
        assertFalse(controller.dragActive)
        assertEquals(TouchTrackpadController.BTN_LEFT to false, emitter.buttons.last())

        // Three-finger tap toggles keyboard.
        sm.onDown(GesturePoint(200f, 200f), nowMs = 3_000L, controlMode = ControlMode.TRACKPAD)
        sm.onPointerFrame(
            listOf(GesturePoint(200f, 200f), GesturePoint(300f, 200f), GesturePoint(400f, 200f)),
            nowMs = 3_020L,
            viewport = viewport,
        )
        sm.onPointerFrame(emptyList(), nowMs = 3_070L, viewport = viewport)
        assertEquals(1, emitter.keyboardToggles)
    }
}
