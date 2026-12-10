package app.tetherly.pro

import android.view.KeyEvent

/**
 * Pure Kotlin mapping between Windows VK codes (sent by Tetherly desktop/web
 * clients on the `TIN1` wire protocol) and Android `KeyEvent` keycodes & meta
 * state, plus normalized `0..10000` coordinate scaling.
 */
object ProInputKeyMapper {
    const val MOD_SHIFT = 1
    const val MOD_CTRL = 2
    const val MOD_ALT = 4
    const val MOD_WIN = 8

    fun mapModifiers(mods: Int): Int {
        var meta = 0
        if ((mods and MOD_SHIFT) != 0) meta = meta or KeyEvent.META_SHIFT_ON or KeyEvent.META_SHIFT_LEFT_ON
        if ((mods and MOD_CTRL) != 0) meta = meta or KeyEvent.META_CTRL_ON or KeyEvent.META_CTRL_LEFT_ON
        if ((mods and MOD_ALT) != 0) meta = meta or KeyEvent.META_ALT_ON or KeyEvent.META_ALT_LEFT_ON
        if ((mods and MOD_WIN) != 0) meta = meta or KeyEvent.META_META_ON or KeyEvent.META_META_LEFT_ON
        return meta
    }

    fun vkToKeyCode(vk: Int): Int = when (vk) {
        0x08 -> KeyEvent.KEYCODE_DEL
        0x09 -> KeyEvent.KEYCODE_TAB
        0x0D -> KeyEvent.KEYCODE_ENTER
        0x10, 0xA0 -> KeyEvent.KEYCODE_SHIFT_LEFT
        0xA1 -> KeyEvent.KEYCODE_SHIFT_RIGHT
        0x11, 0xA2 -> KeyEvent.KEYCODE_CTRL_LEFT
        0xA3 -> KeyEvent.KEYCODE_CTRL_RIGHT
        0x12, 0xA4 -> KeyEvent.KEYCODE_ALT_LEFT
        0xA5 -> KeyEvent.KEYCODE_ALT_RIGHT
        0x14 -> KeyEvent.KEYCODE_CAPS_LOCK
        0x1B -> KeyEvent.KEYCODE_ESCAPE
        0x20 -> KeyEvent.KEYCODE_SPACE
        0x21 -> KeyEvent.KEYCODE_PAGE_UP
        0x22 -> KeyEvent.KEYCODE_PAGE_DOWN
        0x23 -> KeyEvent.KEYCODE_MOVE_END
        0x24 -> KeyEvent.KEYCODE_MOVE_HOME
        0x25 -> KeyEvent.KEYCODE_DPAD_LEFT
        0x26 -> KeyEvent.KEYCODE_DPAD_UP
        0x27 -> KeyEvent.KEYCODE_DPAD_RIGHT
        0x28 -> KeyEvent.KEYCODE_DPAD_DOWN
        0x2D -> KeyEvent.KEYCODE_INSERT
        0x2E -> KeyEvent.KEYCODE_FORWARD_DEL
        in 0x30..0x39 -> KeyEvent.KEYCODE_0 + (vk - 0x30)
        in 0x41..0x5A -> KeyEvent.KEYCODE_A + (vk - 0x41)
        0x5B -> KeyEvent.KEYCODE_META_LEFT
        0x5C -> KeyEvent.KEYCODE_META_RIGHT
        in 0x60..0x69 -> KeyEvent.KEYCODE_NUMPAD_0 + (vk - 0x60)
        in 0x70..0x7B -> KeyEvent.KEYCODE_F1 + (vk - 0x70)
        0xBA -> KeyEvent.KEYCODE_SEMICOLON
        0xBB -> KeyEvent.KEYCODE_EQUALS
        0xBC -> KeyEvent.KEYCODE_COMMA
        0xBD -> KeyEvent.KEYCODE_MINUS
        0xBE -> KeyEvent.KEYCODE_PERIOD
        0xBF -> KeyEvent.KEYCODE_SLASH
        0xC0 -> KeyEvent.KEYCODE_GRAVE
        0xDB -> KeyEvent.KEYCODE_LEFT_BRACKET
        0xDC -> KeyEvent.KEYCODE_BACKSLASH
        0xDD -> KeyEvent.KEYCODE_RIGHT_BRACKET
        0xDE -> KeyEvent.KEYCODE_APOSTROPHE
        else -> KeyEvent.KEYCODE_UNKNOWN
    }

    fun isAsciiDirectInjectable(cp: Int): Boolean =
        cp == '\n'.code || cp == '\t'.code || cp in 0x20..0x7E

    fun normalizedToPx(norm: Int, extentPx: Int): Float {
        val clamped = norm.coerceIn(0, 10_000)
        return (clamped.toFloat() / 10_000f) * (extentPx.coerceAtLeast(1) - 1).toFloat().coerceAtLeast(1f)
    }
}
