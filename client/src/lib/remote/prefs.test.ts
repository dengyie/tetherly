import { describe, expect, it } from "vitest";
import {
  loadRdPrefs,
  RD_DEFAULT_KEYMAP,
  RD_PREFS_KEY,
  RD_ZOOM_DEFAULT,
  RD_ZOOM_MAX,
  RD_ZOOM_MIN,
  resolveRdPrefs,
  saveRdPrefs,
} from "./prefs";

function makeMemoryStorage(initial?: Record<string, string>) {
  const map = new Map<string, string>(Object.entries(initial ?? {}));
  return {
    map,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v);
    },
  };
}

describe("remote desktop prefs helpers", () => {
  it("resolves default preferences when storage is empty or unavailable", () => {
    expect(loadRdPrefs(null)).toEqual({});
    expect(resolveRdPrefs(loadRdPrefs(null))).toEqual({
      autoReconnect: false,
      hideLocalCursor: false,
      fitToContainer: true,
      zoomPct: RD_ZOOM_DEFAULT,
      keymap: RD_DEFAULT_KEYMAP,
    });

    const empty = makeMemoryStorage();
    expect(loadRdPrefs(empty)).toEqual({});
    expect(resolveRdPrefs(loadRdPrefs(empty))).toEqual({
      autoReconnect: false,
      hideLocalCursor: false,
      fitToContainer: true,
      zoomPct: 100,
      keymap: "auto",
    });
  });

  it("handles corrupt JSON and non-object payloads without throwing", () => {
    const corrupt = makeMemoryStorage({ [RD_PREFS_KEY]: "{not-valid-json" });
    expect(loadRdPrefs(corrupt)).toEqual({});

    const primitive = makeMemoryStorage({ [RD_PREFS_KEY]: "12345" });
    expect(loadRdPrefs(primitive)).toEqual({});

    const nullJson = makeMemoryStorage({ [RD_PREFS_KEY]: "null" });
    expect(loadRdPrefs(nullJson)).toEqual({});
    expect(resolveRdPrefs(null)).toEqual({
      autoReconnect: false,
      hideLocalCursor: false,
      fitToContainer: true,
      zoomPct: 100,
      keymap: "auto",
    });
  });

  it("validates zoomPct bounds [50, 200] and falls back to 100 when out of range or wrong type", () => {
    expect(resolveRdPrefs({ zoomPct: RD_ZOOM_MIN }).zoomPct).toBe(50);
    expect(resolveRdPrefs({ zoomPct: RD_ZOOM_MAX }).zoomPct).toBe(200);
    expect(resolveRdPrefs({ zoomPct: 125 }).zoomPct).toBe(125);
    expect(resolveRdPrefs({ zoomPct: 49 }).zoomPct).toBe(100);
    expect(resolveRdPrefs({ zoomPct: 201 }).zoomPct).toBe(100);
    expect(resolveRdPrefs({ zoomPct: Number.NaN }).zoomPct).toBe(100);
    expect(resolveRdPrefs({ zoomPct: "150" as unknown as number }).zoomPct).toBe(100);
  });

  it("validates keymap, fitToContainer, hideLocalCursor, and autoReconnect types", () => {
    expect(
      resolveRdPrefs({
        autoReconnect: true,
        hideLocalCursor: true,
        fitToContainer: false,
        zoomPct: 150,
        keymap: "mac_to_windows",
      }),
    ).toEqual({
      autoReconnect: true,
      hideLocalCursor: true,
      fitToContainer: false,
      zoomPct: 150,
      keymap: "mac_to_windows",
    });

    expect(
      resolveRdPrefs({
        keymap: 42 as unknown as string,
      }),
    ).toMatchObject({
      keymap: "auto",
      fitToContainer: true,
    });
  });

  it("round-trips saved prefs and ignores storage quota/security errors", () => {
    const store = makeMemoryStorage();
    const prefs = {
      autoReconnect: true,
      hideLocalCursor: false,
      fitToContainer: false,
      zoomPct: 175,
      keymap: "windows_to_mac",
    };
    saveRdPrefs(prefs, store);
    expect(store.map.get(RD_PREFS_KEY)).toBe(JSON.stringify(prefs));
    expect(resolveRdPrefs(loadRdPrefs(store))).toEqual(prefs);

    const throwingStore = {
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(() => saveRdPrefs(prefs, throwingStore)).not.toThrow();
    expect(() => saveRdPrefs(prefs, null)).not.toThrow();
  });
});
