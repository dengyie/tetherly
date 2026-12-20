package app.tetherly

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.Ringtone
import android.media.RingtoneManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.VibrationAttributes
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.webkit.MimeTypeMap
import androidx.core.app.NotificationCompat
import androidx.core.content.FileProvider
import app.tetherly.pro.ProEngineManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

enum class ForegroundKeepState {
    STOPPED,
    STARTING,
    RUNNING,
    TIMED_OUT,
    RESTART_PENDING,
    FAILED,
}

/** Small, synchronized lifecycle model that can be checked without Android. */
internal class ForegroundKeepStateMachine {
    @Volatile
    var state: ForegroundKeepState = ForegroundKeepState.STOPPED
        private set

    @Synchronized
    fun markStarting(): Boolean {
        if (state == ForegroundKeepState.STARTING || state == ForegroundKeepState.RUNNING) {
            return false
        }
        state = ForegroundKeepState.STARTING
        return true
    }

    @Synchronized
    fun markCreated(): Boolean {
        if (state == ForegroundKeepState.STOPPED) state = ForegroundKeepState.STARTING
        return state == ForegroundKeepState.STARTING
    }

    @Synchronized
    fun markRunning(): Boolean {
        if (state != ForegroundKeepState.STARTING) return false
        state = ForegroundKeepState.RUNNING
        return true
    }

    @Synchronized
    fun markTimedOut(): Boolean {
        if (state != ForegroundKeepState.RUNNING) return false
        state = ForegroundKeepState.TIMED_OUT
        return true
    }

    @Synchronized
    fun markRestartPending() {
        state = ForegroundKeepState.RESTART_PENDING
    }

    @Synchronized
    fun markFailed() {
        state = ForegroundKeepState.FAILED
    }

    @Synchronized
    fun markStopped() {
        state = ForegroundKeepState.STOPPED
    }
}

internal object ForegroundNotificationPolicy {
    fun shouldPollInService(uiForeground: Boolean): Boolean = !uiForeground
    fun shouldPollClipsInService(uiForeground: Boolean): Boolean = !uiForeground
    fun shouldPollAlertsInService(mainForeground: Boolean): Boolean = !mainForeground
    fun shouldPostAlertNotification(mainForeground: Boolean): Boolean = !mainForeground
}

/** Ensures background notifications & alerts stay alive once paired/connected without requiring NotifyListener. */
internal object ForegroundKeepAutoStartPolicy {
    fun shouldStartFromActivity(
        isUiForeground: Boolean,
        connState: Int,
        serviceState: ForegroundKeepState,
        hostActionBusy: Boolean = false,
        retryFailedAllowed: Boolean = true,
    ): Boolean {
        if (!isUiForeground || hostActionBusy) return false
        if (connState != 2) return false
        return when (serviceState) {
            ForegroundKeepState.STOPPED,
            ForegroundKeepState.TIMED_OUT -> true
            ForegroundKeepState.FAILED -> retryFailedAllowed
            ForegroundKeepState.STARTING,
            ForegroundKeepState.RUNNING,
            ForegroundKeepState.RESTART_PENDING -> false
        }
    }
}

/**
 * Pure-Kotlin recovery policy for Android 15 `dataSync` 6-hour timeouts and Android 12-16
 * background FGS start restrictions:
 * - Never schedules a background restart after `onTimeout()`; defers restart until UI becomes visible
 *   so the process gains TOP start eligibility and resets Android 15's dataSync quota.
 * - Prevents `NotifyListener.onListenerConnected()` from calling `startForegroundService()` while
 *   backgrounded.
 */
internal object ForegroundTimeoutRecoveryPolicy {
    fun shouldScheduleBackgroundRestartAfterTimeout(uiForeground: Boolean): Boolean = false

    fun shouldRestartOnUiVisible(
        uiForeground: Boolean,
        serviceState: ForegroundKeepState,
        stopRequested: Boolean,
    ): Boolean {
        if (!uiForeground || stopRequested) return false
        return serviceState == ForegroundKeepState.TIMED_OUT
    }

    fun shouldStartFromNotifyListener(uiForeground: Boolean): Boolean = uiForeground
}

/**
 * Pure-Kotlin active resumed-Activity tracker feeding [ForegroundKeep.setUiVisibility].
 *
 * Tracks distinct resumed activity keys AND tracks `MainActivity` separately so:
 * - Switching between `MainActivity` and `RemoteDesktopActivity` keeps `uiForeground == true`
 *   (clipboard stays owned by the active UI activity),
 * - While `mainForeground == false` inside `RemoteDesktopActivity` so `ForegroundKeep`
 *   continues polling and posting notifications for incoming files and PullMirror requests.
 */
internal class ForegroundVisibilityPolicy {
    private val lock = Any()
    private val resumedActivityKeys = HashSet<Int>()
    private val resumedMainKeys = HashSet<Int>()

    val resumedCount: Int
        get() = synchronized(lock) { resumedActivityKeys.size }

    val isUiForeground: Boolean
        get() = synchronized(lock) { resumedActivityKeys.isNotEmpty() }

    val isMainForeground: Boolean
        get() = synchronized(lock) { resumedMainKeys.isNotEmpty() }

    fun onActivityResumed(activityKey: Int, isMainActivity: Boolean = false): Boolean {
        synchronized(lock) {
            resumedActivityKeys.add(activityKey)
            if (isMainActivity) {
                resumedMainKeys.add(activityKey)
            }
            return resumedActivityKeys.isNotEmpty()
        }
    }

    fun onActivityPaused(activityKey: Int): Boolean {
        synchronized(lock) {
            resumedActivityKeys.remove(activityKey)
            resumedMainKeys.remove(activityKey)
            return resumedActivityKeys.isNotEmpty()
        }
    }

    fun onActivityDestroyed(activityKey: Int): Boolean {
        synchronized(lock) {
            resumedActivityKeys.remove(activityKey)
            resumedMainKeys.remove(activityKey)
            return resumedActivityKeys.isNotEmpty()
        }
    }

    fun reset() {
        synchronized(lock) {
            resumedActivityKeys.clear()
            resumedMainKeys.clear()
        }
    }
}

/** Documented foreground service. No black keep-alive. */
class ForegroundKeep : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val ioScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var clipboardManager: ClipboardManager? = null
    private var clipListener: ClipboardManager.OnPrimaryClipChangedListener? = null
    private var pollJob: Job? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val earlyExit = stopRequested.get() || !lifecycle.markCreated()
        try {
            val nm = getSystemService(NotificationManager::class.java)
            if (Build.VERSION.SDK_INT >= 26) {
                nm.createNotificationChannel(
                    NotificationChannel(CH, "Tetherly", NotificationManager.IMPORTANCE_LOW),
                )
                nm.createNotificationChannel(
                    NotificationChannel(CH_ALERTS, "Tetherly 传输与投屏请求", NotificationManager.IMPORTANCE_HIGH),
                )
                val locateChannel = NotificationChannel(
                    CH_LOCATE,
                    "Tetherly 查找手机响铃",
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    setSound(null, null)
                    enableVibration(false)
                }
                nm.createNotificationChannel(locateChannel)
            }
            val open = PendingIntent.getActivity(
                this, 0, Intent(this, MainActivity::class.java),
                PendingIntent.FLAG_IMMUTABLE,
            )
            val n = NotificationCompat.Builder(this, CH)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle("Tetherly")
                .setContentText("通知转发已开启")
                .setContentIntent(open)
                .setOngoing(true)
                .build()
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIFICATION_ID, n)
            }
            if (earlyExit) {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return
            }
            registerClipboardWatcher()
            startBackgroundPolling()
        } catch (_: Throwable) {
            lifecycle.markFailed()
            stopSelf()
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP_LOCATE) {
            val reqId = intent.getStringExtra(EXTRA_LOCATE_REQUEST_ID)
            stopLocate(applicationContext, reqId)
            return if (lifecycle.state == ForegroundKeepState.RUNNING) START_STICKY else START_NOT_STICKY
        }
        // Android 15 may call the two-argument onTimeout() for dataSync.
        // START_STICKY also covers process death; the state gate prevents a
        // stale command from attaching a second native session after stop().
        if (!lifecycle.markRunning()) return START_NOT_STICKY
        return try {
            // Idempotent: Application.onCreate auto-starts a paired install on
            // process recreation, and ensureStarted skips the redundant
            // attach instead of tearing down and redialing.
            TetherlyApp.instance.session.ensureStarted()
            START_STICKY
        } catch (_: Throwable) {
            lifecycle.markFailed()
            START_NOT_STICKY
        }
    }

    /** Kept for the shortService callback shape on API 35. */
    override fun onTimeout(startId: Int) {
        handleTimeout(startId)
    }

    /** dataSync/mediaProcessing timeout callback introduced for target 35. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        handleTimeout(startId)
    }

    private fun handleTimeout(startId: Int) {
        if (!lifecycle.markTimedOut()) return
        // Android 15 dataSync 6-hour quota reached: keep the native session alive
        // while the OS keeps the process resident (SessionOwnershipPolicy: FGS_TIMEOUT
        // -> no teardown) and do NOT schedule a background restart while !uiForeground.
        // Restart is deferred until ForegroundKeep.setUiVisibility(true, ...) resumes
        // in foreground, which grants TOP FGS eligibility and resets the quota.
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf(startId)
    }

    override fun onDestroy() {
        stopLocate(applicationContext, null)
        handoffNotifPool.clear()
        stopBackgroundPolling()
        ioScope.cancel()
        unregisterClipboardWatcher()
        // The service being destroyed (timeout, explicit stop, or system reclaim)
        // does not itself tear down the native session (SessionOwnershipPolicy:
        // SERVICE_DESTROYED -> no teardown). Preserve TIMED_OUT so returning to
        // foreground restarts ForegroundKeep cleanly.
        if (lifecycle.state != ForegroundKeepState.RESTART_PENDING &&
            lifecycle.state != ForegroundKeepState.TIMED_OUT
        ) {
            lifecycle.markStopped()
        }
        super.onDestroy()
    }

    private fun registerClipboardWatcher() {
        if (clipListener != null) return
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            val session = TetherlyApp.instance.session
            if (session.state() != 2) return@OnPrimaryClipChangedListener
            val text = cm.primaryClip
                ?.takeIf { it.itemCount > 0 }
                ?.getItemAt(0)
                ?.coerceToText(this)
                ?.toString()
                .orEmpty()
            if (session.shouldSendLocalClip(text) &&
                !ProEngineManager.shouldSuppressClipboardEcho(text)
            ) {
                session.sendClip(text)
            }
        }
        clipboardManager = cm
        clipListener = listener
        cm.addPrimaryClipChangedListener(listener)
    }

    private fun unregisterClipboardWatcher() {
        val cm = clipboardManager
        val listener = clipListener
        if (cm != null && listener != null) {
            try {
                cm.removePrimaryClipChangedListener(listener)
            } catch (_: Throwable) {
            }
        }
        clipListener = null
        clipboardManager = null
    }

    private fun startBackgroundPolling() {
        if (pollJob?.isActive == true) return
        pollJob = ioScope.launch {
            while (isActive) {
                delay(BG_POLL_MS)
                pollBackgroundSessionEvents()
            }
        }
    }

    private fun stopBackgroundPolling() {
        pollJob?.cancel()
        pollJob = null
    }

    private fun pollBackgroundSessionEvents() {
        val session = TetherlyApp.instance.session
        val state = session.state()
        if (state != 2) {
            if (!mainForeground) {
                if (session.activeOutboundStagedPaths().isNotEmpty()) {
                    session.reconcileOutboundStagedTransfers(NativeBridge.fileTransfers())
                }
                pollParityInBackground(session)
            }
            return
        }

        val prefs = Prefs(this)
        if (prefs.pin.isNotEmpty()) {
            prefs.pin = ""
        }

        if (ForegroundNotificationPolicy.shouldPollClipsInService(uiForeground)) {
            val clips = session.takeClips()
            val latestClip = clips.lastOrNull { it.isNotEmpty() }
            if (latestClip != null && session.tryMarkRemoteClipApplied(latestClip)) {
                mainHandler.post {
                    clipboardManager?.setPrimaryClip(ClipData.newPlainText("Tetherly", latestClip))
                }
            }
        }

        if (!ForegroundNotificationPolicy.shouldPollAlertsInService(mainForeground)) {
            return
        }

        if (session.activeOutboundStagedPaths().isNotEmpty()) {
            session.reconcileOutboundStagedTransfers(NativeBridge.fileTransfers())
        }

        val pullReqs = NativeBridge.takePullMirrorRequests()
        if (pullReqs.isNotEmpty()) {
            session.enqueuePullMirrorRequests(pullReqs)
            if (ForegroundNotificationPolicy.shouldPostAlertNotification(mainForeground)) {
                notifyPullMirrorRequest(pullReqs.last())
            }
        }

        val rxFiles = NativeBridge.takeReceivedFiles()
        if (rxFiles.isNotEmpty()) {
            session.enqueueReceivedFiles(rxFiles)
            if (ForegroundNotificationPolicy.shouldPostAlertNotification(mainForeground)) {
                for (file in rxFiles) {
                    notifyReceivedFile(file)
                }
            }
        }

        pollParityInBackground(session)
    }

    private fun pollParityInBackground(session: NodeSession) {
        val parity = session.pollInboundDesktopParity(inForeground = false)
        val shouldNotify = ForegroundNotificationPolicy.shouldPostAlertNotification(mainForeground)

        if (parity.newHandoffs.isNotEmpty() && shouldNotify) {
            for (handoff in parity.newHandoffs) {
                notifyReceivedHandoff(handoff)
            }
        }

        if (parity.locateStarted != null) {
            startLocateAlarm(
                ctx = applicationContext,
                alert = parity.locateStarted,
                postNotification = shouldNotify,
            )
        } else if (parity.locateStopped) {
            stopLocate(applicationContext, null)
        } else {
            val activeAlert = parity.snapshot.activeLocateAlert
            if (activeAlert != null && shouldNotify && LocateAlarmController.isActiveFor(activeAlert.requestId)) {
                ensureLocateNotificationPosted(applicationContext, activeAlert)
            }
        }
    }

    private fun notifyReceivedHandoff(handoff: ReceivedHandoff) {
        val validUrl = DesktopParityPolicy.validateInboundHttpUrl(handoff.url) ?: return
        val nm = getSystemService(NotificationManager::class.java) ?: return
        val notifId = handoffNotifPool.allocate(handoff.id)
        val viewIntent = Intent(Intent.ACTION_VIEW, Uri.parse(validUrl)).apply {
            addCategory(Intent.CATEGORY_BROWSABLE)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val pi = PendingIntent.getActivity(
            this,
            notifId,
            viewIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val title = handoff.title.ifBlank { "收到来自电脑的网页链接" }
        val n = NotificationCompat.Builder(this, CH_ALERTS)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle(title)
            .setContentText(validUrl)
            .setContentIntent(pi)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .build()
        nm.notify(notifId, n)
    }

    private fun notifyPullMirrorRequest(req: PullMirrorRequest) {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val pi = PendingIntent.getActivity(
            this,
            PULL_NOTIF_ID,
            openIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(this, CH_ALERTS)
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setContentTitle("电脑请求查看手机屏幕")
            .setContentText("来自 ${req.clientDeviceId.ifBlank { "已配对桌面端" }}，点击确认")
            .setContentIntent(pi)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .build()
        nm.notify(PULL_NOTIF_ID, n)
    }

    private fun notifyReceivedFile(file: ReceivedFile) {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        val targetFile = File(file.path)
        val mime = if (file.isApk) {
            "application/vnd.android.package-archive"
        } else {
            InboxFilePolicy.detectMimeType(file.name) { ext ->
                MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
            }
        }
        val tapIntent = try {
            if (!targetFile.exists()) throw IllegalStateException("file missing")
            val uri = FileProvider.getUriForFile(
                this,
                "${packageName}.fileprovider",
                targetFile,
            )
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, mime)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        } catch (_: Throwable) {
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
            }
        }
        val pi = PendingIntent.getActivity(
            this,
            file.id.hashCode(),
            tapIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val sizeStr = InboxFilePolicy.formatFileSize(file.size)
        val title = if (file.isApk) "收到安装包 ${file.name}" else "已接收文件 ${file.name}"
        val body = if (file.isApk) "点击安装 APK（$sizeStr）" else "点击打开或保存（$sizeStr）"
        val n = NotificationCompat.Builder(this, CH_ALERTS)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle(title)
            .setContentText(body)
            .setContentIntent(pi)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .build()
        nm.notify(FILE_NOTIF_BASE_ID + (file.id.hashCode() and 0x0FFF), n)
    }

    companion object {
        private const val CH = "tetherly"
        private const val CH_ALERTS = "tetherly_alerts"
        private const val CH_LOCATE = "tetherly_locate"
        private const val NOTIFICATION_ID = 1
        private const val PULL_NOTIF_ID = 10
        private const val LOCATE_NOTIF_ID = 20
        private const val LOCATE_STOP_REQ_CODE = 21
        private const val FILE_NOTIF_BASE_ID = 100
        private const val HANDOFF_NOTIF_BASE_ID = 200
        private const val BG_POLL_MS = 1_500L
        const val ACTION_STOP_LOCATE = "app.tetherly.action.STOP_LOCATE"
        const val EXTRA_LOCATE_REQUEST_ID = "locate_request_id"
        private val handoffNotifPool = BoundedNotificationIdPool(
            baseId = HANDOFF_NOTIF_BASE_ID,
            capacity = DesktopParityPolicy.MAX_HANDOFF_NOTIFICATIONS,
        )
        @Volatile
        private var postedLocateNotifRequestId: String? = null
        private val lifecycle = ForegroundKeepStateMachine()
        private val stopRequested = AtomicBoolean(false)
        private val startStopLock = Any()

        @Volatile
        private var uiForeground: Boolean = false

        @Volatile
        private var mainForeground: Boolean = false

        fun isUiForeground(): Boolean = uiForeground

        fun setUiForeground(foreground: Boolean, ctx: Context? = null) {
            uiForeground = foreground
            if (!foreground) {
                mainForeground = false
            } else {
                maybeRecoverTimedOutOnForeground(ctx)
            }
        }

        fun setUiVisibility(
            uiForeground: Boolean,
            mainForeground: Boolean,
            ctx: Context? = null,
        ) {
            this.uiForeground = uiForeground
            this.mainForeground = mainForeground
            if (uiForeground) {
                maybeRecoverTimedOutOnForeground(ctx)
            }
        }

        private fun maybeRecoverTimedOutOnForeground(ctx: Context?) {
            if (!ForegroundTimeoutRecoveryPolicy.shouldRestartOnUiVisible(
                    uiForeground = uiForeground,
                    serviceState = lifecycle.state,
                    stopRequested = stopRequested.get(),
                )
            ) {
                return
            }
            val appCtx = ctx?.applicationContext
                ?: try {
                    TetherlyApp.instance.applicationContext
                } catch (_: Throwable) {
                    null
                }
                ?: return
            startIfSessionConnected(appCtx)
        }

        /** Current service lifecycle, safe to read from the Compose poller. */
        val state: ForegroundKeepState
            get() = lifecycle.state

        fun start(ctx: Context) {
            synchronized(startStopLock) {
                stopRequested.set(false)
                // Attach before the asynchronous service callback so a
                // notification arriving immediately after listener connect is
                // not silently dropped. Idempotent: Application.onCreate may
                // already have auto-started a paired install.
                TetherlyApp.instance.session.ensureStarted()
                if (Build.VERSION.SDK_INT >= 31 && !uiForeground) {
                    return
                }
                if (!lifecycle.markStarting()) return
                try {
                    val i = Intent(ctx, ForegroundKeep::class.java)
                    if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
                } catch (_: Throwable) {
                    lifecycle.markFailed()
                }
            }
        }

        /** Starts ForegroundKeep only if the native session is already live-connected, without re-attaching it. */
        fun startIfSessionConnected(ctx: Context): Boolean {
            synchronized(startStopLock) {
                if (Build.VERSION.SDK_INT >= 31 && !uiForeground) return false
                if (TetherlyApp.instance.session.state() != 2) return false
                stopRequested.set(false)
                if (!lifecycle.markStarting()) return false
                if (stopRequested.get() || TetherlyApp.instance.session.state() != 2) {
                    lifecycle.markStopped()
                    return false
                }
                return try {
                    val i = Intent(ctx, ForegroundKeep::class.java)
                    if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
                    true
                } catch (_: Throwable) {
                    lifecycle.markFailed()
                    false
                }
            }
        }

        /** Explicit stop: tears down both the service and the native session
         *  (SessionOwnershipPolicy: EXPLICIT_STOP -> teardown). */
        fun stop(ctx: Context) {
            synchronized(startStopLock) {
                stopRequested.set(true)
                lifecycle.markStopped()
                stopLocate(ctx.applicationContext, null)
                TetherlyApp.instance.session.stop()
                ctx.stopService(Intent(ctx, ForegroundKeep::class.java))
            }
        }

        fun startLocateAlarm(
            ctx: Context,
            alert: LocateAlertState,
            postNotification: Boolean,
        ) {
            val app = ctx.applicationContext
            LocateAlarmController.start(app, alert) { expiredReqId ->
                cancelLocateNotification(app, expiredReqId)
                try {
                    TetherlyApp.instance.session.dismissLocateAlert(expiredReqId)
                } catch (_: Throwable) {
                }
            }
            if (postNotification) {
                postLocateNotification(app, alert)
            }
        }

        fun stopLocate(ctx: Context, requestId: String? = null) {
            val app = ctx.applicationContext
            val stopped = LocateAlarmController.stop(requestId)
            val cleanReqId = requestId?.trim().orEmpty()
            if (stopped || cleanReqId.isEmpty() || postedLocateNotifRequestId == cleanReqId) {
                cancelLocateNotification(app, requestId)
            }
            try {
                TetherlyApp.instance.session.dismissLocateAlert(requestId)
            } catch (_: Throwable) {
            }
        }

        private fun ensureLocateNotificationPosted(ctx: Context, alert: LocateAlertState) {
            if (postedLocateNotifRequestId == alert.requestId) return
            postLocateNotification(ctx, alert)
        }

        private fun postLocateNotification(ctx: Context, alert: LocateAlertState) {
            val app = ctx.applicationContext
            val nm = app.getSystemService(NotificationManager::class.java) ?: return
            if (Build.VERSION.SDK_INT >= 26 && nm.getNotificationChannel(CH_LOCATE) == null) {
                val ch = NotificationChannel(
                    CH_LOCATE,
                    "Tetherly 查找手机响铃",
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    setSound(null, null)
                    enableVibration(false)
                }
                nm.createNotificationChannel(ch)
            }
            val openIntent = Intent(app, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
            }
            val openPi = PendingIntent.getActivity(
                app,
                LOCATE_NOTIF_ID,
                openIntent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val stopIntent = Intent(app, LocateStopReceiver::class.java).apply {
                action = ACTION_STOP_LOCATE
                putExtra(EXTRA_LOCATE_REQUEST_ID, alert.requestId)
            }
            val stopPi = PendingIntent.getBroadcast(
                app,
                LOCATE_STOP_REQ_CODE,
                stopIntent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val body = alert.message.ifBlank { "电脑端正在请求响铃定位此设备" }
            val n = NotificationCompat.Builder(app, CH_LOCATE)
                .setSmallIcon(android.R.drawable.ic_lock_idle_alarm)
                .setContentTitle("正在响铃查找手机")
                .setContentText(body)
                .setContentIntent(openPi)
                .addAction(android.R.drawable.ic_media_pause, "停止响铃", stopPi)
                .setCategory(NotificationCompat.CATEGORY_ALARM)
                .setPriority(NotificationCompat.PRIORITY_MAX)
                .setOngoing(true)
                .setAutoCancel(false)
                .build()
            postedLocateNotifRequestId = alert.requestId
            nm.notify(LOCATE_NOTIF_ID, n)
        }

        private fun cancelLocateNotification(ctx: Context, requestId: String? = null) {
            val cleanReqId = requestId?.trim().orEmpty()
            if (cleanReqId.isNotEmpty() &&
                postedLocateNotifRequestId != null &&
                postedLocateNotifRequestId != cleanReqId
            ) {
                return
            }
            postedLocateNotifRequestId = null
            val nm = ctx.applicationContext.getSystemService(NotificationManager::class.java) ?: return
            nm.cancel(LOCATE_NOTIF_ID)
        }
    }

    private object LocateAlarmController {
        private val lock = Any()
        private val mainHandler = Handler(Looper.getMainLooper())
        private var generation = 0L
        private var activeRequestId: String? = null
        private var activeRingtone: Ringtone? = null
        private var activeVibrator: Vibrator? = null
        private var timeoutRunnable: Runnable? = null
        private var loopWatchRunnable: Runnable? = null

        fun isActiveFor(requestId: String): Boolean = synchronized(lock) {
            activeRequestId == requestId
        }

        fun start(
            ctx: Context,
            alert: LocateAlertState,
            onTimeoutExpired: (String) -> Unit,
        ) {
            val app = ctx.applicationContext
            val durationSecs = DesktopParityPolicy.clampLocateDurationSecs(alert.durationSecs)
            val durationMs = durationSecs * 1_000L

            val audioManager = app.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            val ringerMode = try {
                audioManager?.ringerMode
            } catch (_: Throwable) {
                null
            }
            val playAudio = DesktopParityPolicy.shouldPlayLocateAudio(alert.overrideSilent, ringerMode)
            val playVibrate = DesktopParityPolicy.shouldVibrateLocate(alert.overrideSilent, ringerMode)

            val alarmAttrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_ALARM)
                .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                .build()

            synchronized(lock) {
                stopLocked()
                val gen = ++generation
                activeRequestId = alert.requestId

                if (playAudio) {
                    val ringtone = acquireAlarmRingtone(app, alarmAttrs)
                    activeRingtone = ringtone
                    if (ringtone != null) {
                        try {
                            if (Build.VERSION.SDK_INT >= 28) {
                                ringtone.isLooping = true
                            }
                            ringtone.play()
                        } catch (_: Throwable) {
                            releaseRingtoneLocked()
                        }
                    }
                    if (activeRingtone != null && Build.VERSION.SDK_INT < 28) {
                        val watcher = object : Runnable {
                            override fun run() {
                                synchronized(lock) {
                                    if (generation != gen) return
                                    val rt = activeRingtone ?: return
                                    try {
                                        if (!rt.isPlaying) {
                                            rt.play()
                                        }
                                    } catch (_: Throwable) {
                                    }
                                    mainHandler.postDelayed(this, 1_000L)
                                }
                            }
                        }
                        loopWatchRunnable = watcher
                        mainHandler.postDelayed(watcher, 1_000L)
                    }
                }

                if (playVibrate) {
                    val vibrator = acquireVibrator(app)
                    if (vibrator != null && vibrator.hasVibrator()) {
                        activeVibrator = vibrator
                        try {
                            val effect = VibrationEffect.createWaveform(longArrayOf(0L, 600L, 400L), 0)
                            if (Build.VERSION.SDK_INT >= 33) {
                                val vibAttrs = VibrationAttributes.Builder()
                                    .setUsage(VibrationAttributes.USAGE_ALARM)
                                    .build()
                                vibrator.vibrate(effect, vibAttrs)
                            } else {
                                @Suppress("DEPRECATION")
                                vibrator.vibrate(effect, alarmAttrs)
                            }
                        } catch (_: Throwable) {
                            cancelVibratorLocked()
                        }
                    }
                }

                val expiry = Runnable {
                    val expiredReqId = synchronized(lock) {
                        if (generation != gen) return@Runnable
                        val reqId = activeRequestId
                        stopLocked()
                        reqId
                    }
                    if (expiredReqId != null) {
                        onTimeoutExpired(expiredReqId)
                    }
                }
                timeoutRunnable = expiry
                mainHandler.postDelayed(expiry, durationMs)
            }
        }

        fun stop(requestId: String? = null): Boolean {
            val cleanId = requestId?.trim().orEmpty()
            synchronized(lock) {
                if (activeRequestId == null && activeRingtone == null && activeVibrator == null) {
                    return false
                }
                if (cleanId.isNotEmpty() && activeRequestId != null && activeRequestId != cleanId) {
                    return false
                }
                stopLocked()
                return true
            }
        }

        private fun stopLocked() {
            generation++
            activeRequestId = null
            timeoutRunnable?.let(mainHandler::removeCallbacks)
            timeoutRunnable = null
            loopWatchRunnable?.let(mainHandler::removeCallbacks)
            loopWatchRunnable = null
            releaseRingtoneLocked()
            cancelVibratorLocked()
        }

        private fun releaseRingtoneLocked() {
            val rt = activeRingtone
            activeRingtone = null
            if (rt != null) {
                try {
                    if (rt.isPlaying) {
                        rt.stop()
                    }
                } catch (_: Throwable) {
                }
            }
        }

        private fun cancelVibratorLocked() {
            val vib = activeVibrator
            activeVibrator = null
            if (vib != null) {
                try {
                    vib.cancel()
                } catch (_: Throwable) {
                }
            }
        }

        private fun acquireAlarmRingtone(ctx: Context, alarmAttrs: AudioAttributes): Ringtone? {
            val candidateTypes = intArrayOf(
                RingtoneManager.TYPE_ALARM,
                RingtoneManager.TYPE_RINGTONE,
                RingtoneManager.TYPE_NOTIFICATION,
            )
            for (type in candidateTypes) {
                val uri = try {
                    RingtoneManager.getDefaultUri(type)
                } catch (_: Throwable) {
                    null
                } ?: continue
                val rt = try {
                    RingtoneManager.getRingtone(ctx, uri)
                } catch (_: Throwable) {
                    null
                } ?: continue
                try {
                    rt.audioAttributes = alarmAttrs
                } catch (_: Throwable) {
                }
                return rt
            }
            return null
        }

        private fun acquireVibrator(ctx: Context): Vibrator? =
            try {
                if (Build.VERSION.SDK_INT >= 31) {
                    ctx.getSystemService(VibratorManager::class.java)?.defaultVibrator
                } else {
                    @Suppress("DEPRECATION")
                    ctx.getSystemService(Vibrator::class.java)
                }
            } catch (_: Throwable) {
                null
            }
    }
}

/** Handles the "停止响铃" action button from the Find-My-Phone notification. */
class LocateStopReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        if (intent?.action != ForegroundKeep.ACTION_STOP_LOCATE) return
        val reqId = intent.getStringExtra(ForegroundKeep.EXTRA_LOCATE_REQUEST_ID)
        ForegroundKeep.stopLocate(context.applicationContext, reqId)
    }
}
