package app.tetherly

import android.app.Notification
import android.app.RemoteInput
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log

/**
 * Pure-Kotlin filter for Android notifications (JVM unit-testable).
 * Skips self-echo, ongoing, foreground-service, group-summary, and blank notifications.
 */
internal object NotificationFilterPolicy {
    const val FLAG_ONGOING_EVENT = 0x00000002
    const val FLAG_FOREGROUND_SERVICE = 0x00000040
    const val FLAG_GROUP_SUMMARY = 0x00000200

    fun shouldForward(
        selfPackageName: String,
        sbnPackageName: String?,
        notificationFlags: Int,
        title: String?,
        body: String?,
    ): Boolean {
        val pkg = sbnPackageName?.trim().orEmpty()
        if (pkg.isEmpty() || pkg == selfPackageName) return false
        val skipMask = FLAG_ONGOING_EVENT or FLAG_FOREGROUND_SERVICE or FLAG_GROUP_SUMMARY
        if ((notificationFlags and skipMask) != 0) return false
        return !title.isNullOrBlank() || !body.isNullOrBlank()
    }
}

/**
 * Phase 1 ingress. Does not read the SMS database. Forwards title/body over
 * the Noise session; OTP extraction happens on the desktop.
 *
 * Also drains quick replies typed on the desktop and fires the notification's
 * own remote-input reply action (in place). The reply text is user content and
 * is never logged.
 */
class NotifyListener : NotificationListenerService() {
    private val handler = Handler(Looper.getMainLooper())
    private val pendingReplies = QuickReplyQueue()
    private var drainScheduled = false
    private var listenerConnected = false

    override fun onListenerConnected() {
        super.onListenerConnected()
        // Always ensure the native session is started so notification forwarding
        // survives NMS rebinds, but never call startForegroundService() while
        // backgrounded (Android 12-16 throws ForegroundServiceStartNotAllowedException).
        // ForegroundKeepAutoStartPolicy starts the FGS cleanly once the UI is foregrounded.
        TetherlyApp.instance.session.ensureStarted()
        if (ForegroundTimeoutRecoveryPolicy.shouldStartFromNotifyListener(
                uiForeground = ForegroundKeep.isUiForeground(),
            )
        ) {
            ForegroundKeep.start(this)
        }
        listenerConnected = true
        scheduleDrain()
    }

    override fun onDestroy() {
        listenerConnected = false
        handler.removeCallbacksAndMessages(null)
        drainScheduled = false
        pendingReplies.clear()
        // The native session outlives this service: a ROM rebind (transient
        // onListenerDisconnected or full destroy) must not tear down the
        // auto-reconnected session — nothing else would restart it until the
        // next process cold start. Session ownership stays with
        // NodeSession/ForegroundKeep; only the listener's own state resets.
        // (SessionOwnershipPolicy: LISTENER_DESTROYED -> no teardown.)
        super.onDestroy()
    }

    override fun onListenerDisconnected() {
        // Transient NMS rebinds happen on some ROMs (observed: binding dies
        // without recovery). Tearing down the session here would leave a
        // paired install silently dead until the next cold start, so keep the
        // session and foreground service running; the rebind lands in
        // onListenerConnected, whose start is idempotent.
        // (SessionOwnershipPolicy: LISTENER_DISCONNECTED -> no teardown.)
        listenerConnected = false
        drainReplies()
        handler.removeCallbacksAndMessages(null)
        drainScheduled = false
        super.onListenerDisconnected()
    }


    override fun onNotificationPosted(sbn: StatusBarNotification) {
        val n = sbn.notification ?: return
        val extras = n.extras ?: Bundle.EMPTY
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val text = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty()
        val big = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString().orEmpty()
        val body = if (big.isNotEmpty()) big else text
        if (!NotificationFilterPolicy.shouldForward(packageName, sbn.packageName, n.flags, title, body)) {
            return
        }
        val appName = try {
            packageManager.getApplicationLabel(packageManager.getApplicationInfo(sbn.packageName, 0)).toString()
        } catch (_: Exception) {
            sbn.packageName
        }
        TetherlyApp.instance.session.enqueueNotify(
            PhoneNotify(
                uid = sbn.key,
                appId = sbn.packageName,
                appName = appName,
                title = title.take(4096),
                body = body.take(4096),
                ts = sbn.postTime,
            ),
        )
        // A reply may have arrived before this notification was posted.
        scheduleDrain(0L)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        // The desktop reply may race notification removal. Keep it queued and
        // let the bounded retry window handle a transient disappearance.
        scheduleDrain()
    }

    /**
     * Fire every quick reply the desktop sent us. The native queue is
     * destructive, so take() happens only once and the Kotlin queue owns the
     * retry until the notification action accepts it.
     */
    private fun drainReplies() {
        val now = System.currentTimeMillis()
        // Drain through NodeSession so the listener and foreground service use
        // the same native session ownership boundary.
        pendingReplies.enqueue(TetherlyApp.instance.session.takeReplies(), now)
        if (!pendingReplies.hasPending(now)) {
            // There is no native callback when a reply arrives; keep polling
            // while the listener is connected so a reply does not depend on a
            // later notification-post event.
            if (listenerConnected) scheduleDrain()
            return
        }
        val active = try {
            activeNotifications
        } catch (_: Exception) {
            if (listenerConnected) scheduleDrain()
            return
        }
        for (pending in pendingReplies.takeAttempts(now)) {
            val sbn = active.firstOrNull {
                it.key == pending.reply.uid && it.packageName == pending.reply.appId
            }
            // Count both lookup and action failures. This bounds work even if
            // activeNotifications is stale or the target never exposes input.
            val delivered = sbn != null && fireRemoteReply(sbn, pending.reply.text)
            pendingReplies.finish(pending, delivered, now)
            if (!delivered && pending.attempts >= QuickReplyQueue.DEFAULT_MAX_ATTEMPTS) {
                Log.i(TAG, "quick reply expired before delivery")
            }
        }
        if (listenerConnected || pendingReplies.hasPending(now)) scheduleDrain()
    }

    private fun scheduleDrain(delayMs: Long = REPLY_RETRY_INTERVAL_MS) {
        if (drainScheduled) return
        drainScheduled = true
        handler.postDelayed({
            drainScheduled = false
            drainReplies()
        }, delayMs)
    }

    private fun fireRemoteReply(sbn: StatusBarNotification, text: String): Boolean {
        val n = sbn.notification ?: return false
        val action = n.actions?.firstOrNull {
            it.remoteInputs?.any { ri -> ri.allowFreeFormInput } == true
        } ?: return false
        val inputs = action.remoteInputs ?: return false
        val intent = Intent()
        val bundle = Bundle()
        for (ri in inputs) bundle.putCharSequence(ri.resultKey, text)
        RemoteInput.addResultsToIntent(inputs, intent, bundle)
        return try {
            action.actionIntent.send(this, 0, intent)
            true
        } catch (_: Exception) {
            false
        }
    }

    companion object {
        private const val TAG = "TetherlyNotify"
        private const val REPLY_RETRY_INTERVAL_MS = 2_000L
    }
}
