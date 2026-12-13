import { afterEach, describe, expect, it, vi } from "vitest";
import {
  getNativeFullscreen,
  listenNativeFullscreen,
  parseNavTarget,
  takePendingNav,
} from "./bridge";
import type { TauriBridge } from "../transport/tauri";

describe("shell bridge helpers (nav + native fullscreen)", () => {
  afterEach(() => {
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
    vi.restoreAllMocks();
  });

  it("takePendingNav returns null outside Tauri or on non-string/empty/error replies, and trims strings", async () => {
    expect(await takePendingNav()).toBeNull();

    let reply: unknown = {};
    let shouldThrow = false;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          expect(cmd).toBe("take_pending_nav");
          if (shouldThrow) throw new Error("ipc failed");
          return reply as T;
        },
      },
      event: { listen: async () => () => {} },
    };

    expect(await takePendingNav()).toBeNull();

    reply = "   ";
    expect(await takePendingNav()).toBeNull();

    reply = "  tetherly://pair?pin=1234  ";
    expect(await takePendingNav()).toBe("tetherly://pair?pin=1234");

    reply = { route: "remote", peer: "peer-1" };
    expect(await takePendingNav()).toBe("remote?peer=peer-1");

    shouldThrow = true;
    expect(await takePendingNav()).toBeNull();
  });

  it("getNativeFullscreen returns strict boolean in Tauri and false otherwise", async () => {
    expect(await getNativeFullscreen()).toBe(false);

    let reply: unknown = {};
    let shouldThrow = false;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          expect(cmd).toBe("get_fullscreen");
          if (shouldThrow) throw new Error("window missing");
          return reply as T;
        },
      },
      event: { listen: async () => () => {} },
    };

    // Unhandled mock object `{}` must NOT be coerced to true!
    expect(await getNativeFullscreen()).toBe(false);

    reply = true;
    expect(await getNativeFullscreen()).toBe(true);

    reply = false;
    expect(await getNativeFullscreen()).toBe(false);

    shouldThrow = true;
    expect(await getNativeFullscreen()).toBe(false);
  });

  it("listenNativeFullscreen subscribes to tetherly://fullscreen, handles boolean & object payloads, and unlistens", async () => {
    const noop = await listenNativeFullscreen(() => {});
    noop();

    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const unlistenSpy = vi.fn();
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: { invoke: async <T,>() => ({}) as T },
      event: {
        listen(event, handler) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => {
            unlistenSpy();
            set!.delete(handler);
          });
        },
      },
    };

    const seen: boolean[] = [];
    const unsub = await listenNativeFullscreen((fs) => seen.push(fs));
    for (const h of listeners.get("tetherly://fullscreen") ?? []) {
      h({ payload: true });
      h({ payload: { fullscreen: false } });
      h({ payload: "invalid" });
      h({ payload: {} });
    }
    expect(seen).toEqual([true, false]);

    unsub();
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
    for (const h of listeners.get("tetherly://fullscreen") ?? []) {
      h({ payload: true });
    }
    expect(seen).toEqual([true, false]);
  });

  it("parseNavTarget normalizes tetherly:// deep links, tray routes, and JSON payloads", () => {
    expect(parseNavTarget(null)).toBeNull();
    expect(parseNavTarget("  ")).toBeNull();
    expect(parseNavTarget("tetherly://pair?addrs=1.2.3.4&pin=1234")).toEqual({ route: "pair" });
    expect(parseNavTarget("tetherly://dial")).toEqual({ route: "pair-dial" });
    expect(parseNavTarget("tetherly://remote?peer=d1")).toEqual({ route: "remote", peer: "d1" });
    expect(parseNavTarget("tetherly://remote/d2")).toEqual({ route: "remote", peer: "d2" });
    expect(parseNavTarget("tetherly://navigate?route=remote&peer=d3")).toEqual({ route: "remote", peer: "d3" });
    expect(parseNavTarget("remote:d4")).toEqual({ route: "remote", peer: "d4" });
    expect(parseNavTarget("remote?peer=d5")).toEqual({ route: "remote", peer: "d5" });
    expect(parseNavTarget('{"route":"pair-dial"}')).toEqual({ route: "pair-dial" });
    expect(parseNavTarget("devices")).toEqual({ route: "devices" });
  });
});
