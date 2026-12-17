import type { Device, RemoteInputItem } from "../api/gen/api";

export const DEVICE_ACTION = {
  BACK: 1,
  HOME: 2,
  RECENTS: 3,
  NOTIFICATIONS: 4,
  QUICK_SETTINGS: 5,
  POWER: 6,
  VOLUME_UP: 7,
  VOLUME_DOWN: 8,
  ROTATE: 9,
  LOCK_SCREEN: 10,
  APP_SWITCH: 11,
} as const;

export const TOUCH_ACTION = {
  DOWN: 0,
  MOVE: 1,
  UP: 2,
  CANCEL: 3,
} as const;

const MIN_CONTENT_W = 240;
const MAX_CONTENT_W = 1440;
const MIN_CONTENT_H = 240;
const MAX_CONTENT_H = 960;

export const PHONE_MIRROR_SENSITIVITY_KEY = "tetherly.phoneMirror.scrollSensitivity.v1";
export const PHONE_WHEEL_STEP_PX = 50;
export const PHONE_WHEEL_LINE_PX = 34;
export const PHONE_WHEEL_PAGE_PX = 150;
export const PHONE_WHEEL_SENSITIVITY_MIN = 0.2;
export const PHONE_WHEEL_SENSITIVITY_MAX = 2.0;
export const PHONE_WHEEL_SENSITIVITY_DEFAULT = 0.5;
export const PHONE_DRAG_SENSITIVITY_MIN = 0.3;
export const PHONE_DRAG_SENSITIVITY_MAX = 1.5;
export const PHONE_DRAG_SENSITIVITY_DEFAULT = 0.6;

export type PhoneMirrorSensitivity = {
  wheel: number;
  drag: number;
};

export type PhoneMirrorSensitivityPreset = "low" | "normal" | "fast" | "custom";

export const PHONE_MIRROR_SENSITIVITY_PRESETS: Record<
  "low" | "normal" | "fast",
  PhoneMirrorSensitivity
> = {
  low: { wheel: 0.5, drag: 0.6 },
  normal: { wheel: 1.0, drag: 1.0 },
  fast: { wheel: 1.5, drag: 1.2 },
};

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function roundSensitivity(v: number): number {
  return Math.round(v * 100) / 100;
}

export function normalizePhoneMirrorSensitivity(
  raw?: Partial<PhoneMirrorSensitivity> | null,
): PhoneMirrorSensitivity {
  const wheelRaw =
    raw && typeof raw.wheel === "number" && Number.isFinite(raw.wheel)
      ? raw.wheel
      : PHONE_WHEEL_SENSITIVITY_DEFAULT;
  const dragRaw =
    raw && typeof raw.drag === "number" && Number.isFinite(raw.drag)
      ? raw.drag
      : PHONE_DRAG_SENSITIVITY_DEFAULT;
  return {
    wheel: roundSensitivity(
      clamp(wheelRaw, PHONE_WHEEL_SENSITIVITY_MIN, PHONE_WHEEL_SENSITIVITY_MAX),
    ),
    drag: roundSensitivity(
      clamp(dragRaw, PHONE_DRAG_SENSITIVITY_MIN, PHONE_DRAG_SENSITIVITY_MAX),
    ),
  };
}

export function matchPhoneMirrorSensitivityPreset(
  s: PhoneMirrorSensitivity,
): PhoneMirrorSensitivityPreset {
  for (const preset of ["low", "normal", "fast"] as const) {
    const p = PHONE_MIRROR_SENSITIVITY_PRESETS[preset];
    if (Math.abs(s.wheel - p.wheel) < 0.01 && Math.abs(s.drag - p.drag) < 0.01) {
      return preset;
    }
  }
  return "custom";
}

export function loadPhoneMirrorSensitivity(
  storage?: Pick<Storage, "getItem"> | null,
): PhoneMirrorSensitivity {
  try {
    const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
    const raw = store?.getItem(PHONE_MIRROR_SENSITIVITY_KEY);
    if (!raw) return normalizePhoneMirrorSensitivity();
    const parsed = JSON.parse(raw) as Partial<PhoneMirrorSensitivity> | null;
    return normalizePhoneMirrorSensitivity(parsed);
  } catch {
    return normalizePhoneMirrorSensitivity();
  }
}

export function savePhoneMirrorSensitivity(
  s: PhoneMirrorSensitivity,
  storage?: Pick<Storage, "setItem"> | null,
): PhoneMirrorSensitivity {
  const normalized = normalizePhoneMirrorSensitivity(s);
  try {
    const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
    store?.setItem(PHONE_MIRROR_SENSITIVITY_KEY, JSON.stringify(normalized));
  } catch {
    // ignore storage quota / privacy mode failures
  }
  return normalized;
}

export function scalePhoneWheelDeltas(
  deltaX: number,
  deltaY: number,
  deltaMode: number,
  wheelSensitivity: number,
): { dx: number; dy: number } {
  const sens = clamp(
    Number.isFinite(wheelSensitivity) ? wheelSensitivity : PHONE_WHEEL_SENSITIVITY_DEFAULT,
    PHONE_WHEEL_SENSITIVITY_MIN,
    PHONE_WHEEL_SENSITIVITY_MAX,
  );
  const modeScale =
    deltaMode === 1 ? PHONE_WHEEL_LINE_PX : deltaMode === 2 ? PHONE_WHEEL_PAGE_PX : 1;
  const safeX = Number.isFinite(deltaX) ? deltaX : 0;
  const safeY = Number.isFinite(deltaY) ? deltaY : 0;
  return {
    dx: safeX * modeScale * sens,
    dy: safeY * modeScale * sens,
  };
}

export function scalePhoneDragPoint(
  anchor: { x: number; y: number },
  raw: { x: number; y: number },
  dragSensitivity: number,
): { x: number; y: number } {
  const sens = clamp(
    Number.isFinite(dragSensitivity) ? dragSensitivity : PHONE_DRAG_SENSITIVITY_DEFAULT,
    PHONE_DRAG_SENSITIVITY_MIN,
    PHONE_DRAG_SENSITIVITY_MAX,
  );
  if (Math.abs(sens - 1) < 1e-4) {
    return {
      x: clamp(Math.round(raw.x), 0, 10_000),
      y: clamp(Math.round(raw.y), 0, 10_000),
    };
  }
  return {
    x: clamp(Math.round(anchor.x + (raw.x - anchor.x) * sens), 0, 10_000),
    y: clamp(Math.round(anchor.y + (raw.y - anchor.y) * sens), 0, 10_000),
  };
}

export function isMobilePlatform(platform?: string | null): boolean {
  const p = (platform ?? "").trim().toLowerCase();
  return p === "android" || p === "ios";
}

export function supportsPhoneMirror(device: Pick<Device, "online" | "platform" | "caps">): boolean {
  return Boolean(device.online && (isMobilePlatform(device.platform) || device.caps.includes("reverse_mirror=1")));
}

export function parsePhoneMirrorHash(hash: string): {
  isMirror: boolean;
  peerId: string;
  peerName: string;
  autoAttach: boolean;
} {
  const empty = { isMirror: false, peerId: "", peerName: "", autoAttach: false };
  if (!hash) return empty;
  const trimmed = hash.startsWith("#") ? hash.slice(1) : hash;
  if (!/^phone-mirror(?:[&?]|$)/.test(trimmed)) return empty;

  const rest = trimmed.slice("phone-mirror".length);
  const query = rest.startsWith("&") || rest.startsWith("?") ? rest.slice(1) : "";
  const params = new URLSearchParams(query);
  const peerId = (params.get("peer") ?? "").trim();
  const peerName = (params.get("name") ?? "").trim();
  const attachRaw = (params.get("attach") ?? "").trim().toLowerCase();
  const autoAttach = attachRaw === "1" || attachRaw === "true";

  return { isMirror: true, peerId, peerName, autoAttach };
}

export function computePhoneMirrorMaxBounds(
  chromeH: number,
  screen?: { availWidth?: number; availHeight?: number } | null,
): { maxWidth: number; maxHeight: number } {
  const safeChrome = Number.isFinite(chromeH) ? Math.max(0, Math.round(chromeH)) : 0;
  const src = screen === undefined && typeof window !== "undefined" ? window.screen : screen;
  const availW =
    src && typeof src.availWidth === "number" && Number.isFinite(src.availWidth) && src.availWidth > 0
      ? src.availWidth
      : 0;
  const availH =
    src && typeof src.availHeight === "number" && Number.isFinite(src.availHeight) && src.availHeight > 0
      ? src.availHeight
      : 0;
  const maxWidth =
    availW > 0 ? Math.max(MIN_CONTENT_W, Math.min(MAX_CONTENT_W, Math.floor(availW * 0.88))) : MAX_CONTENT_W;
  const maxHeight =
    availH > 0
      ? Math.max(MIN_CONTENT_H, Math.min(MAX_CONTENT_H, Math.floor(availH * 0.88) - safeChrome))
      : MAX_CONTENT_H;
  return { maxWidth, maxHeight };
}

/**
 * Compute total window `(width, height)` locked to `videoW / videoH` inside content bounds
 * `minW=240, maxW=1440 (or custom maxBounds), minH=240, maxH=960 (or custom maxBounds)`,
 * adding `chromeH` for total window height.
 */
export function computeAspectLockedWindowSize(
  videoW: number,
  videoH: number,
  requestedW: number,
  requestedH: number,
  chromeH: number,
  basis: "width" | "height" | "auto",
  maxBounds?: { maxWidth?: number; maxHeight?: number },
): { width: number; height: number } {
  const safeChrome = Number.isFinite(chromeH) ? Math.max(0, Math.round(chromeH)) : 0;
  const maxW =
    maxBounds?.maxWidth !== undefined && Number.isFinite(maxBounds.maxWidth)
      ? Math.max(MIN_CONTENT_W, Math.round(maxBounds.maxWidth))
      : MAX_CONTENT_W;
  const maxH =
    maxBounds?.maxHeight !== undefined && Number.isFinite(maxBounds.maxHeight)
      ? Math.max(MIN_CONTENT_H, Math.round(maxBounds.maxHeight))
      : MAX_CONTENT_H;
  const reqW = Number.isFinite(requestedW) && requestedW > 0 ? requestedW : 420;
  const reqCH =
    Number.isFinite(requestedH) && requestedH > safeChrome
      ? requestedH - safeChrome
      : 720;

  if (!(videoW > 0) || !(videoH > 0)) {
    return {
      width: clamp(Math.round(reqW), MIN_CONTENT_W, maxW),
      height: clamp(Math.round(reqCH), MIN_CONTENT_H, maxH) + safeChrome,
    };
  }

  const aspect = videoW / videoH;
  let cw: number;
  let ch: number;

  if (basis === "width") {
    cw = clamp(reqW, MIN_CONTENT_W, maxW);
    ch = cw / aspect;
  } else if (basis === "height") {
    ch = clamp(reqCH, MIN_CONTENT_H, maxH);
    cw = ch * aspect;
  } else {
    const s = Math.min(reqW / videoW, reqCH / videoH);
    cw = videoW * s;
    ch = videoH * s;
  }

  // Enforce upper bounds while preserving aspect ratio
  if (cw > maxW) {
    cw = maxW;
    ch = cw / aspect;
  }
  if (ch > maxH) {
    ch = maxH;
    cw = ch * aspect;
  }

  // Enforce lower bounds while preserving aspect ratio
  if (cw < MIN_CONTENT_W) {
    cw = MIN_CONTENT_W;
    ch = cw / aspect;
  }
  if (ch < MIN_CONTENT_H) {
    ch = MIN_CONTENT_H;
    cw = ch * aspect;
  }

  // Final upper cap in case lower-bound expansion exceeded max bounds
  if (cw > maxW) {
    cw = maxW;
    ch = cw / aspect;
  }
  if (ch > maxH) {
    ch = maxH;
    cw = ch * aspect;
  }

  return {
    width: clamp(Math.round(cw), MIN_CONTENT_W, maxW),
    height: clamp(Math.round(ch), MIN_CONTENT_H, maxH) + safeChrome,
  };
}

/**
 * Compute next aspect-locked PhoneMirror window size on initial video stream,
 * portrait-landscape orientation flip (preserving current content scale), or
 * same-orientation aspect adjustment, clamped within 88% available screen area.
 */
export function computePhoneMirrorResize(opts: {
  videoW: number;
  videoH: number;
  prevVideoW: number;
  prevVideoH: number;
  curWinW: number;
  curWinH: number;
  chromeH: number;
  screen?: { availWidth?: number; availHeight?: number } | null;
}): { width: number; height: number } {
  const safeChrome = Number.isFinite(opts.chromeH) ? Math.max(0, Math.round(opts.chromeH)) : 0;
  const bounds = computePhoneMirrorMaxBounds(safeChrome, opts.screen);
  const curW = opts.curWinW > 0 ? opts.curWinW : 360;
  const curH = opts.curWinH > safeChrome ? opts.curWinH : 824;

  if (opts.prevVideoW === 0 || opts.prevVideoH === 0) {
    const defaultW = opts.videoH >= opts.videoW ? Math.max(curW, 380) : Math.max(curW, 760);
    const defaultH = opts.videoH >= opts.videoW ? Math.max(curH, 760) : Math.max(curH, 460);
    return computeAspectLockedWindowSize(opts.videoW, opts.videoH, defaultW, defaultH, safeChrome, "auto", bounds);
  }
  if ((opts.prevVideoW > opts.prevVideoH) !== (opts.videoW > opts.videoH)) {
    const curContentW = Math.max(MIN_CONTENT_W, curW);
    const curContentH = Math.max(MIN_CONTENT_H, curH - safeChrome);
    return computeAspectLockedWindowSize(
      opts.videoW,
      opts.videoH,
      curContentH,
      curContentW + safeChrome,
      safeChrome,
      "auto",
      bounds,
    );
  }
  return computeAspectLockedWindowSize(opts.videoW, opts.videoH, curW, curH, safeChrome, "width", bounds);
}

/**
 * Emit a 2-finger pinch-out (`zoomIn=true`) or pinch-in (`zoomIn=false`) touch sequence
 * (`DOWN -> MOVE -> UP`) for `pointer_id: 0` & `pointer_id: 1`, clamped to `0..=10_000`.
 */
export function buildPinchTouchEvents(
  centerX: number,
  centerY: number,
  zoomIn: boolean,
): RemoteInputItem[] {
  const cx = clamp(Math.round(centerX), 0, 10_000);
  const cy = clamp(Math.round(centerY), 0, 10_000);
  const startOffset = zoomIn ? 400 : 1400;
  const endOffset = zoomIn ? 1400 : 400;
  const midOffset = Math.round((startOffset + endOffset) / 2);

  const pt = (dx: number, dy: number) => ({
    x: clamp(cx + dx, 0, 10_000),
    y: clamp(cy + dy, 0, 10_000),
  });

  const p0Start = pt(-startOffset, -startOffset);
  const p1Start = pt(startOffset, startOffset);
  const p0Mid = pt(-midOffset, -midOffset);
  const p1Mid = pt(midOffset, midOffset);
  const p0End = pt(-endOffset, -endOffset);
  const p1End = pt(endOffset, endOffset);

  return [
    { kind: "touch", pointer_id: 0, action: TOUCH_ACTION.DOWN, x: p0Start.x, y: p0Start.y, pressure: 1 },
    { kind: "touch", pointer_id: 1, action: TOUCH_ACTION.DOWN, x: p1Start.x, y: p1Start.y, pressure: 1 },
    { kind: "touch", pointer_id: 0, action: TOUCH_ACTION.MOVE, x: p0Mid.x, y: p0Mid.y, pressure: 1 },
    { kind: "touch", pointer_id: 1, action: TOUCH_ACTION.MOVE, x: p1Mid.x, y: p1Mid.y, pressure: 1 },
    { kind: "touch", pointer_id: 0, action: TOUCH_ACTION.MOVE, x: p0End.x, y: p0End.y, pressure: 1 },
    { kind: "touch", pointer_id: 1, action: TOUCH_ACTION.MOVE, x: p1End.x, y: p1End.y, pressure: 1 },
    { kind: "touch", pointer_id: 0, action: TOUCH_ACTION.UP, x: p0End.x, y: p0End.y, pressure: 0 },
    { kind: "touch", pointer_id: 1, action: TOUCH_ACTION.UP, x: p1End.x, y: p1End.y, pressure: 0 },
  ];
}

export const PINCH_COALESCE_WINDOW_MS = 60;

/**
 * Coalesce rapid `Ctrl/Cmd+Wheel` trackpad or smooth-wheel pinch bursts into
 * one `buildPinchTouchEvents` gesture per window instead of flooding 8 touch
 * events on every wheel tick.
 */
export function createPinchCoalescer(
  onFlush: (events: RemoteInputItem[]) => void,
  windowMs = PINCH_COALESCE_WINDOW_MS,
) {
  let pendingDeltaY = 0;
  let lastX = 5000;
  let lastY = 5000;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function flush(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (pendingDeltaY === 0) return;
    const zoomIn = pendingDeltaY < 0;
    pendingDeltaY = 0;
    onFlush(buildPinchTouchEvents(lastX, lastY, zoomIn));
  }

  function push(cx: number, cy: number, deltaY: number): void {
    if (!Number.isFinite(deltaY) || deltaY === 0) return;
    lastX = cx;
    lastY = cy;
    pendingDeltaY += deltaY;
    if (timer === null) {
      timer = setTimeout(flush, windowMs);
    }
  }

  function reset(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    pendingDeltaY = 0;
  }

  return {
    push,
    flush,
    reset,
    dispose: reset,
  };
}
