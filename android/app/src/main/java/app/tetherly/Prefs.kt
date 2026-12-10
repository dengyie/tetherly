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
}
