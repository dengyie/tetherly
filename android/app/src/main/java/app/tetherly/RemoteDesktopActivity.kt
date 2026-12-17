package app.tetherly

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.ActivityInfo
import android.graphics.SurfaceTexture
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.TextureView
import android.view.ViewConfiguration
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.PointerType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.tetherly.pro.ProEngineManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.roundToInt

private const val MOD_SHIFT = 1
private const val MOD_CTRL = 2
private const val MOD_ALT = 4
private const val MOD_WIN = 8

private const val VK_BACK = 0x08
private const val VK_TAB = 0x09
private const val VK_RETURN = 0x0D
private const val VK_SHIFT = 0x10
private const val VK_CONTROL = 0x11
private const val VK_MENU = 0x12
private const val VK_PAUSE = 0x13
private const val VK_ESCAPE = 0x1B
private const val VK_SPACE = 0x20
private const val VK_LEFT = 0x25
private const val VK_UP = 0x26
private const val VK_RIGHT = 0x27
private const val VK_DOWN = 0x28
private const val VK_SNAPSHOT = 0x2C
private const val VK_DELETE = 0x2E
private const val VK_LWIN = 0x5B
private const val VK_APPS = 0x5D
private const val VK_MULTIPLY = 0x6A
private const val VK_ADD = 0x6B
private const val VK_SUBTRACT = 0x6D
private const val VK_DECIMAL = 0x6E
private const val VK_DIVIDE = 0x6F
private const val VK_NUMLOCK = 0x90
private const val VK_SCROLL = 0x91

/**
 * Fullscreen remote desktop viewer & controller Activity.
 * Streams H.264 frames from [NativeBridge.rdPollH264] into a hardware-backed
 * [VideoDecoder], renders a Compose cursor overlay in trackpad mode, and
 * forwards touch, IME, hardware keyboard, and external mouse events.
 */
class RemoteDesktopActivity : ComponentActivity() {
    companion object {
        const val EXTRA_HOST_NAME = "host_name"
        const val EXTRA_PRESET = "preset"
    }

    private val stopped = AtomicBoolean(false)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val keyDispatchTracker = HardwareKeyDispatchTracker()
    private val externalPointerPolicy = ExternalPointerPolicy()
    private val overlayBounds = HashMap<String, FloatArray>()
    private var pointerOwnedByOverlay: Boolean = false
    private var pointerOwnedByCanvas: Boolean = false

    // Updated by Compose layout so external mouse events map accurately.
    @Volatile var viewportWidthPx: Float = 0f
    @Volatile var viewportHeightPx: Float = 0f
    @Volatile var viewportContainRect: FloatArray = floatArrayOf(0f, 0f, 1f, 1f)
    @Volatile var viewportZoom: Float = 1f
    @Volatile var viewportPanX: Float = 0f
    @Volatile var viewportPanY: Float = 0f

    @Volatile var imeComposing: Boolean = false
    @Volatile var imeVisible: Boolean = false
    @Volatile var stickyModifiersMask: Int = 0
    @Volatile var scrollSensitivity: Float = 1.0f
    @Volatile var naturalScroll: Boolean = false
    @Volatile var localModalOpen: Boolean = false
    @Volatile var onExternalCursorMoved: ((Int, Int) -> Unit)? = null
    @Volatile var onStickyModifiersCleared: (() -> Unit)? = null
    @Volatile var onHostStopCleanup: (() -> Unit)? = null
    @Volatile var onHostStartResume: (() -> Unit)? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        enableEdgeToEdge()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        hideSystemBars()

        val prefs = Prefs(this)
        TetherlyApp.instance.session.setRdAudioEnabled(prefs.rdAudioEnabled)
        val hostName = intent.getStringExtra(EXTRA_HOST_NAME)?.takeIf { it.isNotBlank() } ?: "远程电脑"
        val initialPreset = Prefs.normalizePreset(
            intent.getStringExtra(EXTRA_PRESET)?.takeIf { it.isNotBlank() } ?: prefs.remoteDesktopPreset,
        )

        setContent {
            MaterialTheme(colorScheme = darkColorScheme()) {
                RemoteDesktopScreen(
                    activity = this,
                    hostName = hostName,
                    initialPreset = initialPreset,
                    onDisconnect = {
                        stopRemoteDesktop()
                        finish()
                    },
                )
            }
        }
    }

    override fun onStart() {
        super.onStart()
        onHostStartResume?.invoke()
    }

    override fun onStop() {
        releaseHeldPhysicalKeys()
        releaseExternalPointerButtons()
        if (stickyModifiersMask != 0) {
            releaseModifierKeys(stickyModifiersMask)
            stickyModifiersMask = 0
            onStickyModifiersCleared?.invoke()
        }
        onHostStopCleanup?.invoke()
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) {
            releaseHeldPhysicalKeys()
            releaseExternalPointerButtons()
        } else if (!imeVisible) {
            hideSystemBars()
        }
    }

    override fun onDestroy() {
        onExternalCursorMoved = null
        onStickyModifiersCleared = null
        onHostStopCleanup = null
        onHostStartResume = null
        stopRemoteDesktop()
        super.onDestroy()
    }

    fun runOnMainThread(action: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            action()
        } else {
            mainHandler.post(action)
        }
    }

    fun registerOverlayBounds(key: String, left: Float, top: Float, right: Float, bottom: Float) {
        overlayBounds[key] = floatArrayOf(left, top, right, bottom)
    }

    fun unregisterOverlayBounds(key: String) {
        overlayBounds.remove(key)
    }

    private fun isPointInsideOverlay(x: Float, y: Float): Boolean {
        for (rect in overlayBounds.values) {
            if (x >= rect[0] && x <= rect[2] && y >= rect[1] && y <= rect[3]) {
                return true
            }
        }
        return false
    }

    private fun releaseHeldPhysicalKeys() {
        for (vk in keyDispatchTracker.drainHeldVks()) {
            NativeBridge.rdSendKey(vk, false, 0)
        }
    }

    private fun releaseExternalPointerButtons() {
        pointerOwnedByOverlay = false
        pointerOwnedByCanvas = false
        for ((mask, down) in externalPointerPolicy.releaseAll()) {
            NativeBridge.rdSendButton(mask, down)
        }
    }

    private fun applyExternalPointerResult(res: ExternalPointerDispatchResult) {
        res.moveTo?.let { (rx, ry) ->
            NativeBridge.rdSendMove(rx, ry)
            onExternalCursorMoved?.invoke(rx, ry)
        }
        for ((mask, down) in res.buttonTransitions) {
            NativeBridge.rdSendButton(mask, down)
        }
        res.wheelDelta?.let { (dx, dy) ->
            NativeBridge.rdSendWheel(dx, dy)
        }
    }

    fun restoreImmersiveSystemBars() {
        if (!imeVisible) hideSystemBars()
    }

    private fun hideSystemBars() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun stopRemoteDesktop() {
        if (stopped.compareAndSet(false, true)) {
            releaseHeldPhysicalKeys()
            releaseExternalPointerButtons()
            releaseModifierKeys(stickyModifiersMask)
            stickyModifiersMask = 0
            NativeBridge.rdStop()
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val isVirtual = event.deviceId == KeyCharacterMap.VIRTUAL_KEYBOARD
        // Let the soft IME finish composing Chinese/Unicode candidates first.
        if (isVirtual && imeComposing) {
            return super.dispatchKeyEvent(event)
        }
        val vk = androidKeyCodeToVk(event.keyCode)
        if (vk != null && (!isVirtual || isNonPrintableControlKey(event.keyCode))) {
            when (event.action) {
                KeyEvent.ACTION_DOWN -> {
                    keyDispatchTracker.onKeyDownDispatched(event.keyCode, vk)
                    val currentSticky = stickyModifiersMask
                    val mods = buildModsFromKeyEvent(event) or currentSticky
                    NativeBridge.rdSendKey(vk, true, mods)
                    return true
                }
                KeyEvent.ACTION_UP -> {
                    if (!keyDispatchTracker.consumeMatchingKeyUp(event.keyCode)) {
                        return super.dispatchKeyEvent(event)
                    }
                    val currentSticky = stickyModifiersMask
                    val mods = buildModsFromKeyEvent(event) or currentSticky
                    NativeBridge.rdSendKey(vk, false, mods)
                    if (HardwareKeyStickyPolicy.shouldClearStickyAfterKey(vk, event.action, currentSticky)) {
                        releaseModifierKeys(currentSticky)
                        stickyModifiersMask = 0
                        onStickyModifiersCleared?.invoke()
                    }
                    return true
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        val toolType = if (ev.pointerCount > 0) ev.getToolType(0) else MotionEvent.TOOL_TYPE_UNKNOWN
        if (!ExternalPointerPolicy.isExternalPointerDevice(ev.source, toolType)) {
            return super.dispatchTouchEvent(ev)
        }
        val overOverlay = localModalOpen || isPointInsideOverlay(ev.x, ev.y)
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                if (overOverlay && !pointerOwnedByCanvas) {
                    pointerOwnedByOverlay = true
                    return super.dispatchTouchEvent(ev)
                }
                pointerOwnedByOverlay = false
                pointerOwnedByCanvas = true
            }
            MotionEvent.ACTION_MOVE -> {
                if (pointerOwnedByOverlay) {
                    return super.dispatchTouchEvent(ev)
                }
                if (!pointerOwnedByCanvas && overOverlay) {
                    return super.dispatchTouchEvent(ev)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> {
                if (pointerOwnedByOverlay) {
                    if (ev.actionMasked == MotionEvent.ACTION_UP || ev.actionMasked == MotionEvent.ACTION_CANCEL) {
                        pointerOwnedByOverlay = false
                    }
                    return super.dispatchTouchEvent(ev)
                }
            }
        }
        val res = externalPointerPolicy.onTouchEvent(
            actionMasked = ev.actionMasked,
            buttonState = ev.buttonState,
            toolType = toolType,
            remotePoint = mapViewPointToRemote(ev.x, ev.y),
        )
        applyExternalPointerResult(res)
        if ((ev.actionMasked == MotionEvent.ACTION_UP || ev.actionMasked == MotionEvent.ACTION_CANCEL) &&
            !externalPointerPolicy.hasActivePress()
        ) {
            pointerOwnedByCanvas = false
        }
        return if (res.consumed) true else super.dispatchTouchEvent(ev)
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        val toolType = if (ev.pointerCount > 0) ev.getToolType(0) else MotionEvent.TOOL_TYPE_UNKNOWN
        if (!ExternalPointerPolicy.isExternalPointerDevice(ev.source, toolType)) {
            return super.dispatchGenericMotionEvent(ev)
        }
        if (pointerOwnedByOverlay) {
            return super.dispatchGenericMotionEvent(ev)
        }
        val overOverlay = localModalOpen || isPointInsideOverlay(ev.x, ev.y)
        if (!pointerOwnedByCanvas && !externalPointerPolicy.hasActivePress() && overOverlay) {
            return super.dispatchGenericMotionEvent(ev)
        }

        if (ev.actionMasked == MotionEvent.ACTION_BUTTON_PRESS) {
            pointerOwnedByCanvas = true
        }
        val res = externalPointerPolicy.onGenericMotionEvent(
            actionMasked = ev.actionMasked,
            actionButton = ev.actionButton,
            buttonState = ev.buttonState,
            hScroll = ev.getAxisValue(MotionEvent.AXIS_HSCROLL),
            vScroll = ev.getAxisValue(MotionEvent.AXIS_VSCROLL),
            remotePoint = mapViewPointToRemote(ev.x, ev.y),
            scrollSensitivity = scrollSensitivity,
            naturalScroll = naturalScroll,
        )
        applyExternalPointerResult(res)
        if (ev.actionMasked == MotionEvent.ACTION_BUTTON_RELEASE && !externalPointerPolicy.hasActivePress()) {
            pointerOwnedByCanvas = false
        }
        return if (res.consumed) true else super.dispatchGenericMotionEvent(ev)
    }

    private fun mapViewPointToRemote(viewX: Float, viewY: Float): Pair<Int, Int>? {
        val cw = viewportWidthPx
        val ch = viewportHeightPx
        if (cw <= 0f || ch <= 0f) return null
        val zoom = viewportZoom.coerceAtLeast(1f)
        val unscaledX = (viewX - cw / 2f - viewportPanX) / zoom + cw / 2f
        val unscaledY = (viewY - ch / 2f - viewportPanY) / zoom + ch / 2f
        return VideoCodecUtil.mapPointToRemote(unscaledX, unscaledY, viewportContainRect)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RemoteDesktopScreen(
    activity: RemoteDesktopActivity,
    hostName: String,
    initialPreset: String,
    onDisconnect: () -> Unit,
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val prefs = remember(context) { Prefs(context) }
    val session = TetherlyApp.instance.session
    var peerPlatform by remember { mutableStateOf(session.peerPlatform().lowercase()) }
    val isMacPeer = peerPlatform.contains("mac") || peerPlatform.contains("darwin")

    var preset by remember { mutableStateOf(Prefs.normalizePreset(initialPreset)) }
    var rdState by remember { mutableIntStateOf(NativeBridge.rdState()) }
    var rdError by remember { mutableStateOf(NativeBridge.rdLastError()) }
    var remoteSize by remember { mutableStateOf(1920 to 1080) }
    var displaysSnapshot by remember { mutableStateOf(DisplaysSnapshot(0, emptyList())) }

    var showPanel by remember { mutableStateOf(false) }
    var showImeBar by remember { mutableStateOf(false) }
    var showVirtualKeyboard by remember { mutableStateOf(false) }
    var isLandscape by remember { mutableStateOf(true) }
    var rdAudioEnabled by remember { mutableStateOf(prefs.rdAudioEnabled) }
    var audioMuted by remember { mutableStateOf(!prefs.rdAudioEnabled) }
    var audioVolume by remember { mutableFloatStateOf(prefs.rdAudioVolume) }
    var touchpadSensitivity by remember { mutableFloatStateOf(prefs.touchpadSensitivity) }
    var scrollSensitivity by remember { mutableFloatStateOf(prefs.scrollSensitivity) }
    var naturalScroll by remember { mutableStateOf(prefs.naturalScroll) }
    var showStatsHud by remember { mutableStateOf(prefs.rdShowStatsHud) }
    var showDisplayMenu by remember { mutableStateOf(false) }
    var pendingDisplaySwitchId by remember { mutableStateOf<Int?>(null) }
    var pendingDisplaySwitchUntilMs by remember { mutableLongStateOf(0L) }
    var stickyMods by remember { mutableIntStateOf(0) }
    var statusBanner by remember { mutableStateOf<String?>(null) }
    var reconnectSeq by remember { mutableIntStateOf(0) }
    val audioPlayer = remember(context) { RemoteAudioPlayer(context.applicationContext) }
    val reconnectPolicy = remember { RdReconnectPolicy() }
    val backPressPolicy = remember { RdBackPressPolicy() }
    val statsTracker = remember { RemoteStreamStatsTracker() }
    var statsSnapshot by remember {
        mutableStateOf(
            RemoteStreamStats(
                fps = 0f,
                kbps = 0,
                droppedFrames = 0L,
                codecName = "",
                isHardwareDecoder = false,
                routeKind = session.routeKind(),
                width = 1920,
                height = 1080,
            ),
        )
    }

    // Used to trigger Compose redraws when TouchTrackpadController mutates internal cursor/zoom fields.
    var renderTick by remember { mutableLongStateOf(0L) }
    var dragVisualActive by remember { mutableStateOf(false) }

    val controller = remember {
        TouchTrackpadController(
            object : TouchTrackpadController.InputEmitter {
                override fun sendMove(x: Int, y: Int) {
                    NativeBridge.rdSendMove(x, y)
                }

                override fun sendButton(mask: Int, down: Boolean) {
                    NativeBridge.rdSendButton(mask, down)
                }

                override fun sendWheel(dx: Int, dy: Int) {
                    NativeBridge.rdSendWheel(dx, dy)
                }

                override fun onToggleKeyboard() {
                    val next = !showImeBar
                    showImeBar = next
                    if (next) showVirtualKeyboard = false
                }
            },
        )
    }

    var controlMode by remember { mutableStateOf(controller.mode) }

    // Synchronize sticky modifiers, scroll settings, modal state, and IME visibility with Activity.
    LaunchedEffect(stickyMods) {
        activity.stickyModifiersMask = stickyMods
    }
    LaunchedEffect(scrollSensitivity, naturalScroll, showDisplayMenu) {
        activity.scrollSensitivity = scrollSensitivity
        activity.naturalScroll = naturalScroll
        activity.localModalOpen = showDisplayMenu
    }

    DisposableEffect(activity) {
        activity.onExternalCursorMoved = { rx, ry ->
            controller.setCursorPosition(rx, ry)
            renderTick++
        }
        activity.onStickyModifiersCleared = { stickyMods = 0 }
        activity.onHostStopCleanup = {
            controller.cancelDirectTouch()
            controller.setDragActive(false)
            dragVisualActive = false
            audioPlayer.pause()
            renderTick++
        }
        activity.onHostStartResume = {
            if (!audioMuted) {
                audioPlayer.resume()
            }
        }
        onDispose {
            activity.onExternalCursorMoved = null
            activity.onStickyModifiersCleared = null
            activity.onHostStopCleanup = null
            activity.onHostStartResume = null
        }
    }

    LaunchedEffect(showImeBar) {
        activity.imeVisible = showImeBar
        if (!showImeBar) {
            activity.restoreImmersiveSystemBars()
        }
    }

    BackHandler(enabled = true) {
        when (
            backPressPolicy.onBackPressed(
                panelOpen = showPanel,
                keyboardOrImeOpen = showImeBar || showVirtualKeyboard,
                nowMs = SystemClock.uptimeMillis(),
            )
        ) {
            BackAction.CollapsePanel -> showPanel = false
            BackAction.CloseKeyboard -> {
                showImeBar = false
                activity.imeComposing = false
                showVirtualKeyboard = false
            }
            BackAction.PromptExitAgain -> {
                statusBanner = "再按一次返回退出远程桌面"
            }
            BackAction.ExitActivity -> {
                controller.cancelDirectTouch()
                controller.setDragActive(false)
                onDisconnect()
            }
        }
    }

    fun toggleLocalAudioMute() {
        val nextMuted = !audioMuted
        audioMuted = nextMuted
        audioPlayer.setMuted(nextMuted)
        statusBanner = when {
            nextMuted -> "声音已静音"
            !rdAudioEnabled -> "本地未静音（远程音频流已关闭，可在更多面板开启并重连）"
            else -> "声音已开启"
        }
    }

    fun toggleOrientation() {
        val nextLandscape = !isLandscape
        isLandscape = nextLandscape
        activity.requestedOrientation = if (nextLandscape) {
            ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        } else {
            ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        }
        statusBanner = if (nextLandscape) "已切换至横屏" else "已切换至竖屏"
    }

    LaunchedEffect(statusBanner) {
        if (statusBanner != null) {
            delay(2_200)
            statusBanner = null
        }
    }

    val decoderLock = remember { Any() }
    var activeDecoder by remember { mutableStateOf<VideoDecoder?>(null) }
    var activeSurface by remember { mutableStateOf<Surface?>(null) }

    fun selectDisplay(display: DisplayInfo) {
        NativeBridge.rdSwitchDisplay(display.id)
        pendingDisplaySwitchId = display.id
        pendingDisplaySwitchUntilMs = SystemClock.uptimeMillis() + 1_800L
        displaysSnapshot = displaysSnapshot.copy(activeDisplayId = display.id)
        if (display.width > 0 && display.height > 0) {
            remoteSize = display.width to display.height
        }
        controller.resetZoom()
        renderTick++
        statusBanner = "已切换至 ${display.name}"
    }

    // Start remote desktop session (auto-stopping any active mirror first) and poll state / display list.
    LaunchedEffect(reconnectSeq) {
        val activePreset = Prefs.normalizePreset(preset)
        if (reconnectSeq > 0) {
            synchronized(decoderLock) {
                activeDecoder?.reset()
            }
            statsTracker.reset()
        }

        if (ProjectionService.isRunning.value || NativeBridge.mirrorState() != 0) {
            statusBanner = "正在结束手机投屏并切换控制..."
            ProjectionService.stop(context)
            withContext(Dispatchers.IO) {
                NativeBridge.mirrorStop()
                repeat(16) {
                    if (NativeBridge.mirrorState() == 0) return@withContext
                    delay(50)
                }
            }
            delay(200)
        }

        val startErr = withContext(Dispatchers.IO) {
            session.rdStart(activePreset, rdAudioEnabled)
        }
        if (startErr.isNotEmpty()) {
            rdError = startErr
        }

        // Wait up to 2.5s for handshake; if rejected as Busy from an active mirror teardown race, retry once.
        var retriedBusy = false
        for (i in 0 until 25) {
            val st = NativeBridge.rdState()
            val err = NativeBridge.rdLastError()
            rdState = st
            rdError = err
            if (st in 2..3) {
                reconnectPolicy.onStreamingConnected()
                break
            }
            if (st == 4) {
                if (!retriedBusy && err.contains("Busy", ignoreCase = true)) {
                    retriedBusy = true
                    delay(450)
                    withContext(Dispatchers.IO) {
                        NativeBridge.rdStop()
                        session.rdStart(activePreset, rdAudioEnabled)
                    }
                    continue
                }
                break
            }
            delay(100)
        }

        val sz = withContext(Dispatchers.IO) { NativeBridge.rdScreenSize() }
        if (sz.first > 0 && sz.second > 0) {
            remoteSize = sz
        }
        withContext(Dispatchers.IO) { NativeBridge.rdDisplays() }?.let { snap ->
            if (snap.displays.isNotEmpty()) {
                displaysSnapshot = snap
            }
        }
        if (reconnectSeq > 0) {
            NativeBridge.rdRequestKeyframe()
        }

        while (isActive) {
            val pollResult = withContext(Dispatchers.IO) {
                val st = NativeBridge.rdState()
                val err = NativeBridge.rdLastError()
                val sessState = session.state()
                val route = session.routeKind()
                val rttMs = NativeBridge.rttMs()
                val plat = session.peerPlatform().lowercase()
                val disp = if (st in 2..3) NativeBridge.rdDisplays() else null
                val clips = session.takeClips()
                RdPollSnapshot(st, err, sessState, route, rttMs, plat, disp, clips)
            }
            rdState = pollResult.rdState
            rdError = pollResult.rdError
            if (pollResult.peerPlatform.isNotEmpty() && pollResult.peerPlatform != peerPlatform) {
                peerPlatform = pollResult.peerPlatform
            }

            val nowMs = SystemClock.uptimeMillis()
            val snap = pollResult.displays
            if (snap != null && snap.displays.isNotEmpty()) {
                val pendingId = pendingDisplaySwitchId
                val prevActiveId = displaysSnapshot.activeDisplayId
                if (pendingId != null) {
                    if (snap.activeDisplayId == pendingId || nowMs >= pendingDisplaySwitchUntilMs) {
                        pendingDisplaySwitchId = null
                        if (prevActiveId != snap.activeDisplayId && displaysSnapshot.displays.isNotEmpty()) {
                            controller.resetZoom()
                            renderTick++
                        }
                        displaysSnapshot = snap
                    } else {
                        displaysSnapshot = snap.copy(activeDisplayId = pendingId)
                    }
                } else {
                    if (prevActiveId != snap.activeDisplayId && displaysSnapshot.displays.isNotEmpty()) {
                        controller.resetZoom()
                        renderTick++
                    }
                    displaysSnapshot = snap
                }
            }

            val latestClip = pollResult.clips.lastOrNull { it.isNotEmpty() }
            if (latestClip != null && session.tryMarkRemoteClipApplied(latestClip)) {
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("Tetherly", latestClip))
            }

            if (showStatsHud) {
                val codecName = synchronized(decoderLock) { activeDecoder?.currentCodecName().orEmpty() }
                statsSnapshot = statsTracker.snapshot(
                    nowMs = nowMs,
                    codecName = codecName,
                    routeKind = pollResult.routeKind,
                    width = remoteSize.first,
                    height = remoteSize.second,
                    rttMs = pollResult.rttMs,
                )
            }

            if (reconnectPolicy.evaluate(
                    rdState = pollResult.rdState,
                    controlSessionState = pollResult.sessionState,
                    rdError = pollResult.rdError,
                    nowMs = nowMs,
                )
            ) {
                statusBanner = "正在自动重连 (${reconnectPolicy.attempts}/${reconnectPolicy.maxAutoAttempts})..."
                withContext(Dispatchers.IO) { NativeBridge.rdStop() }
                reconnectSeq++
                break
            }

            delay(500)
        }
    }

    LaunchedEffect(showStatsHud) {
        if (!showStatsHud) return@LaunchedEffect
        val (route, rttMs) = withContext(Dispatchers.IO) {
            session.routeKind() to NativeBridge.rttMs()
        }
        val codecName = synchronized(decoderLock) { activeDecoder?.currentCodecName().orEmpty() }
        statsSnapshot = statsTracker.snapshot(
            nowMs = SystemClock.uptimeMillis(),
            codecName = codecName,
            routeKind = route,
            width = remoteSize.first,
            height = remoteSize.second,
            rttMs = rttMs,
        )
    }

    DisposableEffect(Unit) {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            if (session.state() != 2) return@OnPrimaryClipChangedListener
            val text = cm?.primaryClip
                ?.takeIf { it.itemCount > 0 }
                ?.getItemAt(0)
                ?.coerceToText(context)
                ?.toString()
                .orEmpty()
            if (session.shouldSendLocalClip(text) &&
                !ProEngineManager.shouldSuppressClipboardEcho(text)
            ) {
                session.sendClip(text)
            }
        }
        cm?.addPrimaryClipChangedListener(listener)
        onDispose {
            cm?.removePrimaryClipChangedListener(listener)
        }
    }

    // Decoder lifecycle bound to TextureView SurfaceTexture + background H.264/audio polling loops.
    DisposableEffect(audioPlayer) {
        audioPlayer.setVolume(audioVolume)
        audioPlayer.setMuted(audioMuted)
        onDispose {
            audioPlayer.release()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            synchronized(decoderLock) {
                activeDecoder?.release()
                activeDecoder = null
                activeSurface?.release()
                activeSurface = null
            }
        }
    }

    LaunchedEffect(reconnectSeq) {
        withContext(Dispatchers.IO) {
            var lastAudioGen = 0L
            while (isActive) {
                if (!RdPollBackoffPolicy.shouldPoll(NativeBridge.rdState())) {
                    delay(RdPollBackoffPolicy.INACTIVE_DELAY_MS)
                    continue
                }
                val startMs = SystemClock.uptimeMillis()
                val pkt = NativeBridge.rdPollAudio(lastAudioGen, 100)
                val elapsedMs = (SystemClock.uptimeMillis() - startMs).coerceAtLeast(0L)
                if (pkt != null) {
                    lastAudioGen = pkt.gen
                    if (!audioMuted) {
                        audioPlayer.writePacket(pkt)
                    }
                } else {
                    val backoffMs = RdPollBackoffPolicy.nextDelayMs(
                        rdState = NativeBridge.rdState(),
                        receivedPacket = false,
                        elapsedMs = elapsedMs,
                    )
                    if (backoffMs > 0L) {
                        delay(backoffMs)
                    }
                }
            }
        }
    }

    LaunchedEffect(reconnectSeq) {
        withContext(Dispatchers.IO) {
            var lastGen = 0L
            var lastStreamW = 0
            var lastStreamH = 0
            while (isActive) {
                if (!RdPollBackoffPolicy.shouldPoll(NativeBridge.rdState())) {
                    delay(RdPollBackoffPolicy.INACTIVE_DELAY_MS)
                    continue
                }
                val startMs = SystemClock.uptimeMillis()
                val pkt = NativeBridge.rdPollH264(lastGen, 250)
                val elapsedMs = (SystemClock.uptimeMillis() - startMs).coerceAtLeast(0L)
                if (pkt != null) {
                    lastGen = pkt.gen
                    statsTracker.recordFrame(
                        timestampMs = SystemClock.uptimeMillis(),
                        byteCount = pkt.annexB.size,
                        seq = pkt.seq,
                        discontinuity = pkt.discontinuity,
                    )
                    if (pkt.width > 0 && pkt.height > 0 &&
                        (pkt.width != lastStreamW || pkt.height != lastStreamH)
                    ) {
                        lastStreamW = pkt.width
                        lastStreamH = pkt.height
                        val nextSize = pkt.width to pkt.height
                        withContext(Dispatchers.Main.immediate) {
                            if (remoteSize != nextSize) {
                                remoteSize = nextSize
                            }
                        }
                    }
                    synchronized(decoderLock) {
                        val dec = activeDecoder
                        dec?.feed(pkt)
                    }
                } else {
                    val backoffMs = RdPollBackoffPolicy.nextDelayMs(
                        rdState = NativeBridge.rdState(),
                        receivedPacket = false,
                        elapsedMs = elapsedMs,
                    )
                    if (backoffMs > 0L) {
                        delay(backoffMs)
                    }
                }
            }
        }
    }

    val touchSlopPx = remember(context) {
        ViewConfiguration.get(context).scaledTouchSlop.toFloat()
    }
    val doubleTapTimeoutMs = remember { ViewConfiguration.getDoubleTapTimeout().toLong() }
    val longPressTimeoutMs = remember { ViewConfiguration.getLongPressTimeout().toLong() }

    // Floating pill drag position in px.
    var pillOffsetX by remember { mutableFloatStateOf(24f) }
    var pillOffsetY by remember { mutableFloatStateOf(24f) }
    var pillInitialized by remember { mutableStateOf(false) }

    fun toggleStickyMod(modBit: Int, vkCode: Int) {
        val turningOn = (stickyMods and modBit) == 0
        val next = if (turningOn) stickyMods or modBit else stickyMods and modBit.inv()
        stickyMods = next
        NativeBridge.rdSendKey(vkCode, turningOn, next)
    }

    fun releaseAllStickyMods() {
        if (stickyMods != 0) {
            releaseModifierKeys(stickyMods)
            stickyMods = 0
        }
    }

    fun sendTapKey(vkCode: Int, extraMods: Int = 0) {
        val combinedMods = stickyMods or extraMods
        applyExtraMods(extraMods, true, combinedMods)
        NativeBridge.rdSendKey(vkCode, true, combinedMods)
        NativeBridge.rdSendKey(vkCode, false, combinedMods)
        applyExtraMods(extraMods, false, stickyMods)
        releaseAllStickyMods()
    }

    fun sendMacro(vararg vks: Int) {
        val last = vks.lastOrNull() ?: return
        val mods = vks.dropLast(1)
        var mask = stickyMods
        mods.forEach { vk ->
            mask = mask or vkToModBit(vk)
            NativeBridge.rdSendKey(vk, true, mask)
        }
        NativeBridge.rdSendKey(last, true, mask)
        NativeBridge.rdSendKey(last, false, mask)
        mods.asReversed().forEach { vk ->
            mask = mask and vkToModBit(vk).inv()
            NativeBridge.rdSendKey(vk, false, mask)
        }
        releaseAllStickyMods()
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
            val containerW = constraints.maxWidth.toFloat().coerceAtLeast(1f)
            val containerH = constraints.maxHeight.toFloat().coerceAtLeast(1f)

            if (!pillInitialized) {
                pillOffsetX = (containerW - with(density) { 290.dp.toPx() }).coerceAtLeast(16f)
                pillOffsetY = with(density) { 16.dp.toPx() }
                pillInitialized = true
            }
            LaunchedEffect(containerW, containerH) {
                pillOffsetX = pillOffsetX.coerceIn(0f, (containerW - 160f).coerceAtLeast(0f))
                pillOffsetY = pillOffsetY.coerceIn(0f, (containerH - 80f).coerceAtLeast(0f))
            }

            val containRect = remember(containerW, containerH, remoteSize) {
                VideoCodecUtil.computeContainRect(
                    containerW,
                    containerH,
                    remoteSize.first.coerceAtLeast(1),
                    remoteSize.second.coerceAtLeast(1),
                )
            }
            val rectLeft = containRect[0]
            val rectTop = containRect[1]
            // Center-symmetric contain invariant works for both [l,t,w,h] and [l,t,r,b].
            val rectW = (containerW - 2f * rectLeft).coerceAtLeast(1f)
            val rectH = (containerH - 2f * rectTop).coerceAtLeast(1f)

            // Read renderTick to stay synchronized with TouchTrackpadController zoom/pan/cursor.
            val currentTick = renderTick
            val zoom = remember(currentTick) { controller.zoomScale.coerceAtLeast(1f) }
            val panX = remember(currentTick) { controller.panX }
            val panY = remember(currentTick) { controller.panY }

            LaunchedEffect(containerW, containerH, rectW, rectH) {
                val (maxX, maxY) = controller.computeMaxPan(containerW, containerH, rectW, rectH)
                controller.updatePan(0f, 0f, maxX, maxY)
                renderTick++
            }

            activity.viewportWidthPx = containerW
            activity.viewportHeightPx = containerH
            activity.viewportContainRect = containRect
            activity.viewportZoom = zoom
            activity.viewportPanX = panX
            activity.viewportPanY = panY

            val fittedWidthDp = with(density) { rectW.toDp() }
            val fittedHeightDp = with(density) { rectH.toDp() }

            // Video viewport positioned at containRect and transformed by zoomScale/panX/panY.
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer {
                        scaleX = zoom
                        scaleY = zoom
                        translationX = panX
                        translationY = panY
                    },
            ) {
                AndroidView(
                    modifier = Modifier
                        .offset { IntOffset(rectLeft.roundToInt(), rectTop.roundToInt()) }
                        .size(fittedWidthDp, fittedHeightDp),
                    factory = { ctx ->
                        TextureView(ctx).apply {
                            isOpaque = true
                            surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                                override fun onSurfaceTextureAvailable(
                                    surfaceTexture: SurfaceTexture,
                                    width: Int,
                                    height: Int,
                                ) {
                                    val surf = Surface(surfaceTexture)
                                    synchronized(decoderLock) {
                                        activeDecoder?.release()
                                        activeSurface?.release()
                                        activeSurface = surf
                                        activeDecoder = VideoDecoder(
                                            surface = surf,
                                            onResolutionChanged = { w, h ->
                                                if (w > 0 && h > 0) {
                                                    activity.runOnMainThread {
                                                        if (remoteSize.first != w || remoteSize.second != h) {
                                                            remoteSize = w to h
                                                        }
                                                    }
                                                }
                                            },
                                            onRequestKeyframe = {
                                                NativeBridge.rdRequestKeyframe()
                                            },
                                            onFrameDropped = {
                                                statsTracker.recordDroppedFrame()
                                            },
                                        )
                                    }
                                    NativeBridge.rdRequestKeyframe()
                                }

                                override fun onSurfaceTextureSizeChanged(
                                    surfaceTexture: SurfaceTexture,
                                    width: Int,
                                    height: Int,
                                ) = Unit

                                override fun onSurfaceTextureDestroyed(
                                    surfaceTexture: SurfaceTexture,
                                ): Boolean {
                                    synchronized(decoderLock) {
                                        activeDecoder?.release()
                                        activeDecoder = null
                                        activeSurface?.release()
                                        activeSurface = null
                                    }
                                    return true
                                }

                                override fun onSurfaceTextureUpdated(surfaceTexture: SurfaceTexture) = Unit
                            }
                        }
                    },
                )
            }

            // Gesture surface overlay driving TouchTrackpadController via RdGestureStateMachine.
            val viewport = ViewportTransform(
                containerW = containerW,
                containerH = containerH,
                rectLeft = rectLeft,
                rectTop = rectTop,
                rectW = rectW,
                rectH = rectH,
            )
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .pointerInput(controlMode, containerW, containerH, rectLeft, rectTop, rectW, rectH) {
                        coroutineScope {
                            val gestureState = RdGestureStateMachine(
                                controller = controller,
                                touchSlopPx = touchSlopPx,
                                doubleTapTimeoutMs = doubleTapTimeoutMs,
                                longPressTimeoutMs = longPressTimeoutMs,
                            )
                            awaitEachGesture {
                                var firstDown: PointerInputChange
                                while (true) {
                                    val candidate = awaitFirstDown(requireUnconsumed = false)
                                    if (candidate.type == PointerType.Touch) {
                                        firstDown = candidate
                                        break
                                    }
                                    // Non-touch pointers (Mouse/Stylus) are routed via Activity MotionEvent dispatch.
                                    do {
                                        val ev = awaitPointerEvent()
                                    } while (ev.changes.any { it.pressed && it.type != PointerType.Touch })
                                }
                                val downTimeMs = SystemClock.uptimeMillis()
                                val timerPlan = gestureState.onDown(
                                    pos = GesturePoint(firstDown.position.x, firstDown.position.y),
                                    nowMs = downTimeMs,
                                    controlMode = controlMode,
                                )
                                var longPressJob: Job? = if (timerPlan.scheduleLongPress) {
                                    launch {
                                        delay(gestureState.longPressTimeoutMs)
                                        if (gestureState.onLongPressTimeout(SystemClock.uptimeMillis())) {
                                            renderTick++
                                        }
                                    }
                                } else {
                                    null
                                }
                                var directTouchJob: Job? = if (timerPlan.scheduleDirectTouchCommit) {
                                    launch {
                                        delay(gestureState.directTouchDisambiguationMs)
                                        if (gestureState.onDirectTouchCommitTimeout(viewport)) {
                                            renderTick++
                                        }
                                    }
                                } else {
                                    null
                                }

                                try {
                                    while (true) {
                                        val event = awaitPointerEvent()
                                        val pressed = event.changes.filter {
                                            it.pressed && it.type == PointerType.Touch
                                        }
                                        val frameRes = gestureState.onPointerFrame(
                                            pressed = pressed.map {
                                                GesturePoint(it.position.x, it.position.y)
                                            },
                                            nowMs = SystemClock.uptimeMillis(),
                                            viewport = viewport,
                                            touchpadSensitivity = touchpadSensitivity,
                                            scrollSensitivity = scrollSensitivity,
                                            naturalScroll = naturalScroll,
                                        )
                                        if (frameRes.cancelLongPress) {
                                            longPressJob?.cancel()
                                            longPressJob = null
                                        }
                                        if (frameRes.cancelDirectTouchCommit) {
                                            directTouchJob?.cancel()
                                            directTouchJob = null
                                        }
                                        dragVisualActive = gestureState.dragVisualActive
                                        if (frameRes.renderChanged) {
                                            renderTick++
                                        }
                                        if (pressed.isEmpty() || frameRes.gestureFinished) {
                                            break
                                        }
                                        pressed.forEach { it.consume() }
                                    }
                                } finally {
                                    longPressJob?.cancel()
                                    directTouchJob?.cancel()
                                    if (gestureState.cancelActiveGesture()) {
                                        dragVisualActive = gestureState.dragVisualActive
                                        renderTick++
                                    }
                                }
                            }
                        }
                    },
            )

            // Crisp local cursor indicator drawn in TRACKPAD mode.
            if (controlMode == ControlMode.TRACKPAD) {
                Canvas(modifier = Modifier.fillMaxSize()) {
                    @Suppress("UNUSED_EXPRESSION")
                    renderTick
                    val normX = (controller.cursorX / TouchTrackpadController.COORD_MAX.toFloat()).coerceIn(0f, 1f)
                    val normY = (controller.cursorY / TouchTrackpadController.COORD_MAX.toFloat()).coerceIn(0f, 1f)
                    val unscaledX = rectLeft + normX * rectW
                    val unscaledY = rectTop + normY * rectH
                    val cx = (unscaledX - containerW / 2f) * zoom + containerW / 2f + panX
                    val cy = (unscaledY - containerH / 2f) * zoom + containerH / 2f + panY

                    val pointerPath = Path().apply {
                        moveTo(cx, cy)
                        lineTo(cx, cy + 28f)
                        lineTo(cx + 7.5f, cy + 21.5f)
                        lineTo(cx + 13.5f, cy + 32f)
                        lineTo(cx + 18f, cy + 29.5f)
                        lineTo(cx + 12f, cy + 19f)
                        lineTo(cx + 21f, cy + 18.5f)
                        close()
                    }
                    drawPath(
                        path = pointerPath,
                        color = Color(0xCC0D1117),
                        style = Stroke(width = 4.5f),
                    )
                    drawPath(
                        path = pointerPath,
                        color = if (dragVisualActive) Color(0xFF64B5F6) else Color.White,
                    )
                    if (dragVisualActive) {
                        drawCircle(
                            color = Color(0xAA64B5F6),
                            radius = 16f,
                            center = Offset(cx, cy),
                            style = Stroke(width = 2.5f),
                        )
                    }
                }
            }

            // Connection / status chip if connecting, error, or action feedback.
            val topStatusText = statusBanner ?: when (rdState) {
                0 -> "连接桌面中..."
                1 -> "连接中 · $hostName"
                2 -> null
                3 -> null
                4 -> "错误: $rdError"
                else -> if (rdError.isNotEmpty()) rdError else "准备中..."
            }
            if (topStatusText != null) {
                Surface(
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .statusBarsPadding()
                        .padding(top = 12.dp)
                        .trackOverlayBounds(activity, "topStatus"),
                    shape = RoundedCornerShape(999.dp),
                    color = Color(0xCC161B22),
                    tonalElevation = 4.dp,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = topStatusText,
                            color = Color.White,
                            style = MaterialTheme.typography.labelMedium,
                        )
                        if (rdState == 4 && statusBanner == null) {
                            Text(
                                text = "重试",
                                color = Color(0xFF64B5F6),
                                style = MaterialTheme.typography.labelMedium,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier
                                    .clip(RoundedCornerShape(999.dp))
                                    .background(Color(0x3364B5F6))
                                    .clickable {
                                        reconnectPolicy.resetForManualRetry()
                                        NativeBridge.rdStop()
                                        reconnectSeq++
                                    }
                                    .padding(horizontal = 8.dp, vertical = 2.dp),
                            )
                        }
                    }
                }
            }

            // Top-start zoom reset & quick multi-display switcher badges.
            val currentDisplaysList = displaysSnapshot.displays
            if (zoom > 1.01f || currentDisplaysList.size > 1) {
                Row(
                    modifier = Modifier
                        .align(Alignment.TopStart)
                        .statusBarsPadding()
                        .padding(start = 12.dp, top = 12.dp)
                        .trackOverlayBounds(activity, "topControls"),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (zoom > 1.01f) {
                        Surface(
                            shape = RoundedCornerShape(999.dp),
                            color = Color(0xCC161B22),
                            tonalElevation = 4.dp,
                            modifier = Modifier
                                .border(1.dp, Color(0x5564B5F6), RoundedCornerShape(999.dp))
                                .clickable {
                                    controller.resetZoom()
                                    renderTick++
                                },
                        ) {
                            Text(
                                text = "${String.format(Locale.US, "%.1f", zoom)}× · 重置缩放",
                                color = Color(0xFF90CAF9),
                                style = MaterialTheme.typography.labelMedium,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            )
                        }
                    }
                    if (currentDisplaysList.size > 1) {
                        val activeIdx = currentDisplaysList.indexOfFirst {
                            it.id == displaysSnapshot.activeDisplayId
                        }.let { if (it >= 0) it else 0 }
                        val activeDisp = currentDisplaysList[activeIdx]
                        Box {
                            Surface(
                                shape = RoundedCornerShape(999.dp),
                                color = Color(0xCC161B22),
                                tonalElevation = 4.dp,
                                modifier = Modifier
                                    .border(1.dp, Color(0x44FFFFFF), RoundedCornerShape(999.dp))
                                    .clickable { showDisplayMenu = true },
                            ) {
                                Text(
                                    text = "屏幕 ${activeIdx + 1}/${currentDisplaysList.size}: ${activeDisp.name} ▾",
                                    color = Color.White,
                                    style = MaterialTheme.typography.labelMedium,
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                                )
                            }
                            DropdownMenu(
                                expanded = showDisplayMenu,
                                onDismissRequest = { showDisplayMenu = false },
                            ) {
                                currentDisplaysList.forEach { d ->
                                    val isCur = d.id == displaysSnapshot.activeDisplayId
                                    DropdownMenuItem(
                                        text = {
                                            Text(
                                                text = (if (isCur) "✓ " else "") +
                                                    "${d.name} (${d.width}×${d.height})",
                                            )
                                        },
                                        onClick = {
                                            showDisplayMenu = false
                                            selectDisplay(d)
                                        },
                                    )
                                }
                            }
                        }
                    }
                }
            }

            // Compact live stream telemetry HUD overlay (toggled from control panel).
            if (showStatsHud) {
                Surface(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .statusBarsPadding()
                        .padding(end = 12.dp, top = 56.dp)
                        .trackOverlayBounds(activity, "statsHud"),
                    shape = RoundedCornerShape(10.dp),
                    color = Color(0xBF0F141B),
                    tonalElevation = 4.dp,
                ) {
                    Column(
                        modifier = Modifier
                            .border(1.dp, Color(0x33FFFFFF), RoundedCornerShape(10.dp))
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = RdTelemetryFormatter.formatPrimaryLine(statsSnapshot),
                            color = Color(0xFF90CAF9),
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = RdTelemetryFormatter.formatSecondaryLine(statsSnapshot),
                            color = Color.White,
                            fontSize = 10.sp,
                        )
                        Text(
                            text = RdTelemetryFormatter.formatCodecLine(statsSnapshot),
                            color = Color(0xFF9BA7B4),
                            fontSize = 10.sp,
                        )
                    }
                }
            }

            // Draggable floating control pill (quick actions / expanded panel).
            Box(
                modifier = Modifier
                    .offset {
                        IntOffset(
                            pillOffsetX.roundToInt().coerceIn(
                                0,
                                (containerW - 160f).roundToInt().coerceAtLeast(0),
                            ),
                            pillOffsetY.roundToInt().coerceIn(
                                0,
                                (containerH - 80f).roundToInt().coerceAtLeast(0),
                            ),
                        )
                    }
                    .trackOverlayBounds(activity, "floatingControl")
                    .pointerInput(containerW, containerH) {
                        detectDragGestures { change, dragAmount ->
                            change.consume()
                            pillOffsetX = (pillOffsetX + dragAmount.x)
                                .coerceIn(0f, (containerW - 160f).coerceAtLeast(0f))
                            pillOffsetY = (pillOffsetY + dragAmount.y)
                                .coerceIn(0f, (containerH - 80f).coerceAtLeast(0f))
                        }
                    },
            ) {
                if (!showPanel) {
                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = Color(0xD41B222C),
                        tonalElevation = 6.dp,
                        modifier = Modifier.border(
                            1.dp,
                            Color(0x44FFFFFF),
                            RoundedCornerShape(999.dp),
                        ),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(8.dp)
                                    .background(
                                        when (rdState) {
                                            2, 3 -> Color(0xFF4CAF50)
                                            4 -> Color(0xFFE53935)
                                            else -> Color(0xFFFFB74D)
                                        },
                                        CircleShape,
                                    ),
                            )
                            PillQuickChip(
                                label = "输入法",
                                active = showImeBar,
                                onClick = {
                                    val next = !showImeBar
                                    showImeBar = next
                                    if (next) showVirtualKeyboard = false
                                },
                            )
                            PillQuickChip(
                                label = "PC键盘",
                                active = showVirtualKeyboard,
                                onClick = {
                                    val next = !showVirtualKeyboard
                                    showVirtualKeyboard = next
                                    if (next) showImeBar = false
                                },
                            )
                            PillQuickChip(
                                label = if (audioMuted) {
                                    stringResource(R.string.rd_audio_local_mute)
                                } else {
                                    stringResource(R.string.rd_audio_local_unmute)
                                },
                                active = !audioMuted,
                                onClick = { toggleLocalAudioMute() },
                            )
                            PillQuickChip(
                                label = if (isLandscape) "切竖屏" else "切横屏",
                                active = false,
                                onClick = { toggleOrientation() },
                            )
                            PillQuickChip(
                                label = "更多",
                                active = false,
                                onClick = { showPanel = true },
                            )
                        }
                    }
                } else {
                    val maxPanelHeightDp = with(density) { (containerH * 0.85f).toDp() }
                    Surface(
                        shape = RoundedCornerShape(18.dp),
                        color = Color(0xE6161B22),
                        tonalElevation = 8.dp,
                        modifier = Modifier
                            .width(320.dp)
                            .heightIn(max = maxPanelHeightDp)
                            .border(1.dp, Color(0x33FFFFFF), RoundedCornerShape(18.dp)),
                    ) {
                        Column(
                            modifier = Modifier
                                .verticalScroll(rememberScrollState())
                                .padding(14.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column {
                                    Text(
                                        text = hostName,
                                        color = Color.White,
                                        style = MaterialTheme.typography.titleSmall,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = "${remoteSize.first}×${remoteSize.second} · ${if (isMacPeer) "macOS" else "桌面端"}",
                                        color = Color(0xFF9BA7B4),
                                        style = MaterialTheme.typography.labelSmall,
                                    )
                                }
                                OutlinedButton(
                                    onClick = { showPanel = false },
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                ) {
                                    Text("收起", fontSize = 12.sp)
                                }
                            }

                            // Trackpad / Direct + Orientation toggle
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                FilledTonalButton(
                                    onClick = {
                                        controller.cancelDirectTouch()
                                        controller.setDragActive(false)
                                        dragVisualActive = false
                                        val next =
                                            if (controlMode == ControlMode.TRACKPAD) {
                                                ControlMode.DIRECT_TOUCH
                                            } else {
                                                ControlMode.TRACKPAD
                                            }
                                        controller.mode = next
                                        controlMode = next
                                        renderTick++
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(
                                        if (controlMode == ControlMode.TRACKPAD) {
                                            "切到直触"
                                        } else {
                                            "切到触控板"
                                        },
                                        fontSize = 12.sp,
                                    )
                                }
                                FilledTonalButton(
                                    onClick = { toggleOrientation() },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (isLandscape) "切换竖屏" else "切换横屏", fontSize = 12.sp)
                                }
                            }

                            // Soft IME + Virtual PC Keyboard toggles
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                FilledTonalButton(
                                    onClick = {
                                        val next = !showImeBar
                                        showImeBar = next
                                        if (next) showVirtualKeyboard = false
                                        showPanel = false
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (showImeBar) "隐藏输入法" else "系统输入法", fontSize = 12.sp)
                                }
                                FilledTonalButton(
                                    onClick = {
                                        val next = !showVirtualKeyboard
                                        showVirtualKeyboard = next
                                        if (next) showImeBar = false
                                        showPanel = false
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (showVirtualKeyboard) "隐藏PC键盘" else "PC 虚拟键盘", fontSize = 12.sp)
                                }
                            }

                            // Display switcher
                            val currentDisplays = displaysSnapshot.displays
                            LaunchedEffect(showPanel) {
                                if (showPanel) {
                                    withContext(Dispatchers.IO) { NativeBridge.rdDisplays() }?.let { snap ->
                                        if (snap.displays.isNotEmpty()) {
                                            displaysSnapshot = snap
                                        }
                                    }
                                }
                            }
                            if (currentDisplays.isNotEmpty()) {
                                Text(
                                    text = "显示器切换",
                                    color = Color(0xFF9BA7B4),
                                    style = MaterialTheme.typography.labelSmall,
                                )
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    currentDisplays.forEach { d ->
                                        val selected = d.id == displaysSnapshot.activeDisplayId
                                        FilterChip(
                                            selected = selected,
                                            onClick = { selectDisplay(d) },
                                            label = {
                                                Text(
                                                    "${d.name} (${d.width}×${d.height})",
                                                    fontSize = 11.sp,
                                                )
                                            },
                                        )
                                    }
                                }
                            }

                            // Quality preset selector (all H.264 presets matching Rust rd_viewer)
                            Text(
                                text = "画质预设",
                                color = Color(0xFF9BA7B4),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Column(
                                modifier = Modifier.fillMaxWidth(),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                ExternalPointerPolicy.RD_QUALITY_PRESETS.chunked(3).forEach { rowPresets ->
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    ) {
                                        rowPresets.forEach { (key, label) ->
                                            FilterChip(
                                                selected = preset == key,
                                                onClick = {
                                                    preset = key
                                                    prefs.remoteDesktopPreset = key
                                                    NativeBridge.rdSetPreset(key)
                                                    statusBanner = "画质: $label"
                                                },
                                                label = { Text(label, fontSize = 11.sp) },
                                                modifier = Modifier.weight(1f),
                                            )
                                        }
                                    }
                                }
                            }

                            // Sensitivity & scroll controls
                            Text(
                                text = "触控灵敏度 (${String.format(Locale.US, "%.1f", touchpadSensitivity)}×)",
                                color = Color(0xFF9BA7B4),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Slider(
                                value = touchpadSensitivity,
                                onValueChange = {
                                    val clamped = Prefs.clampSensitivity(it)
                                    touchpadSensitivity = clamped
                                    prefs.touchpadSensitivity = clamped
                                },
                                valueRange = Prefs.MIN_SENSITIVITY..Prefs.MAX_SENSITIVITY,
                            )

                            Text(
                                text = "双指滚轮灵敏度 (${String.format(Locale.US, "%.1f", scrollSensitivity)}×)",
                                color = Color(0xFF9BA7B4),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Slider(
                                value = scrollSensitivity,
                                onValueChange = {
                                    val clamped = Prefs.clampSensitivity(it)
                                    scrollSensitivity = clamped
                                    prefs.scrollSensitivity = clamped
                                },
                                valueRange = Prefs.MIN_SENSITIVITY..Prefs.MAX_SENSITIVITY,
                            )

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("自然滚动", color = Color.White, fontSize = 12.sp)
                                Switch(
                                    checked = naturalScroll,
                                    onCheckedChange = {
                                        naturalScroll = it
                                        prefs.naturalScroll = it
                                    },
                                )
                            }

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = stringResource(R.string.rd_audio_cap_title),
                                        color = Color.White,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Medium,
                                    )
                                    Text(
                                        text = stringResource(R.string.rd_audio_cap_subtitle),
                                        color = Color(0xFF9BA7B4),
                                        fontSize = 10.sp,
                                    )
                                }
                                Spacer(Modifier.width(8.dp))
                                Switch(
                                    checked = rdAudioEnabled,
                                    onCheckedChange = { nextEnabled ->
                                        rdAudioEnabled = nextEnabled
                                        prefs.rdAudioEnabled = nextEnabled
                                        session.setRdAudioEnabled(nextEnabled)
                                        val nextMuted = !nextEnabled
                                        audioMuted = nextMuted
                                        audioPlayer.setMuted(nextMuted)
                                        statusBanner = if (rdState in 2..3) {
                                            if (nextEnabled) {
                                                "已开启远程音频流（重连画面后生效）"
                                            } else {
                                                "已关闭远程音频流（已静音，重连画面后生效）"
                                            }
                                        } else {
                                            if (nextEnabled) "已开启远程音频流" else "已关闭远程音频流"
                                        }
                                    },
                                )
                            }

                            // Audio volume slider + Stats HUD toggle
                            Text(
                                text = "远控音量 (${(audioVolume * 100f).roundToInt()}%)",
                                color = Color(0xFF9BA7B4),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Slider(
                                value = audioVolume,
                                onValueChange = {
                                    val clamped = Prefs.clampVolume(it)
                                    audioVolume = clamped
                                    prefs.rdAudioVolume = clamped
                                    audioPlayer.setVolume(clamped)
                                },
                                valueRange = 0f..1f,
                            )

                            // Clipboard sync, audio mute, stats HUD & disconnect
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                FilterChip(
                                    selected = audioMuted,
                                    onClick = { toggleLocalAudioMute() },
                                    label = {
                                        Text(
                                            if (audioMuted) "静音" else "声音",
                                            fontSize = 11.sp,
                                        )
                                    },
                                )
                                FilterChip(
                                    selected = showStatsHud,
                                    onClick = {
                                        val next = !showStatsHud
                                        showStatsHud = next
                                        prefs.rdShowStatsHud = next
                                    },
                                    label = { Text("状态HUD", fontSize = 11.sp) },
                                )
                                OutlinedButton(
                                    onClick = {
                                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                                        val localText = cm.primaryClip
                                            ?.takeIf { it.itemCount > 0 }
                                            ?.getItemAt(0)
                                            ?.coerceToText(context)
                                            ?.toString()
                                            .orEmpty()
                                        val ok = if (localText.isNotEmpty()) session.sendClip(localText) else false
                                        val incoming = session.takeClips()
                                        if (incoming.isNotEmpty()) {
                                            val latest = incoming.last()
                                            if (latest.isNotEmpty()) {
                                                session.markRemoteClipApplied(latest)
                                                cm.setPrimaryClip(ClipData.newPlainText("Tetherly", latest))
                                            }
                                        }
                                        statusBanner = when {
                                            incoming.isNotEmpty() && ok -> "剪贴板已双向同步"
                                            incoming.isNotEmpty() -> "已拉取电脑剪贴板"
                                            ok -> "已发送手机剪贴板"
                                            else -> "剪贴板为空"
                                        }
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text("剪贴板", fontSize = 12.sp)
                                }
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                OutlinedButton(
                                    onClick = {
                                        reconnectPolicy.resetForManualRetry()
                                        NativeBridge.rdStop()
                                        reconnectSeq++
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text("重连画面", fontSize = 12.sp)
                                }
                                Button(
                                    onClick = {
                                        controller.cancelDirectTouch()
                                        controller.setDragActive(false)
                                        onDisconnect()
                                    },
                                    colors = ButtonDefaults.buttonColors(
                                        containerColor = Color(0xFFB71C1C),
                                        contentColor = Color.White,
                                    ),
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text("断开", fontSize = 12.sp)
                                }
                            }
                        }
                    }
                }
            }

            // Native Android IME bridge + sticky modifiers bar
            RemoteImeBridgeField(
                activity = activity,
                visible = showImeBar,
                stickyMods = stickyMods,
                onComposingChanged = { composing -> activity.imeComposing = composing },
                onCommitText = { committed ->
                    // When Ctrl/Alt/Win sticky modifiers are active and user types single ASCII key,
                    // dispatch real Win32 VK + modifiers instead of Unicode so Ctrl+C / Win+R work!
                    if ((stickyMods and (MOD_CTRL or MOD_ALT or MOD_WIN)) != 0 && committed.length == 1) {
                        val mapped = asciiCharToWinVk(committed[0])
                        if (mapped != null) {
                            val (vk, needShift) = mapped
                            val extra = if (needShift) MOD_SHIFT else 0
                            sendTapKey(vk, extraMods = extra)
                            return@RemoteImeBridgeField
                        }
                    }
                    commitImeText(committed, stickyMods)
                    releaseAllStickyMods()
                },
                onTapControlVk = { vk -> sendTapKey(vk) },
                onToggleMod = { bit, vk -> toggleStickyMod(bit, vk) },
                onSendMacro = { vks -> sendMacro(*vks) },
                onClose = {
                    showImeBar = false
                    activity.imeComposing = false
                },
                isMacPeer = isMacPeer,
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .trackOverlayBounds(activity, "imeBar"),
            )

            // Built-in simulated PC virtual keyboard (Esc / F1-F12 / QWERTY / Ctrl / Alt / Win)
            if (showVirtualKeyboard) {
                SimulatedPcKeyboardPanel(
                    stickyMods = stickyMods,
                    isMacPeer = isMacPeer,
                    onToggleMod = { bit, vk -> toggleStickyMod(bit, vk) },
                    onTapKey = { vk -> sendTapKey(vk) },
                    onSendMacro = { vks -> sendMacro(*vks) },
                    onSwitchToIme = {
                        showVirtualKeyboard = false
                        showImeBar = true
                    },
                    onClose = { showVirtualKeyboard = false },
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .trackOverlayBounds(activity, "pcKeyboard"),
                )
            }
        }
    }
}

@Composable
private fun Modifier.trackOverlayBounds(
    activity: RemoteDesktopActivity,
    key: String,
): Modifier {
    DisposableEffect(activity, key) {
        onDispose {
            activity.unregisterOverlayBounds(key)
        }
    }
    return this.onGloballyPositioned { coords ->
        val rect = coords.boundsInWindow()
        activity.registerOverlayBounds(key, rect.left, rect.top, rect.right, rect.bottom)
    }
}

@Composable
private fun PillQuickChip(label: String, active: Boolean, onClick: () -> Unit) {
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(if (active) Color(0xFF1E88E5) else Color(0xFF28313D))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp, vertical = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = Color.White,
            fontSize = 11.sp,
            fontWeight = FontWeight.Medium,
        )
    }
}

private fun commitImeText(text: String, stickyMods: Int) {
    // Handle embedded newlines as Return key events so multi-line IME commits work cleanly.
    var idx = 0
    while (idx < text.length) {
        val nl = text.indexOf('\n', idx)
        if (nl < 0) {
            val chunk = text.substring(idx)
            if (chunk.isNotEmpty()) NativeBridge.rdSendText(chunk)
            break
        } else {
            val chunk = text.substring(idx, nl)
            if (chunk.isNotEmpty()) NativeBridge.rdSendText(chunk)
            NativeBridge.rdSendKey(VK_RETURN, true, stickyMods)
            NativeBridge.rdSendKey(VK_RETURN, false, stickyMods)
            idx = nl + 1
        }
    }
}

private fun vkToModBit(vk: Int): Int = when (vk) {
    VK_SHIFT -> MOD_SHIFT
    VK_CONTROL -> MOD_CTRL
    VK_MENU -> MOD_ALT
    VK_LWIN -> MOD_WIN
    else -> 0
}

private fun applyExtraMods(extraMods: Int, down: Boolean, modsMask: Int) {
    if ((extraMods and MOD_CTRL) != 0) NativeBridge.rdSendKey(VK_CONTROL, down, modsMask)
    if ((extraMods and MOD_ALT) != 0) NativeBridge.rdSendKey(VK_MENU, down, modsMask)
    if ((extraMods and MOD_SHIFT) != 0) NativeBridge.rdSendKey(VK_SHIFT, down, modsMask)
    if ((extraMods and MOD_WIN) != 0) NativeBridge.rdSendKey(VK_LWIN, down, modsMask)
}

private fun releaseModifierKeys(modsMask: Int) {
    if ((modsMask and MOD_CTRL) != 0) NativeBridge.rdSendKey(VK_CONTROL, false, 0)
    if ((modsMask and MOD_ALT) != 0) NativeBridge.rdSendKey(VK_MENU, false, 0)
    if ((modsMask and MOD_SHIFT) != 0) NativeBridge.rdSendKey(VK_SHIFT, false, 0)
    if ((modsMask and MOD_WIN) != 0) NativeBridge.rdSendKey(VK_LWIN, false, 0)
}

private fun buildModsFromKeyEvent(ev: KeyEvent): Int {
    var mods = 0
    if (ev.isShiftPressed) mods = mods or MOD_SHIFT
    if (ev.isCtrlPressed) mods = mods or MOD_CTRL
    if (ev.isAltPressed) mods = mods or MOD_ALT
    if (ev.isMetaPressed) mods = mods or MOD_WIN
    return mods
}

private fun isNonPrintableControlKey(keyCode: Int): Boolean = when (keyCode) {
    KeyEvent.KEYCODE_DEL,
    KeyEvent.KEYCODE_FORWARD_DEL,
    KeyEvent.KEYCODE_ENTER,
    KeyEvent.KEYCODE_NUMPAD_ENTER,
    KeyEvent.KEYCODE_ESCAPE,
    KeyEvent.KEYCODE_TAB,
    KeyEvent.KEYCODE_INSERT,
    KeyEvent.KEYCODE_DPAD_LEFT,
    KeyEvent.KEYCODE_DPAD_UP,
    KeyEvent.KEYCODE_DPAD_RIGHT,
    KeyEvent.KEYCODE_DPAD_DOWN,
    KeyEvent.KEYCODE_MOVE_HOME,
    KeyEvent.KEYCODE_MOVE_END,
    KeyEvent.KEYCODE_PAGE_UP,
    KeyEvent.KEYCODE_PAGE_DOWN,
    KeyEvent.KEYCODE_NUM_LOCK,
    KeyEvent.KEYCODE_SYSRQ,
    KeyEvent.KEYCODE_SCROLL_LOCK,
    KeyEvent.KEYCODE_BREAK,
    KeyEvent.KEYCODE_MENU,
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> true
    else -> false
}

internal fun androidKeyCodeToVk(keyCode: Int): Int? = when (keyCode) {
    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x41 + (keyCode - KeyEvent.KEYCODE_A)
    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> 0x30 + (keyCode - KeyEvent.KEYCODE_0)
    in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 -> 0x60 + (keyCode - KeyEvent.KEYCODE_NUMPAD_0)
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x70 + (keyCode - KeyEvent.KEYCODE_F1)
    KeyEvent.KEYCODE_NUMPAD_MULTIPLY -> VK_MULTIPLY
    KeyEvent.KEYCODE_NUMPAD_ADD -> VK_ADD
    KeyEvent.KEYCODE_NUMPAD_SUBTRACT -> VK_SUBTRACT
    KeyEvent.KEYCODE_NUMPAD_DOT -> VK_DECIMAL
    KeyEvent.KEYCODE_NUMPAD_DIVIDE -> VK_DIVIDE
    KeyEvent.KEYCODE_NUM_LOCK -> VK_NUMLOCK
    KeyEvent.KEYCODE_SYSRQ -> VK_SNAPSHOT
    KeyEvent.KEYCODE_SCROLL_LOCK -> VK_SCROLL
    KeyEvent.KEYCODE_BREAK -> VK_PAUSE
    KeyEvent.KEYCODE_MENU -> VK_APPS
    KeyEvent.KEYCODE_SPACE -> VK_SPACE
    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> VK_RETURN
    KeyEvent.KEYCODE_DEL -> VK_BACK
    KeyEvent.KEYCODE_FORWARD_DEL -> VK_DELETE
    KeyEvent.KEYCODE_TAB -> VK_TAB
    KeyEvent.KEYCODE_ESCAPE -> VK_ESCAPE
    KeyEvent.KEYCODE_DPAD_LEFT -> VK_LEFT
    KeyEvent.KEYCODE_DPAD_UP -> VK_UP
    KeyEvent.KEYCODE_DPAD_RIGHT -> VK_RIGHT
    KeyEvent.KEYCODE_DPAD_DOWN -> VK_DOWN
    KeyEvent.KEYCODE_MOVE_HOME -> 0x24
    KeyEvent.KEYCODE_MOVE_END -> 0x23
    KeyEvent.KEYCODE_PAGE_UP -> 0x21
    KeyEvent.KEYCODE_PAGE_DOWN -> 0x22
    KeyEvent.KEYCODE_INSERT -> 0x2D
    KeyEvent.KEYCODE_SHIFT_LEFT, KeyEvent.KEYCODE_SHIFT_RIGHT -> VK_SHIFT
    KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_CTRL_RIGHT -> VK_CONTROL
    KeyEvent.KEYCODE_ALT_LEFT, KeyEvent.KEYCODE_ALT_RIGHT -> VK_MENU
    KeyEvent.KEYCODE_META_LEFT, KeyEvent.KEYCODE_META_RIGHT -> VK_LWIN
    KeyEvent.KEYCODE_CAPS_LOCK -> 0x14
    KeyEvent.KEYCODE_SEMICOLON -> 0xBA
    KeyEvent.KEYCODE_EQUALS -> 0xBB
    KeyEvent.KEYCODE_COMMA -> 0xBC
    KeyEvent.KEYCODE_MINUS -> 0xBD
    KeyEvent.KEYCODE_PERIOD -> 0xBE
    KeyEvent.KEYCODE_SLASH -> 0xBF
    KeyEvent.KEYCODE_GRAVE -> 0xC0
    KeyEvent.KEYCODE_LEFT_BRACKET -> 0xDB
    KeyEvent.KEYCODE_BACKSLASH -> 0xDC
    KeyEvent.KEYCODE_RIGHT_BRACKET -> 0xDD
    KeyEvent.KEYCODE_APOSTROPHE -> 0xDE
    else -> null
}

private data class RdPollSnapshot(
    val rdState: Int,
    val rdError: String,
    val sessionState: Int,
    val routeKind: String,
    val rttMs: Int,
    val peerPlatform: String,
    val displays: DisplaysSnapshot?,
    val clips: List<String>,
)

internal object HardwareKeyStickyPolicy {
    fun isModifierVk(vk: Int): Boolean =
        vk == VK_SHIFT || vk == VK_CONTROL || vk == VK_MENU || vk == VK_LWIN

    fun shouldClearStickyAfterKey(vk: Int, action: Int, stickyMask: Int): Boolean =
        stickyMask != 0 && action == KeyEvent.ACTION_UP && !isModifierVk(vk)
}

internal class HardwareKeyDispatchTracker {
    private val downKeyCodes = LinkedHashMap<Int, Int>()

    fun onKeyDownDispatched(
        keyCode: Int,
        vk: Int = androidKeyCodeToVk(keyCode) ?: 0,
    ) {
        downKeyCodes[keyCode] = vk
    }

    fun consumeMatchingKeyUp(keyCode: Int): Boolean =
        downKeyCodes.remove(keyCode) != null

    fun drainHeldVks(): List<Int> {
        if (downKeyCodes.isEmpty()) return emptyList()
        val vks = LinkedHashSet<Int>()
        for (vk in downKeyCodes.values) {
            if (vk != 0) {
                vks.add(vk)
            }
        }
        downKeyCodes.clear()
        return vks.toList()
    }

    fun clear() {
        downKeyCodes.clear()
    }
}
