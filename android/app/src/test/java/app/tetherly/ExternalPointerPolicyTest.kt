package app.tetherly

import android.view.InputDevice
import android.view.MotionEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ExternalPointerPolicyTest {
    @Test
    fun detectsExternalPointerSourcesAndExcludesFingerTouchscreen() {
        assertTrue(ExternalPointerPolicy.isExternalPointerDevice(InputDevice.SOURCE_MOUSE))
        assertTrue(ExternalPointerPolicy.isExternalPointerDevice(InputDevice.SOURCE_STYLUS))
        assertTrue(ExternalPointerPolicy.isExternalPointerDevice(InputDevice.SOURCE_TRACKBALL))
        assertTrue(ExternalPointerPolicy.isExternalPointerDevice(InputDevice.SOURCE_TOUCHPAD))
        assertTrue(
            ExternalPointerPolicy.isExternalPointerDevice(
                InputDevice.SOURCE_TOUCHSCREEN,
                MotionEvent.TOOL_TYPE_MOUSE,
            ),
        )
        assertFalse(
            ExternalPointerPolicy.isExternalPointerDevice(
                InputDevice.SOURCE_TOUCHSCREEN,
                MotionEvent.TOOL_TYPE_FINGER,
            ),
        )
    }

    @Test
    fun mouseClickDeduplicatesTouchAndGenericMotionButtonEvents() {
        val policy = ExternalPointerPolicy()

        // Android delivers ACTION_DOWN followed by ACTION_BUTTON_PRESS for one mouse click.
        val downRes = policy.onTouchEvent(
            actionMasked = MotionEvent.ACTION_DOWN,
            buttonState = MotionEvent.BUTTON_PRIMARY,
            toolType = MotionEvent.TOOL_TYPE_MOUSE,
            remotePoint = 1200 to 3400,
        )
        assertTrue(downRes.consumed)
        assertEquals(1200 to 3400, downRes.moveTo)
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), downRes.buttonTransitions)

        val pressRes = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_BUTTON_PRESS,
            actionButton = MotionEvent.BUTTON_PRIMARY,
            buttonState = MotionEvent.BUTTON_PRIMARY,
            hScroll = 0f,
            vScroll = 0f,
            remotePoint = 1200 to 3400,
        )
        assertTrue(pressRes.consumed)
        assertTrue("ACTION_BUTTON_PRESS must not emit duplicate press", pressRes.buttonTransitions.isEmpty())

        // Drag move maintains held button without re-pressing.
        val moveRes = policy.onTouchEvent(
            actionMasked = MotionEvent.ACTION_MOVE,
            buttonState = MotionEvent.BUTTON_PRIMARY,
            toolType = MotionEvent.TOOL_TYPE_MOUSE,
            remotePoint = 2500 to 4000,
        )
        assertEquals(2500 to 4000, moveRes.moveTo)
        assertTrue(moveRes.buttonTransitions.isEmpty())
        assertTrue(policy.hasActivePress())

        // Android delivers ACTION_BUTTON_RELEASE followed by ACTION_UP.
        val releaseRes = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_BUTTON_RELEASE,
            actionButton = MotionEvent.BUTTON_PRIMARY,
            buttonState = 0,
            hScroll = 0f,
            vScroll = 0f,
            remotePoint = 2500 to 4000,
        )
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to false), releaseRes.buttonTransitions)

        val upRes = policy.onTouchEvent(
            actionMasked = MotionEvent.ACTION_UP,
            buttonState = 0,
            toolType = MotionEvent.TOOL_TYPE_MOUSE,
            remotePoint = 2500 to 4000,
        )
        assertTrue("ACTION_UP must not emit duplicate release", upRes.buttonTransitions.isEmpty())
        assertFalse(policy.hasActivePress())
    }

    @Test
    fun supportsSideButtonsScrollPreferencesStylusAndReleaseAll() {
        val policy = ExternalPointerPolicy()

        // Side buttons: BUTTON_BACK -> BTN_X1 (8), BUTTON_FORWARD -> BTN_X2 (16).
        val backPress = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_BUTTON_PRESS,
            actionButton = MotionEvent.BUTTON_BACK,
            buttonState = MotionEvent.BUTTON_BACK,
            hScroll = 0f,
            vScroll = 0f,
            remotePoint = 500 to 500,
        )
        assertEquals(listOf(TouchTrackpadController.BTN_X1 to true), backPress.buttonTransitions)

        val forwardPress = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_BUTTON_PRESS,
            actionButton = MotionEvent.BUTTON_FORWARD,
            buttonState = MotionEvent.BUTTON_BACK or MotionEvent.BUTTON_FORWARD,
            hScroll = 0f,
            vScroll = 0f,
            remotePoint = 500 to 500,
        )
        assertEquals(listOf(TouchTrackpadController.BTN_X2 to true), forwardPress.buttonTransitions)

        // releaseAll releases all held buttons cleanly.
        assertEquals(
            listOf(
                TouchTrackpadController.BTN_X1 to false,
                TouchTrackpadController.BTN_X2 to false,
            ),
            policy.releaseAll(),
        )
        assertFalse(policy.hasActivePress())

        // Scroll honors sensitivity & naturalScroll.
        val scrollNormal = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_SCROLL,
            actionButton = 0,
            buttonState = 0,
            hScroll = 0.5f,
            vScroll = -1.0f,
            remotePoint = null,
            scrollSensitivity = 2.0f,
            naturalScroll = false,
        )
        assertEquals(120 to -240, scrollNormal.wheelDelta)

        val scrollNatural = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_SCROLL,
            actionButton = 0,
            buttonState = 0,
            hScroll = 0.5f,
            vScroll = -1.0f,
            remotePoint = null,
            scrollSensitivity = 1.0f,
            naturalScroll = true,
        )
        assertEquals(-60 to 120, scrollNatural.wheelDelta)

        val scrollNan = policy.onGenericMotionEvent(
            actionMasked = MotionEvent.ACTION_SCROLL,
            actionButton = 0,
            buttonState = 0,
            hScroll = Float.NaN,
            vScroll = 0f,
            remotePoint = null,
        )
        assertNull(scrollNan.wheelDelta)

        // Stylus tip touch without buttonState synthesizes BTN_LEFT down and up.
        val stylusDown = policy.onTouchEvent(
            actionMasked = MotionEvent.ACTION_DOWN,
            buttonState = 0,
            toolType = MotionEvent.TOOL_TYPE_STYLUS,
            remotePoint = 100 to 200,
        )
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to true), stylusDown.buttonTransitions)
        val stylusUp = policy.onTouchEvent(
            actionMasked = MotionEvent.ACTION_UP,
            buttonState = 0,
            toolType = MotionEvent.TOOL_TYPE_STYLUS,
            remotePoint = 150 to 250,
        )
        assertEquals(listOf(TouchTrackpadController.BTN_LEFT to false), stylusUp.buttonTransitions)
    }

    @Test
    fun setCursorPositionSyncsTrackpadControllerCoordinates() {
        val ctrl = TouchTrackpadController(
            object : TouchTrackpadController.InputEmitter {
                override fun sendMove(x: Int, y: Int) = Unit
                override fun sendButton(mask: Int, down: Boolean) = Unit
                override fun sendWheel(dx: Int, dy: Int) = Unit
                override fun onToggleKeyboard() = Unit
            },
        )
        ctrl.setCursorPosition(8400, 1200)
        assertEquals(8400, ctrl.cursorX)
        assertEquals(1200, ctrl.cursorY)

        ctrl.setCursorPosition(-50, 99_999)
        assertEquals(0, ctrl.cursorX)
        assertEquals(10_000, ctrl.cursorY)
    }
}
