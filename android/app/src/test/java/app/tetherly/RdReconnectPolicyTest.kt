package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RdReconnectPolicyTest {
    @Test
    fun backsOffBoundedlyWhenControlConnectedAndPausesWhileOffline() {
        val policy = RdReconnectPolicy(
            maxAutoAttempts = 3,
            baseDelayMs = 1_000L,
            maxDelayMs = 4_000L,
        )

        // First error schedules +1000ms.
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 1_000L))
        assertEquals(500L, policy.pendingDelayMs(1_500L))
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 1_999L))
        assertTrue(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 2_000L))
        assertEquals(1, policy.attempts)

        // Control session drops offline -> timer pauses and attempts do NOT advance.
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, 1, "control offline", 3_000L))
        assertNull(policy.pendingDelayMs(3_000L))
        assertEquals(1, policy.attempts)

        // Control session recovers -> schedules attempt 2 (+2000ms).
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 5_000L))
        assertEquals(2_000L, policy.pendingDelayMs(5_000L))
        assertTrue(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 7_000L))
        assertEquals(2, policy.attempts)

        // Attempt 3 (+4000ms).
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 8_000L))
        assertTrue(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 12_000L))
        assertEquals(3, policy.attempts)
        assertTrue(policy.isExhausted())

        // Exhausted: no further auto attempts until manual retry or streaming success.
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "channel closed", 50_000L))
        assertNull(policy.pendingDelayMs(50_000L))

        policy.resetForManualRetry()
        assertEquals(0, policy.attempts)
        assertFalse(policy.isExhausted())
    }

    @Test
    fun rejectsPermanentErrorsAndResetsOnStreaming() {
        val policy = RdReconnectPolicy()
        assertFalse(RdReconnectPolicy.isRetryableError("remote session rejected: user denied"))
        assertTrue(RdReconnectPolicy.isRetryableError("remote session rejected: Busy"))
        assertTrue(RdReconnectPolicy.isRetryableError("screen channel closed"))

        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "remote session rejected: denied", 1_000L))
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "remote session rejected: denied", 10_000L))

        // Busy retries and resets when streaming resumes.
        assertFalse(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "Busy", 1_000L))
        assertTrue(policy.evaluate(RdReconnectPolicy.RD_ERROR, RdReconnectPolicy.SESSION_CONNECTED, "Busy", 2_000L))
        assertEquals(1, policy.attempts)

        assertFalse(policy.evaluate(RdReconnectPolicy.RD_STREAMING, RdReconnectPolicy.SESSION_CONNECTED, "", 2_500L))
        assertEquals(0, policy.attempts)
    }

    @Test
    fun doubleBackPolicyDismissesOverlaysBeforeDoubleTapExit() {
        val back = RdBackPressPolicy(doublePressWindowMs = 2_000L)
        assertEquals(BackAction.CollapsePanel, back.onBackPressed(panelOpen = true, keyboardOrImeOpen = true, nowMs = 100L))
        assertEquals(BackAction.CloseKeyboard, back.onBackPressed(panelOpen = false, keyboardOrImeOpen = true, nowMs = 200L))
        assertEquals(BackAction.PromptExitAgain, back.onBackPressed(panelOpen = false, keyboardOrImeOpen = false, nowMs = 1_000L))
        // Window expired (>2s) -> prompt again instead of exiting.
        assertEquals(BackAction.PromptExitAgain, back.onBackPressed(panelOpen = false, keyboardOrImeOpen = false, nowMs = 3_500L))
        // Within 2s -> exit.
        assertEquals(BackAction.ExitActivity, back.onBackPressed(panelOpen = false, keyboardOrImeOpen = false, nowMs = 4_800L))
    }

    @Test
    fun prefsNormalizationSupportsAllRdPresetsIncludingAutoAndLossless() {
        assertEquals("auto", Prefs.normalizePreset("auto"))
        assertEquals("ultra_smooth", Prefs.normalizePreset("ultra_smooth"))
        assertEquals("smooth", Prefs.normalizePreset("smooth"))
        assertEquals("balanced", Prefs.normalizePreset("balanced"))
        assertEquals("sharp", Prefs.normalizePreset("sharp"))
        assertEquals("lossless", Prefs.normalizePreset("lossless"))
        assertEquals("lossless", Prefs.normalizePreset("  LOSSLESS "))
        assertEquals("auto", Prefs.normalizePreset(" AUTO "))
        assertEquals("smooth", Prefs.normalizePreset("unknown_preset"))
        assertEquals("smooth", Prefs.normalizePreset(""))
        assertEquals(
            Prefs.VALID_PRESETS,
            ExternalPointerPolicy.RD_QUALITY_PRESETS.map { it.first }.toSet(),
        )

        assertEquals(0.4f, Prefs.clampSensitivity(0.1f), 0.001f)
        assertEquals(2.5f, Prefs.clampSensitivity(9.0f), 0.001f)
        assertEquals(1.0f, Prefs.clampSensitivity(Float.NaN), 0.001f)
        assertEquals(0.0f, Prefs.clampVolume(-0.5f), 0.001f)
        assertEquals(1.0f, Prefs.clampVolume(1.5f), 0.001f)
    }

    @Test
    fun pollBackoffPolicyGatesInactiveStatesAndFastNullPolls() {
        assertFalse(RdPollBackoffPolicy.shouldPoll(-1))
        assertFalse(RdPollBackoffPolicy.shouldPoll(RdReconnectPolicy.RD_IDLE))
        assertFalse(RdPollBackoffPolicy.shouldPoll(RdReconnectPolicy.RD_CONNECTING))
        assertTrue(RdPollBackoffPolicy.shouldPoll(RdReconnectPolicy.RD_STREAMING))
        assertTrue(RdPollBackoffPolicy.shouldPoll(RdReconnectPolicy.RD_CONTROLLING))
        assertFalse(RdPollBackoffPolicy.shouldPoll(RdReconnectPolicy.RD_ERROR))

        // Inactive states always back off 100ms.
        assertEquals(
            RdPollBackoffPolicy.INACTIVE_DELAY_MS,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_IDLE, receivedPacket = false, elapsedMs = 0L),
        )
        assertEquals(
            RdPollBackoffPolicy.INACTIVE_DELAY_MS,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_ERROR, receivedPacket = false, elapsedMs = 250L),
        )

        // Active streaming + fast null (< 20ms) backs off 50ms to prevent busy-spin.
        assertEquals(
            RdPollBackoffPolicy.FAST_NULL_BACKOFF_MS,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_STREAMING, receivedPacket = false, elapsedMs = 0L),
        )
        assertEquals(
            RdPollBackoffPolicy.FAST_NULL_BACKOFF_MS,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_CONTROLLING, receivedPacket = false, elapsedMs = 19L),
        )

        // Active streaming + normal blocking timeout (>= 20ms) or packet received returns 0ms delay.
        assertEquals(
            0L,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_STREAMING, receivedPacket = false, elapsedMs = 20L),
        )
        assertEquals(
            0L,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_STREAMING, receivedPacket = false, elapsedMs = 250L),
        )
        assertEquals(
            0L,
            RdPollBackoffPolicy.nextDelayMs(RdReconnectPolicy.RD_STREAMING, receivedPacket = true, elapsedMs = 1L),
        )
    }
}
