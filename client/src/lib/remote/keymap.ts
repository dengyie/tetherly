// Helpers for interactive Remote Desktop canvas: DOM KeyboardEvent.code to
// Windows VK mapping, normalized [0, 10000] coordinate projection,
// fractional wheel accumulation, remote shortcut sequences, and
// zero-copy binary RGBA8 frame decoding ([gen: u64 LE][w: u32 LE][h: u32 LE][RGBA8]).

import type { RemoteInputItem } from "../api/gen/api";

export const REMOTE_SCREEN_UNITS = 10000;
export const FRAME_HEADER_BYTES = 16;

export const MOD_SHIFT = 1;
export const MOD_CTRL = 2;
export const MOD_ALT = 4;
export const MOD_META = 8;

const NAMED_VK: Record<string, number> = {
  Backspace: 0x08,
  Tab: 0x09,
  Enter: 0x0d,
  NumpadEnter: 0x0d,
  ShiftLeft: 0xa0,
  ShiftRight: 0xa1,
  ControlLeft: 0xa2,
  ControlRight: 0xa3,
  AltLeft: 0xa4,
  AltRight: 0xa5,
  Pause: 0x13,
  CapsLock: 0x14,
  KanaMode: 0x15,
  Lang1: 0x15,
  Lang2: 0x19,
  Escape: 0x1b,
  Space: 0x20,
  PageUp: 0x21,
  PageDown: 0x22,
  End: 0x23,
  Home: 0x24,
  ArrowLeft: 0x25,
  ArrowUp: 0x26,
  ArrowRight: 0x27,
  ArrowDown: 0x28,
  PrintScreen: 0x2c,
  Insert: 0x2d,
  Delete: 0x2e,
  MetaLeft: 0x5b,
  OSLeft: 0x5b,
  MetaRight: 0x5c,
  OSRight: 0x5c,
  ContextMenu: 0x5d,
  NumLock: 0x90,
  ScrollLock: 0x91,
  NumpadEqual: 0x92,
  NumpadMultiply: 0x6a,
  NumpadAdd: 0x6b,
  NumpadSubtract: 0x6d,
  NumpadDecimal: 0x6e,
  NumpadDivide: 0x6f,
  BrowserBack: 0xa6,
  BrowserForward: 0xa7,
  AudioVolumeMute: 0xad,
  AudioVolumeDown: 0xae,
  AudioVolumeUp: 0xaf,
  MediaPlayPause: 0xb3,
  Semicolon: 0xba,
  Equal: 0xbb,
  Comma: 0xbc,
  Minus: 0xbd,
  Period: 0xbe,
  Slash: 0xbf,
  Backquote: 0xc0,
  IntlRo: 0xc1,
  BracketLeft: 0xdb,
  Backslash: 0xdc,
  IntlYen: 0xdc,
  BracketRight: 0xdd,
  Quote: 0xde,
  IntlBackslash: 0xe2,
};

/**
 * Map a standard Web `KeyboardEvent.code` string to a Windows Virtual-Key code
 * expected by Tetherly's `InputEvent::Key`. Returns `null` for unsupported keys.
 */
export function domCodeToWinVk(code: string): number | null {
  if (!code) return null;
  if (code in NAMED_VK) return NAMED_VK[code];

  if (code.length === 4 && code.startsWith("Key")) {
    const ch = code.charCodeAt(3);
    if (ch >= 0x41 && ch <= 0x5a) return ch;
  }
  if (code.length === 6 && code.startsWith("Digit")) {
    const ch = code.charCodeAt(5);
    if (ch >= 0x30 && ch <= 0x39) return ch;
  }
  if (code.length === 7 && code.startsWith("Numpad")) {
    const ch = code.charCodeAt(6);
    if (ch >= 0x30 && ch <= 0x39) return 0x60 + (ch - 0x30);
  }
  if (code.startsWith("F")) {
    const n = Number(code.slice(1));
    if (Number.isInteger(n) && n >= 1 && n <= 24) return 0x70 + (n - 1);
  }
  return null;
}

/** Return true if `code` is a modifier key whose `repeat` events should not flood the link. */
export function isModifierDomCode(code: string): boolean {
  return (
    code === "ShiftLeft" ||
    code === "ShiftRight" ||
    code === "ControlLeft" ||
    code === "ControlRight" ||
    code === "AltLeft" ||
    code === "AltRight" ||
    code === "MetaLeft" ||
    code === "MetaRight" ||
    code === "OSLeft" ||
    code === "OSRight"
  );
}

/** Encode Web modifier flags into Tetherly's compact 4-bit wire mask. */
export function domEventMods(ev: {
  shiftKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
}): number {
  let mask = 0;
  if (ev.shiftKey) mask |= MOD_SHIFT;
  if (ev.ctrlKey) mask |= MOD_CTRL;
  if (ev.altKey) mask |= MOD_ALT;
  if (ev.metaKey) mask |= MOD_META;
  return mask;
}

/**
 * Compute the rendered pixel rectangle of a `width`×`height` content bitmap
 * inside `container` using `object-fit: contain` aspect-ratio fitting. Falls
 * back to `container` if any dimension is non-positive.
 */
export function computeContainRect(
  container: { left: number; top: number; width: number; height: number },
  contentW: number,
  contentH: number,
): { left: number; top: number; width: number; height: number } {
  if (!(container.width > 0) || !(container.height > 0) || !(contentW > 0) || !(contentH > 0)) {
    return container;
  }
  const scale = Math.min(container.width / contentW, container.height / contentH);
  const w = contentW * scale;
  const h = contentH * scale;
  return {
    left: container.left + (container.width - w) / 2,
    top: container.top + (container.height - h) / 2,
    width: w,
    height: h,
  };
}

/**
 * Project DOM pointer coordinates inside `rect` onto normalized [0, 10000]
 * virtual screen coordinates. Returns `null` if `rect` has non-positive size
 * or the pointer lies outside the rendered video rectangle (e.g. letterbox bars).
 */
export function mapClientPointToRemote(
  clientX: number,
  clientY: number,
  rect: { left: number; top: number; width: number; height: number },
): { x: number; y: number } | null {
  if (!(rect.width > 0) || !(rect.height > 0)) return null;
  if (
    clientX < rect.left ||
    clientX > rect.left + rect.width ||
    clientY < rect.top ||
    clientY > rect.top + rect.height
  ) {
    return null;
  }
  const nx = (clientX - rect.left) / rect.width;
  const ny = (clientY - rect.top) / rect.height;
  return {
    x: Math.round(nx * REMOTE_SCREEN_UNITS),
    y: Math.round(ny * REMOTE_SCREEN_UNITS),
  };
}

/**
 * Accumulate fractional trackpad / wheel pixel deltas and emit integer remote
 * scroll detents while preserving sub-step remainders for smooth precision.
 */
export class WheelAccumulator {
  private accX = 0;
  private accY = 0;
  private readonly step: number;
  private readonly maxDetents: number;

  constructor(step = 40, maxDetents = 10) {
    this.step = Math.max(1, step);
    this.maxDetents = Math.max(1, maxDetents);
  }

  reset(): void {
    this.accX = 0;
    this.accY = 0;
  }

  push(deltaX: number, deltaY: number, deltaMode = 0): { dx: number; dy: number } | null {
    const mult = deltaMode === 1 ? this.step : deltaMode === 2 ? this.step * 3 : 1;
    this.accX += deltaX * mult;
    this.accY += -deltaY * mult;

    const rawDx = Math.trunc(this.accX / this.step);
    const rawDy = Math.trunc(this.accY / this.step);
    this.accX -= rawDx * this.step;
    this.accY -= rawDy * this.step;

    const dx = Math.max(-this.maxDetents, Math.min(this.maxDetents, rawDx));
    const dy = Math.max(-this.maxDetents, Math.min(this.maxDetents, rawDy));
    if (dx === 0 && dy === 0) return null;
    return { dx, dy };
  }
}

export type RemoteShortcut = {
  id: string;
  label: string;
  hint: string;
  events: () => RemoteInputItem[];
};

const VK_MOD_MASK: Record<number, number> = {
  0xa0: MOD_SHIFT,
  0xa1: MOD_SHIFT,
  0xa2: MOD_CTRL,
  0xa3: MOD_CTRL,
  0xa4: MOD_ALT,
  0xa5: MOD_ALT,
  0x5b: MOD_META,
  0x5c: MOD_META,
};

function buildKeyChord(codes: number[]): RemoteInputItem[] {
  const out: RemoteInputItem[] = [];
  let mods = 0;
  for (const code of codes) {
    mods |= VK_MOD_MASK[code] ?? 0;
    out.push({ kind: "key", code, down: true, mods });
  }
  for (let i = codes.length - 1; i >= 0; i -= 1) {
    const code = codes[i];
    const releaseMods = mods;
    mods &= ~(VK_MOD_MASK[code] ?? 0);
    out.push({ kind: "key", code, down: false, mods: releaseMods });
  }
  return out;
}

export const REMOTE_SHORTCUTS: readonly RemoteShortcut[] = [
  {
    id: "ctrl_alt_del",
    label: "Ctrl+Alt+Del",
    hint: "发送系统安全组合键",
    events: () => buildKeyChord([NAMED_VK.ControlLeft, NAMED_VK.AltLeft, NAMED_VK.Delete]),
  },
  {
    id: "alt_tab",
    label: "Alt+Tab",
    hint: "切换远端窗口",
    events: () => buildKeyChord([NAMED_VK.AltLeft, NAMED_VK.Tab]),
  },
  {
    id: "win_cmd",
    label: "Win / Cmd",
    hint: "打开开始菜单或聚焦系统启动器",
    events: () => buildKeyChord([NAMED_VK.MetaLeft]),
  },
  {
    id: "win_d",
    label: "Win+D",
    hint: "显示或恢复远端桌面",
    events: () => buildKeyChord([NAMED_VK.MetaLeft, 0x44]),
  },
  {
    id: "ctrl_shift_esc",
    label: "Ctrl+Shift+Esc",
    hint: "打开任务管理器",
    events: () => buildKeyChord([NAMED_VK.ControlLeft, NAMED_VK.ShiftLeft, NAMED_VK.Escape]),
  },
  {
    id: "alt_f4",
    label: "Alt+F4",
    hint: "关闭当前远端窗口",
    events: () => buildKeyChord([NAMED_VK.AltLeft, 0x73]),
  },
  {
    id: "cmd_space",
    label: "Cmd+Space",
    hint: "打开 macOS Spotlight",
    events: () => buildKeyChord([NAMED_VK.MetaLeft, NAMED_VK.Space]),
  },
  {
    id: "print_screen",
    label: "PrintScreen",
    hint: "发送系统截屏按键",
    events: () => buildKeyChord([NAMED_VK.PrintScreen]),
  },
];

export type DecodedBinaryFrame = {
  seq: number;
  width: number;
  height: number;
  rgba: Uint8ClampedArray<ArrayBuffer>;
};

/**
 * Parse a binary frame returned by `GET /api/v1/screen/frame`:
 * `[seq: u64 LE][width: u32 LE][height: u32 LE][RGBA8 pixels]`.
 * Uses a zero-copy `Uint8ClampedArray` view when backed by an `ArrayBuffer`.
 */
export function parseBinaryFrame(bytes: Uint8Array): DecodedBinaryFrame | null {
  if (bytes.byteLength < FRAME_HEADER_BYTES) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const seqLow = view.getUint32(0, true);
  const seqHigh = view.getUint32(4, true);
  const seq = seqLow + seqHigh * 0x1_0000_0000;
  const width = view.getUint32(8, true);
  const height = view.getUint32(12, true);
  if (width === 0 || height === 0) return null;
  const payloadBytes = width * height * 4;
  const expected = FRAME_HEADER_BYTES + payloadBytes;
  if (bytes.byteLength !== expected) return null;
  const rgba =
    bytes.buffer instanceof ArrayBuffer
      ? new Uint8ClampedArray(bytes.buffer, bytes.byteOffset + FRAME_HEADER_BYTES, payloadBytes)
      : new Uint8ClampedArray(bytes.subarray(FRAME_HEADER_BYTES, expected));
  return { seq, width, height, rgba };
}
