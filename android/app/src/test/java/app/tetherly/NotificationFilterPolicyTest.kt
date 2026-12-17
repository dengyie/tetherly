package app.tetherly

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationFilterPolicyTest {
    @Test
    fun skipsSelfOngoingForegroundSummaryAndBlankNotifications() {
        val self = "app.tetherly"
        // Self-echo
        assertFalse(NotificationFilterPolicy.shouldForward(self, self, 0, "Tetherly", "Running"))
        // Ongoing event
        assertFalse(
            NotificationFilterPolicy.shouldForward(
                self,
                "com.spotify.music",
                NotificationFilterPolicy.FLAG_ONGOING_EVENT,
                "Playing",
                "Track",
            ),
        )
        // Foreground service
        assertFalse(
            NotificationFilterPolicy.shouldForward(
                self,
                "com.example.sync",
                NotificationFilterPolicy.FLAG_FOREGROUND_SERVICE,
                "Syncing",
                "In progress",
            ),
        )
        // Group summary
        assertFalse(
            NotificationFilterPolicy.shouldForward(
                self,
                "com.whatsapp",
                NotificationFilterPolicy.FLAG_GROUP_SUMMARY,
                "3 new messages",
                "summary",
            ),
        )
        // Blank title & body
        assertFalse(NotificationFilterPolicy.shouldForward(self, "com.msg", 0, "  ", ""))
        assertFalse(NotificationFilterPolicy.shouldForward(self, null, 0, "Title", "Body"))

        // Valid messages
        assertTrue(NotificationFilterPolicy.shouldForward(self, "com.msg", 0, "Alice", "Code 123456"))
        assertTrue(NotificationFilterPolicy.shouldForward(self, "com.msg", 0, "", "Only body"))
        assertTrue(NotificationFilterPolicy.shouldForward(self, "com.msg", 0, "Only title", ""))
    }

    @Test
    fun foregroundNotificationPolicySuppressesDuplicateBackgroundAlerts() {
        assertTrue(ForegroundNotificationPolicy.shouldPollInService(uiForeground = false))
        assertTrue(ForegroundNotificationPolicy.shouldPollClipsInService(uiForeground = false))
        assertTrue(ForegroundNotificationPolicy.shouldPollAlertsInService(mainForeground = false))
        assertTrue(ForegroundNotificationPolicy.shouldPostAlertNotification(mainForeground = false))
        assertFalse(ForegroundNotificationPolicy.shouldPollInService(uiForeground = true))
        assertFalse(ForegroundNotificationPolicy.shouldPollClipsInService(uiForeground = true))
        assertFalse(ForegroundNotificationPolicy.shouldPollAlertsInService(mainForeground = true))
        assertFalse(ForegroundNotificationPolicy.shouldPostAlertNotification(mainForeground = true))
    }
}
