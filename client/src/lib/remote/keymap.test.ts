import { describe, expect, it } from "vitest";
import {
  computeContainRect,
  domCodeToWinVk,
  domEventMods,
  mapClientPointToRemote,
  MOD_ALT,
  MOD_CTRL,
  MOD_META,
  MOD_SHIFT,
  parseBinaryFrame,
  REMOTE_SCREEN_UNITS,
} from "./keymap";

describe("remote desktop keymap and frame helpers", () => {
  it("maps alphanumeric, function, navigation, modifier, and OEM keys", () => {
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
    expect(domCodeToWinVk("UnknownCustomKey")).toBeNull();
  });

  it("packs DOM modifier flags into the wire bitmask", () => {
    expect(domEventMods({})).toBe(0);
    expect(domEventMods({ shiftKey: true, altKey: true })).toBe(MOD_SHIFT | MOD_ALT);
    expect(domEventMods({ ctrlKey: true, metaKey: true })).toBe(MOD_CTRL | MOD_META);
  });

  it("clamps canvas pointer coordinates onto [0, 10000]", () => {
    const rect = { left: 100, top: 50, width: 800, height: 600 };
    expect(mapClientPointToRemote(100, 50, rect)).toEqual({ x: 0, y: 0 });
    expect(mapClientPointToRemote(500, 350, rect)).toEqual({ x: 5000, y: 5000 });
    expect(mapClientPointToRemote(9999, 9999, rect)).toEqual({
      x: REMOTE_SCREEN_UNITS,
      y: REMOTE_SCREEN_UNITS,
    });
    expect(mapClientPointToRemote(-10, -20, rect)).toEqual({ x: 0, y: 0 });
    expect(mapClientPointToRemote(10, 10, { left: 0, top: 0, width: 0, height: 100 })).toBeNull();
  });

  it("decodes valid binary RGBA8 packets and rejects malformed frames", () => {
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
    expect(Array.from(parsed?.rgba ?? [])).toEqual([10, 20, 30, 255, 40, 50, 60, 255]);

    expect(parseBinaryFrame(pkt.subarray(0, 12))).toBeNull();
    expect(parseBinaryFrame(pkt.subarray(0, 18))).toBeNull();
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
