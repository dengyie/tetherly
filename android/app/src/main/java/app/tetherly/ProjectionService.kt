package app.tetherly

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.media.AudioManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import app.tetherly.pro.ProEngineManager
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Dedicated `foregroundServiceType="mediaProjection"` service for Android 14/15
 * compliant screen capture and reverse mirroring.
 *
 * Strict lifecycle order:
 * 1. `startForeground(..., FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)` BEFORE `getMediaProjection`.
 * 2. Register `MediaProjection.Callback` BEFORE `createVirtualDisplay`.
 * 3. On `MediaProjection.Callback.onStop()` (e.g. Android 15 lockscreen revocation),
 *    cleanly stops `ScreenEncoder`, `NativeBridge.mirrorStop()`, and the service.
 */
class ProjectionService : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())

    private var projection: MediaProjection? = null
    private var projectionCallback: MediaProjection.Callback? = null
    private var encoder: ScreenEncoder? = null
    private var audioCapture: MirrorAudioCapture? = null
    private var audioForwardingActive: Boolean = false
    private var mutedPhoneSpeakerByUs: Boolean = false
    private var savedMusicVolume: Int = -1
    private var currentAllowControl: Boolean = true
    private var currentHasRecordAudio: Boolean = false
    private var currentMicFgsFallback: Boolean = false
    private var currentVirtualDisplay: Boolean = false
    private var currentVirtualOrientation: String = Prefs.DEFAULT_ORIENTATION
    private var currentScreenOffOnMirror: Boolean = false
    private var displayListener: DisplayManager.DisplayListener? = null
    private var screenOnReceiver: BroadcastReceiver? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var lastDispatchedRawSize: Pair<Int, Int>? = null
    private val debouncedRotateRunnable = Runnable {
        if (currentVirtualDisplay && currentVirtualOrientation != Prefs.DEFAULT_ORIENTATION) {
            return@Runnable
        }
        val (w, h, dpi) = currentDisplayMetrics()
        val sz = w to h
        if (lastDispatchedRawSize != sz) {
            lastDispatchedRawSize = sz
            encoder?.updateResolution(w, h, dpi)
        }
    }
    @Volatile
    private var lastA11yWarnAtMs: Long = 0L

    private var foregroundStarted: Boolean = false
    private var stopping: Boolean = false
    private var captureSessionId: Long = 0L

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeInstance = this
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null || intent.action == ACTION_STOP) {
            stopping = true
            if (!foregroundStarted) {
                ensureMinimalForegroundForStop()
            }
            stopCaptureAndForeground("投屏已停止")
            stopSelf()
            return START_NOT_STICKY
        }
        if (intent.action == ACTION_TOGGLE_SCREEN_OFF) {
            if (stopping || stopRequested.get() || !_isRunning.value || !foregroundStarted) {
                if (!foregroundStarted) {
                    ensureMinimalForegroundForStop()
                    try {
                        stopForeground(STOP_FOREGROUND_REMOVE)
                    } catch (_: Throwable) {
                    }
                    stopSelf()
                }
                return START_NOT_STICKY
            }
            performToggleScreenOff()
            return START_NOT_STICKY
        }
        if (intent.action == ACTION_UPDATE_ENCODER) {
            if (stopping || stopRequested.get() || !_isRunning.value || !foregroundStarted) {
                if (!foregroundStarted) {
                    ensureMinimalForegroundForStop()
                    try {
                        stopForeground(STOP_FOREGROUND_REMOVE)
                    } catch (_: Throwable) {
                    }
                    stopSelf()
                }
                return START_NOT_STICKY
            }
            val rawBitrate = if (intent.hasExtra(EXTRA_BITRATE_KBPS)) {
                intent.getIntExtra(EXTRA_BITRATE_KBPS, 0)
            } else {
                null
            }
            val rawFps = if (intent.hasExtra(EXTRA_FPS)) {
                intent.getIntExtra(EXTRA_FPS, 0)
            } else {
                null
            }
            val rawMaxLongSide = if (intent.hasExtra(EXTRA_MAX_LONG_SIDE)) {
                intent.getIntExtra(EXTRA_MAX_LONG_SIDE, 0)
            } else {
                null
            }
            applyLiveEncoderUpdate(rawBitrate, rawFps, rawMaxLongSide)
            return START_NOT_STICKY
        }

        val virtualDisplayMode = intent.getBooleanExtra(EXTRA_VIRTUAL_DISPLAY, false)
        val virtualDisplayPkg = intent.getStringExtra(EXTRA_VIRTUAL_PACKAGE) ?: ""
        val virtualOrientation = Prefs.normalizeVirtualOrientation(
            intent.getStringExtra(EXTRA_VIRTUAL_ORIENTATION),
        )
        val screenOffOnMirror = intent.getBooleanExtra(EXTRA_SCREEN_OFF, false)
        val hasRecordAudio = Build.VERSION.SDK_INT < 29 ||
            checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        stopping = false
        val notif = buildNotification(isVirtualDisplay = virtualDisplayMode)
        val fgsRes = FgsFallbackPolicy.executeStart(
            sdkInt = Build.VERSION.SDK_INT,
            virtualDisplayMode = virtualDisplayMode,
            hasRecordAudio = hasRecordAudio,
            dataSyncType = ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            mediaProjectionType = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION,
            microphoneType = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
        ) { fgsTypes ->
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIF_ID, notif, fgsTypes)
            } else {
                startForeground(NOTIF_ID, notif)
            }
        }
        if (!fgsRes.started) {
            foregroundStarted = false
            _statusText.value = "前台服务启动失败: ${fgsRes.errorMessage ?: "unknown"}"
            _isRunning.value = false
            stopSelf()
            return START_NOT_STICKY
        }
        foregroundStarted = true
        activeInstance = this

        if (stopRequested.get()) {
            stopCaptureAndForeground("投屏已停止")
            stopSelf()
            return START_NOT_STICKY
        }

        val maxLongSide = MirrorEncoderPolicy.clampMaxLongSide(
            intent.getIntExtra(EXTRA_MAX_LONG_SIDE, 1600),
        )
        val fps = MirrorEncoderPolicy.clampFps(intent.getIntExtra(EXTRA_FPS, 30))
        val bitrateKbps = MirrorEncoderPolicy.clampBitrateKbps(
            intent.getIntExtra(EXTRA_BITRATE_KBPS, 3000),
        )
        val allowControl = intent.getBooleanExtra(EXTRA_ALLOW_CONTROL, true)
        val pullSessionId = intent.getStringExtra(EXTRA_PULL_SESSION_ID) ?: ""
        val mutePhoneSpeaker = intent.getBooleanExtra(EXTRA_MUTE_PHONE_SPEAKER, true)
        val effectiveHasRecordAudio = fgsRes.effectiveHasRecordAudio

        // Tear down any previous capture WITHOUT dropping foreground state before getMediaProjection.
        teardownCapture("正在启动投屏...")
        val mySessionId = ++captureSessionId

        currentAllowControl = allowControl
        currentHasRecordAudio = effectiveHasRecordAudio
        currentMicFgsFallback = fgsRes.microphoneFallbackTriggered
        currentVirtualDisplay = virtualDisplayMode
        currentVirtualOrientation = virtualOrientation
        currentScreenOffOnMirror = screenOffOnMirror && !virtualDisplayMode

        if (fgsRes.microphoneFallbackTriggered) {
            Toast.makeText(
                applicationContext,
                "后台受限暂无法捕获手机音频，当前仅投屏画面",
                Toast.LENGTH_SHORT,
            ).show()
        }

        var proj: MediaProjection? = null
        if (!virtualDisplayMode) {
            val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
            val data = extractResultData(intent)
            if (resultCode != Activity.RESULT_OK || data == null) {
                stopCaptureAndForeground("缺少投屏授权")
                stopSelf()
                return START_NOT_STICKY
            }

            val mgr = getSystemService(MediaProjectionManager::class.java)
            proj = try {
                mgr?.getMediaProjection(resultCode, data)
            } catch (t: Throwable) {
                stopCaptureAndForeground("获取 MediaProjection 失败: ${t.message ?: "unknown"}")
                stopSelf()
                return START_NOT_STICKY
            }

            if (proj == null) {
                stopCaptureAndForeground("MediaProjection 不可用")
                stopSelf()
                return START_NOT_STICKY
            }
            projection = proj

            // Must register MediaProjection.Callback BEFORE createVirtualDisplay() (Android 14+ requirement).
            val cb = object : MediaProjection.Callback() {
                override fun onStop() {
                    mainHandler.post {
                        if (activeInstance !== this@ProjectionService || captureSessionId != mySessionId) {
                            return@post
                        }
                        stopCaptureAndForeground("系统已停止投屏")
                        stopSelf()
                    }
                }
            }
            projectionCallback = cb
            proj.registerCallback(cb, mainHandler)
        } else if (!ProEngineManager.isReady()) {
            stopCaptureAndForeground("Pro 引擎未连接，无法创建虚拟副屏")
            stopSelf()
            return START_NOT_STICKY
        }

        val (rawW, rawH, dpi) = currentDisplayMetrics()
        lastDispatchedRawSize = rawW to rawH
        val (encW, encH) = VideoCodecUtil.scaleToMaxSide(rawW, rawH, maxLongSide)

        val mirrorErr = NativeBridge.mirrorStart(encW, encH, allowControl, pullSessionId)
        if (mirrorErr.isNotEmpty()) {
            stopCaptureAndForeground("投屏通道启动失败: $mirrorErr")
            stopSelf()
            return START_NOT_STICKY
        }

        val enc = ScreenEncoder(
            appContext = applicationContext,
            projection = proj,
            initialWidth = rawW,
            initialHeight = rawH,
            initialDpi = dpi,
            maxLongSide = maxLongSide,
            fps = fps,
            bitrateKbps = bitrateKbps,
            allowControl = allowControl,
            virtualDisplayMode = virtualDisplayMode,
            virtualDisplayPackage = virtualDisplayPkg,
            onStopped = {
                mainHandler.post {
                    if (activeInstance !== this@ProjectionService || captureSessionId != mySessionId) {
                        return@post
                    }
                    val mirrorErrMsg = if (NativeBridge.mirrorState() == MirrorStateWatchdog.MIRROR_ERROR) {
                        NativeBridge.mirrorLastError().takeIf { it.isNotBlank() }
                    } else {
                        null
                    }
                    stopCaptureAndForeground(
                        if (mirrorErrMsg != null) "投屏已断开: $mirrorErrMsg" else "投屏已停止",
                    )
                    stopSelf()
                }
            },
            onStreamingStarted = {
                mainHandler.post {
                    if (activeInstance !== this@ProjectionService || captureSessionId != mySessionId) {
                        return@post
                    }
                    if (stopping || stopRequested.get() || !_isRunning.value) {
                        return@post
                    }
                    if (currentScreenOffOnMirror && ProEngineManager.isReady()) {
                        if (ProEngineManager.setScreenPowerOff(true)) {
                            val curW = encoder?.encodedWidth ?: 0
                            val curH = encoder?.encodedHeight ?: 0
                            if (curW > 0 && curH > 0) {
                                _statusText.value = buildRunningStatusText(curW, curH)
                            }
                        }
                    }
                }
            },
            onResolutionUpdated = { newW, newH ->
                mainHandler.post {
                    if (activeInstance !== this@ProjectionService || captureSessionId != mySessionId) {
                        return@post
                    }
                    if (_isRunning.value) {
                        _statusText.value = buildRunningStatusText(newW, newH)
                    }
                }
            },
            onAccessibilityRequired = {
                val now = android.os.SystemClock.uptimeMillis()
                if (now - lastA11yWarnAtMs >= 8_000L && !ProEngineManager.isReady()) {
                    lastA11yWarnAtMs = now
                    mainHandler.post {
                        if (activeInstance !== this@ProjectionService || captureSessionId != mySessionId) {
                            return@post
                        }
                        _statusText.value = "投屏中 · ⚠️ 未开启无障碍，电脑点击/按键无法生效"
                        Toast.makeText(
                            applicationContext,
                            "请先在 Tetherly 中开启「无障碍服务」或启动 Shizuku Pro 引擎",
                            Toast.LENGTH_SHORT,
                        ).show()
                    }
                }
            },
        )
        encoder = enc
        try {
            enc.start()
        } catch (t: Throwable) {
            stopCaptureAndForeground("编码器启动失败: ${t.message ?: "unknown"}")
            stopSelf()
            return START_NOT_STICKY
        }

        audioForwardingActive = false
        if (!virtualDisplayMode && proj != null && Build.VERSION.SDK_INT >= 29 && effectiveHasRecordAudio) {
            val cap = MirrorAudioCapture(proj, hasRecordAudioPermission = true)
            if (cap.start()) {
                audioCapture = cap
                audioForwardingActive = true
                if (mutePhoneSpeaker) {
                    mutePhoneSpeakerForMirror()
                }
            }
        }

        if (!virtualDisplayMode) {
            registerScreenOnReceiver()
        }
        registerDisplayOrientationListener()
        acquireWakeLock()
        _isRunning.value = true
        _statusText.value = buildRunningStatusText(enc.encodedWidth, enc.encodedHeight)
        return START_NOT_STICKY
    }

    private fun buildRunningStatusText(encW: Int, encH: Int): String {
        val parts = ArrayList<String>(4)
        val prefix = when {
            currentVirtualDisplay -> "独立虚拟副屏 (${encW}x${encH})"
            ProEngineManager.state.value.screenPowerOff -> "熄屏投屏中 (${encW}x${encH})"
            else -> "投屏中 (${encW}x${encH})"
        }
        parts.add(prefix)
        when {
            audioForwardingActive && mutedPhoneSpeakerByUs -> parts.add("电脑播放音频")
            audioForwardingActive -> parts.add("同步音频")
            !currentVirtualDisplay && currentMicFgsFallback ->
                parts.add("⚠️ 后台受限，暂未转发音频")
            !currentVirtualDisplay && Build.VERSION.SDK_INT >= 29 && !currentHasRecordAudio ->
                parts.add("⚠️ 未授权音频权限")
        }
        if (currentAllowControl && !ProEngineManager.isReady() && !TetherlyInputService.isRunning.value) {
            parts.add("⚠️ 需开启无障碍或 Pro 引擎")
        } else if (currentAllowControl && ProEngineManager.isReady()) {
            parts.add("Pro 输入引擎")
        }
        return parts.joinToString(" · ")
    }

    private fun mutePhoneSpeakerForMirror() {
        val am = getSystemService(AudioManager::class.java) ?: return
        try {
            val curVol = am.getStreamVolume(AudioManager.STREAM_MUSIC)
            val alreadyMuted = if (Build.VERSION.SDK_INT >= 23) {
                am.isStreamMute(AudioManager.STREAM_MUSIC) || curVol == 0
            } else {
                curVol == 0
            }
            if (!SpeakerMutePolicy.shouldMutePhoneSpeaker(true, audioForwardingActive, alreadyMuted)) {
                return
            }
            savedMusicVolume = curVol
            if (Build.VERSION.SDK_INT >= 23) {
                am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_MUTE, 0)
            }
            val stillAudible = am.getStreamVolume(AudioManager.STREAM_MUSIC) > 0 &&
                !(Build.VERSION.SDK_INT >= 23 && am.isStreamMute(AudioManager.STREAM_MUSIC))
            if (stillAudible) {
                am.setStreamVolume(AudioManager.STREAM_MUSIC, 0, 0)
            }
            mutedPhoneSpeakerByUs = true
        } catch (_: Throwable) {
        }
    }

    private fun restorePhoneSpeakerIfMuted() {
        val wasMutedByUs = mutedPhoneSpeakerByUs
        val prevVol = savedMusicVolume
        mutedPhoneSpeakerByUs = false
        savedMusicVolume = -1
        audioForwardingActive = false
        if (!wasMutedByUs) return
        val am = getSystemService(AudioManager::class.java) ?: return
        try {
            if (Build.VERSION.SDK_INT >= 23) {
                am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_UNMUTE, 0)
            }
            val nowVol = am.getStreamVolume(AudioManager.STREAM_MUSIC)
            if (SpeakerMutePolicy.shouldRestoreVolume(true, prevVol, nowVol)) {
                am.setStreamVolume(AudioManager.STREAM_MUSIC, prevVol, 0)
            }
        } catch (_: Throwable) {
        }
    }

    private fun acquireWakeLock() {
        try {
            if (wakeLock?.isHeld == true) return
            val pm = getSystemService(PowerManager::class.java) ?: return
            val wl = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Tetherly:ProjectionWakeLock").apply {
                setReferenceCounted(false)
                acquire(WAKE_LOCK_TIMEOUT_MS)
            }
            wakeLock = wl
        } catch (_: Throwable) {
        }
    }

    private fun releaseWakeLock() {
        val wl = wakeLock
        wakeLock = null
        if (wl != null) {
            try {
                if (wl.isHeld) wl.release()
            } catch (_: Throwable) {
            }
        }
    }

    override fun onTimeout(startId: Int) {
        handleTimeout(startId)
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        handleTimeout(startId)
    }

    private fun handleTimeout(startId: Int) {
        stopping = true
        stopCaptureAndForeground("投屏超时已停止")
        stopSelf(startId)
    }

    override fun onDestroy() {
        stopping = true
        stopCaptureAndForeground("投屏已停止")
        super.onDestroy()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (currentVirtualDisplay && currentVirtualOrientation != Prefs.DEFAULT_ORIENTATION) return
        scheduleDebouncedOrientationUpdate()
    }

    private fun scheduleDebouncedOrientationUpdate() {
        mainHandler.removeCallbacks(debouncedRotateRunnable)
        mainHandler.postDelayed(debouncedRotateRunnable, 180L)
    }

    private fun registerScreenOnReceiver() {
        if (screenOnReceiver != null) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                if (intent?.action != Intent.ACTION_SCREEN_ON) return
                if (activeInstance !== this@ProjectionService || stopping || !_isRunning.value) {
                    return
                }
                if (ProEngineManager.state.value.screenPowerOff) {
                    ProEngineManager.resyncScreenPowerOffFalse()
                    val encW = encoder?.encodedWidth ?: 0
                    val encH = encoder?.encodedHeight ?: 0
                    if (encW > 0 && encH > 0) {
                        _statusText.value = buildRunningStatusText(encW, encH)
                    }
                }
            }
        }
        screenOnReceiver = receiver
        try {
            ContextCompat.registerReceiver(
                this,
                receiver,
                IntentFilter(Intent.ACTION_SCREEN_ON),
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
        } catch (_: Throwable) {
            screenOnReceiver = null
        }
    }

    private fun unregisterScreenOnReceiver() {
        val receiver = screenOnReceiver ?: return
        screenOnReceiver = null
        try {
            unregisterReceiver(receiver)
        } catch (_: Throwable) {
        }
    }

    private fun updateVirtualOrientation(orientation: String) {
        if (stopping || stopRequested.get() || !_isRunning.value || !currentVirtualDisplay) {
            return
        }
        currentVirtualOrientation = Prefs.normalizeVirtualOrientation(orientation)
        val (w, h, dpi) = currentDisplayMetrics()
        val sz = w to h
        if (lastDispatchedRawSize != sz) {
            lastDispatchedRawSize = sz
            encoder?.updateResolution(w, h, dpi)
        }
    }

    private fun registerDisplayOrientationListener() {
        val dm = getSystemService(DisplayManager::class.java) ?: return
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) {
                if (displayId != Display.DEFAULT_DISPLAY) return
                scheduleDebouncedOrientationUpdate()
            }
        }
        displayListener = listener
        dm.registerDisplayListener(listener, mainHandler)
    }

    private fun ensureMinimalForegroundForStop() {
        val notif = buildNotification(isVirtualDisplay = true)
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIF_ID, notif)
            }
            foregroundStarted = true
        } catch (_: Throwable) {
        }
    }

    private fun performToggleScreenOff() {
        if (stopping || stopRequested.get() || !foregroundStarted || !_isRunning.value || currentVirtualDisplay) {
            return
        }
        if (!ProEngineManager.isReady()) return
        val nextOff = !ProEngineManager.state.value.screenPowerOff
        if (ProEngineManager.setScreenPowerOff(nextOff)) {
            val encW = encoder?.encodedWidth ?: 0
            val encH = encoder?.encodedHeight ?: 0
            if (encW > 0 && encH > 0) {
                _statusText.value = buildRunningStatusText(encW, encH)
            }
        }
    }

    private fun applyLiveEncoderUpdate(
        rawBitrateKbps: Int?,
        rawFps: Int?,
        rawMaxLongSide: Int?,
    ) {
        if (stopping || stopRequested.get() || !_isRunning.value) return
        val enc = encoder ?: return
        val sanitized = MirrorEncoderPolicy.sanitizeUpdate(
            bitrateKbps = rawBitrateKbps,
            fps = rawFps,
            maxLongSide = rawMaxLongSide,
        )
        if (!sanitized.hasAnyChange) return
        enc.applyDirective(
            EncoderDirective(
                requestIdr = false,
                bitrateKbps = sanitized.bitrateKbps,
                fps = sanitized.fps,
                scalePct = null,
                stop = false,
            ),
            newMaxLongSide = sanitized.maxLongSide,
        )
    }

    private fun stopCaptureAndForeground(status: String) {
        if (activeInstance !== this && !foregroundStarted && encoder == null && projection == null) {
            return
        }
        stopping = true
        teardownCapture(status)
        foregroundStarted = false
        if (activeInstance === this) {
            activeInstance = null
        }
        try {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } catch (_: Throwable) {
        }
    }

    private fun teardownCapture(status: String) {
        captureSessionId++
        if (ProEngineManager.state.value.screenPowerOff) {
            ProEngineManager.setScreenPowerOff(false)
            if (ProEngineManager.state.value.screenPowerOff) {
                ProEngineManager.resyncScreenPowerOffFalse()
            }
        }
        currentScreenOffOnMirror = false
        currentMicFgsFallback = false
        unregisterScreenOnReceiver()
        restorePhoneSpeakerIfMuted()
        mainHandler.removeCallbacks(debouncedRotateRunnable)
        lastDispatchedRawSize = null
        releaseWakeLock()
        val dm = getSystemService(DisplayManager::class.java)
        displayListener?.let { l ->
            try {
                dm?.unregisterDisplayListener(l)
            } catch (_: Throwable) {
            }
        }
        displayListener = null

        try {
            audioCapture?.stop()
        } catch (_: Throwable) {
        }
        audioCapture = null

        try {
            encoder?.stop()
        } catch (_: Throwable) {
        }
        encoder = null

        NativeBridge.mirrorStop()

        val cb = projectionCallback
        val proj = projection
        projectionCallback = null
        projection = null
        if (proj != null) {
            if (cb != null) {
                try {
                    proj.unregisterCallback(cb)
                } catch (_: Throwable) {
                }
            }
            try {
                proj.stop()
            } catch (_: Throwable) {
            }
        }

        _isRunning.value = false
        _statusText.value = status
    }

    private fun buildNotification(isVirtualDisplay: Boolean = false): Notification {
        val nm = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= 26) {
            nm?.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    "Tetherly 屏幕投屏",
                    NotificationManager.IMPORTANCE_LOW,
                ),
            )
        }
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, ProjectionService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setContentTitle(if (isVirtualDisplay) "Tetherly 独立虚拟副屏" else "Tetherly 投屏进行中")
            .setContentText(if (isVirtualDisplay) "独立副屏正在运行中" else "正在向桌面实时投影屏幕")
            .setContentIntent(openIntent)
            .addAction(android.R.drawable.ic_media_pause, "停止投屏", stopIntent)
            .setOngoing(true)
        if (ProEngineManager.isReady() && !isVirtualDisplay) {
            val toggleScreenIntent = PendingIntent.getService(
                this,
                2,
                Intent(this, ProjectionService::class.java).setAction(ACTION_TOGGLE_SCREEN_OFF),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            builder.addAction(android.R.drawable.ic_lock_idle_lock, "熄屏/亮屏", toggleScreenIntent)
        }
        return builder.build()
    }

    private fun extractResultData(intent: Intent): Intent? {
        return if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(EXTRA_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(EXTRA_DATA)
        }
    }

    private fun currentDisplayMetrics(): Triple<Int, Int, Int> {
        val dm = getSystemService(DisplayManager::class.java)
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val dpi = resources.configuration.densityDpi.coerceAtLeast(120)
        val wm = getSystemService(WindowManager::class.java)

        var logicalW = 0
        var logicalH = 0
        if (Build.VERSION.SDK_INT >= 30 && wm != null) {
            try {
                val b = wm.maximumWindowMetrics.bounds
                logicalW = b.width()
                logicalH = b.height()
            } catch (_: Throwable) {
            }
        }
        if (logicalW < DisplayMetricsPolicy.MIN_VALID_DIM || logicalH < DisplayMetricsPolicy.MIN_VALID_DIM) {
            val targetDisplay = display ?: @Suppress("DEPRECATION") wm?.defaultDisplay
            if (targetDisplay != null) {
                try {
                    val metrics = DisplayMetrics()
                    @Suppress("DEPRECATION")
                    targetDisplay.getRealMetrics(metrics)
                    logicalW = metrics.widthPixels
                    logicalH = metrics.heightPixels
                } catch (_: Throwable) {
                }
            }
        }

        val mode = display?.mode
        val physW = mode?.physicalWidth ?: 0
        val physH = mode?.physicalHeight ?: 0
        val rot = display?.rotation ?: Surface.ROTATION_0
        val resolved = DisplayMetricsPolicy.resolveLogicalDimensions(
            logicalWidth = logicalW,
            logicalHeight = logicalH,
            physicalWidth = physW,
            physicalHeight = physH,
            rotation = rot,
            dpi = dpi,
        )
        val (finalW, finalH) = if (currentVirtualDisplay) {
            DisplayMetricsPolicy.applyOrientationOverride(
                resolved.width,
                resolved.height,
                currentVirtualOrientation,
            )
        } else {
            resolved.width to resolved.height
        }
        return Triple(finalW, finalH, resolved.dpi)
    }

    companion object {
        private const val TAG = "TetherlyProjection"
        private const val CHANNEL_ID = "tetherly_projection"
        private const val NOTIF_ID = 2
        private const val ACTION_STOP = "app.tetherly.ACTION_STOP_PROJECTION"
        private const val ACTION_TOGGLE_SCREEN_OFF = "app.tetherly.ACTION_TOGGLE_SCREEN_OFF"
        const val ACTION_UPDATE_ENCODER = "app.tetherly.ACTION_UPDATE_ENCODER"
        private const val WAKE_LOCK_TIMEOUT_MS = 4 * 60 * 60 * 1000L

        private const val EXTRA_RESULT_CODE = "result_code"
        private const val EXTRA_DATA = "result_data"
        const val EXTRA_MAX_LONG_SIDE = "max_long_side"
        const val EXTRA_FPS = "fps"
        const val EXTRA_BITRATE_KBPS = "bitrate_kbps"
        private const val EXTRA_ALLOW_CONTROL = "allow_control"
        private const val EXTRA_PULL_SESSION_ID = "pull_session_id"
        private const val EXTRA_MUTE_PHONE_SPEAKER = "mute_phone_speaker"
        private const val EXTRA_VIRTUAL_DISPLAY = "pro_virtual_display"
        private const val EXTRA_VIRTUAL_PACKAGE = "pro_virtual_package"
        private const val EXTRA_VIRTUAL_ORIENTATION = "pro_virtual_orientation"
        private const val EXTRA_SCREEN_OFF = "pro_screen_off"

        private val _isRunning = MutableStateFlow(false)
        val isRunning: StateFlow<Boolean> = _isRunning.asStateFlow()

        private val _statusText = MutableStateFlow("未投屏")
        val statusText: StateFlow<String> = _statusText.asStateFlow()

        @Volatile
        private var activeInstance: ProjectionService? = null

        private val stopRequested = AtomicBoolean(false)

        fun start(
            ctx: Context,
            resultCode: Int,
            data: Intent,
            maxLongSide: Int = 1600,
            fps: Int = 30,
            bitrateKbps: Int = 3000,
            allowControl: Boolean = true,
            pullSessionId: String = "",
            mutePhoneSpeaker: Boolean = true,
            screenOffOnMirror: Boolean = false,
        ): Boolean {
            if (!FgsStartGuardPolicy.canStartForegroundService(
                    sdkInt = Build.VERSION.SDK_INT,
                    isUiForeground = ForegroundKeep.isUiForeground(),
                    isServiceAlreadyRunning = _isRunning.value,
                    hasMediaProjectionConsent = resultCode == Activity.RESULT_OK,
                )
            ) {
                Log.w(TAG, "Refusing background ProjectionService.start() without eligible foreground state")
                _isRunning.value = false
                _statusText.value = "前台服务启动受限，请回到应用前台重试"
                return false
            }
            stopRequested.set(false)
            val intent = Intent(ctx, ProjectionService::class.java).apply {
                putExtra(EXTRA_RESULT_CODE, resultCode)
                putExtra(EXTRA_DATA, data)
                putExtra(EXTRA_MAX_LONG_SIDE, maxLongSide)
                putExtra(EXTRA_FPS, fps)
                putExtra(EXTRA_BITRATE_KBPS, bitrateKbps)
                putExtra(EXTRA_ALLOW_CONTROL, allowControl)
                putExtra(EXTRA_PULL_SESSION_ID, pullSessionId)
                putExtra(EXTRA_MUTE_PHONE_SPEAKER, mutePhoneSpeaker)
                putExtra(EXTRA_VIRTUAL_DISPLAY, false)
                putExtra(EXTRA_SCREEN_OFF, screenOffOnMirror)
            }
            return try {
                if (Build.VERSION.SDK_INT >= 26) {
                    ctx.startForegroundService(intent)
                } else {
                    ctx.startService(intent)
                }
                true
            } catch (t: Throwable) {
                Log.w(TAG, "ProjectionService.start() failed: ${t.javaClass.simpleName}: ${t.message}")
                _isRunning.value = false
                _statusText.value = "前台服务启动失败: ${t.message ?: t.javaClass.simpleName}"
                false
            }
        }

        fun startVirtualDisplay(
            ctx: Context,
            maxLongSide: Int = 1600,
            fps: Int = 30,
            bitrateKbps: Int = 3000,
            allowControl: Boolean = true,
            pullSessionId: String = "",
            launchPackage: String = "",
            orientation: String = Prefs.DEFAULT_ORIENTATION,
        ): Boolean {
            if (!FgsStartGuardPolicy.canStartForegroundService(
                    sdkInt = Build.VERSION.SDK_INT,
                    isUiForeground = ForegroundKeep.isUiForeground(),
                    isServiceAlreadyRunning = _isRunning.value,
                    hasMediaProjectionConsent = false,
                )
            ) {
                Log.w(TAG, "Refusing background ProjectionService.startVirtualDisplay() while UI is not foreground")
                _isRunning.value = false
                _statusText.value = "后台受限，请回到应用前台再启动虚拟副屏"
                return false
            }
            stopRequested.set(false)
            val intent = Intent(ctx, ProjectionService::class.java).apply {
                putExtra(EXTRA_MAX_LONG_SIDE, maxLongSide)
                putExtra(EXTRA_FPS, fps)
                putExtra(EXTRA_BITRATE_KBPS, bitrateKbps)
                putExtra(EXTRA_ALLOW_CONTROL, allowControl)
                putExtra(EXTRA_PULL_SESSION_ID, pullSessionId)
                putExtra(EXTRA_VIRTUAL_DISPLAY, true)
                putExtra(EXTRA_VIRTUAL_PACKAGE, launchPackage)
                putExtra(EXTRA_VIRTUAL_ORIENTATION, Prefs.normalizeVirtualOrientation(orientation))
            }
            return try {
                if (Build.VERSION.SDK_INT >= 26) {
                    ctx.startForegroundService(intent)
                } else {
                    ctx.startService(intent)
                }
                true
            } catch (t: Throwable) {
                Log.w(TAG, "ProjectionService.startVirtualDisplay() failed: ${t.javaClass.simpleName}: ${t.message}")
                _isRunning.value = false
                _statusText.value = "前台服务启动失败: ${t.message ?: t.javaClass.simpleName}"
                false
            }
        }

        fun setVirtualDisplayOrientation(orientation: String) {
            if (!_isRunning.value || stopRequested.get()) return
            val svc = activeInstance ?: return
            svc.mainHandler.post { svc.updateVirtualOrientation(orientation) }
        }

        fun toggleScreenOff(ctx: Context) {
            if (!_isRunning.value || stopRequested.get()) return
            val svc = activeInstance ?: return
            svc.mainHandler.post { svc.performToggleScreenOff() }
        }

        fun updateEncoder(
            ctx: Context,
            bitrateKbps: Int? = null,
            fps: Int? = null,
            maxLongSide: Int? = null,
        ) {
            if (!_isRunning.value || stopRequested.get()) return
            val sanitized = MirrorEncoderPolicy.sanitizeUpdate(
                bitrateKbps = bitrateKbps,
                fps = fps,
                maxLongSide = maxLongSide,
            )
            if (!sanitized.hasAnyChange) return
            val intent = Intent(ctx, ProjectionService::class.java).apply {
                action = ACTION_UPDATE_ENCODER
                sanitized.bitrateKbps?.let { putExtra(EXTRA_BITRATE_KBPS, it) }
                sanitized.fps?.let { putExtra(EXTRA_FPS, it) }
                sanitized.maxLongSide?.let { putExtra(EXTRA_MAX_LONG_SIDE, it) }
            }
            try {
                ctx.startService(intent)
            } catch (_: Throwable) {
                activeInstance?.let { svc ->
                    svc.mainHandler.post {
                        svc.applyLiveEncoderUpdate(
                            sanitized.bitrateKbps,
                            sanitized.fps,
                            sanitized.maxLongSide,
                        )
                    }
                }
            }
        }

        fun stop(ctx: Context) {
            stopRequested.set(true)
            ctx.stopService(Intent(ctx, ProjectionService::class.java))
        }
    }
}
