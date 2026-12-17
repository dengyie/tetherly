import { describe, expect, it, vi } from "vitest";
import { WheelAccumulator } from "./keymap";
import {
  buildPinchTouchEvents,
  computeAspectLockedWindowSize,
  computePhoneMirrorMaxBounds,
  computePhoneMirrorResize,
  createPinchCoalescer,
  DEVICE_ACTION,
  isMobilePlatform,
  loadPhoneMirrorSensitivity,
  matchPhoneMirrorSensitivityPreset,
  normalizePhoneMirrorSensitivity,
  parsePhoneMirrorHash,
  PHONE_MIRROR_SENSITIVITY_KEY,
  PHONE_MIRROR_SENSITIVITY_PRESETS,
  PHONE_WHEEL_STEP_PX,
  savePhoneMirrorSensitivity,
  scalePhoneDragPoint,
  scalePhoneWheelDeltas,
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

  it("normalizes, matches presets, and persists phone mirror sensitivity with low default", () => {
    expect(normalizePhoneMirrorSensitivity()).toEqual({ wheel: 0.5, drag: 0.6 });
    expect(normalizePhoneMirrorSensitivity({ wheel: 9, drag: -1 })).toEqual({
      wheel: 2.0,
      drag: 0.3,
    });
    expect(matchPhoneMirrorSensitivityPreset(PHONE_MIRROR_SENSITIVITY_PRESETS.low)).toBe("low");
    expect(matchPhoneMirrorSensitivityPreset(PHONE_MIRROR_SENSITIVITY_PRESETS.normal)).toBe(
      "normal",
    );
    expect(matchPhoneMirrorSensitivityPreset(PHONE_MIRROR_SENSITIVITY_PRESETS.fast)).toBe("fast");
    expect(matchPhoneMirrorSensitivityPreset({ wheel: 0.7, drag: 0.6 })).toBe("custom");

    const map = new Map<string, string>();
    const storage = {
      getItem: (k: string) => map.get(k) ?? null,
      setItem: (k: string, v: string) => {
        map.set(k, v);
      },
    };
    expect(loadPhoneMirrorSensitivity(storage)).toEqual({ wheel: 0.5, drag: 0.6 });
    savePhoneMirrorSensitivity({ wheel: 1.2, drag: 0.85 }, storage);
    expect(loadPhoneMirrorSensitivity(storage)).toEqual({ wheel: 1.2, drag: 0.85 });

    map.set(PHONE_MIRROR_SENSITIVITY_KEY, "{bad json");
    expect(loadPhoneMirrorSensitivity(storage)).toEqual({ wheel: 0.5, drag: 0.6 });
  });

  it("scales mouse wheel deltas across sensitivity levels and accumulates detents accurately", () => {
    const atLow = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);
    const sLow = scalePhoneWheelDeltas(0, 100, 0, 0.5);
    expect(atLow.push(sLow.dx, sLow.dy, 0)).toEqual({ dx: 0, dy: -1 });

    const atNormal = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);
    const sNormal = scalePhoneWheelDeltas(0, 100, 0, 1.0);
    expect(atNormal.push(sNormal.dx, sNormal.dy, 0)).toEqual({ dx: 0, dy: -2 });

    const atFast = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);
    const sFast = scalePhoneWheelDeltas(0, 100, 0, 1.5);
    expect(atFast.push(sFast.dx, sFast.dy, 0)).toEqual({ dx: 0, dy: -3 });

    const atLine = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);
    const sLine = scalePhoneWheelDeltas(0, 3, 1, 0.5);
    expect(atLine.push(sLine.dx, sLine.dy, 0)).toEqual({ dx: 0, dy: -1 });
  });

  it("scales drag displacement around anchor while keeping 1.0x exact and clamping to bounds", () => {
    expect(
      scalePhoneDragPoint({ x: 5000, y: 7000 }, { x: 5000, y: 4000 }, 0.6),
    ).toEqual({ x: 5000, y: 5200 });
    expect(
      scalePhoneDragPoint({ x: 5000, y: 7000 }, { x: 1234, y: 4321 }, 1.0),
    ).toEqual({ x: 1234, y: 4321 });
    expect(
      scalePhoneDragPoint({ x: 9000, y: 1000 }, { x: 10000, y: 0 }, 1.5),
    ).toEqual({ x: 10000, y: 0 });
  });

  it("clamps PhoneMirror max bounds to 88% of screen.availWidth/availHeight for high-DPI 1080p", () => {
    // Fallback when screen dimensions are 0 (e.g. default jsdom)
    expect(computePhoneMirrorMaxBounds(80, { availWidth: 0, availHeight: 0 })).toEqual({
      maxWidth: 1440,
      maxHeight: 960,
    });

    // 1920x1080 @ 150% DPI scaling -> logical screen ~1280x693
    const dpi150 = computePhoneMirrorMaxBounds(80, { availWidth: 1280, availHeight: 693 });
    expect(dpi150).toEqual({
      maxWidth: Math.floor(1280 * 0.88),
      maxHeight: Math.floor(693 * 0.88) - 80,
    });
    expect(dpi150.maxHeight + 80).toBeLessThanOrEqual(Math.floor(693 * 0.88));
  });

  it("preserves user scale on portrait-landscape orientation flip and respects DPI clamp", () => {
    // User resized portrait window to scaled content ~270x480 + 80 chrome = 270x560 on large screen
    const toLandscape = computePhoneMirrorResize({
      videoW: 1920,
      videoH: 1080,
      prevVideoW: 1080,
      prevVideoH: 1920,
      curWinW: 270,
      curWinH: 560,
      chromeH: 80,
      screen: { availWidth: 2560, availHeight: 1400 },
    });
    // Preserves ~270px scaled height -> width ~480, total height 270+80=350 (NOT snapped back to 780x440!)
    expect(toLandscape).toEqual({ width: 480, height: 350 });

    // Flipping back to portrait from scaled landscape preserves ~270x480
    const backToPortrait = computePhoneMirrorResize({
      videoW: 1080,
      videoH: 1920,
      prevVideoW: 1920,
      prevVideoH: 1080,
      curWinW: toLandscape.width,
      curWinH: toLandscape.height,
      chromeH: 80,
      screen: { availWidth: 2560, availHeight: 1400 },
    });
    expect(backToPortrait).toEqual({ width: 270, height: 560 });

    // 1080p @ 150% DPI clamp constrains initial portrait window within 88% availHeight
    const initial150 = computePhoneMirrorResize({
      videoW: 1080,
      videoH: 1920,
      prevVideoW: 0,
      prevVideoH: 0,
      curWinW: 380,
      curWinH: 800,
      chromeH: 80,
      screen: { availWidth: 1280, availHeight: 693 },
    });
    expect(initial150.height).toBeLessThanOrEqual(Math.floor(693 * 0.88));
    expect(initial150.width).toBeGreaterThanOrEqual(240);
  });

  it("coalesces rapid Ctrl/Cmd+Wheel pinch bursts inside a 60ms window", async () => {
    vi.useFakeTimers();
    try {
      const flushes: ReturnType<typeof buildPinchTouchEvents>[] = [];
      const coalescer = createPinchCoalescer((events) => flushes.push(events), 60);

      for (let i = 0; i < 5; i += 1) {
        coalescer.push(5100 + i * 10, 4800, -15);
      }
      expect(flushes).toHaveLength(0);

      await vi.advanceTimersByTimeAsync(60);
      expect(flushes).toHaveLength(1);
      expect(flushes[0]).toEqual(buildPinchTouchEvents(5140, 4800, true));

      coalescer.push(3000, 3000, 40);
      coalescer.reset();
      await vi.advanceTimersByTimeAsync(60);
      expect(flushes).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
