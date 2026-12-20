package app.tetherly.pro

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import androidx.annotation.Keep
import dalvik.system.PathClassLoader
import java.lang.reflect.Method
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.system.exitProcess

internal fun computeMotionPointerPressure(action: Int, pointerIndex: Int): Float =
    when (action and MotionEvent.ACTION_MASK) {
        MotionEvent.ACTION_POINTER_UP -> {
            val upIndex = (action and MotionEvent.ACTION_POINTER_INDEX_MASK) ushr MotionEvent.ACTION_POINTER_INDEX_SHIFT
            if (pointerIndex == upIndex) 0f else 1f
        }
        MotionEvent.ACTION_UP,
        MotionEvent.ACTION_CANCEL,
        MotionEvent.ACTION_HOVER_MOVE,
        MotionEvent.ACTION_HOVER_ENTER,
        MotionEvent.ACTION_HOVER_EXIT -> 0f
        else -> 1f
    }

internal data class HeldMouseSnapshot(
    val displayId: Int,
    val x: Float,
    val y: Float,
    val downTimeMs: Long,
)

internal data class HeldTouchSnapshot(
    val displayId: Int,
    val downTimeMs: Long,
    val pointerIds: IntArray,
    val xs: FloatArray,
    val ys: FloatArray,
)

internal data class HeldKeySnapshot(
    val displayId: Int,
    val keyCode: Int,
    val downTimeMs: Long,
)

internal data class HeldInputsDrain(
    val mice: List<HeldMouseSnapshot>,
    val touches: List<HeldTouchSnapshot>,
    val keys: List<HeldKeySnapshot>,
)

/**
 * Pure-Kotlin server-side tracker of currently held mouse presses, touch pointers,
 * and keyboard keys in `TetherlyProService` so unexpected client process death
 * (`IBinder.DeathRecipient`) cleanly cancels every held input.
 */
internal class ProServiceHeldInputTracker {
    private val lock = Any()
    private val heldMice = HashMap<Int, HeldMouseSnapshot>()
    private val heldTouchDownTimes = HashMap<Int, Long>()
    private val heldTouchPointers = HashMap<Int, LinkedHashMap<Int, Pair<Float, Float>>>()
    private val heldKeys = HashMap<Int, HashMap<Int, Long>>()

    fun recordMotion(
        displayId: Int,
        action: Int,
        pointerCount: Int,
        pointerIds: IntArray,
        xs: FloatArray,
        ys: FloatArray,
        source: Int,
        downTimeMs: Long,
    ) {
        if (pointerCount <= 0) return
        val masked = action and MotionEvent.ACTION_MASK
        synchronized(lock) {
            if (source == InputDevice.SOURCE_MOUSE) {
                when (masked) {
                    MotionEvent.ACTION_DOWN -> {
                        heldMice[displayId] = HeldMouseSnapshot(displayId, xs[0], ys[0], downTimeMs)
                    }
                    MotionEvent.ACTION_MOVE -> {
                        if (heldMice.containsKey(displayId)) {
                            heldMice[displayId] = HeldMouseSnapshot(displayId, xs[0], ys[0], downTimeMs)
                        }
                    }
                    MotionEvent.ACTION_UP,
                    MotionEvent.ACTION_CANCEL -> {
                        heldMice.remove(displayId)
                    }
                }
            } else {
                when (masked) {
                    MotionEvent.ACTION_DOWN,
                    MotionEvent.ACTION_POINTER_DOWN,
                    MotionEvent.ACTION_MOVE -> {
                        heldTouchDownTimes[displayId] = downTimeMs
                        val pointers = LinkedHashMap<Int, Pair<Float, Float>>(pointerCount)
                        for (i in 0 until pointerCount) {
                            pointers[pointerIds[i]] = xs[i] to ys[i]
                        }
                        heldTouchPointers[displayId] = pointers
                    }
                    MotionEvent.ACTION_POINTER_UP -> {
                        val upIdx = (action and MotionEvent.ACTION_POINTER_INDEX_MASK) ushr MotionEvent.ACTION_POINTER_INDEX_SHIFT
                        val pointers = LinkedHashMap<Int, Pair<Float, Float>>(pointerCount)
                        for (i in 0 until pointerCount) {
                            if (i != upIdx) {
                                pointers[pointerIds[i]] = xs[i] to ys[i]
                            }
                        }
                        if (pointers.isEmpty()) {
                            heldTouchPointers.remove(displayId)
                            heldTouchDownTimes.remove(displayId)
                        } else {
                            heldTouchPointers[displayId] = pointers
                        }
                    }
                    MotionEvent.ACTION_UP,
                    MotionEvent.ACTION_CANCEL -> {
                        heldTouchPointers.remove(displayId)
                        heldTouchDownTimes.remove(displayId)
                    }
                }
            }
        }
    }

    fun recordKey(displayId: Int, action: Int, keyCode: Int, downTimeMs: Long) {
        synchronized(lock) {
            when (action) {
                KeyEvent.ACTION_DOWN -> {
                    val map = heldKeys.getOrPut(displayId) { HashMap() }
                    map.putIfAbsent(keyCode, downTimeMs)
                }
                KeyEvent.ACTION_UP -> {
                    val map = heldKeys[displayId]
                    if (map != null) {
                        map.remove(keyCode)
                        if (map.isEmpty()) {
                            heldKeys.remove(displayId)
                        }
                    }
                }
            }
        }
    }

    fun drainAll(): HeldInputsDrain = synchronized(lock) {
        val mice = heldMice.values.toList()
        heldMice.clear()

        val touches = ArrayList<HeldTouchSnapshot>(heldTouchPointers.size)
        for ((displayId, pointers) in heldTouchPointers) {
            if (pointers.isEmpty()) continue
            val count = pointers.size
            val ids = IntArray(count)
            val xs = FloatArray(count)
            val ys = FloatArray(count)
            var idx = 0
            for ((pid, pt) in pointers) {
                ids[idx] = pid
                xs[idx] = pt.first
                ys[idx] = pt.second
                idx++
            }
            touches += HeldTouchSnapshot(
                displayId = displayId,
                downTimeMs = heldTouchDownTimes[displayId] ?: 0L,
                pointerIds = ids,
                xs = xs,
                ys = ys,
            )
        }
        heldTouchPointers.clear()
        heldTouchDownTimes.clear()

        val keys = ArrayList<HeldKeySnapshot>()
        for ((displayId, keyMap) in heldKeys) {
            for ((keyCode, downTime) in keyMap) {
                keys += HeldKeySnapshot(displayId, keyCode, downTime)
            }
        }
        heldKeys.clear()

        HeldInputsDrain(mice = mice, touches = touches, keys = keys)
    }
}

/**
 * Privileged Shizuku `UserService` running under `uid=2000` (`shell`) or `root`.
 * Provides scrcpy-class Pro capabilities:
 * - Persistent `PROJECT_MEDIA` AppOps grant (`appops set <pkg> PROJECT_MEDIA allow`)
 * - Hardware screen power off/on (`SurfaceControl` / API 34+ `DisplayControl`)
 * - Trusted virtual display creation & resize rendering into the client's `MediaCodec` Surface
 * - System-level `InputManager.injectInputEvent` (works on password fields, system UI, and virtual displays)
 */
@Keep
class TetherlyProService : ITetherlyProService.Stub {
    private val hostContext: Context?

    @Keep
    constructor() : super() {
        hostContext = resolveSystemContextFallback()
    }

    @Keep
    constructor(context: Context?) : super() {
        hostContext = context ?: resolveSystemContextFallback()
    }

    @Volatile
    private var destroyed = false

    @Volatile
    private var screenOff = false

    private val displayLock = Any()
    private var virtualDisplay: VirtualDisplay? = null
    private var activeVirtualDisplayId: Int = Display.INVALID_DISPLAY
    private val clientLock = Any()
    private var registeredClientToken: IBinder? = null
    private var registeredDeathRecipient: IBinder.DeathRecipient? = null
    private val heldInputTracker = ProServiceHeldInputTracker()
    private val clipboardThread by lazy {
        HandlerThread("TetherlyProServiceClip").apply {
            isDaemon = true
            start()
        }
    }

    override fun ping(): String = "ok:api=${Build.VERSION.SDK_INT}"

    override fun grantProjectMedia(packageName: String?): Boolean {
        val pkg = packageName?.trim().orEmpty()
        if (pkg.isEmpty() || !pkg.all { it.isLetterOrDigit() || it == '.' || it == '_' }) {
            return false
        }
        return runShell("cmd", "appops", "set", pkg, "PROJECT_MEDIA", "allow")
    }

    override fun setScreenPowerOff(off: Boolean): Boolean {
        val ok = DisplayPowerBridge.setPhysicalDisplayPower(off)
        if (ok) {
            screenOff = off
        }
        return ok
    }

    override fun isScreenPowerOff(): Boolean = screenOff

    override fun createVirtualDisplay(
        name: String?,
        width: Int,
        height: Int,
        dpi: Int,
        surface: Surface?,
    ): Int {
        if (width <= 0 || height <= 0 || surface == null) return Display.INVALID_DISPLAY
        val ctx = resolveDisplayManagerContext(hostContext) ?: run {
            Log.w(TAG, "createVirtualDisplay: no Context available")
            return Display.INVALID_DISPLAY
        }
        val dm = ctx.getSystemService(DisplayManager::class.java) ?: return Display.INVALID_DISPLAY
        synchronized(displayLock) {
            releaseVirtualDisplayLocked()
            val vd = VirtualDisplayBridge.create(
                dm = dm,
                name = name?.takeIf { it.isNotBlank() } ?: "TetherlyVirtualDisplay",
                width = width,
                height = height,
                dpi = dpi.coerceIn(120, 640),
                surface = surface,
            ) ?: return Display.INVALID_DISPLAY
            virtualDisplay = vd
            val id = vd.display?.displayId ?: Display.INVALID_DISPLAY
            activeVirtualDisplayId = id
            return id
        }
    }

    override fun resizeVirtualDisplay(width: Int, height: Int, dpi: Int): Boolean {
        if (width <= 0 || height <= 0) return false
        synchronized(displayLock) {
            val vd = virtualDisplay ?: return false
            return try {
                vd.resize(width, height, dpi.coerceIn(120, 640))
                true
            } catch (t: Throwable) {
                Log.w(TAG, "resizeVirtualDisplay failed: ${t.message}")
                false
            }
        }
    }

    override fun setVirtualDisplaySurface(surface: Surface?): Boolean {
        synchronized(displayLock) {
            val vd = virtualDisplay ?: return false
            return try {
                vd.surface = surface
                true
            } catch (t: Throwable) {
                Log.w(TAG, "setVirtualDisplaySurface failed: ${t.message}")
                false
            }
        }
    }

    override fun releaseVirtualDisplay() {
        synchronized(displayLock) {
            releaseVirtualDisplayLocked()
        }
    }

    private fun releaseVirtualDisplayLocked() {
        val vd = virtualDisplay
        virtualDisplay = null
        activeVirtualDisplayId = Display.INVALID_DISPLAY
        if (vd != null) {
            try {
                vd.surface = null
            } catch (_: Throwable) {
            }
            try {
                vd.release()
            } catch (_: Throwable) {
            }
        }
    }

    override fun launchAppOnDisplay(displayId: Int, packageName: String?): Boolean {
        if (displayId <= 0) return false
        val pkg = packageName?.trim().orEmpty()
        if (pkg.isNotEmpty() && pkg.all { it.isLetterOrDigit() || it == '.' || it == '_' || it == '/' || it == '$' }) {
            if (pkg.contains('/')) {
                val explicitComponent = parseResolvedComponent(pkg)
                if (explicitComponent != null &&
                    runShell("am", "start", "--display", displayId.toString(), "-n", explicitComponent)
                ) {
                    return true
                }
            } else {
                val component = resolveLauncherComponent(pkg)
                if (component != null &&
                    runShell("am", "start", "--display", displayId.toString(), "-n", component)
                ) {
                    return true
                }
                if (runShell(
                        "am",
                        "start",
                        "--display",
                        displayId.toString(),
                        "-a",
                        "android.intent.action.MAIN",
                        "-c",
                        "android.intent.category.LAUNCHER",
                        "-p",
                        pkg,
                    )
                ) {
                    return true
                }
            }
        }
        return launchDefaultDisplayApp(displayId)
    }

    private fun launchDefaultDisplayApp(displayId: Int): Boolean {
        if (runShell(
                "am",
                "start",
                "--display",
                displayId.toString(),
                "-a",
                "android.settings.SETTINGS",
            )
        ) {
            return true
        }
        val homeComponent = resolveHomeComponent()
        if (homeComponent != null &&
            runShell("am", "start", "--display", displayId.toString(), "-n", homeComponent)
        ) {
            return true
        }
        return runShell(
            "am",
            "start",
            "--display",
            displayId.toString(),
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.HOME",
        )
    }

    private fun resolveLauncherComponent(pkg: String): String? {
        val shellResolved = parseResolvedComponent(
            runShellOutput(
                "cmd",
                "package",
                "resolve-activity",
                "--brief",
                "-a",
                "android.intent.action.MAIN",
                "-c",
                "android.intent.category.LAUNCHER",
                "-p",
                pkg,
            ),
        )
        if (shellResolved != null) return shellResolved
        val ctx = hostContext ?: resolveSystemContextFallback() ?: return null
        return try {
            val intent = ctx.packageManager.getLaunchIntentForPackage(pkg) ?: return null
            intent.component?.flattenToShortString()?.let(::parseResolvedComponent)
        } catch (_: Throwable) {
            null
        }
    }

    private fun resolveHomeComponent(): String? = parseResolvedComponent(
        runShellOutput(
            "cmd",
            "package",
            "resolve-activity",
            "--brief",
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.HOME",
        ),
    )

    override fun injectMotion(
        displayId: Int,
        action: Int,
        pointerCount: Int,
        pointerIds: IntArray?,
        xs: FloatArray?,
        ys: FloatArray?,
        source: Int,
        buttonState: Int,
        downTimeMs: Long,
        eventTimeMs: Long,
    ): Boolean {
        if (pointerCount <= 0 || pointerIds == null || xs == null || ys == null) return false
        if (pointerIds.size < pointerCount || xs.size < pointerCount || ys.size < pointerCount) return false
        val props = Array(pointerCount) { idx ->
            MotionEvent.PointerProperties().apply {
                id = pointerIds[idx]
                toolType = if (source == InputDevice.SOURCE_MOUSE) {
                    MotionEvent.TOOL_TYPE_MOUSE
                } else {
                    MotionEvent.TOOL_TYPE_FINGER
                }
            }
        }
        val coords = Array(pointerCount) { idx ->
            MotionEvent.PointerCoords().apply {
                x = xs[idx]
                y = ys[idx]
                pressure = computeMotionPointerPressure(action, idx)
                size = 1f
            }
        }
        val event = MotionEvent.obtain(
            downTimeMs,
            eventTimeMs,
            action,
            pointerCount,
            props,
            coords,
            0,
            buttonState,
            1f,
            1f,
            0,
            0,
            source,
            0,
        ) ?: return false
        return try {
            val injected = InputBridge.inject(event, displayId)
            if (injected || (action and MotionEvent.ACTION_MASK) == MotionEvent.ACTION_UP ||
                (action and MotionEvent.ACTION_MASK) == MotionEvent.ACTION_CANCEL
            ) {
                heldInputTracker.recordMotion(
                    displayId = displayId,
                    action = action,
                    pointerCount = pointerCount,
                    pointerIds = pointerIds,
                    xs = xs,
                    ys = ys,
                    source = source,
                    downTimeMs = downTimeMs,
                )
            }
            injected
        } finally {
            event.recycle()
        }
    }

    override fun injectScroll(
        displayId: Int,
        x: Float,
        y: Float,
        hScroll: Float,
        vScroll: Float,
        eventTimeMs: Long,
    ): Boolean {
        val props = arrayOf(
            MotionEvent.PointerProperties().apply {
                id = 0
                toolType = MotionEvent.TOOL_TYPE_MOUSE
            },
        )
        val coords = arrayOf(
            MotionEvent.PointerCoords().apply {
                this.x = x
                this.y = y
                setAxisValue(MotionEvent.AXIS_HSCROLL, hScroll)
                setAxisValue(MotionEvent.AXIS_VSCROLL, vScroll)
            },
        )
        val event = MotionEvent.obtain(
            eventTimeMs,
            eventTimeMs,
            MotionEvent.ACTION_SCROLL,
            1,
            props,
            coords,
            0,
            0,
            1f,
            1f,
            0,
            0,
            InputDevice.SOURCE_MOUSE,
            0,
        ) ?: return false
        return try {
            InputBridge.inject(event, displayId)
        } finally {
            event.recycle()
        }
    }

    override fun injectKey(
        displayId: Int,
        action: Int,
        keyCode: Int,
        metaState: Int,
        repeatCount: Int,
        downTimeMs: Long,
        eventTimeMs: Long,
    ): Boolean {
        val event = KeyEvent(
            downTimeMs,
            eventTimeMs,
            action,
            keyCode,
            repeatCount,
            metaState,
            KeyCharacterMap.VIRTUAL_KEYBOARD,
            0,
            0,
            InputDevice.SOURCE_KEYBOARD,
        )
        val injected = InputBridge.inject(event, displayId)
        if (injected || action == KeyEvent.ACTION_UP) {
            heldInputTracker.recordKey(displayId, action, keyCode, downTimeMs)
        }
        return injected
    }

    override fun injectText(displayId: Int, text: String?): Boolean {
        val str = text ?: return false
        if (str.isEmpty()) return true
        val kcm = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD)
        val events = kcm.getEvents(str.toCharArray()) ?: return false
        val now = SystemClock.uptimeMillis()
        var allOk = true
        for (ev in events) {
            val stamped = KeyEvent.changeTimeRepeat(ev, now, 0)
            if (!InputBridge.inject(stamped, displayId)) {
                allOk = false
            }
        }
        return allOk
    }

    override fun performDeviceAction(displayId: Int, action: Int): Boolean {
        val now = SystemClock.uptimeMillis()
        return when (action) {
            1 -> sendKeyClick(displayId, KeyEvent.KEYCODE_BACK, now)
            2 -> sendKeyClick(displayId, KeyEvent.KEYCODE_HOME, now)
            3, 11 -> sendKeyClick(displayId, KeyEvent.KEYCODE_APP_SWITCH, now)
            4 -> runShell("cmd", "statusbar", "expand-notifications")
            5 -> runShell("cmd", "statusbar", "expand-settings")
            6 -> {
                if (screenOff) {
                    setScreenPowerOff(false)
                } else {
                    setScreenPowerOff(true)
                }
            }
            7 -> sendKeyClick(displayId, KeyEvent.KEYCODE_VOLUME_UP, now)
            8 -> sendKeyClick(displayId, KeyEvent.KEYCODE_VOLUME_DOWN, now)
            9 -> {
                runShell("settings", "put", "system", "accelerometer_rotation", "0")
                val cur = runShellOutput("settings", "get", "system", "user_rotation")?.trim()?.toIntOrNull() ?: 0
                val next = if (cur == Surface.ROTATION_0) Surface.ROTATION_90 else Surface.ROTATION_0
                runShell("settings", "put", "system", "user_rotation", next.toString())
            }
            10 -> {
                if (screenOff) {
                    setScreenPowerOff(false)
                }
                sendKeyClick(displayId, KeyEvent.KEYCODE_SLEEP, now)
            }
            else -> false
        }
    }

    override fun setClipboardText(text: String?): Boolean {
        val str = text ?: return false
        if (str.isEmpty() || destroyed) return false
        val ctx = resolveDisplayManagerContext(hostContext) ?: return false
        val targetLooper = clipboardThread.looper ?: return false
        if (Looper.myLooper() == targetLooper) {
            return applyPrimaryClip(ctx, str)
        }
        val latch = CountDownLatch(1)
        var ok = false
        val posted = Handler(targetLooper).post {
            try {
                ok = applyPrimaryClip(ctx, str)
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

    override fun registerClient(token: IBinder?): Boolean {
        if (destroyed || token == null) return false
        val recipient = IBinder.DeathRecipient {
            onClientBinderDied(token)
        }
        synchronized(clientLock) {
            if (destroyed) return false
            unlinkRegisteredClientLocked()
            registeredClientToken = token
            registeredDeathRecipient = recipient
        }
        return try {
            token.linkToDeath(recipient, 0)
            true
        } catch (e: RemoteException) {
            Log.w(TAG, "registerClient: token already dead: ${e.message}")
            onClientBinderDied(token)
            false
        } catch (t: Throwable) {
            Log.w(TAG, "registerClient: linkToDeath failed: ${t.message}")
            synchronized(clientLock) {
                if (registeredClientToken === token) {
                    registeredClientToken = null
                    registeredDeathRecipient = null
                }
            }
            false
        }
    }

    private fun unlinkRegisteredClientLocked() {
        val prevToken = registeredClientToken
        val prevRecipient = registeredDeathRecipient
        registeredClientToken = null
        registeredDeathRecipient = null
        if (prevToken != null && prevRecipient != null) {
            try {
                prevToken.unlinkToDeath(prevRecipient, 0)
            } catch (_: Throwable) {
            }
        }
    }

    private fun onClientBinderDied(deadToken: IBinder) {
        val shouldClean = synchronized(clientLock) {
            if (destroyed || registeredClientToken !== deadToken) {
                false
            } else {
                unlinkRegisteredClientLocked()
                true
            }
        }
        if (!shouldClean) return
        Log.w(TAG, "Client process died unexpectedly; restoring screen power, cancelling held inputs, and releasing virtual display")
        cleanupOnClientDeathOrDestroy()
    }

    private fun cleanupOnClientDeathOrDestroy() {
        if (screenOff) {
            DisplayPowerBridge.setPhysicalDisplayPower(false)
            screenOff = false
        }
        cancelAllTrackedHeldInputs()
        releaseVirtualDisplay()
    }

    private fun cancelAllTrackedHeldInputs() {
        val drained = heldInputTracker.drainAll()
        val now = SystemClock.uptimeMillis()
        for (mouse in drained.mice) {
            try {
                injectMotion(
                    mouse.displayId,
                    MotionEvent.ACTION_CANCEL,
                    1,
                    intArrayOf(0),
                    floatArrayOf(mouse.x),
                    floatArrayOf(mouse.y),
                    InputDevice.SOURCE_MOUSE,
                    0,
                    mouse.downTimeMs,
                    now,
                )
            } catch (_: Throwable) {
            }
        }
        for (touch in drained.touches) {
            try {
                injectMotion(
                    touch.displayId,
                    MotionEvent.ACTION_CANCEL,
                    touch.pointerIds.size,
                    touch.pointerIds,
                    touch.xs,
                    touch.ys,
                    InputDevice.SOURCE_TOUCHSCREEN,
                    0,
                    touch.downTimeMs,
                    now,
                )
            } catch (_: Throwable) {
            }
        }
        for (key in drained.keys) {
            try {
                injectKey(
                    key.displayId,
                    KeyEvent.ACTION_UP,
                    key.keyCode,
                    0,
                    0,
                    key.downTimeMs,
                    now,
                )
            } catch (_: Throwable) {
            }
        }
    }

    private fun applyPrimaryClip(ctx: Context, text: String): Boolean {
        return try {
            val cm = ctx.getSystemService(ClipboardManager::class.java) ?: return false
            cm.setPrimaryClip(ClipData.newPlainText("Tetherly", text))
            true
        } catch (t: Throwable) {
            Log.w(TAG, "setClipboardText failed: ${t.message}")
            false
        }
    }

    private fun sendKeyClick(displayId: Int, keyCode: Int, now: Long): Boolean {
        val downOk = injectKey(displayId, KeyEvent.ACTION_DOWN, keyCode, 0, 0, now, now)
        val upOk = injectKey(displayId, KeyEvent.ACTION_UP, keyCode, 0, 0, now, now)
        return downOk && upOk
    }

    override fun destroy() {
        if (destroyed) return
        destroyed = true
        synchronized(clientLock) {
            unlinkRegisteredClientLocked()
        }
        cleanupOnClientDeathOrDestroy()
        try {
            clipboardThread.quitSafely()
        } catch (_: Throwable) {
        }
        Thread {
            try {
                Thread.sleep(60)
            } catch (_: InterruptedException) {
            }
            exitProcess(0)
        }.start()
    }

    companion object {
        private const val TAG = "TetherlyProService"
        private const val SHELL_TIMEOUT_MS = 4_000L
        private const val MAX_SHELL_OUTPUT_CHARS = 256 * 1024

        internal fun parseResolvedComponent(output: String?): String? {
            if (output.isNullOrBlank()) return null
            val lines = output.lineSequence()
                .map { it.trim() }
                .filter { it.isNotEmpty() }
                .toList()
            for (line in lines.asReversed()) {
                if (' ' in line || '=' in line) continue
                val slash = line.indexOf('/')
                if (slash <= 0 || slash >= line.length - 1) continue
                val pkgPart = line.substring(0, slash)
                val clsPart = line.substring(slash + 1)
                if ('/' in clsPart) continue
                val validPkg = pkgPart.all { it.isLetterOrDigit() || it == '.' || it == '_' }
                val validCls = clsPart.all { it.isLetterOrDigit() || it == '.' || it == '_' || it == '$' }
                if (validPkg && validCls) {
                    return line
                }
            }
            return null
        }

        @SuppressLint("PrivateApi")
        internal fun resolveSystemContextFallback(): Context? = try {
            val atClass = Class.forName("android.app.ActivityThread")
            val cur = try {
                atClass.getDeclaredMethod("currentActivityThread").apply { isAccessible = true }.invoke(null)
            } catch (_: Throwable) {
                null
            } ?: atClass.getDeclaredMethod("systemMain").apply { isAccessible = true }.invoke(null)
            if (cur != null) {
                atClass.getDeclaredMethod("getSystemContext").apply { isAccessible = true }.invoke(cur) as? Context
            } else {
                null
            }
        } catch (_: Throwable) {
            null
        }

        internal fun resolveDisplayManagerContext(base: Context?): Context? {
            val ctx = base ?: resolveSystemContextFallback() ?: return null
            if (android.os.Process.myUid() == 2000 && ctx.opPackageName != "com.android.shell") {
                return try {
                    ctx.createPackageContext("com.android.shell", Context.CONTEXT_IGNORE_SECURITY)
                } catch (_: Throwable) {
                    ctx
                }
            }
            return ctx
        }

        private fun execShell(vararg cmd: String, timeoutMs: Long = SHELL_TIMEOUT_MS): Pair<Boolean, String> {
            var proc: Process? = null
            return try {
                proc = ProcessBuilder(*cmd).redirectErrorStream(true).start()
                try {
                    proc.outputStream.close()
                } catch (_: Throwable) {
                }
                val outBuf = StringBuffer()
                val stream = proc.inputStream
                val readerThread = Thread {
                    try {
                        stream.bufferedReader().use { reader ->
                            val buf = CharArray(2048)
                            while (true) {
                                val n = reader.read(buf)
                                if (n < 0) break
                                synchronized(outBuf) {
                                    if (outBuf.length < MAX_SHELL_OUTPUT_CHARS) {
                                        val take = minOf(n, MAX_SHELL_OUTPUT_CHARS - outBuf.length)
                                        outBuf.append(buf, 0, take)
                                    }
                                }
                            }
                        }
                    } catch (_: Throwable) {
                    }
                }.apply {
                    isDaemon = true
                    name = "TetherlyProShellDrain"
                    start()
                }

                val finished = proc.waitFor(timeoutMs, TimeUnit.MILLISECONDS)
                if (!finished) {
                    proc.destroyForcibly()
                    try {
                        proc.waitFor(200, TimeUnit.MILLISECONDS)
                    } catch (_: Throwable) {
                    }
                    try {
                        stream.close()
                    } catch (_: Throwable) {
                    }
                    try {
                        readerThread.join(200)
                    } catch (_: Throwable) {
                    }
                    return false to ""
                }
                try {
                    readerThread.join(500)
                } catch (_: Throwable) {
                }
                try {
                    stream.close()
                } catch (_: Throwable) {
                }
                val result = synchronized(outBuf) { outBuf.toString() }
                (proc.exitValue() == 0) to result
            } catch (_: Throwable) {
                try {
                    proc?.destroyForcibly()
                } catch (_: Throwable) {
                }
                false to ""
            }
        }

        private fun runShell(vararg cmd: String): Boolean = execShell(*cmd).first

        private fun runShellOutput(vararg cmd: String): String? {
            val (ok, out) = execShell(*cmd)
            return if (ok) out else null
        }
    }
}

internal object DisplayPowerBridge {
    private const val POWER_MODE_OFF = 0
    private const val POWER_MODE_NORMAL = 2

    @SuppressLint("PrivateApi")
    fun setPhysicalDisplayPower(off: Boolean): Boolean {
        val mode = if (off) POWER_MODE_OFF else POWER_MODE_NORMAL
        return try {
            val sc = Class.forName("android.view.SurfaceControl")
            val setPowerMethod = sc.getDeclaredMethod(
                "setDisplayPowerMode",
                IBinder::class.java,
                Int::class.javaPrimitiveType,
            ).apply { isAccessible = true }

            val tokens = resolveDisplayTokens(sc)
            if (tokens.isEmpty()) return false
            var anyOk = false
            for (token in tokens) {
                setPowerMethod.invoke(null, token, mode)
                anyOk = true
            }
            anyOk
        } catch (t: Throwable) {
            Log.w("TetherlyProPower", "setPhysicalDisplayPower($off) failed: ${t.message}")
            false
        }
    }

    @SuppressLint("PrivateApi")
    private fun resolveDisplayTokens(surfaceControl: Class<*>): List<IBinder> {
        val tokens = ArrayList<IBinder>(2)
        // Android 14+ moved getPhysicalDisplayIds/getPhysicalDisplayToken into com.android.server.display.DisplayControl
        if (Build.VERSION.SDK_INT >= 34) {
            val dc = findDisplayControlClass()
            if (dc != null && collectTokensFromHolder(dc, tokens)) {
                return tokens
            }
        }
        // Android 10-13 SurfaceControl physical display APIs
        if (Build.VERSION.SDK_INT >= 29 && collectTokensFromHolder(surfaceControl, tokens)) {
            return tokens
        }
        // Android 8-9 built-in display API
        try {
            val builtIn = surfaceControl.getDeclaredMethod(
                "getBuiltInDisplay",
                Int::class.javaPrimitiveType,
            ).apply { isAccessible = true }
            val token = builtIn.invoke(null, 0) as? IBinder
            if (token != null) tokens.add(token)
        } catch (_: Throwable) {
        }
        return tokens
    }

    private fun collectTokensFromHolder(holder: Class<*>, out: MutableList<IBinder>): Boolean {
        return try {
            val getIds = holder.getDeclaredMethod("getPhysicalDisplayIds").apply { isAccessible = true }
            val getToken = holder.getDeclaredMethod(
                "getPhysicalDisplayToken",
                Long::class.javaPrimitiveType,
            ).apply { isAccessible = true }
            val ids = getIds.invoke(null) as? LongArray ?: return false
            for (id in ids) {
                val t = getToken.invoke(null, id) as? IBinder
                if (t != null) out.add(t)
            }
            out.isNotEmpty()
        } catch (_: Throwable) {
            false
        }
    }

    @SuppressLint("PrivateApi")
    private fun findDisplayControlClass(): Class<*>? {
        try {
            return Class.forName("com.android.server.display.DisplayControl")
        } catch (_: Throwable) {
        }
        return try {
            val loader = PathClassLoader("/system/framework/services.jar", ClassLoader.getSystemClassLoader())
            loader.loadClass("com.android.server.display.DisplayControl")
        } catch (_: Throwable) {
            null
        }
    }
}

internal object VirtualDisplayBridge {
    private const val FLAG_PUBLIC = 1 shl 0
    private const val FLAG_PRESENTATION = 1 shl 1
    private const val FLAG_OWN_CONTENT_ONLY = 1 shl 3
    private const val FLAG_SUPPORTS_TOUCH = 1 shl 6
    private const val FLAG_ROTATES_WITH_CONTENT = 1 shl 7
    private const val FLAG_DESTROY_CONTENT_ON_REMOVAL = 1 shl 8
    private const val FLAG_SHOULD_SHOW_SYSTEM_DECORATIONS = 1 shl 9
    private const val FLAG_TRUSTED = 1 shl 10
    private const val FLAG_OWN_DISPLAY_GROUP = 1 shl 11

    fun create(
        dm: DisplayManager,
        name: String,
        width: Int,
        height: Int,
        dpi: Int,
        surface: Surface,
    ): VirtualDisplay? {
        val candidates = listOf(
            FLAG_PUBLIC or FLAG_PRESENTATION or FLAG_OWN_CONTENT_ONLY or
                FLAG_SUPPORTS_TOUCH or FLAG_ROTATES_WITH_CONTENT or
                FLAG_DESTROY_CONTENT_ON_REMOVAL or FLAG_SHOULD_SHOW_SYSTEM_DECORATIONS or
                FLAG_TRUSTED or FLAG_OWN_DISPLAY_GROUP,
            FLAG_PUBLIC or FLAG_PRESENTATION or FLAG_OWN_CONTENT_ONLY or
                FLAG_SUPPORTS_TOUCH or FLAG_ROTATES_WITH_CONTENT or
                FLAG_DESTROY_CONTENT_ON_REMOVAL or FLAG_TRUSTED,
            FLAG_PUBLIC or FLAG_PRESENTATION or FLAG_OWN_CONTENT_ONLY,
        )
        for (flags in candidates) {
            try {
                val vd = dm.createVirtualDisplay(name, width, height, dpi, surface, flags)
                if (vd != null) return vd
            } catch (t: SecurityException) {
                Log.w("TetherlyProVD", "createVirtualDisplay(flags=0x${flags.toString(16)}) security: ${t.message}")
                println("TetherlyProVD flags=0x${flags.toString(16)} security=${t.message}")
            } catch (t: Throwable) {
                Log.w("TetherlyProVD", "createVirtualDisplay(flags=0x${flags.toString(16)}) failed: ${t.message}")
                println("TetherlyProVD flags=0x${flags.toString(16)} err=${t.javaClass.simpleName}:${t.message}")
            }
        }
        return null
    }
}

internal object InputBridge {
    @Volatile
    private var cachedManager: Any? = null

    @Volatile
    private var cachedInjectMethod: Method? = null

    @Volatile
    private var cachedSetDisplayId: Method? = null

    @SuppressLint("PrivateApi")
    private fun resolveManagerAndMethod(): Pair<Any, Method>? {
        val existingMgr = cachedManager
        val existingMethod = cachedInjectMethod
        if (existingMgr != null && existingMethod != null) {
            return existingMgr to existingMethod
        }
        val mgr = try {
            if (Build.VERSION.SDK_INT >= 34) {
                val cls = Class.forName("android.hardware.input.InputManagerGlobal")
                cls.getDeclaredMethod("getInstance").apply { isAccessible = true }.invoke(null)
            } else {
                InputManager::class.java.getDeclaredMethod("getInstance")
                    .apply { isAccessible = true }
                    .invoke(null)
            }
        } catch (_: Throwable) {
            null
        } ?: return null

        val inject = try {
            mgr.javaClass.getMethod(
                "injectInputEvent",
                InputEvent::class.java,
                Int::class.javaPrimitiveType,
            )
        } catch (_: Throwable) {
            null
        } ?: return null

        cachedManager = mgr
        cachedInjectMethod = inject
        return mgr to inject
    }

    @SuppressLint("PrivateApi")
    private fun applyDisplayId(event: InputEvent, displayId: Int) {
        if (displayId <= 0) return
        try {
            val m = cachedSetDisplayId ?: InputEvent::class.java.getMethod(
                "setDisplayId",
                Int::class.javaPrimitiveType,
            ).also { cachedSetDisplayId = it }
            m.invoke(event, displayId)
        } catch (_: Throwable) {
        }
    }

    fun inject(event: InputEvent, displayId: Int): Boolean {
        val (mgr, method) = resolveManagerAndMethod() ?: return false
        applyDisplayId(event, displayId)
        return try {
            (method.invoke(mgr, event, 0) as? Boolean) ?: false
        } catch (t: Throwable) {
            Log.w("TetherlyProInput", "injectInputEvent failed: ${t.message}")
            false
        }
    }
}
