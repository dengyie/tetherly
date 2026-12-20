package app.tetherly.pro

import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Binder
import android.os.DeadObjectException
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import app.tetherly.AndroidProHelper
import app.tetherly.BuildConfig
import app.tetherly.RemoteInputCmd
import app.tetherly.ReverseGesturePlanner
import app.tetherly.TetherlyApp
import app.tetherly.TetherlyInputService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import rikka.shizuku.Shizuku
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

data class ProEngineState(
    val shizukuRunning: Boolean = false,
    val shizukuGranted: Boolean = false,
    val serviceBound: Boolean = false,
    val screenPowerOff: Boolean = false,
    val virtualDisplayId: Int = Display.INVALID_DISPLAY,
    val lastMessage: String = "",
)

/**
 * Manages the lifecycle of Shizuku permission + privileged `TetherlyProService`
 * UserService binding, and dispatches `RemoteInputCmd` events to `InputManager`
 * (or Accessibility IME for non-ASCII CJK text).
 */
object ProEngineManager {
    private const val TAG = "ProEngineManager"
    private const val REQ_CODE_SHIZUKU = 9104
    private const val CLIP_ECHO_SUPPRESS_WINDOW_MS = 3_000L

    private val _state = MutableStateFlow(ProEngineState())
    val state: StateFlow<ProEngineState> = _state.asStateFlow()

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var initialized: Boolean = false

    @Volatile
    private var bindingInProgress: Boolean = false

    private var serviceConnectGen: Long = 0L

    private val mainHandler: Handler by lazy { Handler(Looper.getMainLooper()) }
    private val ioScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val clipboardThread: HandlerThread by lazy {
        HandlerThread("TetherlyProClipboard").apply {
            isDaemon = true
            start()
        }
    }
    private val clipboardHandler: Handler? by lazy {
        try {
            clipboardThread.looper?.let { Handler(it) }
        } catch (_: Throwable) {
            null
        }
    }
    private val coordinator = ProSessionCoordinator(ioScope = ioScope)
    private val clientDeathToken: IBinder = Binder()
    private val pasteExecutor = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "TetherlyProPaste").apply { isDaemon = true }
    }
    private val clipEchoLock = Any()
    private var hasInjectedClip: Boolean = false
    private var lastInjectedClipText: String = ""
    private var lastInjectedClipAtMs: Long = 0L

    private var activeUserServiceArgs: Shizuku.UserServiceArgs? = null

    private val binderReceivedListener = Shizuku.OnBinderReceivedListener {
        refreshStatus()
        if (hasShizukuPermission()) {
            ensureServiceBound()
        }
    }

    private val binderDeadListener = Shizuku.OnBinderDeadListener {
        clearBoundState("Shizuku 服务已断开")
    }

    private val permissionResultListener =
        Shizuku.OnRequestPermissionResultListener { requestCode, grantResult ->
            if (requestCode == REQ_CODE_SHIZUKU) {
                val granted = grantResult == PackageManager.PERMISSION_GRANTED
                refreshStatus(if (granted) "已授予 Shizuku 权限" else "用户拒绝了 Shizuku 权限")
                if (granted) {
                    ensureServiceBound()
                }
            }
        }

    private val serviceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
            val iface = ITetherlyProService.Stub.asInterface(binder)
            val connectGen: Long
            synchronized(this@ProEngineManager) {
                bindingInProgress = false
                if (iface == null) {
                    clearBoundState("Pro 服务接口绑定为空")
                    return
                }
                connectGen = ++serviceConnectGen
            }
            val ctx = appContext
            val pingCheck = ProEngineStatusPolicy.verifyPing(iface)
            if (!pingCheck.ok) {
                val argsToUnbind = synchronized(this@ProEngineManager) {
                    if (connectGen != serviceConnectGen) {
                        null
                    } else {
                        clearBoundState("Pro 引擎握手失败: ${pingCheck.detail}")
                        activeUserServiceArgs
                    }
                }
                if (argsToUnbind != null) {
                    try {
                        Shizuku.unbindUserService(argsToUnbind, this, true)
                    } catch (_: Throwable) {
                    }
                }
                return
            }
            val pingRes = pingCheck.detail
            synchronized(this@ProEngineManager) {
                if (connectGen != serviceConnectGen) {
                    return
                }
                val binderAlive = try {
                    iface.asBinder().isBinderAlive
                } catch (_: Throwable) {
                    false
                }
                if (!binderAlive) {
                    clearBoundState("Pro 服务已断开")
                    return
                }
                coordinator.onConnected(iface)
                _state.update {
                    it.copy(
                        shizukuRunning = true,
                        shizukuGranted = true,
                        serviceBound = true,
                        lastMessage = "Pro 引擎已连接 ($pingRes)",
                    )
                }
            }
            if (ctx != null) {
                val pkg = ctx.packageName
                ioScope.launch {
                    try {
                        if (coordinator.currentService() === iface && coordinator.isReady()) {
                            iface.registerClient(clientDeathToken)
                        }
                    } catch (t: Throwable) {
                        Log.w(TAG, "registerClient failed: ${t.message}")
                    }
                    try {
                        if (coordinator.currentService() === iface && coordinator.isReady()) {
                            iface.grantProjectMedia(pkg)
                        }
                    } catch (_: Throwable) {
                    }
                }
            } else {
                ioScope.launch {
                    try {
                        if (coordinator.currentService() === iface && coordinator.isReady()) {
                            iface.registerClient(clientDeathToken)
                        }
                    } catch (t: Throwable) {
                        Log.w(TAG, "registerClient failed: ${t.message}")
                    }
                }
            }
            Log.i(TAG, "Connected TetherlyProService: $pingRes")
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            clearBoundState("Pro 服务已断开")
        }
    }

    fun init(context: Context) {
        appContext = context.applicationContext
        if (initialized) {
            refreshStatus()
            return
        }
        initialized = true
        try {
            Shizuku.addBinderReceivedListenerSticky(binderReceivedListener)
            Shizuku.addBinderDeadListener(binderDeadListener)
            Shizuku.addRequestPermissionResultListener(permissionResultListener)
        } catch (t: Throwable) {
            Log.w(TAG, "init Shizuku listeners failed: ${t.message}")
        }
        refreshStatus()
    }

    @Synchronized
    fun refreshStatus(note: String? = null) {
        val running = isBinderAlive()
        val granted = running && hasShizukuPermission()
        val bound = running && coordinator.isReady()
        if (!bound && coordinator.hasService()) {
            clearBoundState(note ?: "Pro 服务已断开")
            return
        }
        _state.update {
            it.copy(
                shizukuRunning = running,
                shizukuGranted = granted,
                serviceBound = bound,
                screenPowerOff = if (bound) it.screenPowerOff else false,
                virtualDisplayId = if (bound) it.virtualDisplayId else Display.INVALID_DISPLAY,
                lastMessage = note ?: it.lastMessage,
            )
        }
    }

    fun isReady(): Boolean = coordinator.isReady()

    fun requestPermissionAndBind(): Boolean {
        val running = isBinderAlive()
        if (!running) {
            val installed = appContext?.let { AndroidProHelper.isShizukuInstalled(it) } ?: false
            refreshStatus(ProEngineStatusPolicy.shizukuUnavailableMessage(installed))
            return false
        }
        return if (hasShizukuPermission()) {
            ensureServiceBound()
            true
        } else {
            try {
                Shizuku.requestPermission(REQ_CODE_SHIZUKU)
                true
            } catch (t: Throwable) {
                refreshStatus("请求 Shizuku 权限失败: ${t.message ?: "unknown"}")
                false
            }
        }
    }

    @Synchronized
    fun ensureServiceBound() {
        val ctx = appContext ?: return
        if (isReady() || bindingInProgress) return
        if (!isBinderAlive() || !hasShizukuPermission()) return
        val version = try {
            Shizuku.getVersion()
        } catch (_: Throwable) {
            -1
        }
        if (version < 10) {
            refreshStatus("需要 Shizuku v10+（当前版本: $version）")
            return
        }
        val args = Shizuku.UserServiceArgs(
            ComponentName(ctx.packageName, TetherlyProService::class.java.name),
        )
            .daemon(false)
            .processNameSuffix("tetherly_pro")
            .debuggable(false)
            .version(BuildConfig.VERSION_CODE)
        activeUserServiceArgs = args
        bindingInProgress = true
        try {
            Shizuku.bindUserService(args, serviceConnection)
        } catch (t: Throwable) {
            bindingInProgress = false
            refreshStatus("绑定 Pro 服务失败: ${t.message ?: "unknown"}")
        }
    }

    @Synchronized
    fun unbindService() {
        val args = activeUserServiceArgs
        activeUserServiceArgs = null
        if (args != null) {
            try {
                Shizuku.unbindUserService(args, serviceConnection, true)
            } catch (_: Throwable) {
            }
        }
        clearBoundState("Pro 引擎已断开")
    }

    fun restartService(): Boolean {
        unbindService()
        val running = isBinderAlive()
        if (!running) {
            val installed = appContext?.let { AndroidProHelper.isShizukuInstalled(it) } ?: false
            refreshStatus(ProEngineStatusPolicy.shizukuUnavailableMessage(installed))
            return false
        }
        if (!hasShizukuPermission()) {
            return requestPermissionAndBind()
        }
        refreshStatus("正在重启 Pro 引擎...")
        mainHandler.postDelayed({
            ensureServiceBound()
        }, 200L)
        return true
    }

    fun grantProjectMedia(): Boolean {
        val ctx = appContext ?: return false
        val svc = coordinator.currentService() ?: return false
        return try {
            val ok = svc.grantProjectMedia(ctx.packageName)
            refreshStatus(if (ok) "已通过 Shizuku 授予 PROJECT_MEDIA" else "授予 PROJECT_MEDIA 失败")
            ok
        } catch (_: Throwable) {
            false
        }
    }

    fun setScreenPowerOff(off: Boolean): Boolean {
        val svc = coordinator.currentService() ?: return false
        return try {
            val ok = svc.setScreenPowerOff(off)
            if (ok) {
                _state.update {
                    it.copy(
                        screenPowerOff = off,
                        lastMessage = if (off) "已开启熄屏挂机" else "已恢复屏幕点亮",
                    )
                }
            }
            ok
        } catch (_: Throwable) {
            false
        }
    }

    fun resyncScreenPowerOffFalse() {
        _state.update {
            it.copy(
                screenPowerOff = false,
                lastMessage = "已恢复屏幕点亮",
            )
        }
        val svc = coordinator.currentService() ?: return
        ioScope.launch {
            try {
                svc.setScreenPowerOff(false)
            } catch (_: Throwable) {
            }
        }
    }

    fun launchAppOnVirtualDisplay(packageName: String): Boolean {
        val cleanPkg = packageName.trim()
        val ok = coordinator.launchAppOnActiveVirtualDisplay(cleanPkg)
        if (ok) {
            val label = cleanPkg.ifEmpty { "系统设置" }
            _state.update { it.copy(lastMessage = "已在虚拟副屏启动 $label") }
        }
        return ok
    }

    fun createVirtualDisplay(
        name: String,
        width: Int,
        height: Int,
        dpi: Int,
        surface: Surface,
        launchPackage: String = "",
    ): Int {
        return try {
            val id = coordinator.createVirtualDisplay(name, width, height, dpi, surface, launchPackage)
            if (id > 0) {
                _state.update { it.copy(virtualDisplayId = id) }
            }
            id
        } catch (t: Throwable) {
            Log.w(TAG, "createVirtualDisplay failed: ${t.message}")
            Display.INVALID_DISPLAY
        }
    }

    fun resizeVirtualDisplay(width: Int, height: Int, dpi: Int): Boolean {
        val svc = coordinator.currentService() ?: return false
        return try {
            svc.resizeVirtualDisplay(width, height, dpi)
        } catch (_: Throwable) {
            false
        }
    }

    fun setVirtualDisplaySurface(surface: Surface?): Boolean {
        val svc = coordinator.currentService() ?: return false
        return try {
            svc.setVirtualDisplaySurface(surface)
        } catch (_: Throwable) {
            false
        }
    }

    fun releaseHeldInputs(displayId: Int? = null): Boolean =
        coordinator.releaseHeldInputs(displayId)

    fun releaseVirtualDisplay() {
        _state.update { it.copy(virtualDisplayId = Display.INVALID_DISPLAY) }
        coordinator.releaseVirtualDisplay()
    }

    /**
     * Dispatches incoming `RemoteInputCmd` events via `ITetherlyProService` when bound.
     * Returns `true` if handled via Pro engine, or `false` if Pro service is unavailable.
     */
    fun dispatchInputs(
        events: List<RemoteInputCmd>,
        displayId: Int,
        screenWidth: Int,
        screenHeight: Int,
    ): Boolean {
        return coordinator.dispatchInputs(
            ctx = appContext,
            events = events,
            displayId = displayId,
            screenWidth = screenWidth,
            screenHeight = screenHeight,
            onScreenOffChanged = { off ->
                _state.update { it.copy(screenPowerOff = off) }
            },
            onBinderDead = {
                onCoordinatorBinderDead("Pro 服务已断开")
            },
        )
    }

    private fun isBinderAlive(): Boolean = try {
        Shizuku.pingBinder()
    } catch (_: Throwable) {
        false
    }

    private fun hasShizukuPermission(): Boolean = try {
        !Shizuku.isPreV11() && Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED
    } catch (_: Throwable) {
        false
    }

    @Synchronized
    private fun onCoordinatorBinderDead(message: String) {
        // If a newer connection already bound while dispatchInputs released its lock, preserve it.
        if (coordinator.hasService()) return
        val running = isBinderAlive()
        val granted = running && hasShizukuPermission()
        _state.update {
            it.copy(
                shizukuRunning = running,
                shizukuGranted = granted,
                serviceBound = false,
                screenPowerOff = false,
                virtualDisplayId = Display.INVALID_DISPLAY,
                lastMessage = message,
            )
        }
    }

    @Synchronized
    private fun clearBoundState(message: String) {
        serviceConnectGen++
        bindingInProgress = false
        coordinator.clearBoundState()
        val running = isBinderAlive()
        val granted = running && hasShizukuPermission()
        _state.update {
            it.copy(
                shizukuRunning = running,
                shizukuGranted = granted,
                serviceBound = false,
                screenPowerOff = false,
                virtualDisplayId = Display.INVALID_DISPLAY,
                lastMessage = message,
            )
        }
    }

    internal fun markInjectedClipboardText(text: String, nowMs: Long = SystemClock.uptimeMillis()) {
        if (text.isEmpty()) return
        synchronized(clipEchoLock) {
            hasInjectedClip = true
            lastInjectedClipText = text
            lastInjectedClipAtMs = nowMs
        }
    }

    fun shouldSuppressClipboardEcho(text: String, nowMs: Long = SystemClock.uptimeMillis()): Boolean {
        if (text.isEmpty()) return false
        synchronized(clipEchoLock) {
            return hasInjectedClip &&
                text == lastInjectedClipText &&
                (nowMs - lastInjectedClipAtMs) <= CLIP_ECHO_SUPPRESS_WINDOW_MS
        }
    }

    internal fun pasteTextViaClipboard(
        ctx: Context?,
        svc: ITetherlyProService,
        displayId: Int,
        text: String,
    ) {
        val appCtx = ctx?.applicationContext ?: ctx
        if (text.isEmpty()) return
        val task = Callable {
            performSerializedClipboardPaste(appCtx, svc, displayId, text)
        }
        val mainLooper = try {
            Looper.getMainLooper()
        } catch (_: Throwable) {
            null
        }
        if (mainLooper != null && Looper.myLooper() == mainLooper) {
            pasteExecutor.execute {
                try {
                    task.call()
                } catch (_: Throwable) {
                }
            }
            return
        }
        val future = pasteExecutor.submit(task)
        try {
            future.get(1_500L, TimeUnit.MILLISECONDS)
        } catch (e: ExecutionException) {
            val cause = e.cause
            if (cause != null) throw cause
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        } catch (_: TimeoutException) {
            Log.w(TAG, "serialized clipboard paste timed out")
        }
    }

    private fun performSerializedClipboardPaste(
        appCtx: Context?,
        svc: ITetherlyProService,
        displayId: Int,
        text: String,
    ) {
        suppressClipboardEcho(text)
        val privilegedSet = try {
            svc.setClipboardText(text)
        } catch (_: Throwable) {
            false
        }
        val clipOk = privilegedSet || (appCtx != null && setClipboardTextOnClipboardThread(appCtx, text))
        if (!clipOk) return
        Thread.sleep(25)
        val now = SystemClock.uptimeMillis()
        svc.injectKey(displayId, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_PASTE, 0, 0, now, now)
        svc.injectKey(displayId, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_PASTE, 0, 0, now, now)
        Thread.sleep(30)
    }

    private fun suppressClipboardEcho(text: String) {
        markInjectedClipboardText(text)
        try {
            TetherlyApp.instance.session.markRemoteClipApplied(text)
        } catch (_: Throwable) {
        }
    }

    private fun setClipboardTextOnClipboardThread(appCtx: Context, text: String): Boolean {
        val handler = clipboardHandler
        val targetLooper = handler?.looper
        if (handler == null || targetLooper == null || Looper.myLooper() == targetLooper) {
            return try {
                suppressClipboardEcho(text)
                val cm = appCtx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("Tetherly", text))
                    true
                } else {
                    false
                }
            } catch (_: Throwable) {
                false
            }
        }
        val latch = CountDownLatch(1)
        var ok = false
        val posted = handler.post {
            try {
                suppressClipboardEcho(text)
                val cm = appCtx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("Tetherly", text))
                    ok = true
                }
            } catch (_: Throwable) {
            } finally {
                latch.countDown()
            }
        }
        if (!posted) return false
        try {
            latch.await(500L, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        return ok
    }

    fun postMain(runnable: Runnable) {
        mainHandler.post(runnable)
    }
}

internal class ProSessionCoordinator(
    internal val dispatcher: ProInputDispatcher = ProInputDispatcher(),
    private val ioScope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
) {
    @Volatile
    private var service: ITetherlyProService? = null

    @Volatile
    var virtualDisplayId: Int = Display.INVALID_DISPLAY
        private set

    @Synchronized
    fun onConnected(svc: ITetherlyProService?) {
        dispatcher.reset()
        service = svc
    }

    fun hasService(): Boolean = service != null

    fun currentService(): ITetherlyProService? = service

    fun isReady(): Boolean = try {
        service?.asBinder()?.isBinderAlive == true
    } catch (_: Throwable) {
        false
    }

    fun createVirtualDisplay(
        name: String,
        width: Int,
        height: Int,
        dpi: Int,
        surface: Surface?,
        launchPackage: String = "",
    ): Int {
        val activeSvc = synchronized(this) { service } ?: return Display.INVALID_DISPLAY
        val createdId = activeSvc.createVirtualDisplay(name, width, height, dpi, surface)
        val stillOwner = synchronized(this) {
            if (service === activeSvc) {
                if (createdId > 0) {
                    virtualDisplayId = createdId
                }
                true
            } else {
                false
            }
        }
        if (!stillOwner) {
            if (createdId > 0) {
                try {
                    activeSvc.releaseVirtualDisplay()
                } catch (_: Throwable) {
                }
            }
            return Display.INVALID_DISPLAY
        }
        if (createdId > 0) {
            ioScope.launch {
                launchAppWithRetry(svc = activeSvc, displayId = createdId, launchPackage = launchPackage)
            }
        }
        return createdId
    }

    fun launchAppOnActiveVirtualDisplay(
        launchPackage: String,
        maxAttempts: Int = 2,
        backoffMs: Long = 200L,
        sleepFn: (Long) -> Unit = Thread::sleep,
    ): Boolean {
        val (svc, id) = synchronized(this) {
            service to virtualDisplayId
        }
        if (svc == null || id <= 0) return false
        return launchAppWithRetry(
            svc = svc,
            displayId = id,
            launchPackage = launchPackage,
            maxAttempts = maxAttempts,
            backoffMs = backoffMs,
            sleepFn = sleepFn,
        )
    }

    internal fun launchAppWithRetry(
        svc: ITetherlyProService,
        displayId: Int,
        launchPackage: String,
        maxAttempts: Int = 2,
        backoffMs: Long = 200L,
        sleepFn: (Long) -> Unit = Thread::sleep,
    ): Boolean {
        if (displayId <= 0) return false
        val attempts = maxAttempts.coerceAtLeast(1)
        for (attempt in 1..attempts) {
            if (currentService() !== svc || virtualDisplayId != displayId) {
                return false
            }
            val ok = try {
                svc.launchAppOnDisplay(displayId, launchPackage)
            } catch (_: Throwable) {
                false
            }
            if (ok) return true
            if (attempt < attempts && backoffMs > 0L) {
                try {
                    sleepFn(backoffMs)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    return false
                }
            }
        }
        return false
    }

    fun dispatchInputs(
        ctx: Context?,
        events: List<RemoteInputCmd>,
        displayId: Int,
        screenWidth: Int,
        screenHeight: Int,
        onScreenOffChanged: (Boolean) -> Unit,
        onBinderDead: (() -> Unit)? = null,
    ): Boolean {
        val svc = synchronized(this) { service } ?: return false
        val alive = try {
            svc.asBinder().isBinderAlive
        } catch (_: Throwable) {
            false
        }
        if (!alive) {
            val cleared = clearBoundStateIfMatches(svc)
            if (cleared) {
                onBinderDead?.invoke()
            }
            return false
        }
        if (events.isEmpty()) return true
        val ok = dispatcher.dispatch(
            ctx = ctx,
            svc = svc,
            events = events,
            displayId = displayId,
            screenWidth = screenWidth,
            screenHeight = screenHeight,
            onScreenOffChanged = onScreenOffChanged,
        )
        if (!ok) {
            val cleared = clearBoundStateIfMatches(svc)
            // Strictly invoke outside ProSessionCoordinator's monitor to avoid AB-BA deadlock with ProEngineManager.
            if (cleared) {
                onBinderDead?.invoke()
            }
        }
        return ok
    }

    fun releaseHeldInputs(
        displayId: Int? = null,
        now: Long = SystemClock.uptimeMillis(),
    ): Boolean {
        val (svc, targetDisplayId) = synchronized(this) {
            val activeSvc = service ?: return false
            val targetId = displayId
                ?: dispatcher.lastDisplayId().takeIf { it > 0 }
                ?: virtualDisplayId.takeIf { it > 0 }
                ?: 0
            activeSvc to targetId
        }
        return dispatcher.releaseHeldInputs(svc, targetDisplayId, now)
    }

    fun releaseVirtualDisplay(now: Long = SystemClock.uptimeMillis()) {
        val (svc, activeDisplayId) = synchronized(this) {
            val activeSvc = service
            val did = virtualDisplayId.takeIf { it > 0 }
                ?: dispatcher.lastDisplayId().takeIf { it > 0 }
                ?: 0
            virtualDisplayId = Display.INVALID_DISPLAY
            activeSvc to did
        }
        if (svc != null && activeDisplayId > 0) {
            dispatcher.releaseHeldInputs(svc, activeDisplayId, now)
        }
        try {
            svc?.releaseVirtualDisplay()
        } catch (_: Throwable) {
        }
    }

    fun clearBoundState(now: Long = SystemClock.uptimeMillis()) {
        val (oldService, activeDisplayId, heldSnapshot) = synchronized(this) {
            val svc = service
            val did = virtualDisplayId.takeIf { it > 0 }
                ?: dispatcher.lastDisplayId().takeIf { it > 0 }
                ?: 0
            service = null
            virtualDisplayId = Display.INVALID_DISPLAY
            val held = dispatcher.takeHeldInputsAndReset()
            Triple(svc, did, held)
        }
        if (oldService != null) {
            dispatcher.sendReleaseSnapshot(oldService, activeDisplayId, heldSnapshot, now)
        }
    }

    private fun clearBoundStateIfMatches(
        expectedSvc: ITetherlyProService,
        now: Long = SystemClock.uptimeMillis(),
    ): Boolean {
        val (oldService, activeDisplayId, heldSnapshot) = synchronized(this) {
            if (service !== expectedSvc) return false
            val did = virtualDisplayId.takeIf { it > 0 }
                ?: dispatcher.lastDisplayId().takeIf { it > 0 }
                ?: 0
            service = null
            virtualDisplayId = Display.INVALID_DISPLAY
            val held = dispatcher.takeHeldInputsAndReset()
            Triple(expectedSvc, did, held)
        }
        dispatcher.sendReleaseSnapshot(oldService, activeDisplayId, heldSnapshot, now)
        return true
    }
}

internal class ProInputDispatcher(
    private val clipboardPasteHandler: (Context?, ITetherlyProService, Int, String) -> Unit =
        ProEngineManager::pasteTextViaClipboard,
) {
    private companion object {
        private const val TAG = "ProInputDispatcher"
    }

    internal data class HeldInputsSnapshot(
        val leftDown: Boolean,
        val leftDownTimeMs: Long,
        val cursorX: Float,
        val cursorY: Float,
        val heldKeys: Map<Int, Long>,
        val activeTouches: Map<Int, Pair<Float, Float>>,
        val touchDownTimeMs: Long?,
    ) {
        val isEmpty: Boolean
            get() = !leftDown && heldKeys.isEmpty() && activeTouches.isEmpty()
    }

    private val stateLock = Any()
    private var cursorX: Float = 0f
    private var cursorY: Float = 0f
    private var leftDown: Boolean = false
    private var leftDownTimeMs: Long = 0L
    private var activeMods: Int = 0
    private var lastDisplayId: Int = 0
    private val keyDownTimes = HashMap<Int, Long>()
    private val touchDownTimes = HashMap<Int, Long>()
    private val activeTouches = LinkedHashMap<Int, Pair<Float, Float>>()

    fun lastDisplayId(): Int = synchronized(stateLock) { lastDisplayId }

    private fun hasHeldInputsLocked(): Boolean =
        leftDown || keyDownTimes.isNotEmpty() || activeTouches.isNotEmpty()

    fun reset() {
        synchronized(stateLock) {
            leftDown = false
            activeMods = 0
            lastDisplayId = 0
            keyDownTimes.clear()
            touchDownTimes.clear()
            activeTouches.clear()
        }
    }

    internal fun takeHeldInputsAndReset(): HeldInputsSnapshot = synchronized(stateLock) {
        val snap = takeHeldInputsLocked()
        lastDisplayId = 0
        snap
    }

    private fun takeHeldInputsLocked(): HeldInputsSnapshot {
        val snap = HeldInputsSnapshot(
            leftDown = leftDown,
            leftDownTimeMs = leftDownTimeMs,
            cursorX = cursorX,
            cursorY = cursorY,
            heldKeys = keyDownTimes.toMap(),
            activeTouches = LinkedHashMap(activeTouches),
            touchDownTimeMs = touchDownTimes[0],
        )
        leftDown = false
        activeMods = 0
        keyDownTimes.clear()
        activeTouches.clear()
        touchDownTimes.clear()
        return snap
    }

    fun dispatch(
        ctx: Context?,
        svc: ITetherlyProService,
        events: List<RemoteInputCmd>,
        displayId: Int,
        screenWidth: Int,
        screenHeight: Int,
        onScreenOffChanged: (Boolean) -> Unit,
    ): Boolean {
        synchronized(stateLock) {
            lastDisplayId = displayId
        }
        val w = screenWidth.coerceAtLeast(1)
        val h = screenHeight.coerceAtLeast(1)
        val unicodeBatch = StringBuilder()

        fun flushUnicodeBatch() {
            if (unicodeBatch.isEmpty()) return
            val text = unicodeBatch.toString()
            unicodeBatch.setLength(0)
            // Runs strictly outside stateLock so slow clipboard paste RPCs (up to 1.5s) never block Main teardown.
            injectUnicodeOrText(ctx, svc, displayId, text)
        }

        for (cmd in events) {
            if (cmd !is RemoteInputCmd.Unicode) {
                try {
                    flushUnicodeBatch()
                } catch (t: Throwable) {
                    if (isBinderDeath(svc, t)) {
                        reset()
                        return false
                    }
                    Log.w(TAG, "flushUnicodeBatch failed (binder alive): ${t.javaClass.simpleName}")
                }
            }
            val now = SystemClock.uptimeMillis()
            try {
                when (cmd) {
                    is RemoteInputCmd.Move -> synchronized(stateLock) {
                        cursorX = ProInputKeyMapper.normalizedToPx(cmd.x, w)
                        cursorY = ProInputKeyMapper.normalizedToPx(cmd.y, h)
                        val action = if (leftDown) MotionEvent.ACTION_MOVE else MotionEvent.ACTION_HOVER_MOVE
                        val btnState = if (leftDown) MotionEvent.BUTTON_PRIMARY else 0
                        svc.injectMotion(
                            displayId,
                            action,
                            1,
                            intArrayOf(0),
                            floatArrayOf(cursorX),
                            floatArrayOf(cursorY),
                            InputDevice.SOURCE_MOUSE,
                            btnState,
                            if (leftDown) leftDownTimeMs else now,
                            now,
                        )
                    }
                    is RemoteInputCmd.Button -> {
                        when (cmd.mask) {
                            1 -> synchronized(stateLock) {
                                if (cmd.down && !leftDown) {
                                    svc.injectMotion(
                                        displayId,
                                        MotionEvent.ACTION_DOWN,
                                        1,
                                        intArrayOf(0),
                                        floatArrayOf(cursorX),
                                        floatArrayOf(cursorY),
                                        InputDevice.SOURCE_MOUSE,
                                        MotionEvent.BUTTON_PRIMARY,
                                        now,
                                        now,
                                    )
                                    leftDown = true
                                    leftDownTimeMs = now
                                } else if (!cmd.down && leftDown) {
                                    val downAt = leftDownTimeMs
                                    leftDown = false
                                    svc.injectMotion(
                                        displayId,
                                        MotionEvent.ACTION_UP,
                                        1,
                                        intArrayOf(0),
                                        floatArrayOf(cursorX),
                                        floatArrayOf(cursorY),
                                        InputDevice.SOURCE_MOUSE,
                                        0,
                                        downAt,
                                        now,
                                    )
                                }
                            }
                            2, 4, 8, 16 -> {
                                if (cmd.down) {
                                    // Invoked outside stateLock because performDeviceAction can run shell commands (4s-12s).
                                    ReverseGesturePlanner.mouseButtonToDeviceAction(cmd.mask)?.let { action ->
                                        svc.performDeviceAction(displayId, action)
                                    }
                                }
                            }
                        }
                    }
                    is RemoteInputCmd.Wheel -> {
                        val (cx, cy) = synchronized(stateLock) { cursorX to cursorY }
                        val hScroll = (cmd.dx.toFloat() / 120f).coerceIn(-10f, 10f)
                        val vScroll = (cmd.dy.toFloat() / 120f).coerceIn(-10f, 10f)
                        svc.injectScroll(displayId, cx, cy, hScroll, vScroll, now)
                    }
                    is RemoteInputCmd.Key -> synchronized(stateLock) {
                        activeMods = cmd.mods
                        val keyCode = ProInputKeyMapper.vkToKeyCode(cmd.code)
                        if (keyCode != KeyEvent.KEYCODE_UNKNOWN) {
                            val action = if (cmd.down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP
                            val wasDown = keyDownTimes.containsKey(keyCode)
                            val downAt = if (cmd.down) {
                                keyDownTimes.getOrPut(keyCode) { now }
                            } else {
                                keyDownTimes.remove(keyCode) ?: now
                            }
                            try {
                                svc.injectKey(
                                    displayId,
                                    action,
                                    keyCode,
                                    ProInputKeyMapper.mapModifiers(cmd.mods),
                                    0,
                                    downAt,
                                    now,
                                )
                            } catch (t: Throwable) {
                                if (cmd.down && !wasDown) {
                                    keyDownTimes.remove(keyCode)
                                }
                                throw t
                            }
                        }
                    }
                    is RemoteInputCmd.Unicode -> {
                        val cp = cmd.codepoint
                        if (ProInputKeyMapper.isAsciiDirectInjectable(cp)) {
                            flushUnicodeBatch()
                            val chStr = String(Character.toChars(cp))
                            if (!svc.injectText(displayId, chStr)) {
                                injectUnicodeOrText(ctx, svc, displayId, chStr)
                            }
                        } else if (cp in 0..Character.MAX_CODE_POINT) {
                            unicodeBatch.append(String(Character.toChars(cp)))
                        }
                    }
                    is RemoteInputCmd.Touch -> synchronized(stateLock) {
                        dispatchTouchLocked(svc, cmd, displayId, w, h, now)
                    }
                    is RemoteInputCmd.DeviceAction -> {
                        val heldSnap = synchronized(stateLock) {
                            if (hasHeldInputsLocked()) takeHeldInputsLocked() else null
                        }
                        if (heldSnap != null && !heldSnap.isEmpty) {
                            sendReleaseSnapshot(svc, displayId, heldSnap, now)
                        }
                        // Invoked strictly outside stateLock so slow shell commands (4s-12s) never block Main teardown.
                        val ok = svc.performDeviceAction(displayId, cmd.action)
                        if ((cmd.action == 6 || cmd.action == 10) && ok) {
                            onScreenOffChanged(svc.isScreenPowerOff)
                        }
                    }
                    RemoteInputCmd.Enter -> {
                        val heldSnap = synchronized(stateLock) {
                            if (hasHeldInputsLocked()) takeHeldInputsLocked() else null
                        }
                        if (heldSnap != null && !heldSnap.isEmpty) {
                            sendReleaseSnapshot(svc, displayId, heldSnap, now)
                        }
                    }
                    RemoteInputCmd.Leave -> {
                        releaseHeldInputs(svc, displayId, now)
                    }
                }
            } catch (t: Throwable) {
                if (isBinderDeath(svc, t)) {
                    reset()
                    return false
                }
                Log.w(TAG, "dispatch cmd failed (binder alive): ${t.javaClass.simpleName}")
            }
        }
        try {
            flushUnicodeBatch()
        } catch (t: Throwable) {
            if (isBinderDeath(svc, t)) {
                reset()
                return false
            }
            Log.w(TAG, "trailing flushUnicodeBatch failed (binder alive): ${t.javaClass.simpleName}")
        }
        return true
    }

    private fun isBinderDeath(svc: ITetherlyProService, error: Throwable): Boolean {
        var cur: Throwable? = error
        var depth = 0
        while (cur != null && depth < 8) {
            if (cur is DeadObjectException ||
                cur.javaClass.simpleName == "DeadObjectException" ||
                cur.message?.contains("DeadObjectException", ignoreCase = true) == true
            ) {
                return true
            }
            cur = cur.cause
            depth++
        }
        val alive = try {
            svc.asBinder().isBinderAlive
        } catch (_: Throwable) {
            false
        }
        return !alive
    }

    internal fun releaseHeldInputs(svc: ITetherlyProService, displayId: Int, now: Long): Boolean {
        val snap = synchronized(stateLock) { takeHeldInputsLocked() }
        return sendReleaseSnapshot(svc, displayId, snap, now)
    }

    internal fun sendReleaseSnapshot(
        svc: ITetherlyProService,
        displayId: Int,
        snap: HeldInputsSnapshot,
        now: Long,
    ): Boolean {
        var released = true
        if (snap.leftDown) {
            released = try {
                svc.injectMotion(
                    displayId,
                    MotionEvent.ACTION_CANCEL,
                    1,
                    intArrayOf(0),
                    floatArrayOf(snap.cursorX),
                    floatArrayOf(snap.cursorY),
                    InputDevice.SOURCE_MOUSE,
                    0,
                    snap.leftDownTimeMs,
                    now,
                )
            } catch (_: Throwable) {
                false
            } && released
        }

        for ((keyCode, downTimeMs) in snap.heldKeys) {
            val keyReleased = try {
                svc.injectKey(
                    displayId,
                    KeyEvent.ACTION_UP,
                    keyCode,
                    0,
                    0,
                    downTimeMs,
                    now,
                )
            } catch (_: Throwable) {
                false
            }
            released = keyReleased && released
        }

        if (snap.activeTouches.isNotEmpty()) {
            val touchesReleased = try {
                sendTouchMapSnapshot(
                    svc = svc,
                    displayId = displayId,
                    touches = snap.activeTouches,
                    action = MotionEvent.ACTION_CANCEL,
                    downTime = snap.touchDownTimeMs ?: now,
                    eventTime = now,
                )
            } catch (_: Throwable) {
                false
            }
            released = touchesReleased && released
        }
        return released
    }

    private fun dispatchTouchLocked(
        svc: ITetherlyProService,
        cmd: RemoteInputCmd.Touch,
        displayId: Int,
        w: Int,
        h: Int,
        now: Long,
    ) {
        val px = ProInputKeyMapper.normalizedToPx(cmd.x, w)
        val py = ProInputKeyMapper.normalizedToPx(cmd.y, h)
        when (cmd.action) {
            0 -> {
                if (activeTouches.containsKey(cmd.pointerId)) {
                    activeTouches[cmd.pointerId] = px to py
                    val downTime = touchDownTimes[0] ?: now
                    sendTouchMapSnapshot(svc, displayId, activeTouches, MotionEvent.ACTION_MOVE, downTime, now)
                    return
                }
                val isFirst = activeTouches.isEmpty()
                if (isFirst) {
                    touchDownTimes[0] = now
                }
                activeTouches[cmd.pointerId] = px to py
                val downTime = touchDownTimes[0] ?: now
                val idx = activeTouches.keys.indexOf(cmd.pointerId).coerceAtLeast(0)
                val motionAction = if (isFirst) {
                    MotionEvent.ACTION_DOWN
                } else {
                    MotionEvent.ACTION_POINTER_DOWN or (idx shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
                }
                try {
                    sendTouchMapSnapshot(svc, displayId, activeTouches, motionAction, downTime, now)
                } catch (t: Throwable) {
                    activeTouches.remove(cmd.pointerId)
                    if (isFirst && activeTouches.isEmpty()) {
                        touchDownTimes.clear()
                    }
                    throw t
                }
            }
            1 -> {
                if (activeTouches.containsKey(cmd.pointerId)) {
                    activeTouches[cmd.pointerId] = px to py
                    val downTime = touchDownTimes[0] ?: now
                    sendTouchMapSnapshot(svc, displayId, activeTouches, MotionEvent.ACTION_MOVE, downTime, now)
                }
            }
            2, 3 -> {
                if (activeTouches.isEmpty() || !activeTouches.containsKey(cmd.pointerId)) return
                activeTouches[cmd.pointerId] = px to py
                val idx = activeTouches.keys.indexOf(cmd.pointerId).coerceAtLeast(0)
                val downTime = touchDownTimes[0] ?: now
                val motionAction = when {
                    cmd.action == 3 -> MotionEvent.ACTION_CANCEL
                    activeTouches.size <= 1 -> MotionEvent.ACTION_UP
                    else -> MotionEvent.ACTION_POINTER_UP or (idx shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
                }
                try {
                    sendTouchMapSnapshot(svc, displayId, activeTouches, motionAction, downTime, now)
                } finally {
                    if (cmd.action == 3) {
                        activeTouches.clear()
                        touchDownTimes.clear()
                    } else {
                        activeTouches.remove(cmd.pointerId)
                        if (activeTouches.isEmpty()) {
                            touchDownTimes.clear()
                        }
                    }
                }
            }
        }
    }

    private fun sendTouchMapSnapshot(
        svc: ITetherlyProService,
        displayId: Int,
        touches: Map<Int, Pair<Float, Float>>,
        action: Int,
        downTime: Long,
        eventTime: Long,
    ): Boolean {
        val count = touches.size.coerceAtLeast(1)
        val ids = IntArray(count)
        val xs = FloatArray(count)
        val ys = FloatArray(count)
        var i = 0
        for ((pid, pt) in touches) {
            ids[i] = pid
            xs[i] = pt.first
            ys[i] = pt.second
            i++
        }
        return svc.injectMotion(
            displayId,
            action,
            count,
            ids,
            xs,
            ys,
            InputDevice.SOURCE_TOUCHSCREEN,
            0,
            downTime,
            eventTime,
        )
    }

    private fun injectUnicodeOrText(
        ctx: Context?,
        svc: ITetherlyProService,
        displayId: Int,
        text: String,
    ) {
        // 1. Direct Accessibility IME on main display preserves clipboard when enabled.
        if (displayId <= 0 && TetherlyInputService.isRunning.value) {
            val cmds = text.codePoints().toArray().map { RemoteInputCmd.Unicode(it) }
            TetherlyInputService.dispatch(cmds)
            return
        }
        // 2. Fallback for virtual displays or disabled Accessibility: serialized clipboard + KEYCODE_PASTE.
        clipboardPasteHandler(ctx, svc, displayId, text)
    }
}

internal data class ProPingResult(
    val ok: Boolean,
    val detail: String,
)

internal object ProEngineStatusPolicy {
    fun shizukuUnavailableMessage(shizukuInstalled: Boolean): String =
        if (shizukuInstalled) {
            "Shizuku 未启动，请先打开 Shizuku 并启动服务"
        } else {
            "未安装 Shizuku，请先安装并启动 Shizuku"
        }

    fun verifyPing(iface: ITetherlyProService?): ProPingResult {
        if (iface == null) {
            return ProPingResult(ok = false, detail = "服务接口为空")
        }
        val raw = try {
            iface.ping()
        } catch (t: Throwable) {
            return ProPingResult(ok = false, detail = t.message ?: t.javaClass.simpleName)
        }
        val clean = raw?.trim().orEmpty()
        if (!clean.startsWith("ok", ignoreCase = true)) {
            return ProPingResult(
                ok = false,
                detail = clean.ifEmpty { "空响应" },
            )
        }
        return ProPingResult(ok = true, detail = clean)
    }
}
