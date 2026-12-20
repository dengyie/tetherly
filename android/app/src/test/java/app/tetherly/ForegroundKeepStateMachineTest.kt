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
        assertFalse(policy.isMainForeground)
        assertEquals(0, policy.resumedCount)
    }

    @Test
    fun mainActivityVisibilityIsTrackedSeparatelyFromRemoteDesktopActivity() {
        val policy = ForegroundVisibilityPolicy()

        // MainActivity active -> suppress both clip polling and alert notifications in ForegroundKeep.
        policy.onActivityResumed(activityKey = 101, isMainActivity = true)
        assertTrue(policy.isUiForeground)
        assertTrue(policy.isMainForeground)
        assertFalse(ForegroundNotificationPolicy.shouldPollClipsInService(policy.isUiForeground))
        assertFalse(ForegroundNotificationPolicy.shouldPollAlertsInService(policy.isMainForeground))
        assertFalse(ForegroundNotificationPolicy.shouldPostAlertNotification(policy.isMainForeground))

        // User opens RemoteDesktopActivity and MainActivity pauses ->
        // uiForeground stays true (RD handles clips), while mainForeground becomes false so
        // ForegroundKeep still polls & notifies incoming files and PullMirror requests!
        policy.onActivityResumed(activityKey = 202, isMainActivity = false)
        policy.onActivityPaused(101)
        assertTrue(policy.isUiForeground)
        assertFalse(policy.isMainForeground)
        assertFalse(ForegroundNotificationPolicy.shouldPollClipsInService(policy.isUiForeground))
        assertTrue(ForegroundNotificationPolicy.shouldPollAlertsInService(policy.isMainForeground))
        assertTrue(ForegroundNotificationPolicy.shouldPostAlertNotification(policy.isMainForeground))

        // RemoteDesktopActivity pauses -> background polls both clips and alerts.
        policy.onActivityPaused(202)
        assertFalse(policy.isUiForeground)
        assertFalse(policy.isMainForeground)
        assertTrue(ForegroundNotificationPolicy.shouldPollClipsInService(policy.isUiForeground))
        assertTrue(ForegroundNotificationPolicy.shouldPollAlertsInService(policy.isMainForeground))
        assertTrue(ForegroundNotificationPolicy.shouldPostAlertNotification(policy.isMainForeground))
    }

    @Test
    fun autoStartPolicyStartsOnlyInForegroundWhenConnectedAndServiceInactive() {
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = false,
                connState = 2,
                serviceState = ForegroundKeepState.STOPPED,
            ),
        )
        for (state in listOf(0, 1, 3)) {
            assertFalse(
                ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                    isUiForeground = true,
                    connState = state,
                    serviceState = ForegroundKeepState.STOPPED,
                ),
            )
        }
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.STARTING,
            ),
        )
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.RUNNING,
            ),
        )
        for (inactive in listOf(
            ForegroundKeepState.STOPPED,
            ForegroundKeepState.TIMED_OUT,
        )) {
            assertTrue(
                ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                    isUiForeground = true,
                    connState = 2,
                    serviceState = inactive,
                ),
            )
        }
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.RESTART_PENDING,
            ),
        )
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.STOPPED,
                hostActionBusy = true,
            ),
        )
        assertTrue(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.FAILED,
                retryFailedAllowed = true,
            ),
        )
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = ForegroundKeepState.FAILED,
                retryFailedAllowed = false,
            ),
        )
    }

    @Test
    fun android15TimeoutDefersRestartUntilForegroundResumeAndBlocksExplicitDisconnectRace() {
        val machine = ForegroundKeepStateMachine()
        assertTrue(machine.markStarting())
        assertTrue(machine.markCreated())
        assertTrue(machine.markRunning())

        // Android 15 dataSync 6h timeout fires in background.
        assertTrue(machine.markTimedOut())
        assertEquals(ForegroundKeepState.TIMED_OUT, machine.state)

        // Never schedule a background restart while !uiForeground.
        assertFalse(ForegroundTimeoutRecoveryPolicy.shouldScheduleBackgroundRestartAfterTimeout(uiForeground = false))
        assertFalse(
            ForegroundTimeoutRecoveryPolicy.shouldRestartOnUiVisible(
                uiForeground = false,
                serviceState = machine.state,
                stopRequested = false,
            ),
        )
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = false,
                connState = 2,
                serviceState = machine.state,
            ),
        )
        // NotifyListener rebind in background must not call startForegroundService().
        assertFalse(ForegroundTimeoutRecoveryPolicy.shouldStartFromNotifyListener(uiForeground = false))
        assertTrue(ForegroundTimeoutRecoveryPolicy.shouldStartFromNotifyListener(uiForeground = true))

        // Returning to foreground triggers restart when not explicitly stopped.
        assertTrue(
            ForegroundTimeoutRecoveryPolicy.shouldRestartOnUiVisible(
                uiForeground = true,
                serviceState = machine.state,
                stopRequested = false,
            ),
        )
        assertTrue(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = machine.state,
            ),
        )

        // Explicit disconnect cancels timeout recovery even if UI becomes visible.
        assertFalse(
            ForegroundTimeoutRecoveryPolicy.shouldRestartOnUiVisible(
                uiForeground = true,
                serviceState = machine.state,
                stopRequested = true,
            ),
        )
        machine.markStopped()
        assertFalse(
            ForegroundTimeoutRecoveryPolicy.shouldRestartOnUiVisible(
                uiForeground = true,
                serviceState = machine.state,
                stopRequested = false,
            ),
        )
        // During an active disconnect (hostActionBusy = true), activity auto-start is blocked.
        assertFalse(
            ForegroundKeepAutoStartPolicy.shouldStartFromActivity(
                isUiForeground = true,
                connState = 2,
                serviceState = machine.state,
                hostActionBusy = true,
            ),
        )
    }
}
