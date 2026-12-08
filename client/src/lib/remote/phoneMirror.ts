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

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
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

/**
 * Compute total window `(width, height)` locked to `videoW / videoH` inside content bounds
 * `minW=240, maxW=1440, minH=240, maxH=960`, adding `chromeH` for total window height.
 */
export function computeAspectLockedWindowSize(
  videoW: number,
  videoH: number,
  requestedW: number,
  requestedH: number,
  chromeH: number,
  basis: "width" | "height" | "auto",
): { width: number; height: number } {
  const safeChrome = Number.isFinite(chromeH) ? Math.max(0, Math.round(chromeH)) : 0;
  const reqW = Number.isFinite(requestedW) && requestedW > 0 ? requestedW : 420;
  const reqCH =
    Number.isFinite(requestedH) && requestedH > safeChrome
      ? requestedH - safeChrome
      : 720;

  if (!(videoW > 0) || !(videoH > 0)) {
    return {
      width: clamp(Math.round(reqW), MIN_CONTENT_W, MAX_CONTENT_W),
      height: clamp(Math.round(reqCH), MIN_CONTENT_H, MAX_CONTENT_H) + safeChrome,
    };
  }

  const aspect = videoW / videoH;
  let cw: number;
  let ch: number;

  if (basis === "width") {
    cw = clamp(reqW, MIN_CONTENT_W, MAX_CONTENT_W);
    ch = cw / aspect;
  } else if (basis === "height") {
    ch = clamp(reqCH, MIN_CONTENT_H, MAX_CONTENT_H);
    cw = ch * aspect;
  } else {
    const s = Math.min(reqW / videoW, reqCH / videoH);
    cw = videoW * s;
    ch = videoH * s;
  }

  // Enforce upper bounds while preserving aspect ratio
  if (cw > MAX_CONTENT_W) {
    cw = MAX_CONTENT_W;
    ch = cw / aspect;
  }
  if (ch > MAX_CONTENT_H) {
    ch = MAX_CONTENT_H;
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
  if (cw > MAX_CONTENT_W) {
    cw = MAX_CONTENT_W;
    ch = cw / aspect;
  }
  if (ch > MAX_CONTENT_H) {
    ch = MAX_CONTENT_H;
    cw = ch * aspect;
  }

  return {
    width: clamp(Math.round(cw), MIN_CONTENT_W, MAX_CONTENT_W),
    height: clamp(Math.round(ch), MIN_CONTENT_H, MAX_CONTENT_H) + safeChrome,
  };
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
