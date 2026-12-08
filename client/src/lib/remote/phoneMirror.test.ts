import { describe, expect, it } from "vitest";
import {
  buildPinchTouchEvents,
  computeAspectLockedWindowSize,
  DEVICE_ACTION,
  isMobilePlatform,
  parsePhoneMirrorHash,
  supportsPhoneMirror,
  TOUCH_ACTION,
} from "./phoneMirror";

describe("phoneMirror helpers", () => {
  it("exports expected DEVICE_ACTION and TOUCH_ACTION constants", () => {
    expect(DEVICE_ACTION).toEqual({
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
    });
    expect(TOUCH_ACTION).toEqual({
      DOWN: 0,
      MOVE: 1,
      UP: 2,
      CANCEL: 3,
    });
  });

  it("identifies mobile platforms case-insensitively and checks mirror support", () => {
    expect(isMobilePlatform("android")).toBe(true);
    expect(isMobilePlatform("Android")).toBe(true);
    expect(isMobilePlatform("iOS")).toBe(true);
    expect(isMobilePlatform("windows")).toBe(false);
    expect(isMobilePlatform(null)).toBe(false);

    expect(supportsPhoneMirror({ online: true, platform: "android", caps: [] })).toBe(true);
    expect(supportsPhoneMirror({ online: true, platform: "ios", caps: [] })).toBe(true);
    expect(supportsPhoneMirror({ online: false, platform: "android", caps: ["reverse_mirror=1"] })).toBe(false);
    expect(supportsPhoneMirror({ online: true, platform: "linux", caps: ["reverse_mirror=1"] })).toBe(true);
    expect(supportsPhoneMirror({ online: true, platform: "windows", caps: ["screen"] })).toBe(false);
  });

  it("parses #phone-mirror hash routes safely", () => {
    expect(parsePhoneMirrorHash("")).toEqual({
      isMirror: false,
      peerId: "",
      peerName: "",
      autoAttach: false,
    });
    expect(parsePhoneMirrorHash("#tray")).toEqual({
      isMirror: false,
      peerId: "",
      peerName: "",
      autoAttach: false,
    });
    expect(
      parsePhoneMirrorHash("#phone-mirror&peer=dev-1&name=%E5%B0%8F%E6%98%8E%20Phone&attach=1"),
    ).toEqual({
      isMirror: true,
      peerId: "dev-1",
      peerName: "小明 Phone",
      autoAttach: true,
    });
    expect(parsePhoneMirrorHash("#phone-mirror&peer=dev-2&attach=0")).toEqual({
      isMirror: true,
      peerId: "dev-2",
      peerName: "",
      autoAttach: false,
    });
  });

  it("computes aspect-locked window sizes across portrait, landscape, and clamped bounds", () => {
    // Portrait 1080x2400 (aspect = 0.45), width basis
    const p1 = computeAspectLockedWindowSize(1080, 2400, 360, 800, 80, "width");
    expect(p1).toEqual({ width: 360, height: 880 });

    // Portrait 1080x2400 with large width that would exceed maxH=960 -> clamps content height to 960, width = 432
    const p2 = computeAspectLockedWindowSize(1080, 2400, 600, 900, 80, "width");
    expect(p2).toEqual({ width: 432, height: 1040 });

    // Landscape 2400x1080 (aspect = 2.222...), height basis
    const l1 = computeAspectLockedWindowSize(2400, 1080, 700, 480, 80, "height");
    expect(l1).toEqual({ width: 889, height: 480 });

    // Auto basis fits inside requested box
    const a1 = computeAspectLockedWindowSize(1080, 2400, 500, 880, 80, "auto");
    expect(a1).toEqual({ width: 360, height: 880 });

    // Minimum bound clamping
    const small = computeAspectLockedWindowSize(1080, 1920, 100, 200, 70, "width");
    expect(small.width).toBe(240);
    expect(small.height).toBe(427 + 70);
  });

  it("builds clamped 2-finger pinch-in and pinch-out touch sequences", () => {
    const zoomIn = buildPinchTouchEvents(5000, 5000, true);
    expect(zoomIn.length).toBeGreaterThanOrEqual(6);
    expect(zoomIn[0]).toEqual({
      kind: "touch",
      pointer_id: 0,
      action: TOUCH_ACTION.DOWN,
      x: 4600,
      y: 4600,
      pressure: 1,
    });
    expect(zoomIn[1]).toEqual({
      kind: "touch",
      pointer_id: 1,
      action: TOUCH_ACTION.DOWN,
      x: 5400,
      y: 5400,
      pressure: 1,
    });
    const last0 = zoomIn[zoomIn.length - 2];
    const last1 = zoomIn[zoomIn.length - 1];
    expect(last0.kind).toBe("touch");
    expect(last1.kind).toBe("touch");
    if (last0.kind === "touch" && last1.kind === "touch") {
      expect(last0.action).toBe(TOUCH_ACTION.UP);
      expect(last1.action).toBe(TOUCH_ACTION.UP);
      // Moved farther apart on zoomIn
      expect(last0.x).toBeLessThan(4600);
      expect(last1.x).toBeGreaterThan(5400);
    }

    // Pinch-in near edge clamps strictly to 0..=10_000
    const edgePinch = buildPinchTouchEvents(50, 9980, false);
    for (const ev of edgePinch) {
      expect(ev.kind).toBe("touch");
      if (ev.kind === "touch") {
        expect(ev.x).toBeGreaterThanOrEqual(0);
        expect(ev.x).toBeLessThanOrEqual(10_000);
        expect(ev.y).toBeGreaterThanOrEqual(0);
        expect(ev.y).toBeLessThanOrEqual(10_000);
      }
    }
  });
});
