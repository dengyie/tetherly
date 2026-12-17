package app.tetherly

import android.content.Context

class Prefs(ctx: Context) {
    private val p = ctx.getSharedPreferences("tetherly", Context.MODE_PRIVATE)

    var desktopAddr: String
        get() = p.getString("desktop_addr", "192.168.1.2:45717") ?: "192.168.1.2:45717"
        set(v) { p.edit().putString("desktop_addr", v).apply() }

    var pin: String
        get() = p.getString("pin", "") ?: ""
        set(v) { p.edit().putString("pin", v).apply() }

    var mutePhoneOnMirror: Boolean
        get() = p.getBoolean("mute_phone_on_mirror", true)
        set(v) { p.edit().putBoolean("mute_phone_on_mirror", v).apply() }

    var proScreenOffOnMirror: Boolean
        get() = p.getBoolean("pro_screen_off_on_mirror", false)
        set(v) { p.edit().putBoolean("pro_screen_off_on_mirror", v).apply() }

    var proVirtualDisplayMode: Boolean
        get() = p.getBoolean("pro_virtual_display_mode", false)
        set(v) { p.edit().putBoolean("pro_virtual_display_mode", v).apply() }

    var proVirtualDisplayPackage: String
        get() = p.getString("pro_virtual_display_package", "") ?: ""
        set(v) { p.edit().putString("pro_virtual_display_package", v).apply() }

    var autoCheckUpdates: Boolean
        get() = p.getBoolean("auto_check_updates", true)
        set(v) { p.edit().putBoolean("auto_check_updates", v).apply() }

    var lastUpdateCheckMs: Long
        get() = p.getLong("last_update_check_ms", 0L)
        set(v) { p.edit().putLong("last_update_check_ms", v).apply() }

    var releaseEtag: String
        get() = p.getString("release_etag", "") ?: ""
        set(v) { p.edit().putString("release_etag", v).apply() }

    var remoteDesktopPreset: String
        get() = normalizePreset(p.getString("remote_desktop_preset", DEFAULT_PRESET))
        set(v) { p.edit().putString("remote_desktop_preset", normalizePreset(v)).apply() }

    var touchpadSensitivity: Float
        get() = clampSensitivity(p.getFloat("touchpad_sensitivity", 1.0f))
        set(v) { p.edit().putFloat("touchpad_sensitivity", clampSensitivity(v)).apply() }

    var scrollSensitivity: Float
        get() = clampSensitivity(p.getFloat("scroll_sensitivity", 1.0f))
        set(v) { p.edit().putFloat("scroll_sensitivity", clampSensitivity(v)).apply() }

    var naturalScroll: Boolean
        get() = p.getBoolean("natural_scroll", false)
        set(v) { p.edit().putBoolean("natural_scroll", v).apply() }

    var rdAudioVolume: Float
        get() = clampVolume(p.getFloat("rd_audio_volume", 1.0f))
        set(v) { p.edit().putFloat("rd_audio_volume", clampVolume(v)).apply() }

    var rdAudioEnabled: Boolean
        get() = p.getBoolean("rd_audio_enabled", true)
        set(v) { p.edit().putBoolean("rd_audio_enabled", v).apply() }

    var rdShowStatsHud: Boolean
        get() = p.getBoolean("rd_show_stats_hud", false)
        set(v) { p.edit().putBoolean("rd_show_stats_hud", v).apply() }

    var proVirtualDisplayOrientation: String
        get() = normalizeVirtualOrientation(p.getString("pro_virtual_display_orientation", DEFAULT_ORIENTATION))
        set(v) { p.edit().putString("pro_virtual_display_orientation", normalizeVirtualOrientation(v)).apply() }

    companion object {
        const val DEFAULT_PRESET = "smooth"
        const val DEFAULT_ORIENTATION = "auto"
        const val MIN_SENSITIVITY = 0.4f
        const val MAX_SENSITIVITY = 2.5f
        val VALID_PRESETS = setOf("auto", "ultra_smooth", "smooth", "balanced", "sharp", "lossless")
        val VALID_ORIENTATIONS = setOf("auto", "portrait", "landscape")

        fun normalizePreset(raw: String?): String {
            val clean = raw?.trim()?.lowercase().orEmpty()
            return if (clean in VALID_PRESETS) clean else DEFAULT_PRESET
        }

        fun normalizeVirtualOrientation(raw: String?): String {
            val clean = raw?.trim()?.lowercase().orEmpty()
            return if (clean in VALID_ORIENTATIONS) clean else DEFAULT_ORIENTATION
        }

        fun clampSensitivity(v: Float): Float =
            if (v.isNaN() || v.isInfinite()) 1.0f else v.coerceIn(MIN_SENSITIVITY, MAX_SENSITIVITY)

        fun clampVolume(v: Float): Float =
            if (v.isNaN() || v.isInfinite()) 1.0f else v.coerceIn(0.0f, 1.0f)
    }
}
