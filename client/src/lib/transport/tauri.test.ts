// TauriTransport unit tests: the window.__TAURI__ bridge is stubbed, so the
// same ServerEvent/LinkState wiring the shell emits can be driven from tests
// without a real WebView.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./transport";
import {
  TauriTransport,
  getShellPrefs,
  isTauri,
  listenNavigate,
  listenNavigateAsync,
  listenSyncClip,
  listenWindowVisibility,
  setShellPrefs,
  type TauriBridge,
} from "./tauri";

type Emit = (channel: string, payload: unknown) => void;

// Install a fake bridge; returns an emit() that replays Rust-side app.emit.
function installBridge(invokeImpl: (cmd: string, args: Record<string, unknown>) => unknown): Emit {
  const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
  const bridge: TauriBridge = {
    core: {
      invoke: async <T,>(cmd: string, args?: Record<string, unknown>) =>
        invokeImpl(cmd, args ?? {}) as T,
    },
    event: {
      listen(event, handler) {
        let set = listeners.get(event);
        if (!set) listeners.set(event, (set = new Set()));
        set.add(handler);
        return Promise.resolve(() => set!.delete(handler));
      },
    },
  };
  (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;
  return (channel, payload) => {
    for (const h of listeners.get(channel) ?? []) h({ payload });
  };
}

beforeEach(() => {
  (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
});
afterEach(() => {
  (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
});

describe("TauriTransport", () => {
  it("requests proxy through invoke and unwraps the reply", async () => {
    const calls: unknown[] = [];
    installBridge((cmd, args) => {
      calls.push([cmd, args]);
      return { status: 200, body: { ok: true } };
    });
    const t = new TauriTransport();
    const out = await t.request<{ ok: boolean }>("PATCH", "/api/v1/settings", { name: "Desk" });
    expect(out.ok).toBe(true);
    expect(calls[0]).toEqual(["api", { method: "PATCH", path: "/api/v1/settings", body: { name: "Desk" } }]);
  });

  it("turns non-2xx replies into ApiError with the daemon's code", async () => {
    installBridge(() => ({
      status: 404,
      body: { error: { code: "not_found", message: "no such device" } },
    }));
    const t = new TauriTransport();
    const err = await t.request("GET", "/api/v1/devices/x").catch((e) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(404);
    expect((err as ApiError).code).toBe("not_found");
  });

  it("204 resolves to undefined without an error", async () => {
    installBridge(() => ({ status: 204, body: null }));
    const t = new TauriTransport();
    await expect(t.request("DELETE", "/api/v1/inbox")).resolves.toBeUndefined();
  });

  it("forwards tetherly://event payloads and link states", async () => {
    const emit = installBridge(() => ({}));
    const t = new TauriTransport();
    const events: unknown[] = [];
    const states: string[] = [];
    t.subscribe(null, (e) => events.push(e), (s) => states.push(s));
    // Simulate the Rust emits; a payload without seq/type is ignored.
    // Rust forwards the envelope's `data` untouched → `{activity: {…}}`.
    emit("tetherly://event", { seq: 3, type: "activity.changed", data: { activity: { k: 1 } } });
    emit("tetherly://event", { seq: 4, type: "snapshot", data: { snapshot: { devices: [] } }, replay: true });
    emit("tetherly://link", "offline");
    emit("tetherly://event", { bogus: true });
    emit("tetherly://link", "sideways");
    // …and the SPA sees a ServerEvent: `id` (fed to lastSeq) + bare payload + optional replay flag.
    expect(events).toEqual([
      { id: 3, type: "activity.changed", data: { k: 1 } },
      { id: 4, type: "snapshot", data: { devices: [] }, replay: true },
    ]);
    expect(states).toEqual(["offline"]);
  });

  it("unsubscribe stops the flow", async () => {
    const emit = installBridge(() => ({}));
    const t = new TauriTransport();
    const events: unknown[] = [];
    const stop = t.subscribe(null, (e) => events.push(e), () => {});
    await stop();
    emit("tetherly://event", { seq: 1, type: "x", data: null });
    expect(events).toEqual([]);
  });

  it("isTauri tracks the bridge presence", () => {
    expect(isTauri()).toBe(false);
    installBridge(() => ({}));
    expect(isTauri()).toBe(true);
  });

  it("listenWindowVisibility forwards boolean payloads and unsubscribes cleanly", async () => {
    const emit = installBridge(() => ({}));
    const seen: boolean[] = [];
    const unsub = listenWindowVisibility((v) => seen.push(v));
    emit("tetherly://window-visibility", { visible: true });
    emit("tetherly://window-visibility", { visible: false });
    emit("tetherly://window-visibility", { visible: "yes" });
    emit("tetherly://window-visibility", null);
    expect(seen).toEqual([true, false]);
    unsub();
    await Promise.resolve();
    emit("tetherly://window-visibility", { visible: true });
    expect(seen).toEqual([true, false]);
  });

  it("listenNavigate forwards route/peer payloads and unsubscribes cleanly", async () => {
    const emit = installBridge(() => ({}));
    const seen: unknown[] = [];
    const unsub = listenNavigate((nav) => seen.push(nav));
    emit("tetherly://navigate", { route: "remote", peer: "d1" });
    emit("tetherly://navigate", { route: "settings" });
    emit("tetherly://navigate", { route: "" });
    emit("tetherly://navigate", {});
    expect(seen).toEqual([{ route: "remote", peer: "d1" }, { route: "settings" }]);
    unsub();
    await Promise.resolve();
    emit("tetherly://navigate", { route: "devices" });
    expect(seen).toEqual([{ route: "remote", peer: "d1" }, { route: "settings" }]);
  });

  it("listenNavigateAsync resolves after listener registration and unlistens cleanly", async () => {
    const emit = installBridge(() => ({}));
    const seen: unknown[] = [];
    const unsub = await listenNavigateAsync((nav) => seen.push(nav));
    emit("tetherly://navigate", { route: "pair" });
    emit("tetherly://navigate", { route: "remote", peer: "p2" });
    expect(seen).toEqual([{ route: "pair" }, { route: "remote", peer: "p2" }]);
    unsub();
    emit("tetherly://navigate", { route: "settings" });
    expect(seen).toEqual([{ route: "pair" }, { route: "remote", peer: "p2" }]);
  });

  it("getShellPrefs and setShellPrefs invoke the corresponding Tauri commands", async () => {
    const calls: unknown[] = [];
    installBridge((cmd, args) => {
      calls.push([cmd, args]);
      if (cmd === "get_shell_prefs") return { tray_click: "panel" };
      if (cmd === "set_shell_prefs") return args.prefs;
      return {};
    });
    await expect(getShellPrefs()).resolves.toEqual({ tray_click: "panel" });
    await expect(setShellPrefs({ tray_click: "window" })).resolves.toEqual({ tray_click: "window" });
    expect(calls).toEqual([
      ["get_shell_prefs", {}],
      ["set_shell_prefs", { prefs: { tray_click: "window" } }],
    ]);
  });

  it("parses structured JSON ApiError and plain string fallback on screen_frame / screen_h264 rejections", async () => {
    installBridge((cmd) => {
      if (cmd === "screen_frame") {
        return Promise.reject(JSON.stringify({ status: 403, code: "forbidden", message: "screen denied" }));
      }
      if (cmd === "screen_h264") {
        return Promise.reject("plain h264 error");
      }
      return null;
    });
    const t = new TauriTransport();
    const err1 = await t.fetchFrame(0, 100).catch((e) => e);
    expect(err1).toBeInstanceOf(ApiError);
    expect((err1 as ApiError).status).toBe(403);
    expect((err1 as ApiError).code).toBe("forbidden");
    expect((err1 as ApiError).message).toBe("screen denied");

    const err2 = await t.fetchH264Frame(0, 100).catch((e) => e);
    expect(err2).toBeInstanceOf(ApiError);
    expect((err2 as ApiError).status).toBe(500);
    expect((err2 as ApiError).code).toBe("internal");
    expect((err2 as ApiError).message).toBe("plain h264 error");
  });

  it("subscribe lets tetherly://link push win over slower link_state pull and ignores pull after unsubscribe", async () => {
    let resolvePull!: (s: string) => void;
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const bridge: TauriBridge = {
      core: {
        invoke: <T,>(cmd: string) => {
          if (cmd === "link_state") {
            return new Promise<T>((res) => {
              resolvePull = (s) => res(s as T);
            });
          }
          return Promise.resolve({} as T);
        },
      },
      event: {
        listen(event, handler) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => set!.delete(handler));
        },
      },
    };
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;

    const states: string[] = [];
    const t = new TauriTransport();
    const stop = t.subscribe(null, () => {}, (s) => states.push(s));

    // Wait a microtask so event.listen settles, then push "live" before slow pull resolves.
    await Promise.resolve();
    for (const h of listeners.get("tetherly://link") ?? []) h({ payload: "live" });
    expect(states).toEqual(["live"]);

    // Slow initial pull resolves with older "connecting" -> must NOT overwrite fresher push.
    resolvePull("connecting");
    await Promise.resolve();
    expect(states).toEqual(["live"]);
    stop();

    // Second subscription: unsubscribe before slow pull resolves -> pull never emits.
    const states2: string[] = [];
    let resolvePull2!: (s: string) => void;
    bridge.core.invoke = <T,>(cmd: string) => {
      if (cmd === "link_state") {
        return new Promise<T>((res) => {
          resolvePull2 = (s) => res(s as T);
        });
      }
      return Promise.resolve({} as T);
    };
    const stop2 = t.subscribe(null, () => {}, (s) => states2.push(s));
    stop2();
    resolvePull2("live");
    await Promise.resolve();
    expect(states2).toEqual([]);
  });

  it("listenChannel and subscribe unlisten immediately when unsubscribed before listen() resolves", async () => {
    const pendingListeners: Array<{
      channel: string;
      handler: (e: { payload: unknown }) => void;
      resolve: (unsub: () => void) => void;
      unlistenSpy: ReturnType<typeof vi.fn<() => void>>;
    }> = [];
    const bridge: TauriBridge = {
      core: {
        invoke: async <T,>() => "connecting" as T,
      },
      event: {
        listen(channel, handler) {
          const unlistenSpy = vi.fn<() => void>();
          return new Promise<() => void>((resolve) => {
            pendingListeners.push({ channel, handler, resolve, unlistenSpy });
          });
        },
      },
    };
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;

    const clipCalls: number[] = [];
    const unsubClip = listenSyncClip(() => clipCalls.push(1));
    // Unsubscribe BEFORE event.listen resolves.
    unsubClip();
    expect(pendingListeners).toHaveLength(1);
    pendingListeners[0].handler({ payload: null });
    expect(clipCalls).toEqual([]);
    pendingListeners[0].resolve(pendingListeners[0].unlistenSpy);
    await Promise.resolve();
    expect(pendingListeners[0].unlistenSpy).toHaveBeenCalledTimes(1);

    // Same pre-resolve unlisten check for TauriTransport.subscribe.
    const events: unknown[] = [];
    const states: string[] = [];
    const t = new TauriTransport();
    const stop = t.subscribe(null, (e) => events.push(e), (s) => states.push(s));
    stop();
    expect(pendingListeners).toHaveLength(3);
    for (const p of pendingListeners.slice(1)) {
      p.handler({ payload: p.channel === "tetherly://link" ? "live" : { seq: 1, type: "x", data: null } });
      p.resolve(p.unlistenSpy);
    }
    await Promise.resolve();
    expect(events).toEqual([]);
    expect(states).toEqual([]);
    expect(pendingListeners[1].unlistenSpy).toHaveBeenCalledTimes(1);
    expect(pendingListeners[2].unlistenSpy).toHaveBeenCalledTimes(1);
  });
});
