package app.tetherly

import android.net.NetworkCapabilities
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NetworkTransitionPolicyTest {
    @Test
    fun ignoresInitialRegistrationAndDuplicateCapabilitiesEvents() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)

        // Initial registration callback + immediate capabilities for that handle must be ignored.
        assertFalse(policy.onAvailable(100L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 1_010L,
            ),
        )
        // Subsequent RSSI/link speed updates with identical handle & transports are ignored.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 5_000L,
            ),
        )
        // Duplicate onAvailable for same handle is ignored.
        assertFalse(policy.onAvailable(100L, nowMs = 5_500L))
    }

    @Test
    fun triggersOnHandleSwitchAndTransportChangeAndIgnoresStaleOnLost() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)

        assertFalse(policy.onAvailable(100L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 1_010L,
            ),
        )

        // Switch from Wi-Fi (100) to Cellular (200).
        assertTrue(policy.onAvailable(200L, nowMs = 2_000L))
        // Initial capabilities report for the newly active handle 200 does not double-fire.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(NetworkCapabilities.TRANSPORT_CELLULAR),
                nowMs = 2_010L,
            ),
        )
        // Stale onLost for superseded handle 100 must be ignored.
        assertFalse(policy.onLost(100L, nowMs = 2_020L))

        // VPN added on top of cellular changes transport set meaningfully.
        assertTrue(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_CELLULAR,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 3_000L,
            ),
        )
        // Duplicate transport set with VPN stays quiet.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_CELLULAR,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 4_000L,
            ),
        )
    }

    @Test
    fun triggersOnDropAndImmediateRecoveryEvenWithinDebounceWindow() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)

        assertFalse(policy.onAvailable(100L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 1_010L,
            ),
        )

        // Active network drops.
        assertTrue(policy.onLost(100L, nowMs = 2_000L))
        // Duplicate drop/unavailable while already offline is ignored.
        assertFalse(policy.onLost(100L, nowMs = 2_020L))
        assertFalse(policy.onUnavailable(nowMs = 2_030L))

        // Network recovers 40ms later: recovery from offline must never be suppressed by debounce.
        assertTrue(policy.onAvailable(300L, nowMs = 2_040L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 300L,
                transports = setOf(NetworkCapabilities.TRANSPORT_ETHERNET),
                nowMs = 2_045L,
            ),
        )
    }

    @Test
    fun startingOfflineWakesOnFirstAvailableNetwork() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)
        policy.reset(initiallyOffline = true)

        assertTrue(policy.onAvailable(400L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 400L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 1_005L,
            ),
        )
        assertTrue(policy.onUnavailable(nowMs = 2_000L))
        assertFalse(policy.onUnavailable(nowMs = 2_500L))
    }

    @Test
    fun debouncesRapidCapabilityFlapsAndResetsCleanly() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)

        assertFalse(policy.onAvailable(100L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_CELLULAR),
                nowMs = 1_010L,
            ),
        )

        // First meaningful transport change on cellular fires.
        assertTrue(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_CELLULAR,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 2_000L,
            ),
        )
        // Flap within 250ms is debounced.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_CELLULAR),
                nowMs = 2_100L,
            ),
        )
        // Subsequent change after debounce window fires.
        assertTrue(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_CELLULAR,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 2_300L,
            ),
        )

        // Reset restores initial-registration suppression.
        policy.reset(initiallyOffline = false)
        assertFalse(policy.onAvailable(500L, nowMs = 3_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 500L,
                transports = setOf(NetworkCapabilities.TRANSPORT_CELLULAR),
                nowMs = 3_010L,
            ),
        )
    }

    @Test
    fun vpnToggleOnUnchangedWifiOrEthernetDoesNotTriggerNetworkReset() {
        val policy = NetworkTransitionPolicy(minIntervalMs = 250L)
        val lanLink = "wlan0|192.168.1.42/24"

        assertFalse(policy.onAvailable(100L, nowMs = 1_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 1_010L,
                linkIdentity = lanLink,
            ),
        )

        // Enabling VPN overlay on unchanged Wi-Fi handle & link must NOT tear down LAN mirroring.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_WIFI,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 2_000L,
                linkIdentity = lanLink,
            ),
        )
        // Disabling VPN overlay on unchanged Wi-Fi handle & link also stays quiet.
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 100L,
                transports = setOf(NetworkCapabilities.TRANSPORT_WIFI),
                nowMs = 3_000L,
                linkIdentity = lanLink,
            ),
        )

        // Same stability guarantee for Ethernet LAN.
        assertTrue(policy.onAvailable(200L, nowMs = 4_000L))
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(NetworkCapabilities.TRANSPORT_ETHERNET),
                nowMs = 4_010L,
                linkIdentity = "eth0|10.0.0.15/24",
            ),
        )
        assertFalse(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(
                    NetworkCapabilities.TRANSPORT_ETHERNET,
                    NetworkCapabilities.TRANSPORT_VPN,
                ),
                nowMs = 5_000L,
                linkIdentity = "eth0|10.0.0.15/24",
            ),
        )

        // Genuine link IP/interface change alongside VPN toggle DOES emit a network reset.
        assertTrue(
            policy.onCapabilitiesChanged(
                networkHandle = 200L,
                transports = setOf(NetworkCapabilities.TRANSPORT_ETHERNET),
                nowMs = 6_000L,
                linkIdentity = "eth0|10.0.99.15/24",
            ),
        )
    }
}
