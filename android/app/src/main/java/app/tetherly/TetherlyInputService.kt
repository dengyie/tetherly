package app.tetherly

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.GestureDescription
import android.content.Intent
import android.graphics.Path
import android.media.AudioManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.util.DisplayMetrics
import android.view.Surface
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.EditorInfo
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.ArrayDeque

/**
 * AccessibilityService providing reverse remote-control injection for
 * standard (non-ADB) phone mirroring:
 * - Incremental continuous drag via `StrokeDescription(..., willContinue = true)`
 * - Multi-touch tracking via `TYPE_INPUT_TOUCH`
 * - Smooth wheel scroll strokes
 * - Unicode text injection via API 33+ `InputMethod` with `ACTION_SET_TEXT` fallback
 * - Android navigation & device global actions (`1..=11`)
 *
 * Security: never logs injected text or Unicode codepoints.
 */
class TetherlyInputService : AccessibilityService() {
    private val mainHandler = Handler(Looper.getMainLooper())

    private var cursorPxX: Float = 0f
    private var cursorPxY: Float = 0f
    private var leftDown: Boolean = false
    private var dragStroke: GestureDescription.StrokeDescription? = null
    private var dragLastX: Float = 0f
    private var dragLastY: Float = 0f
    private var gestureInFlight: Boolean = false
    private var pendingDragPoint: Pair<Float, Float>? = null
    private var pendingDragClose: Boolean = false

    private val gestureQueue = ArrayDeque<GestureDescription>()
    private val activeTouches = LinkedHashMap<Int, TouchPointerState>()

    private data class TouchPointerState(
        var x: Float,
        var y: Float,
        var stroke: GestureDescription.StrokeDescription?,
    )

    override fun onServiceConnected() {
        super.onServiceConnected()
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                serviceInfo = serviceInfo?.apply {
                    flags = flags or AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
                }
            } catch (_: Throwable) {
            }
        }
        val (w, h) = screenBounds()
        cursorPxX = w * 0.5f
        cursorPxY = h * 0.5f
        instance = this
        _isRunning.value = true
    }

    override fun onUnbind(intent: Intent?): Boolean {
        clearState()
        _isRunning.value = false
        if (instance === this) instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        clearState()
        _isRunning.value = false
        if (instance === this) instance = null
        super.onDestroy()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    override fun onInterrupt() {}

    private fun clearState() {
        leftDown = false
        dragStroke = null
        gestureInFlight = false
        pendingDragPoint = null
        pendingDragClose = false
        gestureQueue.clear()
        activeTouches.clear()
    }

    private fun handleEvents(events: List<RemoteInputCmd>) {
        if (events.isEmpty()) return
        val (screenW, screenH) = screenBounds()
        for (cmd in events) {
            when (cmd) {
                is RemoteInputCmd.Move -> {
                    val (px, py) = normToPx(cmd.x, cmd.y, screenW, screenH)
                    cursorPxX = px
                    cursorPxY = py
                    if (leftDown) {
                        onDragMove(px, py)
                    }
                }
                is RemoteInputCmd.Button -> {
                    handleButton(cmd.mask, cmd.down, screenW, screenH)
                }
                is RemoteInputCmd.Wheel -> {
                    handleWheel(cmd.dx, cmd.dy, screenW, screenH)
                }
                is RemoteInputCmd.Touch -> {
                    handleTouch(cmd, screenW, screenH)
                }
                is RemoteInputCmd.Unicode -> {
                    handleUnicode(cmd.codepoint)
                }
                is RemoteInputCmd.DeviceAction -> {
                    handleDeviceAction(cmd.action)
                }
                is RemoteInputCmd.Key -> {
                    handleKey(cmd)
                }
                RemoteInputCmd.Enter -> {}
                RemoteInputCmd.Leave -> {
                    if (leftDown) {
                        leftDown = false
                        finishDrag(cursorPxX, cursorPxY)
                    }
                }
            }
        }
    }

    private fun handleButton(mask: Int, down: Boolean, screenW: Int, screenH: Int) {
        when (mask) {
            BTN_LEFT -> {
                if (down) {
                    if (!leftDown) {
                        leftDown = true
                        dragStroke = null
                        dragLastX = cursorPxX
                        dragLastY = cursorPxY
                        pendingDragPoint = null
                        pendingDragClose = false
                    }
                } else if (leftDown) {
                    leftDown = false
                    if (dragStroke == null && !gestureInFlight) {
                        dispatchTap(cursorPxX, cursorPxY)
                    } else {
                        finishDrag(cursorPxX, cursorPxY)
                    }
                }
            }
            BTN_RIGHT -> {
                if (down) performGlobalAction(GLOBAL_ACTION_BACK)
            }
            BTN_MIDDLE -> {
                if (down) performGlobalAction(GLOBAL_ACTION_HOME)
            }
            BTN_X1 -> {
                if (down) performGlobalAction(GLOBAL_ACTION_RECENTS)
            }
            BTN_X2 -> {
                if (down) performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS)
            }
        }
    }

    private fun onDragMove(px: Float, py: Float) {
        if (gestureInFlight) {
            pendingDragPoint = px to py
            return
        }
        val prevStroke = dragStroke
        val path = Path().apply {
            moveTo(dragLastX, dragLastY)
            lineTo(px, py)
        }
        val nextStroke = if (prevStroke == null) {
            GestureDescription.StrokeDescription(path, 0L, DRAG_STEP_MS, true)
        } else {
            prevStroke.continueStroke(path, 0L, DRAG_STEP_MS, true)
        }
        dragStroke = nextStroke
        dragLastX = px
        dragLastY = py
        dispatchNextGesture(GestureDescription.Builder().addStroke(nextStroke).build())
    }

    private fun finishDrag(px: Float, py: Float) {
        if (gestureInFlight) {
            pendingDragPoint = px to py
            pendingDragClose = true
            return
        }
        val stroke = dragStroke
        if (stroke == null) {
            dispatchTap(px, py)
            return
        }
        val path = Path().apply {
            moveTo(dragLastX, dragLastY)
            lineTo(px, py)
        }
        val closing = stroke.continueStroke(path, 0L, DRAG_STEP_MS, false)
        dragStroke = null
        pendingDragPoint = null
        pendingDragClose = false
        dispatchNextGesture(GestureDescription.Builder().addStroke(closing).build())
    }

    private fun dispatchTap(px: Float, py: Float) {
        val path = Path().apply { moveTo(px, py) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, TAP_DURATION_MS, false)
        enqueueOrDispatch(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun handleWheel(dx: Int, dy: Int, screenW: Int, screenH: Int) {
        if (dx == 0 && dy == 0) return
        val startX = cursorPxX.coerceIn(1f, (screenW - 2).coerceAtLeast(1).toFloat())
        val startY = cursorPxY.coerceIn(1f, (screenH - 2).coerceAtLeast(1).toFloat())
        val deltaX = (dx.coerceIn(-10, 10) * WHEEL_STEP_PX)
        val deltaY = (dy.coerceIn(-10, 10) * WHEEL_STEP_PX)
        val endX = (startX + deltaX).coerceIn(0f, (screenW - 1).coerceAtLeast(1).toFloat())
        val endY = (startY + deltaY).coerceIn(0f, (screenH - 1).coerceAtLeast(1).toFloat())
        if (endX == startX && endY == startY) return

        val path = Path().apply {
            moveTo(startX, startY)
            lineTo(endX, endY)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, SCROLL_DURATION_MS, false)
        enqueueOrDispatch(GestureDescription.Builder().addStroke(stroke).build())
    }

    private fun handleTouch(cmd: RemoteInputCmd.Touch, screenW: Int, screenH: Int) {
        val (px, py) = normToPx(cmd.x, cmd.y, screenW, screenH)
        when (cmd.action) {
            TOUCH_ACTION_DOWN -> {
                if (activeTouches.size >= GestureDescription.getMaxStrokeCount()) return
                val path = Path().apply { moveTo(px, py) }
                val stroke = GestureDescription.StrokeDescription(path, 0L, DRAG_STEP_MS, true)
                activeTouches[cmd.pointerId] = TouchPointerState(px, py, stroke)
                dispatchTouchSnapshot()
            }
            TOUCH_ACTION_MOVE -> {
                val state = activeTouches[cmd.pointerId] ?: return
                val prev = state.stroke
                val path = Path().apply {
                    moveTo(state.x, state.y)
                    lineTo(px, py)
                }
                state.stroke = prev?.continueStroke(path, 0L, DRAG_STEP_MS, true)
                    ?: GestureDescription.StrokeDescription(path, 0L, DRAG_STEP_MS, true)
                state.x = px
                state.y = py
                dispatchTouchSnapshot()
            }
            TOUCH_ACTION_UP, TOUCH_ACTION_CANCEL -> {
                val state = activeTouches.remove(cmd.pointerId) ?: return
                val prev = state.stroke ?: return
                val path = Path().apply {
                    moveTo(state.x, state.y)
                    lineTo(px, py)
                }
                val closing = prev.continueStroke(path, 0L, DRAG_STEP_MS, false)
                val builder = GestureDescription.Builder().addStroke(closing)
                for ((_, other) in activeTouches) {
                    val otherStroke = other.stroke ?: continue
                    val holdPath = Path().apply { moveTo(other.x, other.y) }
                    val cont = otherStroke.continueStroke(holdPath, 0L, DRAG_STEP_MS, true)
                    other.stroke = cont
                    builder.addStroke(cont)
                }
                enqueueOrDispatch(builder.build())
            }
        }
    }

    private fun dispatchTouchSnapshot() {
        if (activeTouches.isEmpty()) return
        val builder = GestureDescription.Builder()
        var count = 0
        for ((_, state) in activeTouches) {
            val s = state.stroke ?: continue
            builder.addStroke(s)
            count += 1
        }
        if (count > 0) {
            enqueueOrDispatch(builder.build())
        }
    }

    private fun enqueueOrDispatch(gesture: GestureDescription) {
        if (gestureInFlight) {
            if (gestureQueue.size < MAX_GESTURE_QUEUE) {
                gestureQueue.addLast(gesture)
            }
            return
        }
        dispatchNextGesture(gesture)
    }

    private fun dispatchNextGesture(gesture: GestureDescription) {
        gestureInFlight = true
        val accepted = try {
            dispatchGesture(
                gesture,
                object : GestureResultCallback() {
                    override fun onCompleted(gestureDescription: GestureDescription?) {
                        onGestureFinished(cancelled = false)
                    }

                    override fun onCancelled(gestureDescription: GestureDescription?) {
                        onGestureFinished(cancelled = true)
                    }
                },
                mainHandler,
            )
        } catch (_: Throwable) {
            false
        }
        if (!accepted) {
            onGestureFinished(cancelled = true)
        }
    }

    private fun onGestureFinished(cancelled: Boolean) {
        gestureInFlight = false
        if (cancelled) {
            dragStroke = null
            pendingDragPoint = null
            pendingDragClose = false
            activeTouches.clear()
        } else {
            val pendingPt = pendingDragPoint
            val shouldClose = pendingDragClose
            pendingDragPoint = null
            pendingDragClose = false
            if (shouldClose) {
                val target = pendingPt ?: (cursorPxX to cursorPxY)
                finishDrag(target.first, target.second)
                return
            }
            if (leftDown && pendingPt != null) {
                onDragMove(pendingPt.first, pendingPt.second)
                return
            }
        }
        val queued = gestureQueue.pollFirst()
        if (queued != null) {
            dispatchNextGesture(queued)
        }
    }

    private fun handleUnicode(codepoint: Int) {
        if (!Character.isValidCodePoint(codepoint) || codepoint == 0) return
        val text = String(Character.toChars(codepoint))

        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.commitText(text, 1, null)
                    return
                }
            } catch (_: Throwable) {
            }
        }

        val root = rootInActiveWindow ?: return
        val focus = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        if (!focus.isEditable) return
        val existing = if (focus.isShowingHintText) "" else (focus.text?.toString() ?: "")
        val args = Bundle().apply {
            putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                existing + text,
            )
        }
        focus.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun handleKey(cmd: RemoteInputCmd.Key) {
        if (!cmd.down) return
        when (cmd.code) {
            VK_BACK -> deleteAroundCursor(before = 1, after = 0)
            VK_DELETE -> deleteAroundCursor(before = 0, after = 1)
            VK_RETURN -> handleReturnKey()
            VK_ESCAPE -> performGlobalAction(GLOBAL_ACTION_BACK)
            VK_HOME -> performGlobalAction(GLOBAL_ACTION_HOME)
            VK_TAB -> handleUnicode('\t'.code)
            else -> {
                if ((cmd.mods and (MOD_CTRL or MOD_ALT or MOD_WIN)) == 0) {
                    vkToPrintableChar(cmd.code, (cmd.mods and MOD_SHIFT) != 0)?.let { ch ->
                        handleUnicode(ch.code)
                    }
                }
            }
        }
    }

    private fun deleteAroundCursor(before: Int, after: Int) {
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val ic = inputMethod?.currentInputConnection
                if (ic != null) {
                    ic.deleteSurroundingText(before, after)
                    return
                }
            } catch (_: Throwable) {
            }
        }
        if (before > 0) {
            val root = rootInActiveWindow ?: return
            val focus = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
            if (!focus.isEditable || focus.isShowingHintText) return
            val existing = focus.text?.toString() ?: return
            if (existing.isEmpty()) return
            val updated = existing.dropLast(before)
            val args = Bundle().apply {
                putCharSequence(
                    AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                    updated,
                )
            }
            focus.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
        }
    }

    private fun handleReturnKey() {
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                val im = inputMethod
                val ic = im?.currentInputConnection
                if (ic != null) {
                    val info = im.currentInputEditorInfo
                    val inputType = info?.inputType ?: 0
                    val isMultiLine = (inputType and InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0
                    val imeAction = (info?.imeOptions ?: 0) and EditorInfo.IME_MASK_ACTION
                    if (!isMultiLine &&
                        imeAction != EditorInfo.IME_ACTION_NONE &&
                        imeAction != EditorInfo.IME_ACTION_UNSPECIFIED
                    ) {
                        ic.performEditorAction(imeAction)
                    } else {
                        ic.commitText("\n", 1, null)
                    }
                    return
                }
            } catch (_: Throwable) {
            }
        }
        handleUnicode('\n'.code)
    }

    private fun vkToPrintableChar(code: Int, shift: Boolean): Char? = when (code) {
        VK_SPACE -> ' '
        in 0x30..0x39 -> if (shift) ")!@#$%^&*("[code - 0x30] else ('0'.code + (code - 0x30)).toChar()
        in 0x41..0x5A -> {
            val base = if (shift) 'A'.code else 'a'.code
            (base + (code - 0x41)).toChar()
        }
        0xBA -> if (shift) ':' else ';'
        0xBB -> if (shift) '+' else '='
        0xBC -> if (shift) '<' else ','
        0xBD -> if (shift) '_' else '-'
        0xBE -> if (shift) '>' else '.'
        0xBF -> if (shift) '?' else '/'
        0xC0 -> if (shift) '~' else '`'
        0xDB -> if (shift) '{' else '['
        0xDC -> if (shift) '|' else '\\'
        0xDD -> if (shift) '}' else ']'
        0xDE -> if (shift) '"' else '\''
        else -> null
    }

    private fun handleDeviceAction(action: Int) {
        when (action) {
            DEVICE_ACTION_BACK -> performGlobalAction(GLOBAL_ACTION_BACK)
            DEVICE_ACTION_HOME -> performGlobalAction(GLOBAL_ACTION_HOME)
            DEVICE_ACTION_RECENTS, DEVICE_ACTION_APP_SWITCH -> performGlobalAction(GLOBAL_ACTION_RECENTS)
            DEVICE_ACTION_NOTIFICATIONS -> performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS)
            DEVICE_ACTION_QUICK_SETTINGS -> performGlobalAction(GLOBAL_ACTION_QUICK_SETTINGS)
            DEVICE_ACTION_POWER -> performGlobalAction(GLOBAL_ACTION_POWER_DIALOG)
            DEVICE_ACTION_VOLUME_UP -> adjustMusicVolume(AudioManager.ADJUST_RAISE)
            DEVICE_ACTION_VOLUME_DOWN -> adjustMusicVolume(AudioManager.ADJUST_LOWER)
            DEVICE_ACTION_ROTATE -> toggleRotationIfPermitted()
            DEVICE_ACTION_LOCK_SCREEN -> {
                if (Build.VERSION.SDK_INT >= 28) {
                    performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN)
                }
            }
        }
    }

    private fun adjustMusicVolume(direction: Int) {
        try {
            val am = getSystemService(AudioManager::class.java)
            am?.adjustStreamVolume(AudioManager.STREAM_MUSIC, direction, AudioManager.FLAG_SHOW_UI)
        } catch (_: Throwable) {
        }
    }

    private fun toggleRotationIfPermitted() {
        try {
            if (!Settings.System.canWrite(this)) return
            val cr = contentResolver
            val current = Settings.System.getInt(cr, Settings.System.USER_ROTATION, Surface.ROTATION_0)
            val next = if (current == Surface.ROTATION_0) Surface.ROTATION_90 else Surface.ROTATION_0
            Settings.System.putInt(cr, Settings.System.ACCELEROMETER_ROTATION, 0)
            Settings.System.putInt(cr, Settings.System.USER_ROTATION, next)
        } catch (_: Throwable) {
        }
    }

    private fun screenBounds(): Pair<Int, Int> {
        val wm = getSystemService(WindowManager::class.java) ?: return 1080 to 2400
        return if (Build.VERSION.SDK_INT >= 30) {
            val b = wm.maximumWindowMetrics.bounds
            b.width().coerceAtLeast(1) to b.height().coerceAtLeast(1)
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(dm)
            dm.widthPixels.coerceAtLeast(1) to dm.heightPixels.coerceAtLeast(1)
        }
    }

    private fun normToPx(nx: Int, ny: Int, width: Int, height: Int): Pair<Float, Float> {
        val maxX = (width - 1).coerceAtLeast(1).toFloat()
        val maxY = (height - 1).coerceAtLeast(1).toFloat()
        val px = (nx.coerceIn(0, COORD_MAX) / COORD_MAX.toFloat() * maxX).coerceIn(0f, maxX)
        val py = (ny.coerceIn(0, COORD_MAX) / COORD_MAX.toFloat() * maxY).coerceIn(0f, maxY)
        return px to py
    }

    companion object {
        private val _isRunning = MutableStateFlow(false)
        val isRunning: StateFlow<Boolean> = _isRunning.asStateFlow()

        @Volatile
        private var instance: TetherlyInputService? = null

        fun dispatch(events: List<RemoteInputCmd>) {
            val svc = instance ?: return
            if (events.isEmpty()) return
            val copy = events.toList()
            svc.mainHandler.post { svc.handleEvents(copy) }
        }

        private const val COORD_MAX = 10_000
        private const val BTN_LEFT = 1
        private const val BTN_RIGHT = 2
        private const val BTN_MIDDLE = 4
        private const val BTN_X1 = 8
        private const val BTN_X2 = 16

        private const val TOUCH_ACTION_DOWN = 0
        private const val TOUCH_ACTION_MOVE = 1
        private const val TOUCH_ACTION_UP = 2
        private const val TOUCH_ACTION_CANCEL = 3

        private const val DEVICE_ACTION_BACK = 1
        private const val DEVICE_ACTION_HOME = 2
        private const val DEVICE_ACTION_RECENTS = 3
        private const val DEVICE_ACTION_NOTIFICATIONS = 4
        private const val DEVICE_ACTION_QUICK_SETTINGS = 5
        private const val DEVICE_ACTION_POWER = 6
        private const val DEVICE_ACTION_VOLUME_UP = 7
        private const val DEVICE_ACTION_VOLUME_DOWN = 8
        private const val DEVICE_ACTION_ROTATE = 9
        private const val DEVICE_ACTION_LOCK_SCREEN = 10
        private const val DEVICE_ACTION_APP_SWITCH = 11

        private const val VK_BACK = 0x08
        private const val VK_TAB = 0x09
        private const val VK_RETURN = 0x0D
        private const val VK_ESCAPE = 0x1B
        private const val VK_SPACE = 0x20
        private const val VK_HOME = 0x24
        private const val VK_DELETE = 0x2E

        private const val MOD_SHIFT = 1
        private const val MOD_CTRL = 2
        private const val MOD_ALT = 4
        private const val MOD_WIN = 8

        private const val DRAG_STEP_MS = 16L
        private const val TAP_DURATION_MS = 40L
        private const val SCROLL_DURATION_MS = 60L
        private const val WHEEL_STEP_PX = 48f
        private const val MAX_GESTURE_QUEUE = 64
    }
}
