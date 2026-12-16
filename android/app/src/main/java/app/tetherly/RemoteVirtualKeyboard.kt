package app.tetherly

import android.app.Activity
import android.content.Context
import android.text.InputType
import android.view.KeyEvent
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

private const val VK_BACK = 0x08
private const val VK_TAB = 0x09
private const val VK_RETURN = 0x0D
private const val VK_SHIFT = 0x10
private const val VK_CONTROL = 0x11
private const val VK_MENU = 0x12
private const val VK_CAPITAL = 0x14
private const val VK_ESCAPE = 0x1B
private const val VK_SPACE = 0x20
private const val VK_PRIOR = 0x21
private const val VK_NEXT = 0x22
private const val VK_END = 0x23
private const val VK_HOME = 0x24
private const val VK_LEFT = 0x25
private const val VK_UP = 0x26
private const val VK_RIGHT = 0x27
private const val VK_DOWN = 0x28
private const val VK_INSERT = 0x2D
private const val VK_DELETE = 0x2E
private const val VK_LWIN = 0x5B
private const val VK_F1 = 0x70

private const val MOD_SHIFT_BIT = 1
private const val MOD_CTRL_BIT = 2
private const val MOD_ALT_BIT = 4
private const val MOD_WIN_BIT = 8

data class ShortcutMacroSpec(
    val label: String,
    val vks: IntArray,
    val highlighted: Boolean = false,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is ShortcutMacroSpec) return false
        return label == other.label && vks.contentEquals(other.vks) && highlighted == other.highlighted
    }

    override fun hashCode(): Int {
        var result = label.hashCode()
        result = 31 * result + vks.contentHashCode()
        result = 31 * result + highlighted.hashCode()
        return result
    }
}

fun buildQuickShortcutSpecs(isMacPeer: Boolean): List<ShortcutMacroSpec> =
    if (isMacPeer) {
        listOf(
            ShortcutMacroSpec("Cmd+C", intArrayOf(VK_LWIN, 0x43), highlighted = true),
            ShortcutMacroSpec("Cmd+V", intArrayOf(VK_LWIN, 0x56), highlighted = true),
            ShortcutMacroSpec("Cmd+X", intArrayOf(VK_LWIN, 0x58), highlighted = true),
            ShortcutMacroSpec("Cmd+A", intArrayOf(VK_LWIN, 0x41), highlighted = true),
            ShortcutMacroSpec("Cmd+Z", intArrayOf(VK_LWIN, 0x5A), highlighted = true),
            ShortcutMacroSpec("Cmd+W", intArrayOf(VK_LWIN, 0x57), highlighted = true),
            ShortcutMacroSpec("Cmd+Q", intArrayOf(VK_LWIN, 0x51), highlighted = true),
            ShortcutMacroSpec("Cmd+Tab", intArrayOf(VK_LWIN, VK_TAB), highlighted = true),
            ShortcutMacroSpec("Cmd+Space", intArrayOf(VK_LWIN, VK_SPACE), highlighted = true),
        )
    } else {
        listOf(
            ShortcutMacroSpec("Ctrl+C", intArrayOf(VK_CONTROL, 0x43), highlighted = true),
            ShortcutMacroSpec("Ctrl+V", intArrayOf(VK_CONTROL, 0x56), highlighted = true),
            ShortcutMacroSpec("Ctrl+X", intArrayOf(VK_CONTROL, 0x58), highlighted = true),
            ShortcutMacroSpec("Ctrl+A", intArrayOf(VK_CONTROL, 0x41), highlighted = true),
            ShortcutMacroSpec("Ctrl+Z", intArrayOf(VK_CONTROL, 0x5A), highlighted = true),
            ShortcutMacroSpec("Alt+Tab", intArrayOf(VK_MENU, VK_TAB), highlighted = true),
            ShortcutMacroSpec("Win+D", intArrayOf(VK_LWIN, 0x44), highlighted = true),
            ShortcutMacroSpec("Ctrl+Alt+Del", intArrayOf(VK_CONTROL, VK_MENU, VK_DELETE), highlighted = true),
        )
    }

/**
 * Translates printable / control ASCII characters into `(win32VkCode, needsShift)`.
 * Used both by the IME bridge (so `Ctrl+a` typed on a soft keyboard fires a real
 * key combo rather than Unicode text) and by unit tests.
 */
fun asciiCharToWinVk(ch: Char): Pair<Int, Boolean>? = when (ch) {
    in 'a'..'z' -> (0x41 + (ch.code - 'a'.code)) to false
    in 'A'..'Z' -> (0x41 + (ch.code - 'A'.code)) to true
    in '0'..'9' -> (0x30 + (ch.code - '0'.code)) to false
    ' ' -> VK_SPACE to false
    '\t' -> VK_TAB to false
    '\n', '\r' -> VK_RETURN to false
    ')' -> 0x30 to true
    '!' -> 0x31 to true
    '@' -> 0x32 to true
    '#' -> 0x33 to true
    '$' -> 0x34 to true
    '%' -> 0x35 to true
    '^' -> 0x36 to true
    '&' -> 0x37 to true
    '*' -> 0x38 to true
    '(' -> 0x39 to true
    ';' -> 0xBA to false
    ':' -> 0xBA to true
    '=' -> 0xBB to false
    '+' -> 0xBB to true
    ',' -> 0xBC to false
    '<' -> 0xBC to true
    '-' -> 0xBD to false
    '_' -> 0xBD to true
    '.' -> 0xBE to false
    '>' -> 0xBE to true
    '/' -> 0xBF to false
    '?' -> 0xBF to true
    '`' -> 0xC0 to false
    '~' -> 0xC0 to true
    '[' -> 0xDB to false
    '{' -> 0xDB to true
    '\\' -> 0xDC to false
    '|' -> 0xDC to true
    ']' -> 0xDD to false
    '}' -> 0xDD to true
    '\'' -> 0xDE to false
    '"' -> 0xDE to true
    else -> null
}

enum class ImeKeyDisposition {
    DISPATCH_DOWN,
    CONSUME_UP,
    FORWARD_SUPER,
}

/**
 * Pure-Kotlin composing & key-pairing state machine for [RemoteImeEditText].
 *
 * Prevents stuck `isComposing == true` deadlocks when Chinese IMEs clear the
 * composing buffer via `deleteSurroundingText`, and pairs `ACTION_DOWN` /
 * `ACTION_UP` for control keys so matched key-ups are consumed cleanly instead
 * of clearing sticky modifiers.
 */
class ImeComposingStateMachine {
    var isComposing: Boolean = false
        private set

    private val pendingControlKeyUps = HashSet<Int>()

    /** Updates composing state from `setComposingText`; returns the new state if it changed, else `null`. */
    fun onSetComposingText(text: CharSequence?): Boolean? =
        transitionTo(!text.isNullOrEmpty())

    /** Updates composing state from `setComposingRegion`; returns the new state if it changed, else `null`. */
    fun onSetComposingRegion(start: Int, end: Int): Boolean? =
        transitionTo(start >= 0 && end > start)

    /** Clears composing state on `commitText` / `finishComposingText`; returns `true` if it transitioned from composing to idle. */
    fun onCommitOrFinish(): Boolean = transitionTo(false) == false

    /**
     * Re-evaluates composing state after `deleteSurroundingText` / `deleteSurroundingTextInCodePoints`.
     * Clears `isComposing = false` when no composing span remains (`composingSpanStart < 0`)
     * or the editable buffer is empty, returning `true` if it transitioned from composing to idle.
     */
    fun onAfterDeleteSurroundingText(
        composingSpanStart: Int,
        editableEmpty: Boolean,
    ): Boolean {
        if (composingSpanStart < 0 || editableEmpty) {
            return transitionTo(false) == false
        }
        return false
    }

    /**
     * Evaluates `InputConnection.sendKeyEvent` for mappable control keys (`DEL`, `ENTER`, arrows, etc.).
     * Dispatches on `ACTION_DOWN` when idle, consumes the matching `ACTION_UP`, and otherwise
     * forwards to `super.sendKeyEvent`.
     */
    fun onControlKeyEvent(keyCode: Int, action: Int): ImeKeyDisposition {
        if (action == KeyEvent.ACTION_DOWN && !isComposing) {
            pendingControlKeyUps.add(keyCode)
            return ImeKeyDisposition.DISPATCH_DOWN
        }
        if (action == KeyEvent.ACTION_UP && pendingControlKeyUps.remove(keyCode)) {
            return ImeKeyDisposition.CONSUME_UP
        }
        return ImeKeyDisposition.FORWARD_SUPER
    }

    fun reset(): Boolean {
        pendingControlKeyUps.clear()
        return transitionTo(false) == false
    }

    private fun transitionTo(next: Boolean): Boolean? {
        if (isComposing == next) return null
        isComposing = next
        return next
    }
}

/**
 * Custom View `EditText` that avoids fullscreen extract UI in landscape and
 * reliably delivers committed CJK/Unicode text, backspace on empty buffer,
 * and special IME control keys (Enter/Tab/Escape/DPAD).
 */
class RemoteImeEditText(context: Context) : EditText(context) {
    var onComposingChanged: (Boolean) -> Unit = {}
    var onCommitTextBridge: (String) -> Unit = {}
    var onSendControlVk: (Int) -> Unit = {}

    private val stateMachine = ImeComposingStateMachine()

    init {
        isSingleLine = true
        imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_ACTION_NONE
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        isFocusable = true
        isFocusableInTouchMode = true
        setBackgroundColor(android.graphics.Color.TRANSPARENT)
        setTextColor(android.graphics.Color.WHITE)
        setHintTextColor(0xFF7D8A99.toInt())
        hint = "点击输入中文或英文发送至电脑…"
        textSize = 14f
        setPadding(0, 0, 0, 0)
    }

    private fun syncComposingFromEditable() {
        val editable = this@RemoteImeEditText.text
        val spanStart = if (editable != null) {
            BaseInputConnection.getComposingSpanStart(editable)
        } else {
            -1
        }
        if (stateMachine.onAfterDeleteSurroundingText(spanStart, editable.isNullOrEmpty())) {
            onComposingChanged(false)
        }
    }

    private fun clearEditableInPlace() {
        val editable = this@RemoteImeEditText.text
        if (!editable.isNullOrEmpty()) {
            editable.clear()
        }
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        if (stateMachine.reset()) {
            onComposingChanged(false)
        }
        outAttrs.imeOptions = outAttrs.imeOptions or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_ACTION_NONE
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        val base = super.onCreateInputConnection(outAttrs) ?: BaseInputConnection(this, true)
        return object : android.view.inputmethod.InputConnectionWrapper(base, true) {
            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                stateMachine.onSetComposingText(text)?.let(onComposingChanged)
                return super.setComposingText(text, newCursorPosition)
            }

            override fun setComposingRegion(start: Int, end: Int): Boolean {
                stateMachine.onSetComposingRegion(start, end)?.let(onComposingChanged)
                return super.setComposingRegion(start, end)
            }

            override fun finishComposingText(): Boolean {
                val committed = this@RemoteImeEditText.text?.toString().orEmpty()
                val res = super.finishComposingText()
                if (stateMachine.onCommitOrFinish()) {
                    onComposingChanged(false)
                }
                if (committed.isNotEmpty()) {
                    clearEditableInPlace()
                    onCommitTextBridge(committed)
                }
                return res
            }

            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                val current = text?.toString().orEmpty()
                val res = super.commitText("", 1)
                if (stateMachine.onCommitOrFinish()) {
                    onComposingChanged(false)
                }
                clearEditableInPlace()
                if (current.isNotEmpty()) {
                    onCommitTextBridge(current)
                }
                return res
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (!stateMachine.isComposing && this@RemoteImeEditText.text.isNullOrEmpty()) {
                    repeat(beforeLength.coerceIn(0, 8)) { onSendControlVk(VK_BACK) }
                    repeat(afterLength.coerceIn(0, 8)) { onSendControlVk(VK_DELETE) }
                    return true
                }
                val res = super.deleteSurroundingText(beforeLength, afterLength)
                syncComposingFromEditable()
                return res
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
                if (!stateMachine.isComposing && this@RemoteImeEditText.text.isNullOrEmpty()) {
                    repeat(beforeLength.coerceIn(0, 8)) { onSendControlVk(VK_BACK) }
                    repeat(afterLength.coerceIn(0, 8)) { onSendControlVk(VK_DELETE) }
                    return true
                }
                val res = super.deleteSurroundingTextInCodePoints(beforeLength, afterLength)
                syncComposingFromEditable()
                return res
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                val vk = when (event.keyCode) {
                    KeyEvent.KEYCODE_DEL -> VK_BACK
                    KeyEvent.KEYCODE_FORWARD_DEL -> VK_DELETE
                    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> VK_RETURN
                    KeyEvent.KEYCODE_TAB -> VK_TAB
                    KeyEvent.KEYCODE_ESCAPE -> VK_ESCAPE
                    KeyEvent.KEYCODE_DPAD_LEFT -> VK_LEFT
                    KeyEvent.KEYCODE_DPAD_UP -> VK_UP
                    KeyEvent.KEYCODE_DPAD_RIGHT -> VK_RIGHT
                    KeyEvent.KEYCODE_DPAD_DOWN -> VK_DOWN
                    else -> null
                }
                if (vk != null) {
                    when (stateMachine.onControlKeyEvent(event.keyCode, event.action)) {
                        ImeKeyDisposition.DISPATCH_DOWN -> {
                            onSendControlVk(vk)
                            return true
                        }
                        ImeKeyDisposition.CONSUME_UP -> return true
                        ImeKeyDisposition.FORWARD_SUPER -> Unit
                    }
                }
                val res = super.sendKeyEvent(event)
                if (event.keyCode == KeyEvent.KEYCODE_DEL || event.keyCode == KeyEvent.KEYCODE_FORWARD_DEL) {
                    syncComposingFromEditable()
                }
                return res
            }
        }
    }
}

fun showSoftIme(activity: Activity, view: RemoteImeEditText) {
    view.requestFocus()
    val imm = activity.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
    imm?.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
    WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        .show(WindowInsetsCompat.Type.ime())
    view.postDelayed({
        view.requestFocus()
        imm?.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
    }, 60L)
}

fun hideSoftIme(activity: Activity, view: RemoteImeEditText?) {
    val target = view ?: activity.currentFocus ?: activity.window.decorView
    val imm = activity.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
    imm?.hideSoftInputFromWindow(target.windowToken, 0)
    WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        .hide(WindowInsetsCompat.Type.ime())
}

@Composable
fun RemoteImeBridgeField(
    activity: Activity,
    visible: Boolean,
    stickyMods: Int,
    onComposingChanged: (Boolean) -> Unit,
    onCommitText: (String) -> Unit,
    onTapControlVk: (Int) -> Unit,
    onToggleMod: (Int, Int) -> Unit,
    onSendMacro: (IntArray) -> Unit,
    onClose: () -> Unit,
    isMacPeer: Boolean,
    modifier: Modifier = Modifier,
) {
    if (!visible) return

    var editView by remember { mutableStateOf<RemoteImeEditText?>(null) }

    LaunchedEffect(visible, editView) {
        val v = editView
        if (visible && v != null) {
            showSoftIme(activity, v)
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            onComposingChanged(false)
            hideSoftIme(activity, editView)
        }
    }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .imePadding()
            .background(Color(0xEB11161D))
            .padding(horizontal = 8.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        // Sticky modifiers & quick PC shortcuts bar above the IME
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            VirtualModChip("Ctrl", (stickyMods and MOD_CTRL_BIT) != 0) {
                onToggleMod(MOD_CTRL_BIT, VK_CONTROL)
            }
            VirtualModChip("Alt", (stickyMods and MOD_ALT_BIT) != 0) {
                onToggleMod(MOD_ALT_BIT, VK_MENU)
            }
            VirtualModChip(if (isMacPeer) "Cmd" else "Win", (stickyMods and MOD_WIN_BIT) != 0) {
                onToggleMod(MOD_WIN_BIT, VK_LWIN)
            }
            VirtualModChip("Shift", (stickyMods and MOD_SHIFT_BIT) != 0) {
                onToggleMod(MOD_SHIFT_BIT, VK_SHIFT)
            }
            VirtualActionButton("Esc") { onTapControlVk(VK_ESCAPE) }
            VirtualActionButton("Tab") { onTapControlVk(VK_TAB) }
            VirtualActionButton("⌫") { onTapControlVk(VK_BACK) }
            VirtualActionButton("Enter") { onTapControlVk(VK_RETURN) }
            VirtualActionButton("Del") { onTapControlVk(VK_DELETE) }
            VirtualActionButton("←") { onTapControlVk(VK_LEFT) }
            VirtualActionButton("↑") { onTapControlVk(VK_UP) }
            VirtualActionButton("↓") { onTapControlVk(VK_DOWN) }
            VirtualActionButton("→") { onTapControlVk(VK_RIGHT) }
            VirtualActionButton("Home") { onTapControlVk(VK_HOME) }
            VirtualActionButton("End") { onTapControlVk(VK_END) }
            val shortcutSpecs = remember(isMacPeer) { buildQuickShortcutSpecs(isMacPeer) }
            shortcutSpecs.forEach { spec ->
                VirtualActionButton(spec.label, highlighted = spec.highlighted) {
                    onSendMacro(spec.vks)
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(40.dp)
                    .background(Color(0xFF1E2631), RoundedCornerShape(10.dp))
                    .border(1.dp, Color(0x33FFFFFF), RoundedCornerShape(10.dp))
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                    ) {
                        editView?.let { showSoftIme(activity, it) }
                    }
                    .padding(horizontal = 12.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                AndroidView(
                    modifier = Modifier.fillMaxWidth(),
                    factory = { ctx ->
                        RemoteImeEditText(ctx).also { v ->
                            v.onComposingChanged = onComposingChanged
                            v.onCommitTextBridge = onCommitText
                            v.onSendControlVk = onTapControlVk
                            editView = v
                        }
                    },
                    update = { v ->
                        v.onComposingChanged = onComposingChanged
                        v.onCommitTextBridge = onCommitText
                        v.onSendControlVk = onTapControlVk
                    },
                )
            }
            OutlinedButton(
                onClick = {
                    editView?.let { v -> showSoftIme(activity, v) }
                },
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text("弹起键盘", fontSize = 12.sp)
            }
            OutlinedButton(
                onClick = {
                    hideSoftIme(activity, editView)
                    onClose()
                },
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text("收起", fontSize = 12.sp)
            }
        }
    }
}

private data class PcKeySpec(
    val label: String,
    val shiftLabel: String? = null,
    val vk: Int,
    val weight: Float = 1f,
    val modBit: Int = 0,
    val isAccent: Boolean = false,
)

@Composable
fun SimulatedPcKeyboardPanel(
    stickyMods: Int,
    isMacPeer: Boolean,
    onToggleMod: (Int, Int) -> Unit,
    onTapKey: (Int) -> Unit,
    onSendMacro: (IntArray) -> Unit,
    onSwitchToIme: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var capsOn by remember { mutableStateOf(false) }
    val shiftOn = (stickyMods and MOD_SHIFT_BIT) != 0

    val row1 = remember {
        listOf(
            PcKeySpec("`", "~", 0xC0, 0.9f),
            PcKeySpec("1", "!", 0x31),
            PcKeySpec("2", "@", 0x32),
            PcKeySpec("3", "#", 0x33),
            PcKeySpec("4", "$", 0x34),
            PcKeySpec("5", "%", 0x35),
            PcKeySpec("6", "^", 0x36),
            PcKeySpec("7", "&", 0x37),
            PcKeySpec("8", "*", 0x38),
            PcKeySpec("9", "(", 0x39),
            PcKeySpec("0", ")", 0x30),
            PcKeySpec("-", "_", 0xBD),
            PcKeySpec("=", "+", 0xBB),
            PcKeySpec("⌫", null, VK_BACK, 1.5f),
        )
    }
    val row2 = remember {
        listOf(
            PcKeySpec("Tab", null, VK_TAB, 1.35f),
            PcKeySpec("q", "Q", 0x51),
            PcKeySpec("w", "W", 0x57),
            PcKeySpec("e", "E", 0x45),
            PcKeySpec("r", "R", 0x52),
            PcKeySpec("t", "T", 0x54),
            PcKeySpec("y", "Y", 0x59),
            PcKeySpec("u", "U", 0x55),
            PcKeySpec("i", "I", 0x49),
            PcKeySpec("o", "O", 0x4F),
            PcKeySpec("p", "P", 0x50),
            PcKeySpec("[", "{", 0xDB),
            PcKeySpec("]", "}", 0xDD),
            PcKeySpec("\\", "|", 0xDC, 1.15f),
        )
    }
    val row3 = remember {
        listOf(
            PcKeySpec("Caps", null, VK_CAPITAL, 1.5f),
            PcKeySpec("a", "A", 0x41),
            PcKeySpec("s", "S", 0x53),
            PcKeySpec("d", "D", 0x44),
            PcKeySpec("f", "F", 0x46),
            PcKeySpec("g", "G", 0x47),
            PcKeySpec("h", "H", 0x48),
            PcKeySpec("j", "J", 0x4A),
            PcKeySpec("k", "K", 0x4B),
            PcKeySpec("l", "L", 0x4C),
            PcKeySpec(";", ":", 0xBA),
            PcKeySpec("'", "\"", 0xDE),
            PcKeySpec("Enter", null, VK_RETURN, 1.8f, isAccent = true),
        )
    }
    val row4 = remember {
        listOf(
            PcKeySpec("Shift", null, VK_SHIFT, 1.9f, modBit = MOD_SHIFT_BIT),
            PcKeySpec("z", "Z", 0x5A),
            PcKeySpec("x", "X", 0x58),
            PcKeySpec("c", "C", 0x43),
            PcKeySpec("v", "V", 0x56),
            PcKeySpec("b", "B", 0x42),
            PcKeySpec("n", "N", 0x4E),
            PcKeySpec("m", "M", 0x4D),
            PcKeySpec(",", "<", 0xBC),
            PcKeySpec(".", ">", 0xBE),
            PcKeySpec("/", "?", 0xBF),
            PcKeySpec("↑", null, VK_UP, 1.1f),
            PcKeySpec("Del", null, VK_DELETE, 1.3f),
        )
    }
    val row5 = remember(isMacPeer) {
        listOf(
            PcKeySpec("Ctrl", null, VK_CONTROL, 1.3f, modBit = MOD_CTRL_BIT),
            PcKeySpec(if (isMacPeer) "Cmd" else "Win", null, VK_LWIN, 1.15f, modBit = MOD_WIN_BIT),
            PcKeySpec("Alt", null, VK_MENU, 1.15f, modBit = MOD_ALT_BIT),
            PcKeySpec("Space", null, VK_SPACE, 4.4f),
            PcKeySpec("←", null, VK_LEFT, 1.0f),
            PcKeySpec("↓", null, VK_DOWN, 1.0f),
            PcKeySpec("→", null, VK_RIGHT, 1.0f),
        )
    }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .background(Color(0xE00F141B))
            .border(1.dp, Color(0x28FFFFFF), RoundedCornerShape(topStart = 12.dp, topEnd = 12.dp))
            .padding(horizontal = 6.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        // Function keys & OS macros + close/IME switcher strip
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            VirtualActionButton("Esc") { onTapKey(VK_ESCAPE) }
            for (i in 0 until 12) {
                VirtualActionButton("F${i + 1}") { onTapKey(VK_F1 + i) }
            }
            VirtualActionButton("Ins") { onTapKey(VK_INSERT) }
            VirtualActionButton("Home") { onTapKey(VK_HOME) }
            VirtualActionButton("End") { onTapKey(VK_END) }
            VirtualActionButton("PgUp") { onTapKey(VK_PRIOR) }
            VirtualActionButton("PgDn") { onTapKey(VK_NEXT) }
            val shortcutSpecs = remember(isMacPeer) { buildQuickShortcutSpecs(isMacPeer) }
            shortcutSpecs.forEach { spec ->
                VirtualActionButton(spec.label, highlighted = spec.highlighted) {
                    onSendMacro(spec.vks)
                }
            }
            VirtualActionButton("输入法") { onSwitchToIme() }
            VirtualActionButton("收起") { onClose() }
        }

        val rows = listOf(row1, row2, row3, row4, row5)
        rows.forEach { row ->
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                row.forEach { key ->
                    val isModActive = key.modBit != 0 && (stickyMods and key.modBit) != 0
                    val isCapsKey = key.vk == VK_CAPITAL
                    val highlighted = isModActive || (isCapsKey && capsOn)
                    val isLetter = key.label.length == 1 && key.label[0] in 'a'..'z'
                    val useShift = if (isLetter) (shiftOn xor capsOn) else shiftOn
                    val displayLabel = if (useShift && key.shiftLabel != null) key.shiftLabel else key.label

                    val bg = when {
                        highlighted -> Color(0xFF1E88E5)
                        key.isAccent -> Color(0xFF2E5C9A)
                        else -> Color(0xFF1E2631)
                    }
                    val border = if (highlighted) Color(0xFF90CAF9) else Color(0x28FFFFFF)

                    Box(
                        modifier = Modifier
                            .weight(key.weight)
                            .height(34.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(bg)
                            .border(1.dp, border, RoundedCornerShape(6.dp))
                            .clickable {
                                when {
                                    key.modBit != 0 -> onToggleMod(key.modBit, key.vk)
                                    isCapsKey -> {
                                        capsOn = !capsOn
                                        onTapKey(VK_CAPITAL)
                                    }
                                    else -> onTapKey(key.vk)
                                }
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = displayLabel,
                            color = Color.White,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                            overflow = TextOverflow.Clip,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun VirtualModChip(label: String, active: Boolean, onClick: () -> Unit) {
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(if (active) Color(0xFF1E88E5) else Color(0xFF1B222C))
            .border(1.dp, if (active) Color(0xFF90CAF9) else Color(0x33FFFFFF), RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun VirtualActionButton(
    label: String,
    highlighted: Boolean = false,
    onClick: () -> Unit,
) {
    val bg = if (highlighted) Color(0xFF283548) else Color(0xFF1B222C)
    val border = if (highlighted) Color(0xFF64B5F6) else Color(0x33FFFFFF)
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(bg)
            .border(1.dp, border, RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, maxLines = 1)
    }
}
