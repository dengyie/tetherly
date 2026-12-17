package app.tetherly

import app.tetherly.pro.TetherlyProService
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class MainScreenPolicyTest {
    @Before
    fun resetPullMirrorTracker() {
        PullMirrorTracker.resetForTests()
    }

    @Test
    fun hostMatcherRejectsPrefixCollisionAndPortMismatch() {
        val hostA = SavedHost(
            id = "host-a",
            name = "Router/PC A",
            addrs = listOf("192.168.1.1"),
            port = 45717,
        )
        val hostB = SavedHost(
            id = "host-b",
            name = "PC B",
            addrs = listOf("192.168.1.10"),
            port = 45717,
        )
        val hostOtherPort = SavedHost(
            id = "host-c",
            name = "PC C",
            addrs = listOf("192.168.1.10"),
            port = 45718,
        )
        val all = listOf(hostA, hostB, hostOtherPort)

        assertFalse(
            "192.168.1.1 must not prefix-match 192.168.1.10:45717",
            MainScreenHostMatcher.hostMatchesActive(hostA, "192.168.1.10:45717", null, all),
        )
        assertTrue(
            MainScreenHostMatcher.hostMatchesActive(hostB, "192.168.1.10:45717", null, all),
        )
        assertFalse(
            "mismatched port must not match",
            MainScreenHostMatcher.hostMatchesActive(hostOtherPort, "192.168.1.10:45717", null, all),
        )
    }

    @Test
    fun hostMatcherHandlesIpv6AndDisambiguatesSharedRelayByActiveHostId() {
        val ipv6Host = SavedHost(
            id = "v6",
            name = "IPv6 Host",
            addrs = listOf("::1"),
            port = 45717,
        )
        assertTrue(
            MainScreenHostMatcher.hostMatchesActive(ipv6Host, "[::1]:45717", "v6", listOf(ipv6Host)),
        )

        val relayA = SavedHost(
            id = "relay-a",
            name = "Office",
            addrs = emptyList(),
            port = 45717,
            autoConnect = true,
            relayServer = "relay.example.com:45722",
        )
        val relayB = SavedHost(
            id = "relay-b",
            name = "Home",
            addrs = emptyList(),
            port = 45717,
            autoConnect = false,
            relayServer = "relay.example.com:45722",
        )
        val all = listOf(relayA, relayB)

        assertFalse(
            "explicit activeHostId=relay-b must not mark relay-a as active",
            MainScreenHostMatcher.hostMatchesActive(relayA, "relay.example.com:45722", "relay-b", all),
        )
        assertTrue(
            MainScreenHostMatcher.hostMatchesActive(relayB, "relay.example.com:45722", "relay-b", all),
        )
    }

    @Test
    fun pullMirrorTrackerRejectsSupersededAndCancelledSessionIds() {
        val r1 = PullMirrorRequest("pull-1", "tdev_a", allowControl = true, timestampMs = 100L)
        val r2 = PullMirrorRequest("pull-2", "tdev_a", allowControl = false, timestampMs = 200L)
        val rBlank = PullMirrorRequest("   ", "tdev_a", allowControl = true, timestampMs = 300L)

        val (latest, superseded) = PullMirrorTracker.filterIncomingBatch(listOf(r1, rBlank, r2))
        assertEquals(r2, latest)
        assertEquals(listOf(r1), superseded)

        PullMirrorTracker.markRejectedOrSuperseded(r1.sessionId)
        PullMirrorTracker.markSeen(r2.sessionId)
        assertTrue(PullMirrorTracker.isRejectedOrSuperseded("pull-1"))
        assertFalse(PullMirrorTracker.isRejectedOrSuperseded("pull-2"))

        // Re-delivering already seen or rejected IDs returns nothing.
        val (none, noneSuperseded) = PullMirrorTracker.filterIncomingBatch(listOf(r1, r2))
        assertNull(none)
        assertTrue(noneSuperseded.isEmpty())

        PullMirrorTracker.markRejectedOrSuperseded("pull-2")
        assertTrue(PullMirrorTracker.isRejectedOrSuperseded("pull-2"))
    }

    @Test
    fun invalidatedPullDuringAudioPermNeverFallsBackToPush() {
        val pending = ProjectionConsentPolicy.startRequest(
            pullSessionId = "pull-audio-1",
            originAddr = "192.168.1.10:45717",
            originHostId = "host-a",
            allowControl = true,
            waitingForAudioPerm = true,
        )
        assertEquals(PendingProjectionMode.PULL, pending.mode)
        assertTrue(pending.waitingForAudioPerm)

        val invalidated = ProjectionConsentPolicy.invalidatePull(pending)
        assertEquals(PendingProjectionMode.INVALIDATED, invalidated.mode)
        assertFalse(invalidated.waitingForAudioPerm)
        assertEquals("pull-audio-1", invalidated.pullSessionId)

        // Calling invalidatePull again keeps INVALIDATED and waitingForAudioPerm=false.
        assertEquals(invalidated, ProjectionConsentPolicy.invalidatePull(invalidated))

        val (shouldLaunchProjection, afterAudio) = ProjectionConsentPolicy.consumeAudioPermReady(invalidated)
        assertFalse("invalidated pull must not launch MediaProjection after RECORD_AUDIO", shouldLaunchProjection)
        assertEquals(PendingProjectionMode.INVALIDATED, afterAudio.mode)

        // Even if MediaProjection somehow returned RESULT_OK later, it MUST be dropped and never start PushMirror.
        val decisionUnmarked = ProjectionConsentPolicy.resolveMediaProjectionResult(
            state = afterAudio,
            resultOk = true,
            curState = 2,
            curAddr = "192.168.1.10:45717",
            curHostId = "host-a",
            isPullSuperseded = false,
        )
        assertEquals(PendingProjectionDecision.DropInvalidated("pull-audio-1"), decisionUnmarked)

        val decisionAlreadyMarked = ProjectionConsentPolicy.resolveMediaProjectionResult(
            state = afterAudio,
            resultOk = true,
            curState = 2,
            curAddr = "192.168.1.10:45717",
            curHostId = "host-a",
            isPullSuperseded = true,
        )
        assertEquals(PendingProjectionDecision.DropInvalidated(null), decisionAlreadyMarked)
    }

    @Test
    fun invalidatedPullDuringMediaProjectionDropsEvenOnResultOk() {
        val pending = ProjectionConsentPolicy.startRequest(
            pullSessionId = "pull-mp-1",
            originAddr = "10.0.0.5:45717",
            originHostId = "host-a",
            allowControl = false,
            waitingForAudioPerm = false,
        )
        val invalidated = ProjectionConsentPolicy.invalidatePull(pending)
        assertEquals(PendingProjectionMode.INVALIDATED, invalidated.mode)

        val okDecision = ProjectionConsentPolicy.resolveMediaProjectionResult(
            state = invalidated,
            resultOk = true,
            curState = 2,
            curAddr = "10.0.0.5:45717",
            curHostId = "host-a",
            isPullSuperseded = false,
        )
        assertEquals(PendingProjectionDecision.DropInvalidated("pull-mp-1"), okDecision)

        val cancelDecision = ProjectionConsentPolicy.resolveMediaProjectionResult(
            state = invalidated,
            resultOk = false,
            curState = 2,
            curAddr = "10.0.0.5:45717",
            curHostId = "host-a",
            isPullSuperseded = false,
        )
        assertEquals(PendingProjectionDecision.DropInvalidated("pull-mp-1"), cancelDecision)
    }

    @Test
    fun sharedRelayAddressDisambiguatesPullAndPushByHostId() {
        val relayA = SavedHost(
            id = "relay-a",
            name = "Office",
            addrs = emptyList(),
            port = 45717,
            autoConnect = true,
            relayServer = "relay.example.com:45722",
        )
        val relayB = SavedHost(
            id = "relay-b",
            name = "Home",
            addrs = emptyList(),
            port = 45717,
            autoConnect = false,
            relayServer = "relay.example.com:45722",
        )
        val hosts = listOf(relayA, relayB)
        val sharedAddr = "relay.example.com:45722"

        val originHostId = MainScreenHostMatcher.resolveActiveHostId(sharedAddr, "relay-a", hosts)
        val switchedHostId = MainScreenHostMatcher.resolveActiveHostId(sharedAddr, "relay-b", hosts)
        assertEquals("relay-a", originHostId)
        assertEquals("relay-b", switchedHostId)

        // Pull initiated on relay-a must be dropped when active host switches to relay-b on the SAME relay addr.
        val pullState = ProjectionConsentPolicy.startRequest(
            pullSessionId = "pull-relay-1",
            originAddr = sharedAddr,
            originHostId = originHostId,
            allowControl = true,
            waitingForAudioPerm = false,
        )
        assertEquals(
            PendingProjectionDecision.DropInvalidated("pull-relay-1"),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = pullState,
                resultOk = true,
                curState = 2,
                curAddr = sharedAddr,
                curHostId = switchedHostId,
                isPullSuperseded = false,
            ),
        )
        assertEquals(
            PendingProjectionDecision.StartPull("pull-relay-1", allowControl = true),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = pullState,
                resultOk = true,
                curState = 2,
                curAddr = sharedAddr,
                curHostId = originHostId,
                isPullSuperseded = false,
            ),
        )

        // Push initiated on relay-a must also be dropped if active host switches to relay-b.
        val pushState = ProjectionConsentPolicy.startRequest(
            pullSessionId = "",
            originAddr = sharedAddr,
            originHostId = originHostId,
            allowControl = false,
            waitingForAudioPerm = true,
        )
        assertEquals(PendingProjectionMode.PUSH, pushState.mode)
        // invalidatePull leaves PUSH untouched.
        assertEquals(pushState, ProjectionConsentPolicy.invalidatePull(pushState))
        val (shouldLaunchPush, pushReady) = ProjectionConsentPolicy.consumeAudioPermReady(pushState)
        assertTrue(shouldLaunchPush)
        assertFalse(pushReady.waitingForAudioPerm)

        assertEquals(
            PendingProjectionDecision.DropInvalidated(null),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = pushReady,
                resultOk = true,
                curState = 2,
                curAddr = sharedAddr,
                curHostId = switchedHostId,
                isPullSuperseded = false,
            ),
        )
        assertEquals(
            PendingProjectionDecision.StartPush(allowControl = false),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = pushReady,
                resultOk = true,
                curState = 2,
                curAddr = sharedAddr,
                curHostId = originHostId,
                isPullSuperseded = false,
            ),
        )
    }

    @Test
    fun resolveMediaProjectionHandlesCancelNoneAndDisconnectedStates() {
        assertEquals(
            PendingProjectionDecision.DropInvalidated(null),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = PendingProjectionConsent(),
                resultOk = true,
                curState = 2,
                curAddr = "192.168.1.10:45717",
                curHostId = "host-a",
                isPullSuperseded = false,
            ),
        )

        val pull = ProjectionConsentPolicy.startRequest(
            pullSessionId = "pull-cancel",
            originAddr = "192.168.1.10:45717",
            originHostId = "host-a",
            allowControl = true,
            waitingForAudioPerm = false,
        )
        assertEquals(
            PendingProjectionDecision.Cancelled("pull-cancel"),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = pull,
                resultOk = false,
                curState = 2,
                curAddr = "192.168.1.10:45717",
                curHostId = "host-a",
                isPullSuperseded = false,
            ),
        )

        val push = ProjectionConsentPolicy.startRequest(
            pullSessionId = "",
            originAddr = "192.168.1.10:45717",
            originHostId = "host-a",
            allowControl = true,
            waitingForAudioPerm = false,
        )
        assertEquals(
            PendingProjectionDecision.Cancelled(null),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = push,
                resultOk = false,
                curState = 2,
                curAddr = "192.168.1.10:45717",
                curHostId = "host-a",
                isPullSuperseded = false,
            ),
        )
        assertEquals(
            PendingProjectionDecision.DropInvalidated(null),
            ProjectionConsentPolicy.resolveMediaProjectionResult(
                state = push,
                resultOk = true,
                curState = 0,
                curAddr = "",
                curHostId = "host-a",
                isPullSuperseded = false,
            ),
        )
    }

    @Test
    fun parseResolvedComponentParsesResolveActivityBriefOutput() {
        val output = """
            priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=true
            com.android.chrome/com.google.android.apps.chrome.Main
        """.trimIndent()
        assertEquals(
            "com.android.chrome/com.google.android.apps.chrome.Main",
            TetherlyProService.parseResolvedComponent(output),
        )
        assertEquals(
            "com.example.launcher/.LauncherActivity",
            TetherlyProService.parseResolvedComponent("com.example.launcher/.LauncherActivity\n"),
        )
        assertNull(TetherlyProService.parseResolvedComponent("No activity found"))
        assertNull(TetherlyProService.parseResolvedComponent("   "))
        assertNull(TetherlyProService.parseResolvedComponent("com.bad/pkg;rm -rf /"))
    }

    @Test
    fun relaySecurityPolicyDetectsTokenPlaintextAndConfirmationRequirements() {
        assertFalse(RelaySecurityPolicy.hasRelayToken(null))
        assertFalse(RelaySecurityPolicy.hasRelayToken("   "))
        assertTrue(RelaySecurityPolicy.hasRelayToken("secret-tok"))

        assertTrue(RelaySecurityPolicy.isTlsRelay("relay+tls://relay.example.com:45722"))
        assertTrue(RelaySecurityPolicy.isTlsRelay("  RELAY+TLS://relay.example.com:45722 "))
        assertFalse(RelaySecurityPolicy.isTlsRelay("relay.example.com:45721"))

        assertFalse(RelaySecurityPolicy.isPlaintextRelay(null))
        assertFalse(RelaySecurityPolicy.isPlaintextRelay(""))
        assertFalse(RelaySecurityPolicy.isPlaintextRelay("relay+tls://relay.example.com:45722"))
        assertTrue(RelaySecurityPolicy.isPlaintextRelay("relay.example.com:45721"))

        val safeTlsUri = PairUriResult(
            ok = true,
            addrs = listOf("192.168.1.2"),
            port = 45717,
            pin = "12345678",
            name = "Desk",
            relayServer = "relay+tls://relay.example.com:45722",
            relayToken = null,
            error = "",
        )
        assertFalse(RelaySecurityPolicy.shouldRequirePairConfirmation(safeTlsUri))

        assertTrue(
            RelaySecurityPolicy.shouldRequirePairConfirmation(
                safeTlsUri.copy(relayToken = "shared-token"),
            ),
        )
        assertTrue(
            RelaySecurityPolicy.shouldRequirePairConfirmation(
                safeTlsUri.copy(relayServer = "relay.example.com:45721", relayToken = null),
            ),
        )
    }

    @Test
    fun virtualDisplayFallbackPolicyReportsFallbackWhenProEngineDisconnected() {
        assertEquals(
            VirtualDisplayLaunchMode.VIRTUAL_DISPLAY,
            VirtualDisplayFallbackPolicy.evaluate(proVirtualDisplayMode = true, proServiceBound = true),
        )
        assertEquals(
            VirtualDisplayLaunchMode.FALLBACK_STANDARD,
            VirtualDisplayFallbackPolicy.evaluate(proVirtualDisplayMode = true, proServiceBound = false),
        )
        assertEquals(
            VirtualDisplayLaunchMode.STANDARD,
            VirtualDisplayFallbackPolicy.evaluate(proVirtualDisplayMode = false, proServiceBound = false),
        )
    }
}
