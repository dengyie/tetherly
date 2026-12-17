package app.tetherly

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DesktopParityPolicyTest {
    @Test
    fun nativeBridgeWave6MethodsAreSafeWhenLibraryNotLoaded() {
        assertFalse(NativeBridge.isLoaded)
        assertEquals("[]", NativeBridge.takeHandoffsJson())
        assertTrue(NativeBridge.takeHandoffs().isEmpty())
        assertEquals("", NativeBridge.mediaStateJson())
        assertNull(NativeBridge.mediaState())
        assertEquals("[]", NativeBridge.takeLocateEventsJson())
        assertTrue(NativeBridge.takeLocateEvents().isEmpty())
    }

    @Test
    fun validateInboundHttpUrlAllowsOnlyStrictHttpAndHttps() {
        assertEquals(
            "https://example.com/docs?q=1#top",
            DesktopParityPolicy.validateInboundHttpUrl("https://example.com/docs?q=1#top"),
        )
        assertEquals(
            "http://Example.ORG:8080/Path",
            DesktopParityPolicy.validateInboundHttpUrl("HTTP://Example.ORG:8080/Path"),
        )
        assertEquals(
            "http://[::1]:9000/health",
            DesktopParityPolicy.validateInboundHttpUrl("http://[::1]:9000/health"),
        )

        val rejected = listOf(
            null,
            "",
            "   ",
            " https://example.com",
            "https://example.com ",
            "https://example.com\n",
            "https://example.com/with space",
            "https://example.com/with\ttab",
            "https://example.com/\u0007bell",
            "https://example.com/\u00a0nbsp",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "tetherly://pair?addrs=192.168.1.2&port=45717&pin=12345678",
            "content://media/external/images/1",
            "intent://scan/#Intent;end",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "ftp://example.com/a.zip",
            "mailto:user@example.com",
            "http://user:pass@example.com/",
            "http://169.254.169.254/latest/meta-data",
            "https://example.com/../../secret",
            "https://example.com/bad\\slash",
            "https://",
            "https://example.com:70000/",
            "https://example.com/" + "a".repeat(ShareIntentPolicy.MAX_HANDOFF_URL_BYTES + 1),
        )
        for (candidate in rejected) {
            assertNull("expected rejection for '$candidate'", DesktopParityPolicy.validateInboundHttpUrl(candidate))
            assertFalse(DesktopParityPolicy.isValidInboundHttpUrl(candidate))
        }
    }

    @Test
    fun parseHandoffsJsonHandlesValidMissingOptionalEmptyAndMalformedPayloads() {
        val validJson = """
            [
              {
                "id": "ho_1",
                "url": "HTTPS://Tetherly.dev/guide?lang=zh",
                "title": "指南\u0007",
                "auto_open": true,
                "received_ms": 1700000001000
              },
              {
                "id": "ho_minimal",
                "url": "http://localhost:3000/status"
              },
              {
                "id": "ho_evil_scheme",
                "url": "javascript:alert(1)",
                "title": "Evil",
                "auto_open": true
              },
              {
                "id": "ho_tetherly",
                "url": "tetherly://pair?pin=12345678",
                "auto_open": true
              },
              {
                "id": "",
                "url": "https://example.com/no-id"
              },
              {
                "id": "ho_whitespace",
                "url": "https://example.com/bad space"
              },
              "not-an-object"
            ]
        """.trimIndent()

        val parsed = DesktopParityPolicy.parseHandoffsJson(validJson)
        assertEquals(2, parsed.size)
        assertEquals(
            ReceivedHandoff(
                id = "ho_1",
                url = "https://Tetherly.dev/guide?lang=zh",
                title = "指南",
                autoOpen = true,
                receivedMs = 1700000001000L,
            ),
            parsed[0],
        )
        assertEquals(
            ReceivedHandoff(
                id = "ho_minimal",
                url = "http://localhost:3000/status",
                title = "",
                autoOpen = false,
                receivedMs = 0L,
            ),
            parsed[1],
        )

        assertTrue(DesktopParityPolicy.parseHandoffsJson("[]").isEmpty())
        assertTrue(DesktopParityPolicy.parseHandoffsJson("").isEmpty())
        assertTrue(DesktopParityPolicy.parseHandoffsJson("   ").isEmpty())
        assertTrue(DesktopParityPolicy.parseHandoffsJson("{not-json").isEmpty())
        assertTrue(DesktopParityPolicy.parseHandoffsJson("""{"id":"1"}""").isEmpty())
    }

    @Test
    fun parseMediaStateJsonHandlesFullMinimalEmptyAndMalformedPayloads() {
        val fullJson = """
            {
              "player_id": "vlc",
              "title": "Symphony\u0007 No. 9",
              "artist": "Beethoven",
              "album": "Classics",
              "state": "playing",
              "position_ms": 65000,
              "duration_ms": 240000,
              "volume_percent": 150,
              "muted": true,
              "can_play_pause": true,
              "can_next": false,
              "can_previous": true,
              "can_seek": true,
              "updated_ms": 1700000002000
            }
        """.trimIndent()

        val full = DesktopParityPolicy.parseMediaStateJson(fullJson)
        assertNotNull(full)
        assertEquals(
            RemoteMediaState(
                playerId = "vlc",
                title = "Symphony No. 9",
                artist = "Beethoven",
                album = "Classics",
                state = MediaPlaybackState.PLAYING,
                positionMs = 65_000L,
                durationMs = 240_000L,
                volumePercent = 100,
                muted = true,
                canPlayPause = true,
                canNext = false,
                canPrevious = true,
                canSeek = true,
                updatedMs = 1700000002000L,
            ),
            full,
        )
        assertEquals("1:05", DesktopParityPolicy.formatMediaDurationMs(full!!.positionMs))
        assertEquals("4:00", DesktopParityPolicy.formatMediaDurationMs(full.durationMs))
        assertEquals("Beethoven · Classics", DesktopParityPolicy.formatMediaSubtitle(full))

        val minimal = DesktopParityPolicy.parseMediaStateJson("""{"state":"PAUSED","title":"Episode 1"}""")
        assertEquals(
            RemoteMediaState(
                playerId = "",
                title = "Episode 1",
                artist = "",
                album = "",
                state = MediaPlaybackState.PAUSED,
                positionMs = 0L,
                durationMs = 0L,
                volumePercent = 100,
                muted = false,
                canPlayPause = true,
                canNext = true,
                canPrevious = true,
                canSeek = false,
                updatedMs = 0L,
            ),
            minimal,
        )

        val stopped = DesktopParityPolicy.parseMediaStateJson("""{"state":"stopped","volume_percent":-10}""")
        assertEquals(MediaPlaybackState.STOPPED, stopped?.state)
        assertEquals(0, stopped?.volumePercent)

        assertNull(DesktopParityPolicy.parseMediaStateJson(""))
        assertNull(DesktopParityPolicy.parseMediaStateJson("   "))
        assertNull(DesktopParityPolicy.parseMediaStateJson("null"))
        assertNull(DesktopParityPolicy.parseMediaStateJson("{}"))
        assertNull(DesktopParityPolicy.parseMediaStateJson("[]"))
        assertNull(DesktopParityPolicy.parseMediaStateJson("{bad-json"))
        assertNull(DesktopParityPolicy.parseMediaStateJson("""{"state":"buffering"}"""))
        assertNull(DesktopParityPolicy.parseMediaStateJson("""{"title":"No State"}"""))
    }

    @Test
    fun parseLocateEventsJsonAndReducerHandleStartStopClampingAndMismatches() {
        val json = """
            [
              {
                "kind": "start",
                "request_id": "loc_1",
                "duration_secs": 300,
                "override_silent": true,
                "message": "Look\u0007 under sofa",
                "received_ms": 1000
              },
              {
                "kind": "start",
                "request_id": "loc_minimal"
              },
              {
                "kind": "start",
                "request_id": "loc_zero",
                "duration_secs": 0
              },
              {
                "kind": "stop",
                "request_id": "loc_1",
                "received_ms": 2000
              },
              {
                "kind": "stop",
                "request_id": "",
                "received_ms": 3000
              },
              {
                "kind": "start",
                "request_id": "",
                "duration_secs": 10
              },
              {
                "kind": "unknown",
                "request_id": "x"
              }
            ]
        """.trimIndent()

        val events = DesktopParityPolicy.parseLocateEventsJson(json)
        assertEquals(5, events.size)
        assertEquals(
            LocateEvent.Start(
                requestId = "loc_1",
                durationSecs = 60,
                overrideSilent = true,
                message = "Look under sofa",
                receivedMs = 1000L,
            ),
            events[0],
        )
        assertEquals(
            LocateEvent.Start(
                requestId = "loc_minimal",
                durationSecs = DesktopParityPolicy.DEFAULT_LOCATE_DURATION_SECS,
                overrideSilent = false,
                message = "",
                receivedMs = 0L,
            ),
            events[1],
        )
        assertEquals(1, (events[2] as LocateEvent.Start).durationSecs)
        assertEquals(LocateEvent.Stop("loc_1", 2000L), events[3])
        assertEquals(LocateEvent.Stop("", 3000L), events[4])

        assertTrue(DesktopParityPolicy.parseLocateEventsJson("[]").isEmpty())
        assertTrue(DesktopParityPolicy.parseLocateEventsJson("").isEmpty())
        assertTrue(DesktopParityPolicy.parseLocateEventsJson("{bad").isEmpty())

        // Start -> mismatched Stop keeps active; wildcard Stop clears it.
        val started = DesktopParityPolicy.reduceLocateEvents(
            current = null,
            events = listOf(LocateEvent.Start("loc_a", 25, true, "Find me", 10L)),
            nowElapsedMs = 500L,
        )
        assertNotNull(started.startedAlert)
        assertFalse(started.stopped)
        assertEquals("loc_a", started.nextAlert?.requestId)

        val mismatchedStop = DesktopParityPolicy.reduceLocateEvents(
            current = started.nextAlert,
            events = listOf(LocateEvent.Stop("loc_other", 20L)),
            nowElapsedMs = 600L,
        )
        assertNotNull(mismatchedStop.nextAlert)
        assertNull(mismatchedStop.startedAlert)
        assertFalse(mismatchedStop.stopped)

        val wildcardStop = DesktopParityPolicy.reduceLocateEvents(
            current = mismatchedStop.nextAlert,
            events = listOf(LocateEvent.Stop("", 30L)),
            nowElapsedMs = 700L,
        )
        assertNull(wildcardStop.nextAlert)
        assertNull(wildcardStop.startedAlert)
        assertTrue(wildcardStop.stopped)

        // Start + Stop in the same poll batch cancels out cleanly without ringing.
        val sameBatchCancel = DesktopParityPolicy.reduceLocateEvents(
            current = null,
            events = listOf(
                LocateEvent.Start("loc_fast", 15, true, "Hi", 1L),
                LocateEvent.Stop("loc_fast", 2L),
            ),
            nowElapsedMs = 800L,
        )
        assertNull(sameBatchCancel.nextAlert)
        assertNull(sameBatchCancel.startedAlert)
        assertFalse(sameBatchCancel.stopped)
    }

    @Test
    fun locateSilentPolicyAndNotificationIdPoolWorkCleanly() {
        assertTrue(DesktopParityPolicy.shouldPlayLocateAudio(true, DesktopParityPolicy.RINGER_MODE_SILENT))
        assertTrue(DesktopParityPolicy.shouldVibrateLocate(true, DesktopParityPolicy.RINGER_MODE_SILENT))

        assertFalse(DesktopParityPolicy.shouldPlayLocateAudio(false, DesktopParityPolicy.RINGER_MODE_SILENT))
        assertFalse(DesktopParityPolicy.shouldVibrateLocate(false, DesktopParityPolicy.RINGER_MODE_SILENT))
        assertFalse(DesktopParityPolicy.shouldPlayLocateAudio(false, DesktopParityPolicy.RINGER_MODE_VIBRATE))
        assertTrue(DesktopParityPolicy.shouldVibrateLocate(false, DesktopParityPolicy.RINGER_MODE_VIBRATE))
        assertTrue(DesktopParityPolicy.shouldPlayLocateAudio(false, DesktopParityPolicy.RINGER_MODE_NORMAL))

        val pool = BoundedNotificationIdPool(baseId = 200, capacity = 3)
        val id1 = pool.allocate("ho_1")
        val id2 = pool.allocate("ho_2")
        val id3 = pool.allocate("ho_3")
        assertEquals(setOf(200, 201, 202), setOf(id1, id2, id3))
        assertEquals(id1, pool.allocate("ho_1"))

        // Adding a 4th key evicts the LRU slot (now ho_2 since ho_1 was touched).
        val id4 = pool.allocate("ho_4")
        assertEquals(id2, id4)
        assertNotEquals(id1, id4)
    }

    @Test
    fun inboundCoordinatorDeduplicatesAutoOpenAndResetsTransientStateOnStop() {
        val coordinator = DesktopInboundCoordinator()
        val hoAuto = ReceivedHandoff(
            id = "ho_auto_1",
            url = "https://example.com/auto",
            title = "Auto",
            autoOpen = true,
            receivedMs = 100L,
        )
        val hoManual = ReceivedHandoff(
            id = "ho_manual_1",
            url = "https://example.com/manual",
            title = "Manual",
            autoOpen = false,
            receivedMs = 200L,
        )

        val first = coordinator.ingestPoll(
            handoffs = listOf(hoAuto, hoManual),
            mediaState = RemoteMediaState("spotify", "Song", "Artist", "Album", MediaPlaybackState.PLAYING),
            locateEvents = listOf(LocateEvent.Start("loc_1", 20, true, "Ring")),
            sessionConnected = true,
            allowAutoOpenInForeground = true,
            nowElapsedMs = 1_000L,
        )
        assertEquals(listOf(hoAuto), first.autoOpenHandoffs)
        assertEquals(listOf(hoManual, hoAuto), first.snapshot.handoffs)
        assertNotNull(first.snapshot.mediaState)
        assertNotNull(first.locateStarted)
        assertEquals("loc_1", first.snapshot.activeLocateAlert?.requestId)

        // Re-polling the exact same handoff ID must NOT trigger autoOpen a second time.
        val second = coordinator.ingestPoll(
            handoffs = listOf(hoAuto),
            mediaState = first.snapshot.mediaState,
            locateEvents = emptyList(),
            sessionConnected = true,
            allowAutoOpenInForeground = true,
            nowElapsedMs = 2_000L,
        )
        assertTrue(second.autoOpenHandoffs.isEmpty())
        assertTrue(second.newHandoffs.isEmpty())

        // Background arrival never emits autoOpenHandoffs.
        val bgHandoff = ReceivedHandoff("ho_bg", "https://example.com/bg", "BG", autoOpen = true, 300L)
        val bgPoll = coordinator.ingestPoll(
            handoffs = listOf(bgHandoff),
            mediaState = first.snapshot.mediaState,
            locateEvents = emptyList(),
            sessionConnected = true,
            allowAutoOpenInForeground = false,
            nowElapsedMs = 3_000L,
        )
        assertEquals(listOf(bgHandoff), bgPoll.newHandoffs)
        assertTrue(bgPoll.autoOpenHandoffs.isEmpty())

        // Disconnecting clears mediaState without clearing active locate alert until stop.
        val disconnected = coordinator.ingestPoll(
            handoffs = emptyList(),
            mediaState = first.snapshot.mediaState,
            locateEvents = emptyList(),
            sessionConnected = false,
            allowAutoOpenInForeground = true,
            nowElapsedMs = 4_000L,
        )
        assertNull(disconnected.snapshot.mediaState)
        assertNotNull(disconnected.snapshot.activeLocateAlert)

        // Session stop resets all transient handoff/media/locate state.
        val reset = coordinator.resetTransientState()
        assertTrue(reset.handoffs.isEmpty())
        assertNull(reset.mediaState)
        assertNull(reset.activeLocateAlert)
    }
}
