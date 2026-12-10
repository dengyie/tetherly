package app.tetherly.pro

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProInputKeyMapperTest {
    @Test
    fun mapsCommonVkCodesAndModifiers() {
        assertEquals(KeyEvent.KEYCODE_ENTER, ProInputKeyMapper.vkToKeyCode(0x0D))
        assertEquals(KeyEvent.KEYCODE_ESCAPE, ProInputKeyMapper.vkToKeyCode(0x1B))
        assertEquals(KeyEvent.KEYCODE_A, ProInputKeyMapper.vkToKeyCode(0x41))
        assertEquals(KeyEvent.KEYCODE_Z, ProInputKeyMapper.vkToKeyCode(0x5A))
        assertEquals(KeyEvent.KEYCODE_0, ProInputKeyMapper.vkToKeyCode(0x30))
        assertEquals(KeyEvent.KEYCODE_F12, ProInputKeyMapper.vkToKeyCode(0x7B))
        assertEquals(KeyEvent.KEYCODE_UNKNOWN, ProInputKeyMapper.vkToKeyCode(0xFFFF))

        val mods = ProInputKeyMapper.mapModifiers(
            ProInputKeyMapper.MOD_CTRL or ProInputKeyMapper.MOD_SHIFT,
        )
        assertTrue((mods and KeyEvent.META_CTRL_ON) != 0)
        assertTrue((mods and KeyEvent.META_SHIFT_ON) != 0)
        assertFalse((mods and KeyEvent.META_ALT_ON) != 0)
    }

    @Test
    fun distinguishesAsciiVsUnicodeTextAndScalesCoordinates() {
        assertTrue(ProInputKeyMapper.isAsciiDirectInjectable('A'.code))
        assertTrue(ProInputKeyMapper.isAsciiDirectInjectable('\n'.code))
        assertTrue(ProInputKeyMapper.isAsciiDirectInjectable(' '.code))
        assertFalse(ProInputKeyMapper.isAsciiDirectInjectable('你'.code))

        assertEquals(0f, ProInputKeyMapper.normalizedToPx(-50, 1080), 0.01f)
        assertEquals(1079f, ProInputKeyMapper.normalizedToPx(10_500, 1080), 0.01f)
        assertEquals(539.5f, ProInputKeyMapper.normalizedToPx(5_000, 1080), 0.1f)
    }
}
