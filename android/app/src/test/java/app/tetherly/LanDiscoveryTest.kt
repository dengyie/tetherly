package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LanDiscoveryTest {
    @Test
    fun sanitizeHostAddressStripsIpv6ScopeAndBrackets() {
        assertEquals("fe80::1a2b:3c4d", sanitizeHostAddress("fe80::1a2b:3c4d%wlan0"))
        assertEquals("fe80::1", sanitizeHostAddress("[fe80::1%eth0]"))
        assertEquals("192.168.1.42", sanitizeHostAddress(" 192.168.1.42 "))
        assertNull(sanitizeHostAddress("   "))
        assertNull(sanitizeHostAddress(null))
    }

    @Test
    fun resolveQueueDeduplicatesPrunesLostAndFencesTimeouts() {
        val queue = LanResolveQueue<String>()

        // First item dispatches immediately; second & duplicate queue without duplicating.
        val first = queue.enqueue("desk-a", "info-a1")
        assertNotNull(first)
        assertEquals("desk-a", first!!.key)

        // Duplicate while in-flight is ignored; queued duplicates update in place.
        assertNull(queue.enqueue("desk-a", "info-a2"))
        assertNull(queue.enqueue("desk-b", "info-b1"))
        assertNull(queue.enqueue("desk-b", "info-b2"))
        assertNull(queue.enqueue("desk-c", "info-c1"))
        assertEquals(listOf("desk-b", "desk-c"), queue.pendingKeys())

        // Losing desk-b prunes it before resolution; losing in-flight desk-a invalidates result.
        queue.onServiceLost("desk-b")
        queue.onServiceLost("desk-a")
        assertEquals(listOf("desk-c"), queue.pendingKeys())
        assertFalse(queue.shouldAcceptResult(first.token, "desk-a"))

        // 5s timeout advances to desk-c; late callback for first.token is fenced and ignored.
        val next = queue.onTimeout(first.token)
        assertNotNull(next)
        assertEquals("desk-c", next!!.key)
        assertTrue(queue.shouldAcceptResult(next.token, "desk-c"))

        assertNull(queue.complete(first.token)) // stale token must NOT disturb desk-c!
        assertEquals("desk-c", queue.inFlightKey())

        assertNull(queue.complete(next.token))
        assertNull(queue.inFlightKey())
    }
}
