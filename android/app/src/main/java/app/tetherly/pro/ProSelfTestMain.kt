package app.tetherly.pro

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Looper
import android.os.SystemClock
import android.view.KeyEvent

/**
 * Standalone smoke-test entrypoint executable on a real Android device via:
 * `adb shell CLASSPATH=$(pm path app.tetherly | sed 's/package://') app_process64 /system/bin app.tetherly.pro.ProSelfTestMain`
 *
 * Exercises hidden/system APIs (`TetherlyProService`, `InputManager`,
 * `DisplayPowerBridge` reflection, and `VirtualDisplay` + `MediaCodec` Surface creation)
 * safely and restores physical display power before exiting.
 */
object ProSelfTestMain {
    @JvmStatic
    fun main(args: Array<String>) {
        @Suppress("DEPRECATION")
        if (Looper.myLooper() == null) {
            Looper.prepareMainLooper()
        }
        println("TetherlyProSelfTest sdk=${Build.VERSION.SDK_INT} release=${Build.VERSION.RELEASE}")

        val svc = TetherlyProService(null)
        println("ping=${svc.ping()}")

        // 1. Test InputManager reflection (harmless non-destructive KEYCODE_UNKNOWN / Meta query or key up/down test)
        val now = SystemClock.uptimeMillis()
        val keyOk = svc.injectKey(0, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_SHIFT_LEFT, 0, 0, now, now)
        println("input_inject_ok=$keyOk")

        // 2. Test VirtualDisplay + MediaCodec input Surface creation & resize
        var vdId = -1
        var vdResizeOk = false
        var codec: MediaCodec? = null
        try {
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, 720, 1280).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, 2_000_000)
                setInteger(MediaFormat.KEY_FRAME_RATE, 30)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            }
            codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC).apply {
                configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            }
            val surface = codec.createInputSurface()
            codec.start()
            vdId = svc.createVirtualDisplay("TetherlySelfTestVD", 720, 1280, 240, surface)
            if (vdId > 0) {
                vdResizeOk = svc.resizeVirtualDisplay(1080, 1920, 320)
            }
        } catch (t: Throwable) {
            println("virtual_display_err=${t.javaClass.simpleName}:${t.message}")
        } finally {
            svc.releaseVirtualDisplay()
            try {
                codec?.stop()
                codec?.release()
            } catch (_: Throwable) {
            }
        }
        println("virtual_display_id=$vdId virtual_display_resize_ok=$vdResizeOk")

        // 3. Test display power reflection toggle OFF -> immediately back ON (unless --skip-power)
        if (!args.contains("--skip-power")) {
            val offOk = svc.setScreenPowerOff(true)
            Thread.sleep(150)
            val onOk = svc.setScreenPowerOff(false)
            println("display_power_off_ok=$offOk display_power_on_ok=$onOk")
        }

        if (!keyOk || vdId <= 0 || !vdResizeOk) {
            System.exit(1)
        }
        println("ALL_PRO_SELFTESTS_OK=1")
    }
}
