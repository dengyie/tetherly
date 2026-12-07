import { describe, expect, it } from "vitest";
import {
  computeContainRect,
  domCodeToWinVk,
  domEventMods,
  isModifierDomCode,
  mapClientPointToRemote,
  MOD_ALT,
  MOD_CTRL,
  MOD_META,
  MOD_SHIFT,
  parseBinaryFrame,
  REMOTE_SCREEN_UNITS,
  REMOTE_SHORTCUTS,
  WheelAccumulator,
} from "./keymap";

describe("remote desktop keymap and frame helpers", () => {
  it("maps alphanumeric, function, navigation, modifier, media, browser, intl, and OEM keys", () => {
    expect(domCodeToWinVk("KeyA")).toBe(0x41);
    expect(domCodeToWinVk("KeyZ")).toBe(0x5a);
    expect(domCodeToWinVk("Digit0")).toBe(0x30);
    expect(domCodeToWinVk("Digit9")).toBe(0x39);
    expect(domCodeToWinVk("Numpad5")).toBe(0x65);
    expect(domCodeToWinVk("F1")).toBe(0x70);
    expect(domCodeToWinVk("F12")).toBe(0x7b);
    expect(domCodeToWinVk("Enter")).toBe(0x0d);
    expect(domCodeToWinVk("Escape")).toBe(0x1b);
    expect(domCodeToWinVk("ArrowRight")).toBe(0x27);
    expect(domCodeToWinVk("ControlLeft")).toBe(0xa2);
    expect(domCodeToWinVk("MetaLeft")).toBe(0x5b);
    expect(domCodeToWinVk("Slash")).toBe(0xbf);
    expect(domCodeToWinVk("MediaPlayPause")).toBe(0xb3);
    expect(domCodeToWinVk("AudioVolumeUp")).toBe(0xaf);
    expect(domCodeToWinVk("AudioVolumeDown")).toBe(0xae);
    expect(domCodeToWinVk("AudioVolumeMute")).toBe(0xad);
    expect(domCodeToWinVk("BrowserBack")).toBe(0xa6);
    expect(domCodeToWinVk("BrowserForward")).toBe(0xa7);
    expect(domCodeToWinVk("NumpadEqual")).toBe(0x92);
    expect(domCodeToWinVk("IntlYen")).toBe(0xdc);
    expect(domCodeToWinVk("IntlRo")).toBe(0xc1);
    expect(domCodeToWinVk("KanaMode")).toBe(0x15);
    expect(domCodeToWinVk("Lang1")).toBe(0x15);
    expect(domCodeToWinVk("Lang2")).toBe(0x19);
    expect(domCodeToWinVk("PrintScreen")).toBe(0x2c);
    expect(domCodeToWinVk("Pause")).toBe(0x13);
    expect(domCodeToWinVk("ScrollLock")).toBe(0x91);
    expect(domCodeToWinVk("ContextMenu")).toBe(0x5d);
    expect(domCodeToWinVk("UnknownCustomKey")).toBeNull();
  });

  it("identifies modifier DOM codes to suppress repeat floods", () => {
    expect(isModifierDomCode("ShiftLeft")).toBe(true);
    expect(isModifierDomCode("ControlRight")).toBe(true);
    expect(isModifierDomCode("AltLeft")).toBe(true);
    expect(isModifierDomCode("MetaLeft")).toBe(true);
    expect(isModifierDomCode("KeyA")).toBe(false);
  });

  it("packs DOM modifier flags into the wire bitmask", () => {
    expect(domEventMods({})).toBe(0);
    expect(domEventMods({ shiftKey: true, altKey: true })).toBe(MOD_SHIFT | MOD_ALT);
    expect(domEventMods({ ctrlKey: true, metaKey: true })).toBe(MOD_CTRL | MOD_META);
  });

  it("projects inside points onto [0, 10000] and returns null outside the video rectangle", () => {
    const rect = { left: 100, top: 50, width: 800, height: 600 };
    expect(mapClientPointToRemote(100, 50, rect)).toEqual({ x: 0, y: 0 });
    expect(mapClientPointToRemote(500, 350, rect)).toEqual({ x: 5000, y: 5000 });
    expect(mapClientPointToRemote(900, 650, rect)).toEqual({
      x: REMOTE_SCREEN_UNITS,
      y: REMOTE_SCREEN_UNITS,
    });
    // Letterbox/pillarbox outside areas return null instead of clamping to edge
    expect(mapClientPointToRemote(99, 350, rect)).toBeNull();
    expect(mapClientPointToRemote(901, 350, rect)).toBeNull();
    expect(mapClientPointToRemote(500, 49, rect)).toBeNull();
    expect(mapClientPointToRemote(9999, 9999, rect)).toBeNull();
    expect(mapClientPointToRemote(-10, -20, rect)).toBeNull();
    expect(mapClientPointToRemote(10, 10, { left: 0, top: 0, width: 0, height: 100 })).toBeNull();
  });

  it("decodes valid binary RGBA8 packets with zero-copy view and rejects malformed frames", () => {
    const pkt = new Uint8Array(16 + 2 * 1 * 4);
    const view = new DataView(pkt.buffer);
    view.setUint32(0, 42, true);
    view.setUint32(4, 0, true);
    view.setUint32(8, 2, true);
    view.setUint32(12, 1, true);
    pkt.set([10, 20, 30, 255, 40, 50, 60, 255], 16);

    const parsed = parseBinaryFrame(pkt);
    expect(parsed).not.toBeNull();
    expect(parsed?.seq).toBe(42);
    expect(parsed?.width).toBe(2);
    expect(parsed?.height).toBe(1);
    expect(parsed?.rgba.buffer).toBe(pkt.buffer);
    expect(parsed?.rgba.byteOffset).toBe(16);
    expect(Array.from(parsed?.rgba ?? [])).toEqual([10, 20, 30, 255, 40, 50, 60, 255]);

    expect(parseBinaryFrame(pkt.subarray(0, 12))).toBeNull();
    expect(parseBinaryFrame(pkt.subarray(0, 18))).toBeNull();
  });

  it("accumulates fractional wheel deltas across ticks while preserving remainder", () => {
    const wheel = new WheelAccumulator(40, 10);
    // 3 small trackpad ticks of -15px -> 15, 30, 45 -> emits dy=+1 on 3rd tick, keeps 5 remainder
    expect(wheel.push(0, -15, 0)).toBeNull();
    expect(wheel.push(0, -15, 0)).toBeNull();
    expect(wheel.push(0, -15, 0)).toEqual({ dx: 0, dy: 1 });
    // Next -35px + 5px remainder = 40px -> emits dy=+1 cleanly
    expect(wheel.push(0, -35, 0)).toEqual({ dx: 0, dy: 1 });
    // Horizontal + line-mode scroll
    expect(wheel.push(2, 1, 1)).toEqual({ dx: 2, dy: -1 });
    // Reset clears accumulated remainders
    expect(wheel.push(25, 0, 0)).toBeNull();
    wheel.reset();
    expect(wheel.push(25, 0, 0)).toBeNull();
  });

  it("exports balanced key-down/key-up shortcut sequences", () => {
    expect(REMOTE_SHORTCUTS.map((s) => s.label)).toEqual([
      "Ctrl+Alt+Del",
      "Alt+Tab",
      "Win / Cmd",
      "Win+D",
      "Ctrl+Shift+Esc",
      "Alt+F4",
      "Cmd+Space",
      "PrintScreen",
    ]);
    for (const sc of REMOTE_SHORTCUTS) {
      const evs = sc.events();
      expect(evs.length).toBeGreaterThanOrEqual(2);
      expect(evs.length % 2).toBe(0);
      const downs = evs.filter((e) => e.kind === "key" && e.down);
      const ups = evs.filter((e) => e.kind === "key" && !e.down);
      expect(downs.length).toBe(ups.length);
    }
  });

  it("computes exact object-fit contain content rect across aspect ratios", () => {
    const stage = { left: 10, top: 20, width: 1000, height: 500 };
    // Exact aspect (2:1)
    expect(computeContainRect(stage, 1600, 800)).toEqual(stage);
    // Pillarbox (square content inside wide container)
    expect(computeContainRect(stage, 1000, 1000)).toEqual({
      left: 260,
      top: 20,
      width: 500,
      height: 500,
    });
    // Letterbox (ultra-wide content inside taller container)
    const square = { left: 0, top: 0, width: 400, height: 400 };
    expect(computeContainRect(square, 800, 200)).toEqual({
      left: 0,
      top: 150,
      width: 400,
      height: 100,
    });
    // Zero-dimension fallback returns container untouched
    expect(computeContainRect(stage, 0, 1080)).toEqual(stage);
  });
});
