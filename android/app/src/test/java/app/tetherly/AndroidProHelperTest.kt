package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidProHelperTest {
    @Test
    fun `adb command formats package name cleanly`() {
        assertEquals(
            "adb shell appops set app.tetherly PROJECT_MEDIA allow",
            AndroidProHelper.adbProjectMediaCommand("app.tetherly"),
        )
    }

    @Test
    fun `shizuku package constant matches official package id`() {
        assertEquals("moe.shizuku.privileged.api", AndroidProHelper.SHIZUKU_PACKAGE)
    }

    @Test
    fun `pro status data class preserves flags`() {
        val status = AndroidProHelper.ProStatus(
            projectMediaAllowed = true,
            shizukuInstalled = true,
            shizukuRunning = false,
            adbCommand = AndroidProHelper.adbProjectMediaCommand("app.tetherly"),
        )
        assertTrue(status.projectMediaAllowed)
        assertTrue(status.shizukuInstalled)
        assertFalse(status.shizukuRunning)
        assertTrue(status.adbCommand.contains("PROJECT_MEDIA allow"))
    }
}
