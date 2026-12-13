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
}
