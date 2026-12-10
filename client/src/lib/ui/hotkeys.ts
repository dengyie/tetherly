// Canonical hotkey chord formatting & KeyboardEvent normalization matching `platform/hotkeys.rs`.

const SPECIAL_CODE_MAP: Record<string, string> = {
  Escape: "escape",
  Tab: "tab",
  Space: "space",
  Enter: "enter",
  Backspace: "backspace",
  Delete: "delete",
  Insert: "insert",
  Home: "home",
  End: "end",
  PageUp: "pageup",
  PageDown: "pagedown",
  ArrowUp: "up",
  ArrowDown: "down",
  ArrowLeft: "left",
  ArrowRight: "right",
  ScrollLock: "scrolllock",
  Pause: "pause",
  PrintScreen: "printscreen",
  Minus: "minus",
  Equal: "equal",
  BracketLeft: "bracketleft",
  BracketRight: "bracketright",
  Backslash: "backslash",
  Semicolon: "semicolon",
  Quote: "quote",
  Comma: "comma",
  Period: "period",
  Slash: "slash",
  Backquote: "backquote",
};

const SPECIAL_KEY_MAP: Record<string, string> = {
  escape: "escape",
  esc: "escape",
  tab: "tab",
  " ": "space",
  spacebar: "space",
  enter: "enter",
  backspace: "backspace",
  delete: "delete",
  insert: "insert",
  home: "home",
  end: "end",
  pageup: "pageup",
  pagedown: "pagedown",
  arrowup: "up",
  arrowdown: "down",
  arrowleft: "left",
  arrowright: "right",
  scrolllock: "scrolllock",
  pause: "pause",
  printscreen: "printscreen",
  "-": "minus",
  "=": "equal",
  "[": "bracketleft",
  "]": "bracketright",
  "\\": "backslash",
  ";": "semicolon",
  "'": "quote",
  ",": "comma",
  ".": "period",
  "/": "slash",
  "`": "backquote",
};

const STANDALONE_KEYS = new Set<string>([
  ...Array.from({ length: 24 }, (_, i) => `f${i + 1}`),
  "printscreen",
  "scrolllock",
  "pause",
]);

const MODIFIER_KEYS = new Set(["Control", "Alt", "Shift", "Meta", "AltGraph", "OS"]);

export type RecordedChordResult =
  | { ok: true; chord: string }
  | { ok: false; kind: "ignore" | "cancel" | "need_modifier" | "unsupported"; message?: string };

export function normalizeKeyFromEvent(e: KeyboardEvent): string | null {
  const code = e.code ?? "";
  if (code) {
    if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
    if (/^Digit[0-9]$/.test(code)) return code.slice(5);
    if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code.toLowerCase();
    if (SPECIAL_CODE_MAP[code]) return SPECIAL_CODE_MAP[code];
  }
  const key = (e.key ?? "").toLowerCase();
  if (/^[a-z0-9]$/.test(key)) return key;
  if (/^f([1-9]|1[0-9]|2[0-4])$/.test(key)) return key;
  return SPECIAL_KEY_MAP[key] ?? null;
}

export function chordFromKeyboardEvent(e: KeyboardEvent): RecordedChordResult {
  if (e.isComposing || e.keyCode === 229) {
    return { ok: false, kind: "ignore" };
  }
  if (MODIFIER_KEYS.has(e.key)) {
    return { ok: false, kind: "ignore" };
  }
  const hasMod = e.ctrlKey || e.altKey || e.shiftKey || e.metaKey;
  if ((e.code === "Escape" || e.key === "Escape") && !hasMod) {
    return { ok: false, kind: "cancel" };
  }
  const key = normalizeKeyFromEvent(e);
  if (!key) {
    return { ok: false, kind: "unsupported", message: "不支持该按键" };
  }
  if (!hasMod && !STANDALONE_KEYS.has(key)) {
    return { ok: false, kind: "need_modifier", message: "请配合 Ctrl / Alt / Shift / Super 修饰键" };
  }
  const parts: string[] = [];
  if (e.ctrlKey) parts.push("ctrl");
  if (e.altKey) parts.push("alt");
  if (e.shiftKey) parts.push("shift");
  if (e.metaKey) parts.push("super");
  parts.push(key);
  return { ok: true, chord: parts.join("+") };
}

const TOKEN_DISPLAY_KEY: Record<string, string> = {
  escape: "Esc",
  space: "Space",
  enter: "Enter",
  tab: "Tab",
  backspace: "Backspace",
  delete: "Del",
  insert: "Ins",
  home: "Home",
  end: "End",
  pageup: "PgUp",
  pagedown: "PgDn",
  up: "↑",
  down: "↓",
  left: "←",
  right: "→",
  scrolllock: "ScrollLock",
  pause: "Pause",
  printscreen: "PrtSc",
  minus: "-",
  equal: "=",
  bracketleft: "[",
  bracketright: "]",
  backslash: "\\",
  semicolon: ";",
  quote: "'",
  comma: ",",
  period: ".",
  slash: "/",
  backquote: "`",
};

export function formatChordForDisplay(
  chord: string | null | undefined,
  platform?: string | null,
): string[] {
  if (!chord) return [];
  const isMac = (platform ?? "").toLowerCase().includes("mac");
  return chord
    .split("+")
    .map((raw) => raw.trim().toLowerCase())
    .filter(Boolean)
    .map((tok) => {
      if (tok === "ctrl") return "Ctrl";
      if (tok === "alt") return isMac ? "Option" : "Alt";
      if (tok === "shift") return "Shift";
      if (tok === "super") return isMac ? "Cmd" : "Win";
      if (TOKEN_DISPLAY_KEY[tok]) return TOKEN_DISPLAY_KEY[tok];
      if (/^f\d+$/.test(tok)) return tok.toUpperCase();
      return tok.length === 1 ? tok.toUpperCase() : tok;
    });
}
