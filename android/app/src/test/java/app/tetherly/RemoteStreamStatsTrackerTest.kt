package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteStreamStatsTrackerTest {
    @Test
    fun computesRollingFpsKbpsDropsAndHardwareDecoderBadge() {
        val tracker = RemoteStreamStatsTracker(windowMs = 2_000L)

        // Feed 30 frames of 5000 bytes each over 1000ms (seq 1..30, skipping seq 10 -> 1 drop).
        var t = 1_000L
        for (seq in 1L..30L) {
            if (seq == 10L) continue
            tracker.recordFrame(timestampMs = t, byteCount = 5_000, seq = seq)
            t += 34L
        }
        tracker.recordDroppedFrame(2L)

        val stats = tracker.snapshot(
            nowMs = 2_000L,
            codecName = "c2.qti.avc.decoder",
            routeKind = "LAN",
            width = 1920,
            height = 1080,
            rttMs = 12,
        )
        assertEquals(29.0f, stats.fps, 0.2f)
        // 29 * 5000 bytes * 8 bits / 1000 ms = 1160 Kbps
        assertEquals(1160, stats.kbps)
        assertEquals(3L, stats.droppedFrames)
        assertTrue(stats.isHardwareDecoder)
        assertEquals("LAN", stats.routeKind)
        assertEquals(12, stats.rttMs)

        val swStats = tracker.snapshot(
            nowMs = 5_000L,
            codecName = "c2.android.avc.decoder",
            routeKind = "Relay",
            width = 1280,
            height = 720,
        )
        assertEquals(0f, swStats.fps, 0.01f)
        assertEquals(0, swStats.kbps)
        assertFalse(swStats.isHardwareDecoder)
        assertEquals("Relay", swStats.routeKind)
        assertEquals(-1, swStats.rttMs)

        tracker.reset()
        val cleared = tracker.snapshot(nowMs = 5_000L)
        assertEquals(0L, cleared.droppedFrames)
        assertEquals(0f, cleared.fps, 0.01f)
        assertEquals(-1, cleared.rttMs)
    }

    @Test
    fun telemetryFormatterFormatsRttAndHudLines() {
        assertEquals("--", RdTelemetryFormatter.formatRttMs(-1))
        assertEquals("--", RdTelemetryFormatter.formatRttMs(-25))
        assertEquals("0 ms", RdTelemetryFormatter.formatRttMs(0))
        assertEquals("12 ms", RdTelemetryFormatter.formatRttMs(12))

        val withRtt = RemoteStreamStats(
            fps = 60.0f,
            kbps = 4200,
            droppedFrames = 2L,
            codecName = "c2.qti.avc.decoder",
            isHardwareDecoder = true,
            routeKind = "LAN",
            width = 1920,
            height = 1080,
            rttMs = 12,
        )
        assertEquals("60.0 FPS · 4200 Kbps · LAN", RdTelemetryFormatter.formatPrimaryLine(withRtt))
        assertEquals("1920×1080 · 丢帧 2 · RTT 12 ms", RdTelemetryFormatter.formatSecondaryLine(withRtt))
        assertEquals("HW · c2.qti.avc.decoder", RdTelemetryFormatter.formatCodecLine(withRtt))

        val withoutRtt = RemoteStreamStats(
            fps = 0f,
            kbps = 0,
            droppedFrames = 0L,
            codecName = "",
            isHardwareDecoder = false,
            routeKind = "",
            width = 1280,
            height = 720,
            rttMs = -1,
        )
        assertEquals("0.0 FPS · 0 Kbps · 直连", RdTelemetryFormatter.formatPrimaryLine(withoutRtt))
        assertEquals("1280×720 · 丢帧 0 · RTT --", RdTelemetryFormatter.formatSecondaryLine(withoutRtt))
        assertEquals("--", RdTelemetryFormatter.formatCodecLine(withoutRtt))
    }
}
