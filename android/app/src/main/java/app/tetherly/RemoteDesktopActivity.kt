package app.tetherly

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.SurfaceTexture
import android.os.Bundle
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
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.hypot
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
private const val VK_ESCAPE = 0x1B
private const val VK_SPACE = 0x20
private const val VK_LEFT = 0x25
private const val VK_UP = 0x26
private const val VK_RIGHT = 0x27
private const val VK_DOWN = 0x28
private const val VK_DELETE = 0x2E
private const val VK_LWIN = 0x5B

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

    // Updated by Compose layout so external mouse events map accurately.
    @Volatile var viewportWidthPx: Float = 0f
    @Volatile var viewportHeightPx: Float = 0f
    @Volatile var viewportContainRect: FloatArray = floatArrayOf(0f, 0f, 1f, 1f)
    @Volatile var viewportZoom: Float = 1f
    @Volatile var viewportPanX: Float = 0f
    @Volatile var viewportPanY: Float = 0f

    @Volatile var imeComposing: Boolean = false
    @Volatile var stickyModifiersMask: Int = 0

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        hideSystemBars()

        val hostName = intent.getStringExtra(EXTRA_HOST_NAME)?.takeIf { it.isNotBlank() } ?: "远程电脑"
        val initialPreset = intent.getStringExtra(EXTRA_PRESET)?.takeIf { it.isNotBlank() } ?: "smooth"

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

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) hideSystemBars()
    }

    override fun onDestroy() {
        stopRemoteDesktop()
        super.onDestroy()
    }

    private fun hideSystemBars() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun stopRemoteDesktop() {
        if (stopped.compareAndSet(false, true)) {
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
            val down = event.action == KeyEvent.ACTION_DOWN
            if (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP) {
                val mods = buildModsFromKeyEvent(event) or stickyModifiersMask
                NativeBridge.rdSendKey(vk, down, mods)
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        val fromPointerDevice = ev.isFromSource(InputDevice.SOURCE_MOUSE) ||
            ev.isFromSource(InputDevice.SOURCE_STYLUS) ||
            ev.isFromSource(InputDevice.SOURCE_TRACKBALL)
        if (!fromPointerDevice) {
            return super.dispatchGenericMotionEvent(ev)
        }

        when (ev.actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_MOVE -> {
                mapViewPointToRemote(ev.x, ev.y)?.let { (rx, ry) ->
                    NativeBridge.rdSendMove(rx, ry)
                }
                return true
            }
            MotionEvent.ACTION_SCROLL -> {
                val dx = (ev.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
                val dy = (ev.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                if (dx != 0 || dy != 0) {
                    NativeBridge.rdSendWheel(dx, dy)
                }
                return true
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                val mask = when (ev.actionButton) {
                    MotionEvent.BUTTON_PRIMARY -> 1
                    MotionEvent.BUTTON_SECONDARY -> 2
                    MotionEvent.BUTTON_TERTIARY -> 4
                    else -> 0
                }
                if (mask != 0) {
                    mapViewPointToRemote(ev.x, ev.y)?.let { (rx, ry) ->
                        NativeBridge.rdSendMove(rx, ry)
                    }
                    NativeBridge.rdSendButton(
                        mask,
                        ev.actionMasked == MotionEvent.ACTION_BUTTON_PRESS,
                    )
                    return true
                }
            }
        }
        return super.dispatchGenericMotionEvent(ev)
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
    val session = TetherlyApp.instance.session
    val peerPlatform = remember { session.peerPlatform().lowercase() }
    val isMacPeer = peerPlatform.contains("mac") || peerPlatform.contains("darwin")

    var preset by remember { mutableStateOf(initialPreset) }
    var rdState by remember { mutableIntStateOf(NativeBridge.rdState()) }
    var rdError by remember { mutableStateOf(NativeBridge.rdLastError()) }
    var remoteSize by remember { mutableStateOf(1920 to 1080) }
    var displaysSnapshot by remember { mutableStateOf(DisplaysSnapshot(0, emptyList())) }

    var showPanel by remember { mutableStateOf(false) }
    var showKeyboard by remember { mutableStateOf(false) }
    var audioMuted by remember { mutableStateOf(false) }
    var stickyMods by remember { mutableIntStateOf(0) }
    var statusBanner by remember { mutableStateOf<String?>(null) }
    val audioPlayer = remember { RemoteAudioPlayer() }

    var imeValue by remember { mutableStateOf(TextFieldValue("")) }
    val imeFocusRequester = remember { FocusRequester() }
    val softwareKeyboard = LocalSoftwareKeyboardController.current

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
                    showKeyboard = !showKeyboard
                }
            },
        )
    }

    var controlMode by remember { mutableStateOf(controller.mode) }

    // Synchronize sticky modifiers with Activity for hardware key combos.
    LaunchedEffect(stickyMods) {
        activity.stickyModifiersMask = stickyMods
    }

    LaunchedEffect(statusBanner) {
        if (statusBanner != null) {
            delay(2_200)
            statusBanner = null
        }
    }

    LaunchedEffect(showKeyboard) {
        if (showKeyboard) {
            delay(60)
            imeFocusRequester.requestFocus()
            softwareKeyboard?.show()
        } else {
            softwareKeyboard?.hide()
        }
    }

    // Start remote desktop session and poll state / display list.
    LaunchedEffect(initialPreset) {
        val startErr = withContext(Dispatchers.IO) {
            NativeBridge.rdStart(initialPreset)
        }
        if (startErr.isNotEmpty()) {
            rdError = startErr
        }
        val sz = NativeBridge.rdScreenSize()
        if (sz.first > 0 && sz.second > 0) {
            remoteSize = sz
        }
        NativeBridge.rdDisplays()?.let { displaysSnapshot = it }

        while (isActive) {
            rdState = NativeBridge.rdState()
            rdError = NativeBridge.rdLastError()
            if (displaysSnapshot.displays.isEmpty()) {
                val snap = NativeBridge.rdDisplays()
                if (snap != null && snap.displays.isNotEmpty()) {
                    displaysSnapshot = snap
                }
            }
            val clips = session.takeClips()
            val latestClip = clips.lastOrNull { it.isNotEmpty() }
            if (latestClip != null && latestClip != session.lastRemoteClipText) {
                session.lastRemoteClipText = latestClip
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("Tetherly", latestClip))
            }
            delay(500)
        }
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
            if (text.isNotEmpty() &&
                text != session.lastRemoteClipText &&
                text != session.lastSentClipText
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
    val decoderLock = remember { Any() }
    var activeDecoder by remember { mutableStateOf<VideoDecoder?>(null) }
    var activeSurface by remember { mutableStateOf<Surface?>(null) }

    DisposableEffect(audioPlayer) {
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

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            var lastAudioGen = 0L
            while (isActive) {
                if (rdState in 2..3) {
                    val pkt = NativeBridge.rdPollAudio(lastAudioGen, 100)
                    if (pkt != null) {
                        lastAudioGen = pkt.gen
                        if (!audioMuted) {
                            audioPlayer.writePacket(pkt)
                        }
                    }
                } else {
                    delay(100)
                }
            }
        }
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            var lastGen = 0L
            while (isActive) {
                val pkt = NativeBridge.rdPollH264(lastGen, 250)
                if (pkt != null) {
                    lastGen = pkt.gen
                    if (pkt.width > 0 && pkt.height > 0 &&
                        (pkt.width != remoteSize.first || pkt.height != remoteSize.second)
                    ) {
                        remoteSize = pkt.width to pkt.height
                    }
                    synchronized(decoderLock) {
                        val dec = activeDecoder
                        dec?.feed(pkt)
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
                pillOffsetX = (containerW - with(density) { 210.dp.toPx() }).coerceAtLeast(16f)
                pillOffsetY = with(density) { 20.dp.toPx() }
                pillInitialized = true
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
                                                    remoteSize = w to h
                                                }
                                            },
                                            onRequestKeyframe = {
                                                NativeBridge.rdRequestKeyframe()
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

            // Gesture surface overlay driving TouchTrackpadController.
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .pointerInput(controlMode, containerW, containerH, rectLeft, rectTop, rectW, rectH) {
                        var lastTapUpTimeMs = 0L
                        awaitEachGesture {
                            val firstDown = awaitFirstDown(requireUnconsumed = false)
                            val downTimeMs = SystemClock.uptimeMillis()
                            var lastMoveTimeMs = downTimeMs
                            var maxPointers = 1
                            var totalTravelPx = 0f
                            var longPressTriggered = false
                            var dragStarted = false

                            val isDoubleTapCandidate =
                                controlMode == ControlMode.TRACKPAD &&
                                    (downTimeMs - lastTapUpTimeMs) <= doubleTapTimeoutMs

                            var lastSinglePos = firstDown.position
                            var prevCentroid = firstDown.position
                            var prevSpan = 0f

                            if (controlMode == ControlMode.DIRECT_TOUCH) {
                                val (nx, ny) = toNormalizedVideoCoords(
                                    firstDown.position,
                                    containerW,
                                    containerH,
                                    controller.zoomScale,
                                    controller.panX,
                                    controller.panY,
                                    rectLeft,
                                    rectTop,
                                    rectW,
                                    rectH,
                                )
                                controller.onDirectTouch(nx, ny, down = true, move = false)
                                renderTick++
                            }

                            while (true) {
                                val event = awaitPointerEvent()
                                val pressed = event.changes.filter { it.pressed }
                                if (pressed.isEmpty()) {
                                    // All pointers lifted.
                                    val upTimeMs = SystemClock.uptimeMillis()
                                    val elapsed = upTimeMs - downTimeMs

                                    if (controlMode == ControlMode.DIRECT_TOUCH &&
                                        maxPointers == 1
                                    ) {
                                        val (nx, ny) = toNormalizedVideoCoords(
                                            lastSinglePos,
                                            containerW,
                                            containerH,
                                            controller.zoomScale,
                                            controller.panX,
                                            controller.panY,
                                            rectLeft,
                                            rectTop,
                                            rectW,
                                            rectH,
                                        )
                                        controller.onDirectTouch(nx, ny, down = false, move = false)
                                        renderTick++
                                    } else {
                                        if (dragStarted) {
                                            controller.setDragActive(false)
                                            dragVisualActive = false
                                            renderTick++
                                        } else if (!longPressTriggered && totalTravelPx < touchSlopPx && elapsed < 320L) {
                                            when (maxPointers) {
                                                1 -> {
                                                    controller.onTap()
                                                    lastTapUpTimeMs = upTimeMs
                                                }
                                                2 -> controller.onTwoFingerTap()
                                                3 -> controller.onThreeFingerTap()
                                            }
                                            renderTick++
                                        }
                                    }
                                    break
                                }

                                if (pressed.size > maxPointers) {
                                    maxPointers = pressed.size
                                    if (dragStarted) {
                                        controller.setDragActive(false)
                                        dragVisualActive = false
                                    }
                                    // Initialize multi-touch baseline cleanly.
                                    prevCentroid = centroidOf(pressed.map { it.position })
                                    prevSpan = if (pressed.size >= 2) {
                                        spanOf(pressed[0].position, pressed[1].position)
                                    } else {
                                        0f
                                    }
                                }

                                val nowMs = SystemClock.uptimeMillis()
                                val dtMs = (nowMs - lastMoveTimeMs).coerceAtLeast(1L)

                                if (pressed.size == 1 && maxPointers == 1) {
                                    val p = pressed[0].position
                                    val dx = p.x - lastSinglePos.x
                                    val dy = p.y - lastSinglePos.y
                                    val stepDist = hypot(dx, dy)
                                    totalTravelPx += stepDist
                                    lastSinglePos = p

                                    if (controlMode == ControlMode.DIRECT_TOUCH) {
                                        if (stepDist > 0.25f) {
                                            val (nx, ny) = toNormalizedVideoCoords(
                                                p,
                                                containerW,
                                                containerH,
                                                controller.zoomScale,
                                                controller.panX,
                                                controller.panY,
                                                rectLeft,
                                                rectTop,
                                                rectW,
                                                rectH,
                                            )
                                            controller.onDirectTouch(nx, ny, down = false, move = true)
                                            renderTick++
                                        }
                                    } else {
                                        if (isDoubleTapCandidate && !dragStarted && totalTravelPx >= touchSlopPx) {
                                            dragStarted = true
                                            dragVisualActive = true
                                            controller.setDragActive(true)
                                        }
                                        if (!longPressTriggered && !dragStarted &&
                                            totalTravelPx < touchSlopPx &&
                                            (nowMs - downTimeMs) >= longPressTimeoutMs
                                        ) {
                                            longPressTriggered = true
                                            controller.onLongPress()
                                            renderTick++
                                        }
                                        if (stepDist > 0.25f) {
                                            controller.onPointerDelta(dx, dy, dtMs, 1.0f)
                                            renderTick++
                                        }
                                    }
                                    pressed[0].consume()
                                } else if (pressed.size >= 2) {
                                    val centroid = centroidOf(pressed.map { it.position })
                                    val cdx = centroid.x - prevCentroid.x
                                    val cdy = centroid.y - prevCentroid.y
                                    totalTravelPx += hypot(cdx, cdy)
                                    prevCentroid = centroid

                                    val span = spanOf(pressed[0].position, pressed[1].position)
                                    if (pressed.size == 2 && prevSpan > 16f && span > 16f) {
                                        val zoomFactor = span / prevSpan
                                        if (kotlin.math.abs(zoomFactor - 1f) > 0.012f) {
                                            controller.onPinchZoom(zoomFactor)
                                            prevSpan = span
                                            renderTick++
                                        } else if (hypot(cdx, cdy) > 0.5f) {
                                            controller.onTwoFingerScroll(cdx, cdy)
                                            renderTick++
                                        }
                                    } else if (prevSpan <= 16f && span > 16f) {
                                        prevSpan = span
                                    }
                                    pressed.forEach { it.consume() }
                                }

                                lastMoveTimeMs = nowMs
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
                        .padding(top = 12.dp),
                    shape = RoundedCornerShape(999.dp),
                    color = Color(0xCC161B22),
                    tonalElevation = 4.dp,
                ) {
                    Text(
                        text = topStatusText,
                        color = Color.White,
                        style = MaterialTheme.typography.labelMedium,
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                    )
                }
            }

            // Draggable floating control pill (collapsed / expanded).
            Box(
                modifier = Modifier
                    .offset {
                        IntOffset(
                            pillOffsetX.roundToInt().coerceIn(
                                0,
                                (containerW - 120f).roundToInt().coerceAtLeast(0),
                            ),
                            pillOffsetY.roundToInt().coerceIn(
                                0,
                                (containerH - 80f).roundToInt().coerceAtLeast(0),
                            ),
                        )
                    }
                    .pointerInput(containerW, containerH) {
                        detectDragGestures { change, dragAmount ->
                            change.consume()
                            pillOffsetX = (pillOffsetX + dragAmount.x)
                                .coerceIn(0f, (containerW - 120f).coerceAtLeast(0f))
                            pillOffsetY = (pillOffsetY + dragAmount.y)
                                .coerceIn(0f, (containerH - 80f).coerceAtLeast(0f))
                        }
                    },
            ) {
                if (!showPanel) {
                    Surface(
                        onClick = { showPanel = true },
                        shape = RoundedCornerShape(999.dp),
                        color = Color(0xCC1B222C),
                        tonalElevation = 6.dp,
                        modifier = Modifier.border(
                            1.dp,
                            Color(0x44FFFFFF),
                            RoundedCornerShape(999.dp),
                        ),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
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
                            Text(
                                text = if (controlMode == ControlMode.TRACKPAD) {
                                    "触控板 · 控制"
                                } else {
                                    "直触 · 控制"
                                },
                                color = Color.White,
                                style = MaterialTheme.typography.labelLarge,
                            )
                        }
                    }
                } else {
                    Surface(
                        shape = RoundedCornerShape(18.dp),
                        color = Color(0xE6161B22),
                        tonalElevation = 8.dp,
                        modifier = Modifier
                            .width(308.dp)
                            .border(1.dp, Color(0x33FFFFFF), RoundedCornerShape(18.dp)),
                    ) {
                        Column(
                            modifier = Modifier.padding(14.dp),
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

                            // Trackpad / Direct + Keyboard toggle
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                FilledTonalButton(
                                    onClick = {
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
                                    onClick = {
                                        showKeyboard = !showKeyboard
                                        showPanel = false
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (showKeyboard) "隐藏键盘" else "打开键盘", fontSize = 12.sp)
                                }
                            }

                            // Display switcher
                            val currentDisplays = displaysSnapshot.displays
                            LaunchedEffect(showPanel) {
                                if (showPanel) {
                                    NativeBridge.rdDisplays()?.let { displaysSnapshot = it }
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
                                            onClick = {
                                                NativeBridge.rdSwitchDisplay(d.id)
                                                NativeBridge.rdDisplays()?.let { displaysSnapshot = it }
                                                val sz = NativeBridge.rdScreenSize()
                                                if (sz.first > 0 && sz.second > 0) {
                                                    remoteSize = sz
                                                }
                                                statusBanner = "已切换至 ${d.name}"
                                            },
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

                            // Quality preset selector
                            Text(
                                text = "画质预设",
                                color = Color(0xFF9BA7B4),
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                listOf(
                                    "auto" to "自动",
                                    "smooth" to "流畅",
                                    "balanced" to "均衡",
                                    "sharp" to "高清",
                                ).forEach { (key, label) ->
                                    FilterChip(
                                        selected = preset == key,
                                        onClick = {
                                            preset = key
                                            NativeBridge.rdSetPreset(key)
                                            statusBanner = "画质: $label"
                                        },
                                        label = { Text(label, fontSize = 11.sp) },
                                        modifier = Modifier.weight(1f),
                                    )
                                }
                            }

                            // Clipboard sync, audio mute & disconnect
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                FilterChip(
                                    selected = audioMuted,
                                    onClick = {
                                        val nextMuted = !audioMuted
                                        audioMuted = nextMuted
                                        audioPlayer.setMuted(nextMuted)
                                        statusBanner = if (nextMuted) "声音已静音" else "声音已开启"
                                    },
                                    label = {
                                        Text(
                                            if (audioMuted) "静音" else "声音",
                                            fontSize = 11.sp,
                                        )
                                    },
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
                                                session.lastRemoteClipText = latest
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
                                    Text("同步剪贴板", fontSize = 12.sp)
                                }
                                Button(
                                    onClick = onDisconnect,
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

            // Sticky modifier & macro toolbar + Chinese IME input bridge above keyboard.
            if (showKeyboard) {
                Column(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .imePadding()
                        .background(Color(0xEB11161D))
                        .padding(horizontal = 8.dp, vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    // Horizontally scrollable sticky modifiers, navigation keys, and OS macros.
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        ModifierChip(
                            label = "Ctrl",
                            active = (stickyMods and MOD_CTRL) != 0,
                            onClick = { toggleStickyMod(MOD_CTRL, VK_CONTROL) },
                        )
                        ModifierChip(
                            label = "Alt",
                            active = (stickyMods and MOD_ALT) != 0,
                            onClick = { toggleStickyMod(MOD_ALT, VK_MENU) },
                        )
                        ModifierChip(
                            label = if (isMacPeer) "Cmd" else "Win",
                            active = (stickyMods and MOD_WIN) != 0,
                            onClick = { toggleStickyMod(MOD_WIN, VK_LWIN) },
                        )
                        ModifierChip(
                            label = "Shift",
                            active = (stickyMods and MOD_SHIFT) != 0,
                            onClick = { toggleStickyMod(MOD_SHIFT, VK_SHIFT) },
                        )

                        MacroButton("Esc") { sendTapKey(VK_ESCAPE) }
                        MacroButton("Tab") { sendTapKey(VK_TAB) }
                        MacroButton("←") { sendTapKey(VK_LEFT) }
                        MacroButton("↑") { sendTapKey(VK_UP) }
                        MacroButton("↓") { sendTapKey(VK_DOWN) }
                        MacroButton("→") { sendTapKey(VK_RIGHT) }
                        MacroButton("Del") { sendTapKey(VK_DELETE) }

                        MacroButton("Ctrl+C", highlighted = !isMacPeer) {
                            sendMacro(VK_CONTROL, 0x43)
                        }
                        MacroButton("Ctrl+V", highlighted = !isMacPeer) {
                            sendMacro(VK_CONTROL, 0x56)
                        }
                        MacroButton("Ctrl+Z", highlighted = !isMacPeer) {
                            sendMacro(VK_CONTROL, 0x5A)
                        }
                        MacroButton("Alt+Tab", highlighted = !isMacPeer) {
                            sendMacro(VK_MENU, VK_TAB)
                        }
                        MacroButton("Win+D", highlighted = !isMacPeer) {
                            sendMacro(VK_LWIN, 0x44)
                        }
                        MacroButton("Cmd+Space", highlighted = isMacPeer) {
                            sendMacro(VK_LWIN, VK_SPACE)
                        }
                        MacroButton("Ctrl+Alt+Del", highlighted = !isMacPeer) {
                            sendMacro(VK_CONTROL, VK_MENU, VK_DELETE)
                        }
                    }

                    // Compact IME input bridge: commits finished Unicode/Chinese text without sending composing pinyin.
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .height(38.dp)
                                .background(Color(0xFF1E2631), RoundedCornerShape(10.dp))
                                .border(1.dp, Color(0x33FFFFFF), RoundedCornerShape(10.dp))
                                .padding(horizontal = 12.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (imeValue.text.isEmpty()) {
                                Text(
                                    text = "输入中文或英文发送至电脑…",
                                    color = Color(0xFF7D8A99),
                                    fontSize = 13.sp,
                                )
                            }
                            BasicTextField(
                                value = imeValue,
                                onValueChange = { updated ->
                                    if (updated.composition != null) {
                                        activity.imeComposing = true
                                        imeValue = updated
                                    } else {
                                        activity.imeComposing = false
                                        val committed = updated.text
                                        if (committed.isNotEmpty()) {
                                            commitImeText(committed, stickyMods)
                                            releaseAllStickyMods()
                                        }
                                        imeValue = TextFieldValue("")
                                    }
                                },
                                singleLine = false,
                                textStyle = TextStyle(color = Color.White, fontSize = 14.sp),
                                cursorBrush = SolidColor(Color(0xFF64B5F6)),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .focusRequester(imeFocusRequester)
                                    .onPreviewKeyEvent { keyEv ->
                                        val native = keyEv.nativeKeyEvent
                                        if (native.action == KeyEvent.ACTION_DOWN && imeValue.text.isEmpty()) {
                                            when (native.keyCode) {
                                                KeyEvent.KEYCODE_DEL -> {
                                                    sendTapKey(VK_BACK)
                                                    return@onPreviewKeyEvent true
                                                }
                                                KeyEvent.KEYCODE_ENTER -> {
                                                    sendTapKey(VK_RETURN)
                                                    return@onPreviewKeyEvent true
                                                }
                                            }
                                        }
                                        false
                                    },
                            )
                        }
                        OutlinedButton(
                            onClick = {
                                showKeyboard = false
                                activity.imeComposing = false
                            },
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                        ) {
                            Text("收起键盘", fontSize = 12.sp)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ModifierChip(label: String, active: Boolean, onClick: () -> Unit) {
    FilterChip(
        selected = active,
        onClick = onClick,
        label = { Text(label, fontSize = 12.sp, fontWeight = FontWeight.Medium) },
        colors = FilterChipDefaults.filterChipColors(
            selectedContainerColor = Color(0xFF1E88E5),
            selectedLabelColor = Color.White,
        ),
    )
}

@Composable
private fun MacroButton(
    label: String,
    highlighted: Boolean = false,
    onClick: () -> Unit,
) {
    val container = if (highlighted) Color(0xFF283548) else Color(0xFF1B222C)
    val border = if (highlighted) Color(0xFF64B5F6) else Color(0x33FFFFFF)
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(8.dp),
        color = container,
        modifier = Modifier.border(1.dp, border, RoundedCornerShape(8.dp)),
    ) {
        Text(
            text = label,
            color = Color.White,
            fontSize = 12.sp,
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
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

private fun toNormalizedVideoCoords(
    pos: Offset,
    containerW: Float,
    containerH: Float,
    zoomScale: Float,
    panX: Float,
    panY: Float,
    rectLeft: Float,
    rectTop: Float,
    rectW: Float,
    rectH: Float,
): Pair<Int, Int> {
    val zoom = zoomScale.coerceAtLeast(1f)
    val unscaledX = (pos.x - containerW / 2f - panX) / zoom + containerW / 2f
    val unscaledY = (pos.y - containerH / 2f - panY) / zoom + containerH / 2f
    val nx = ((unscaledX - rectLeft) / rectW).coerceIn(0f, 1f)
    val ny = ((unscaledY - rectTop) / rectH).coerceIn(0f, 1f)
    val ux = (nx * TouchTrackpadController.COORD_MAX).roundToInt().coerceIn(0, TouchTrackpadController.COORD_MAX)
    val uy = (ny * TouchTrackpadController.COORD_MAX).roundToInt().coerceIn(0, TouchTrackpadController.COORD_MAX)
    return ux to uy
}

private fun centroidOf(points: List<Offset>): Offset {
    var sx = 0f
    var sy = 0f
    for (p in points) {
        sx += p.x
        sy += p.y
    }
    return Offset(sx / points.size, sy / points.size)
}

private fun spanOf(a: Offset, b: Offset): Float = hypot(a.x - b.x, a.y - b.y)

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
    KeyEvent.KEYCODE_DPAD_LEFT,
    KeyEvent.KEYCODE_DPAD_UP,
    KeyEvent.KEYCODE_DPAD_RIGHT,
    KeyEvent.KEYCODE_DPAD_DOWN,
    KeyEvent.KEYCODE_MOVE_HOME,
    KeyEvent.KEYCODE_MOVE_END,
    KeyEvent.KEYCODE_PAGE_UP,
    KeyEvent.KEYCODE_PAGE_DOWN,
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> true
    else -> false
}

private fun androidKeyCodeToVk(keyCode: Int): Int? = when (keyCode) {
    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x41 + (keyCode - KeyEvent.KEYCODE_A)
    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> 0x30 + (keyCode - KeyEvent.KEYCODE_0)
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x70 + (keyCode - KeyEvent.KEYCODE_F1)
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
