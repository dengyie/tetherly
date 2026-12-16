package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class TetherlyInputTextPolicyTest {
    @Test
    fun passwordFieldsNeverOverwriteMaskedBulletsWithSetText() {
        assertNull(
            TetherlyInputTextPolicy.planInsert(
                existingText = "••••••",
                isShowingHintText = false,
                isEditable = true,
                isPassword = true,
                selectionStart = 6,
                selectionEnd = 6,
                insertText = "a",
            ),
        )
        assertNull(
            TetherlyInputTextPolicy.planDelete(
                existingText = "••••••",
                isShowingHintText = false,
                isEditable = true,
                isPassword = true,
                selectionStart = 6,
                selectionEnd = 6,
                beforeLength = 1,
                afterLength = 0,
            ),
        )
    }

    @Test
    fun insertAndDeleteRespectCursorOffsetsSelectionsAndHints() {
        // Insert in middle of existing text at offset 3.
        val midInsert = TetherlyInputTextPolicy.planInsert(
            existingText = "abcdef",
            isShowingHintText = false,
            isEditable = true,
            isPassword = false,
            selectionStart = 3,
            selectionEnd = 3,
            insertText = "XY",
        )
        assertEquals(TextEditPlan("abcXYdef", 5, 5), midInsert)

        // Replace selected range [1, 4).
        val replaceSel = TetherlyInputTextPolicy.planInsert(
            existingText = "abcdef",
            isShowingHintText = false,
            isEditable = true,
            isPassword = false,
            selectionStart = 4,
            selectionEnd = 1,
            insertText = "Z",
        )
        assertEquals(TextEditPlan("aZef", 2, 2), replaceSel)

        // Hint text is ignored on insert and rejected on delete.
        val hintInsert = TetherlyInputTextPolicy.planInsert(
            existingText = "Enter name",
            isShowingHintText = true,
            isEditable = true,
            isPassword = false,
            selectionStart = 0,
            selectionEnd = 0,
            insertText = "Hi",
        )
        assertEquals(TextEditPlan("Hi", 2, 2), hintInsert)
        assertNull(
            TetherlyInputTextPolicy.planDelete(
                existingText = "Enter name",
                isShowingHintText = true,
                isEditable = true,
                isPassword = false,
                selectionStart = 0,
                selectionEnd = 0,
                beforeLength = 1,
                afterLength = 0,
            ),
        )

        // Backspace at cursor 3 deletes index 2; forward delete at cursor 3 deletes index 3.
        assertEquals(
            TextEditPlan("abdef", 2, 2),
            TetherlyInputTextPolicy.planDelete("abcdef", false, true, false, 3, 3, 1, 0),
        )
        assertEquals(
            TextEditPlan("abcef", 3, 3),
            TetherlyInputTextPolicy.planDelete("abcdef", false, true, false, 3, 3, 0, 1),
        )
    }

    @Test
    fun mouseSideButtonsAlignBetweenAccessibilityAndPro() {
        assertEquals(ReverseGesturePlanner.DEVICE_ACTION_BACK, ReverseGesturePlanner.mouseButtonToDeviceAction(2))
        assertEquals(ReverseGesturePlanner.DEVICE_ACTION_HOME, ReverseGesturePlanner.mouseButtonToDeviceAction(4))
        assertEquals(ReverseGesturePlanner.DEVICE_ACTION_RECENTS, ReverseGesturePlanner.mouseButtonToDeviceAction(8))
        assertEquals(
            ReverseGesturePlanner.DEVICE_ACTION_NOTIFICATIONS,
            ReverseGesturePlanner.mouseButtonToDeviceAction(16),
        )
        assertNull(ReverseGesturePlanner.mouseButtonToDeviceAction(1))
    }
}
