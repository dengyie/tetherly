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
        )
        assertEquals(29.0f, stats.fps, 0.2f)
        // 29 * 5000 bytes * 8 bits / 1000 ms = 1160 Kbps
        assertEquals(1160, stats.kbps)
        assertEquals(3L, stats.droppedFrames)
        assertTrue(stats.isHardwareDecoder)
        assertEquals("LAN", stats.routeKind)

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

        tracker.reset()
        val cleared = tracker.snapshot(nowMs = 5_000L)
        assertEquals(0L, cleared.droppedFrames)
        assertEquals(0f, cleared.fps, 0.01f)
    }
}
