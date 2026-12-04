// Helpers for interactive Remote Desktop canvas: DOM KeyboardEvent.code to
// Windows VK mapping, normalized [0, 10000] coordinate projection, and
// binary RGBA8 frame decoding ([gen: u64 LE][w: u32 LE][h: u32 LE][RGBA8]).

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
  NumpadMultiply: 0x6a,
  NumpadAdd: 0x6b,
  NumpadSubtract: 0x6d,
  NumpadDecimal: 0x6e,
  NumpadDivide: 0x6f,
  Semicolon: 0xba,
  Equal: 0xbb,
  Comma: 0xbc,
  Minus: 0xbd,
  Period: 0xbe,
  Slash: 0xbf,
  Backquote: 0xc0,
  BracketLeft: 0xdb,
  Backslash: 0xdc,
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
 * virtual screen coordinates, returning `null` if `rect` has non-positive size.
 */
export function mapClientPointToRemote(
  clientX: number,
  clientY: number,
  rect: { left: number; top: number; width: number; height: number },
): { x: number; y: number } | null {
  if (!(rect.width > 0) || !(rect.height > 0)) return null;
  const nx = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
  const ny = Math.min(1, Math.max(0, (clientY - rect.top) / rect.height));
  return {
    x: Math.round(nx * REMOTE_SCREEN_UNITS),
    y: Math.round(ny * REMOTE_SCREEN_UNITS),
  };
}

export type DecodedBinaryFrame = {
  seq: number;
  width: number;
  height: number;
  rgba: Uint8ClampedArray<ArrayBuffer>;
};

/**
 * Parse a binary frame returned by `GET /api/v1/screen/frame`:
 * `[seq: u64 LE][width: u32 LE][height: u32 LE][RGBA8 pixels]`.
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
  const expected = FRAME_HEADER_BYTES + width * height * 4;
  if (bytes.byteLength !== expected) return null;
  const slice = bytes.subarray(FRAME_HEADER_BYTES, expected);
  const rgba = new Uint8ClampedArray(slice.byteLength);
  rgba.set(slice);
  return { seq, width, height, rgba };
}
