package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ClipboardSyncGuardTest {
    @Test
    fun allowsABATransitionBothDirectionsWhileSuppressingEchoes() {
        val guard = ClipboardSyncGuard()

        // 1. Local copies "A" -> send confirmed.
        assertTrue(guard.shouldSendLocal("A"))
        guard.recordConfirmedSend("A")
        assertEquals("A", guard.currentSnapshot())
        assertFalse("immediate echo of A must be suppressed", guard.shouldSendLocal("A"))
        assertFalse("remote echo of A must be suppressed", guard.shouldApplyRemote("A"))

        // 2. Remote pushes "B" -> applied locally; local listener echo of "B" is suppressed.
        assertTrue(guard.tryBeginRemoteApply("B"))
        assertEquals("B", guard.currentSnapshot())
        assertFalse("applying B again is a no-op", guard.tryBeginRemoteApply("B"))
        assertFalse("local listener echo of B must be suppressed", guard.shouldSendLocal("B"))

        // 3. Local copies "A" again (A -> B -> A) -> MUST propagate!
        assertTrue("A -> B -> A local copy must propagate", guard.shouldSendLocal("A"))
        guard.recordConfirmedSend("A")
        assertEquals("A", guard.currentSnapshot())
        assertFalse(guard.shouldSendLocal("A"))

        // 4. Remote pushes "B" again (B -> A -> B) -> MUST propagate!
        assertTrue("B -> A -> B remote push must propagate", guard.tryBeginRemoteApply("B"))
        assertEquals("B", guard.currentSnapshot())
    }

    @Test
    fun failedSendDoesNotUpdateSnapshotSoRetryRemainsEligible() {
        val guard = ClipboardSyncGuard()
        assertTrue(guard.shouldSendLocal("A"))
        guard.recordConfirmedSend("A")

        // User copies "B", NativeBridge.sendClip("B") returns false (e.g. disconnected).
        assertTrue(guard.shouldSendLocal("B"))
        // recordConfirmedSend NOT called.
        assertEquals("A", guard.currentSnapshot())
        assertTrue("failed send of B must remain retryable", guard.shouldSendLocal("B"))
        assertFalse("previously confirmed A remains suppressed until B succeeds", guard.shouldSendLocal("A"))

        // Retry succeeds.
        guard.recordConfirmedSend("B")
        assertEquals("B", guard.currentSnapshot())
        assertFalse(guard.shouldSendLocal("B"))
    }

    @Test
    fun ignoresEmptyStringsAndClearsOnReset() {
        val guard = ClipboardSyncGuard()
        assertFalse(guard.shouldSendLocal(""))
        assertFalse(guard.shouldApplyRemote(""))
        assertFalse(guard.tryBeginRemoteApply(""))
        guard.recordConfirmedSend("")
        guard.recordRemoteApplied("")
        assertEquals("", guard.currentSnapshot())

        guard.recordConfirmedSend("secret")
        assertFalse(guard.shouldSendLocal("secret"))
        guard.reset()
        assertEquals("", guard.currentSnapshot())
        assertTrue(guard.shouldSendLocal("secret"))
    }
}
