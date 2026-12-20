package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProjectionPoliciesTest {
    @Test
    fun displayMetricsPrefersLogicalDimensionsOverScaledPhysicalMode() {
        // FHD+ logical (1080x2400) on QHD+ panel (1440x3200): must pick logical 1080x2400.
        val scaledPhone = DisplayMetricsPolicy.resolveLogicalDimensions(
            logicalWidth = 1080,
            logicalHeight = 2400,
            physicalWidth = 1440,
            physicalHeight = 3200,
            rotation = 0,
            dpi = 420,
        )
        assertEquals(DisplayDimensions(1080, 2400, 420), scaledPhone)

        // Foldable natively landscape at ROTATION_0 (2208x1768) must keep logical 2208x1768.
        val foldable = DisplayMetricsPolicy.resolveLogicalDimensions(
            logicalWidth = 2208,
            logicalHeight = 1768,
            physicalWidth = 2208,
            physicalHeight = 1768,
            rotation = 0,
            dpi = 380,
        )
        assertEquals(DisplayDimensions(2208, 1768, 380), foldable)

        // Fallback to physical mode when logical dimensions are unavailable.
        val fallbackLandscape = DisplayMetricsPolicy.resolveLogicalDimensions(
            logicalWidth = 0,
            logicalHeight = 0,
            physicalWidth = 1080,
            physicalHeight = 2400,
            rotation = 1, // ROTATION_90
            dpi = 80,
        )
        assertEquals(DisplayDimensions(2400, 1080, DisplayMetricsPolicy.MIN_DPI), fallbackLandscape)

        // Ultimate fallback when both unavailable.
        val ultimateFallback = DisplayMetricsPolicy.resolveLogicalDimensions(0, 0, 0, 0, 0, 320)
        assertEquals(DisplayDimensions(1080, 2400, 320), ultimateFallback)
    }

    @Test
    fun virtualDisplayOrientationOverrideForcesPortraitOrLandscape() {
        assertEquals(1080 to 2400, DisplayMetricsPolicy.applyOrientationOverride(2400, 1080, "portrait"))
        assertEquals(2400 to 1080, DisplayMetricsPolicy.applyOrientationOverride(1080, 2400, "landscape"))
        assertEquals(1080 to 2400, DisplayMetricsPolicy.applyOrientationOverride(1080, 2400, "auto"))
    }

    @Test
    fun fgsFallbackRetriesWithoutMicrophoneOnApi34SecurityException() {
        val attempts = mutableListOf<Int>()
        val res = FgsFallbackPolicy.executeStart(
            sdkInt = 34,
            virtualDisplayMode = false,
            hasRecordAudio = true,
        ) { fgsTypes ->
            attempts += fgsTypes
            if ((fgsTypes and FgsFallbackPolicy.TYPE_MICROPHONE) != 0) {
                throw SecurityException("background microphone FGS blocked")
            }
        }

        assertTrue(res.started)
        assertTrue(res.microphoneFallbackTriggered)
        assertFalse(res.effectiveHasRecordAudio)
        assertEquals(
            listOf(
                FgsFallbackPolicy.TYPE_MEDIA_PROJECTION or FgsFallbackPolicy.TYPE_MICROPHONE,
                FgsFallbackPolicy.TYPE_MEDIA_PROJECTION,
            ),
            attempts,
        )
        assertEquals(FgsFallbackPolicy.TYPE_MEDIA_PROJECTION, res.effectiveFgsTypes)
    }

    @Test
    fun fgsFallbackRetriesWithoutMicrophoneOnApi34IllegalStateException() {
        val attempts = mutableListOf<Int>()
        val res = FgsFallbackPolicy.executeStart(
            sdkInt = 35,
            virtualDisplayMode = false,
            hasRecordAudio = true,
        ) { fgsTypes ->
            attempts += fgsTypes
            if ((fgsTypes and FgsFallbackPolicy.TYPE_MICROPHONE) != 0) {
                throw IllegalStateException("ForegroundServiceStartNotAllowedException: microphone blocked")
            }
        }

        assertTrue(res.started)
        assertTrue(res.microphoneFallbackTriggered)
        assertFalse(res.effectiveHasRecordAudio)
        assertEquals(
            listOf(
                FgsFallbackPolicy.TYPE_MEDIA_PROJECTION or FgsFallbackPolicy.TYPE_MICROPHONE,
                FgsFallbackPolicy.TYPE_MEDIA_PROJECTION,
            ),
            attempts,
        )
        assertEquals(FgsFallbackPolicy.TYPE_MEDIA_PROJECTION, res.effectiveFgsTypes)
    }

    @Test
    fun fgsStartGuardBlocksBackgroundVirtualDisplayOnApi31Plus() {
        // Android 12-16 background start without consent or running FGS must be blocked.
        assertFalse(
            FgsStartGuardPolicy.canStartForegroundService(
                sdkInt = 35,
                isUiForeground = false,
                isServiceAlreadyRunning = false,
                hasMediaProjectionConsent = false,
            ),
        )
        // Foreground UI start is allowed.
        assertTrue(
            FgsStartGuardPolicy.canStartForegroundService(
                sdkInt = 35,
                isUiForeground = true,
                isServiceAlreadyRunning = false,
                hasMediaProjectionConsent = false,
            ),
        )
        // MediaProjection consent result grants temporary FGS start eligibility before onResume.
        assertTrue(
            FgsStartGuardPolicy.canStartForegroundService(
                sdkInt = 35,
                isUiForeground = false,
                isServiceAlreadyRunning = false,
                hasMediaProjectionConsent = true,
            ),
        )
        // Already-running FGS update is allowed.
        assertTrue(
            FgsStartGuardPolicy.canStartForegroundService(
                sdkInt = 35,
                isUiForeground = false,
                isServiceAlreadyRunning = true,
                hasMediaProjectionConsent = false,
            ),
        )
        // Pre-API 31 has no background FGS start restriction.
        assertTrue(
            FgsStartGuardPolicy.canStartForegroundService(
                sdkInt = 30,
                isUiForeground = false,
                isServiceAlreadyRunning = false,
                hasMediaProjectionConsent = false,
            ),
        )
    }

    @Test
    fun mirrorStateWatchdogReactsToStreamingErrorAndPostStreamingIdle() {
        val watchdog = MirrorStateWatchdog()
        assertEquals(MirrorWatchdogAction.NONE, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_IDLE))
        assertEquals(MirrorWatchdogAction.NONE, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_CONNECTING))
        assertEquals(MirrorWatchdogAction.STREAMING_STARTED, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_STREAMING))
        assertEquals(MirrorWatchdogAction.NONE, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_STREAMING))
        assertEquals(MirrorWatchdogAction.STOP_MIRROR, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_IDLE))

        watchdog.reset()
        assertEquals(MirrorWatchdogAction.STOP_MIRROR, watchdog.onMirrorState(MirrorStateWatchdog.MIRROR_ERROR))
    }

    @Test
    fun mirrorEncoderPolicyClampsBitrateFpsAndMaxLongSideSafely() {
        assertEquals(MirrorEncoderPolicy.MIN_BITRATE_KBPS, MirrorEncoderPolicy.clampBitrateKbps(50))
        assertEquals(MirrorEncoderPolicy.MAX_BITRATE_KBPS, MirrorEncoderPolicy.clampBitrateKbps(80_000))
        assertEquals(3500, MirrorEncoderPolicy.clampBitrateKbps(3500))

        assertEquals(MirrorEncoderPolicy.MIN_FPS, MirrorEncoderPolicy.clampFps(1))
        assertEquals(MirrorEncoderPolicy.MAX_FPS, MirrorEncoderPolicy.clampFps(120))
        assertEquals(60, MirrorEncoderPolicy.clampFps(60))

        assertEquals(MirrorEncoderPolicy.MIN_MAX_LONG_SIDE, MirrorEncoderPolicy.clampMaxLongSide(120))
        assertEquals(MirrorEncoderPolicy.MAX_MAX_LONG_SIDE, MirrorEncoderPolicy.clampMaxLongSide(8192))
        assertEquals(1920, MirrorEncoderPolicy.clampMaxLongSide(1920))

        val empty = MirrorEncoderPolicy.sanitizeUpdate(null, null, null)
        assertFalse(empty.hasAnyChange)

        val partial = MirrorEncoderPolicy.sanitizeUpdate(bitrateKbps = 999_999, fps = 2, maxLongSide = null)
        assertTrue(partial.hasAnyChange)
        assertEquals(MirrorEncoderPolicy.MAX_BITRATE_KBPS, partial.bitrateKbps)
        assertEquals(MirrorEncoderPolicy.MIN_FPS, partial.fps)
        assertEquals(null, partial.maxLongSide)

        val full = MirrorEncoderPolicy.sanitizeUpdate(bitrateKbps = 150, fps = 144, maxLongSide = 160)
        assertEquals(
            MirrorEncoderUpdate(
                bitrateKbps = MirrorEncoderPolicy.MIN_BITRATE_KBPS,
                fps = MirrorEncoderPolicy.MAX_FPS,
                maxLongSide = MirrorEncoderPolicy.MIN_MAX_LONG_SIDE,
            ),
            full,
        )
    }
}
