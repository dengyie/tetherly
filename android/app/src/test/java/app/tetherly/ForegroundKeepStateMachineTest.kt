package app.tetherly

import org.junit.Assert.assertFalse
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ForegroundKeepStateMachineTest {
    @Test
    fun serviceTransitionsFromStartingToRunning() {
        val machine = ForegroundKeepStateMachine()
        assertEquals(ForegroundKeepState.STOPPED, machine.state)
        assertTrue(machine.markStarting())
        machine.markCreated()
        assertTrue(machine.markRunning())
        assertEquals(ForegroundKeepState.RUNNING, machine.state)
        assertFalse(machine.markStarting())
    }

    @Test
    fun timeoutIsObservableAndOnlyHandledOnce() {
        val machine = ForegroundKeepStateMachine()
        machine.markStarting()
        machine.markCreated()
        machine.markRunning()

        assertTrue(machine.markTimedOut())
        assertEquals(ForegroundKeepState.TIMED_OUT, machine.state)
        assertFalse(machine.markTimedOut())
        machine.markRestartPending()
        assertEquals(ForegroundKeepState.RESTART_PENDING, machine.state)
    }

    @Test
    fun explicitStopBlocksTimeoutRecovery() {
        val machine = ForegroundKeepStateMachine()
        machine.markStarting()
        machine.markStopped()

        assertFalse(machine.markTimedOut())
        assertEquals(ForegroundKeepState.STOPPED, machine.state)
    }

    @Test
    fun visibilityPolicyKeepsForegroundTrueAcrossActivitySwitch() {
        val policy = ForegroundVisibilityPolicy()
        assertFalse(policy.isUiForeground)
        assertEquals(0, policy.resumedCount)

        // MainActivity resumes.
        assertTrue(policy.onActivityResumed(101))
        assertTrue(policy.isUiForeground)
        assertEquals(1, policy.resumedCount)

        // RemoteDesktopActivity resumes while MainActivity is still stopping.
        assertTrue(policy.onActivityResumed(202))
        assertTrue(policy.isUiForeground)
        assertEquals(2, policy.resumedCount)

        // MainActivity pauses and is destroyed -> RemoteDesktopActivity keeps uiForeground == true!
        assertTrue(policy.onActivityPaused(101))
        assertTrue(policy.isUiForeground)
        assertEquals(1, policy.resumedCount)
        assertTrue(policy.onActivityDestroyed(101))
        assertEquals(1, policy.resumedCount)

        // RemoteDesktopActivity pauses -> app goes to background.
        assertFalse(policy.onActivityPaused(202))
        assertFalse(policy.isUiForeground)
        assertEquals(0, policy.resumedCount)
    }

    @Test
    fun visibilityPolicyHandlesDuplicateResumeAndUnpairedPauseSafely() {
        val policy = ForegroundVisibilityPolicy()

        assertFalse(policy.onActivityPaused(999))
        assertEquals(0, policy.resumedCount)

        assertTrue(policy.onActivityResumed(101))
        assertTrue(policy.onActivityResumed(101))
        assertEquals(1, policy.resumedCount)

        // Destroy without pause cleans up cleanly.
        assertFalse(policy.onActivityDestroyed(101))
        assertFalse(policy.isUiForeground)
        assertEquals(0, policy.resumedCount)
    }
}
