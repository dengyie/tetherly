package app.tetherly

import android.app.AppOpsManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process

import app.tetherly.pro.ProEngineManager
import kotlinx.coroutines.flow.StateFlow

/**
 * Android Pro Mode helper (zero extra dependencies):
 * - Checks `AppOpsManager` `PROJECT_MEDIA` mode (`appops set <pkg> PROJECT_MEDIA allow`).
 * - Detects Shizuku (`moe.shizuku.privileged.api`) installation and active provider state.
 * - Integrates with `ProEngineManager` for screen-off mirror, trusted virtual display, and system InputManager control.
 * - Generates the exact ADB shell command to grant `PROJECT_MEDIA` persistently.
 */
object AndroidProHelper {
    const val SHIZUKU_PACKAGE = "moe.shizuku.privileged.api"
    private const val SHIZUKU_PROVIDER_AUTHORITY = "moe.shizuku.privileged.api.shizuku"
    private const val OP_PROJECT_MEDIA = "android:project_media"

    data class ProStatus(
        val projectMediaAllowed: Boolean,
        val shizukuInstalled: Boolean,
        val shizukuRunning: Boolean,
        val adbCommand: String,
    )

    fun inspect(ctx: Context): ProStatus {
        val shizukuInstalled = isShizukuInstalled(ctx)
        val shizukuRunning = if (shizukuInstalled) isShizukuRunning(ctx) else false
        return ProStatus(
            projectMediaAllowed = hasProjectMediaAppOp(ctx),
            shizukuInstalled = shizukuInstalled,
            shizukuRunning = shizukuRunning,
            adbCommand = adbProjectMediaCommand(ctx),
        )
    }

    fun hasProjectMediaAppOp(ctx: Context): Boolean {
        val appOps = ctx.getSystemService(Context.APP_OPS_SERVICE) as? AppOpsManager ?: return false
        return try {
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                appOps.unsafeCheckOpNoThrow(
                    OP_PROJECT_MEDIA,
                    Process.myUid(),
                    ctx.packageName,
                )
            } else {
                @Suppress("DEPRECATION")
                appOps.checkOpNoThrow(
                    OP_PROJECT_MEDIA,
                    Process.myUid(),
                    ctx.packageName,
                )
            }
            mode == AppOpsManager.MODE_ALLOWED
        } catch (_: Throwable) {
            false
        }
    }

    fun isShizukuInstalled(ctx: Context): Boolean {
        val pm = ctx.packageManager
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getPackageInfo(SHIZUKU_PACKAGE, PackageManager.PackageInfoFlags.of(0))
            } else {
                @Suppress("DEPRECATION")
                pm.getPackageInfo(SHIZUKU_PACKAGE, 0)
            }
            true
        } catch (_: PackageManager.NameNotFoundException) {
            resolveShizukuProvider(ctx)
        } catch (_: Throwable) {
            resolveShizukuProvider(ctx)
        }
    }

    fun isShizukuRunning(ctx: Context): Boolean {
        return try {
            val client = ctx.contentResolver.acquireUnstableContentProviderClient(
                SHIZUKU_PROVIDER_AUTHORITY,
            )
            if (client != null) {
                client.use { true }
            } else {
                false
            }
        } catch (_: SecurityException) {
            // Provider exists and enforces Shizuku API permission.
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun adbProjectMediaCommand(ctx: Context): String =
        adbProjectMediaCommand(ctx.packageName)

    fun adbProjectMediaCommand(packageName: String): String =
        "adb shell appops set $packageName PROJECT_MEDIA allow"

    fun openShizukuApp(ctx: Context): Boolean {
        val launch = ctx.packageManager.getLaunchIntentForPackage(SHIZUKU_PACKAGE) ?: return false
        return try {
            ctx.startActivity(launch)
            true
        } catch (_: Throwable) {
            false
        }
    }

    private fun resolveShizukuProvider(ctx: Context): Boolean {
        val pm = ctx.packageManager
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.resolveContentProvider(
                    SHIZUKU_PROVIDER_AUTHORITY,
                    PackageManager.ComponentInfoFlags.of(0),
                ) != null
            } else {
                @Suppress("DEPRECATION")
                pm.resolveContentProvider(SHIZUKU_PROVIDER_AUTHORITY, 0) != null
            }
        } catch (_: Throwable) {
            false
        }
    }
}
