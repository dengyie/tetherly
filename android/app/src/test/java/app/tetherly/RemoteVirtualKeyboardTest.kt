package app.tetherly

import android.view.KeyEvent
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteVirtualKeyboardTest {
    @Test
    fun asciiCharToWinVkMapsLettersDigitsSymbolsAndControlChars() {
        assertEquals(0x41 to false, asciiCharToWinVk('a'))
        assertEquals(0x41 to true, asciiCharToWinVk('A'))
        assertEquals(0x5A to false, asciiCharToWinVk('z'))
        assertEquals(0x30 to false, asciiCharToWinVk('0'))
        assertEquals(0x31 to true, asciiCharToWinVk('!'))
        assertEquals(0x20 to false, asciiCharToWinVk(' '))
        assertEquals(0x09 to false, asciiCharToWinVk('\t'))
        assertEquals(0x0D to false, asciiCharToWinVk('\n'))
        assertEquals(0xBA to true, asciiCharToWinVk(':'))
        assertEquals(0xBF to true, asciiCharToWinVk('?'))
        assertNull(asciiCharToWinVk('你'))
    }

    @Test
    fun quickShortcutSpecsAdaptToMacVsWindowsPeer() {
        val macShortcuts = buildQuickShortcutSpecs(isMacPeer = true)
        assertEquals(
            listOf("Cmd+C", "Cmd+V", "Cmd+X", "Cmd+A", "Cmd+Z", "Cmd+W", "Cmd+Q", "Cmd+Tab", "Cmd+Space"),
            macShortcuts.map { it.label },
        )
        assertArrayEquals(intArrayOf(0x5B, 0x43), macShortcuts.first { it.label == "Cmd+C" }.vks)
        assertArrayEquals(intArrayOf(0x5B, 0x09), macShortcuts.first { it.label == "Cmd+Tab" }.vks)
        assertArrayEquals(intArrayOf(0x5B, 0x20), macShortcuts.first { it.label == "Cmd+Space" }.vks)

        val winShortcuts = buildQuickShortcutSpecs(isMacPeer = false)
        assertEquals(
            listOf("Ctrl+C", "Ctrl+V", "Ctrl+X", "Ctrl+A", "Ctrl+Z", "Alt+Tab", "Win+D", "Ctrl+Alt+Del"),
            winShortcuts.map { it.label },
        )
        assertArrayEquals(intArrayOf(0x11, 0x43), winShortcuts.first { it.label == "Ctrl+C" }.vks)
        assertArrayEquals(intArrayOf(0x11, 0x12, 0x2E), winShortcuts.first { it.label == "Ctrl+Alt+Del" }.vks)
    }

    @Test
    fun hardwareKeyStickyPolicyClearsOnlyAfterNonModifierKeyUp() {
        assertFalse(HardwareKeyStickyPolicy.shouldClearStickyAfterKey(0x43, KeyEvent.ACTION_DOWN, 2))
        assertFalse(HardwareKeyStickyPolicy.shouldClearStickyAfterKey(0x11, KeyEvent.ACTION_UP, 2))
        assertFalse(HardwareKeyStickyPolicy.shouldClearStickyAfterKey(0x5B, KeyEvent.ACTION_UP, 8))
        assertFalse(HardwareKeyStickyPolicy.shouldClearStickyAfterKey(0x43, KeyEvent.ACTION_UP, 0))
        assertTrue(HardwareKeyStickyPolicy.shouldClearStickyAfterKey(0x43, KeyEvent.ACTION_UP, 2))
    }

    @Test
    fun imeComposingStateMachineClearsStuckComposingAfterDeleteSurroundingText() {
        val sm = ImeComposingStateMachine()
        assertFalse(sm.isComposing)

        assertEquals(true, sm.onSetComposingText("ni"))
        assertTrue(sm.isComposing)

        // Still composing when span remains and buffer is non-empty.
        assertFalse(sm.onAfterDeleteSurroundingText(composingSpanStart = 0, editableEmpty = false))
        assertTrue(sm.isComposing)

        // Composing span removed -> clears composing even if non-composing text remains.
        assertTrue(sm.onAfterDeleteSurroundingText(composingSpanStart = -1, editableEmpty = false))
        assertFalse(sm.isComposing)

        // Editable emptied -> clears composing even if span start wasn't cleared first.
        assertEquals(true, sm.onSetComposingText("zh"))
        assertTrue(sm.isComposing)
        assertTrue(sm.onAfterDeleteSurroundingText(composingSpanStart = 0, editableEmpty = true))
        assertFalse(sm.isComposing)

        // Commit/finish transitions back to idle once.
        assertEquals(true, sm.onSetComposingText("zhong"))
        assertTrue(sm.onCommitOrFinish())
        assertFalse(sm.onCommitOrFinish())
    }

    @Test
    fun imeComposingStateMachinePairsControlKeyDownAndConsumesMatchingUp() {
        val sm = ImeComposingStateMachine()

        assertEquals(
            ImeKeyDisposition.DISPATCH_DOWN,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_DOWN),
        )
        // Repeat down while held still pairs cleanly with the final ACTION_UP.
        assertEquals(
            ImeKeyDisposition.DISPATCH_DOWN,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_DOWN),
        )
        assertEquals(
            ImeKeyDisposition.CONSUME_UP,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_UP),
        )
        // Already consumed -> no longer intercepts stray ACTION_UP.
        assertEquals(
            ImeKeyDisposition.FORWARD_SUPER,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_UP),
        )

        // While composing, control keys forward to super and don't record pending up.
        sm.onSetComposingText("ni")
        assertEquals(
            ImeKeyDisposition.FORWARD_SUPER,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_DOWN),
        )
        sm.onCommitOrFinish()
        assertEquals(
            ImeKeyDisposition.FORWARD_SUPER,
            sm.onControlKeyEvent(KeyEvent.KEYCODE_DEL, KeyEvent.ACTION_UP),
        )
    }

    @Test
    fun hardwareKeyDispatchTrackerRejectsUnpairedKeyUp() {
        val tracker = HardwareKeyDispatchTracker()
        assertFalse(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_DEL))

        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_C)
        assertTrue(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_C))
        assertFalse(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_C))

        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_ENTER)
        tracker.clear()
        assertFalse(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_ENTER))
    }

    @Test
    fun androidKeyCodeToVkCoversNumpadAndSystemKeysAndDrainsHeldVks() {
        // Numpad 0..9 and operators
        for (i in 0..9) {
            assertEquals(0x60 + i, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_0 + i))
        }
        assertEquals(0x6A, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_MULTIPLY))
        assertEquals(0x6B, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_ADD))
        assertEquals(0x6D, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_SUBTRACT))
        assertEquals(0x6E, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_DOT))
        assertEquals(0x6F, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_DIVIDE))
        assertEquals(0x0D, androidKeyCodeToVk(KeyEvent.KEYCODE_NUMPAD_ENTER))
        assertEquals(0x90, androidKeyCodeToVk(KeyEvent.KEYCODE_NUM_LOCK))

        // System keys
        assertEquals(0x2C, androidKeyCodeToVk(KeyEvent.KEYCODE_SYSRQ))
        assertEquals(0x91, androidKeyCodeToVk(KeyEvent.KEYCODE_SCROLL_LOCK))
        assertEquals(0x13, androidKeyCodeToVk(KeyEvent.KEYCODE_BREAK))
        assertEquals(0x5D, androidKeyCodeToVk(KeyEvent.KEYCODE_MENU))

        // Held keys drain once cleanly for focus loss / onStop release.
        val tracker = HardwareKeyDispatchTracker()
        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_CTRL_LEFT)
        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_CTRL_RIGHT)
        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_NUMPAD_5)
        tracker.onKeyDownDispatched(KeyEvent.KEYCODE_SYSRQ)
        assertTrue(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_SYSRQ))

        assertEquals(listOf(0x11, 0x65), tracker.drainHeldVks())
        assertTrue(tracker.drainHeldVks().isEmpty())
        assertFalse(tracker.consumeMatchingKeyUp(KeyEvent.KEYCODE_CTRL_LEFT))
    }
}
