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
}
