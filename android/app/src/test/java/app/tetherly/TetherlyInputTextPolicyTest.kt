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

    @Test
    fun selectAllAndCursorNavigationSupportSingleMultiLineShiftAndSurrogates() {
        // Ctrl+A selects all editable text, ignores hints, rejects non-editable.
        assertEquals(
            SelectionPlan(0, 11),
            TetherlyInputTextPolicy.planSelectAll("hello world", isShowingHintText = false, isEditable = true),
        )
        assertEquals(
            SelectionPlan(0, 0),
            TetherlyInputTextPolicy.planSelectAll("Enter text", isShowingHintText = true, isEditable = true),
        )
        assertNull(
            TetherlyInputTextPolicy.planSelectAll("readonly", isShowingHintText = false, isEditable = false),
        )

        // Left / Right / Home / End on multi-line text.
        val multi = "abcde\nxy\n12345"
        // Line 0: 0..5, Line 1: 6..8, Line 2: 9..14
        // Start at "y" (offset 7).
        assertEquals(
            SelectionPlan(6, 6),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x25),
        )
        assertEquals(
            SelectionPlan(8, 8),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x27),
        )
        assertEquals(
            SelectionPlan(6, 6),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x24),
        )
        assertEquals(
            SelectionPlan(8, 8),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x23),
        )
        // Ctrl+Home / Ctrl+End jump to document start / end.
        assertEquals(
            SelectionPlan(0, 0),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x24, jumpDocument = true),
        )
        assertEquals(
            SelectionPlan(multi.length, multi.length),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x23, jumpDocument = true),
        )
        // Up / Down preserve column, clamping to shorter lines and document bounds.
        assertEquals(
            SelectionPlan(8, 8),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 13, 13, keyCode = 0x26),
        )
        assertEquals(
            SelectionPlan(2, 2),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 8, 8, keyCode = 0x26),
        )
        assertEquals(
            SelectionPlan(0, 0),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 4, 4, keyCode = 0x26),
        )
        assertEquals(
            SelectionPlan(8, 8),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 4, 4, keyCode = 0x28),
        )
        assertEquals(
            SelectionPlan(10, 10),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 7, 7, keyCode = 0x28),
        )
        assertEquals(
            SelectionPlan(multi.length, multi.length),
            TetherlyInputTextPolicy.planNavigation(multi, false, true, 10, 10, keyCode = 0x28),
        )

        // Selection collapse without Shift vs extension with Shift + anchorOverride.
        assertEquals(
            SelectionPlan(2, 2),
            TetherlyInputTextPolicy.planNavigation("abcdef", false, true, 2, 5, keyCode = 0x25, extendSelection = false),
        )
        assertEquals(
            SelectionPlan(5, 5),
            TetherlyInputTextPolicy.planNavigation("abcdef", false, true, 2, 5, keyCode = 0x27, extendSelection = false),
        )
        assertEquals(
            SelectionPlan(3, 5),
            TetherlyInputTextPolicy.planNavigation(
                existingText = "abcdef",
                isShowingHintText = false,
                isEditable = true,
                selectionStart = 4,
                selectionEnd = 5,
                keyCode = 0x25,
                extendSelection = true,
                anchorOverride = 5,
            ),
        )

        // Surrogate pair (emoji) step-over keeps UTF-16 code units intact.
        val emoji = "a\uD83D\uDE00b" // length = 4: 'a'(0), high(1), low(2), 'b'(3)
        assertEquals(
            SelectionPlan(3, 3),
            TetherlyInputTextPolicy.planNavigation(emoji, false, true, 1, 1, keyCode = 0x27),
        )
        assertEquals(
            SelectionPlan(1, 1),
            TetherlyInputTextPolicy.planNavigation(emoji, false, true, 3, 3, keyCode = 0x25),
        )
    }
}
