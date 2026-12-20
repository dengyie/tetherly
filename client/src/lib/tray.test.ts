// Tray panel (§6.3): the compact /tray route mounted in the 360×480
// frameless window. The shell opens it with the #tray fragment; these tests
// mount App with that fragment pre-set and drive the MockTransport seam.
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import App, { shouldWakeHydrate, WAKE_HYDRATE_STALE_MS } from "../App.svelte";
import { createTrayResizeCoalescer } from "../routes/Tray.svelte";
import { MockTransport } from "../lib/transport/mock";
import type { Device, Input, Snapshot, Transfer, Transfers } from "../lib/api/gen/api";
import type { TauriBridge } from "../lib/transport/tauri";

// #tray must be present BEFORE mount (the shell opens the window with it).
function mountTray() {
  location.hash = "#tray";
  const t = new MockTransport();
  render(App, { transport: t });
  return t;
}

afterEach(() => {
  location.hash = "";
  (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
  delete (globalThis as { tetherlyTray?: unknown }).tetherlyTray;
});

const device = (id: string, name: string, over: Partial<Device> = {}): Device => ({
  id,
  name,
  alias: null,
  platform: "windows",
  device_type: "other",
  online: true,
  trusted: true,
  blocked: false,
  path: "lan",
  addr: null,
  rtt_ms: 3,
  last_seen_ms: null,
  caps: [],
  features: [],
  tags: [],
  group: null,
  ...over,
});

const localInput: Input = { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true };

const snapshot = (devices: Device[], input: Input = localInput): Snapshot => ({
  system: {
    device_id: "self",
    name: "mac",
    platform: "macos",
    version: "0.2.58",
    api: 1,
    pid: 1,
    uptime_secs: 90,
    ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
    peers: { live: devices.filter((d) => d.online).length, trusted: devices.length },
    caps: [],
    features: [],
    lan_only: false,
  },
  devices,
  pairing: { pin_active: false, pin_expires_in_secs: 0 },
  input,
});

const transfer = (over: Partial<Transfer>): Transfer => ({
  transfer_id: "t1",
  peer: "d1",
  direction: "inbound",
  filename: "report.pdf",
  total: 100,
  transferred: 62,
  speed_bps: 0,
  phase: "transferring",
  error: null,
  started_ms: 0,
  updated_ms: 0,
  ...over,
});

describe("tray panel compact route", () => {
  it("renders the compact view (no nav) with live seat/devices/transfers", async () => {
    const t = mountTray();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });

    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在本机"));
    // Compact: no main-window navigation buttons.
    expect(screen.queryByRole("button", { name: "概览" })).toBeNull();
    expect(screen.getByText("DESKTOP")).toBeTruthy();
    expect(screen.getByText("3ms")).toBeTruthy();
    expect(screen.getByText("没有进行中的传输")).toBeTruthy();
    expect(screen.getByTestId("tray-toggle").textContent).toBe("暂停发现");
  });

  it("takeover + advertise=off wording matches the Rust tray fold", async () => {
    const t = mountTray();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在本机"));

    t.emit({
      id: 2,
      type: "input.changed",
      data: { seat: "remote", channel_open: true, peer: "d1", role: "controller", cursor_here: false },
    });
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在 d1"));

    t.emit({ id: 3, type: "input.changed", data: localInput });
    t.emit({
      id: 4,
      type: "settings.changed",
      data: {
        general: { name: "mac", advertise: false, reconnect: true, loopback_only: true, overlay_enabled: true, tray_owner: "daemon" },
        transfer: { auto_accept: false },
      },
    });
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("共享已暂停"));
    expect(screen.getByTestId("tray-toggle").textContent).toBe("恢复发现");
  });

  it("target side labels by physical cursor, not by seat (§229)", async () => {
    const t = mountTray();
    t.setLinkState("live");
    // Windows target while the Mac controller keeps its cursor at home: this
    // node's seat is still "local", yet the keyboard/mouse are on the Mac.
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([device("d1", "MAC", { platform: "macos" })], {
        seat: "local",
        channel_open: false,
        peer: "d1",
        role: "target",
        cursor_here: false,
      }),
    });
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在 MAC"));
    // "收回" is a controller-only affordance.
    expect(screen.getByTestId("tray-sub").textContent).not.toContain("收回");

    // The controller's cursor entered this screen: the target is being driven.
    t.emit({
      id: 2,
      type: "input.changed",
      data: { seat: "remote", channel_open: false, peer: "d1", role: "target", cursor_here: true },
    });
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在本机"));
    expect(screen.getByTestId("tray-sub").textContent).toContain("MAC");

    t.setLinkState("offline");
    await waitFor(() => expect(screen.getByTestId("tray-state").textContent).toBe("daemon 未连接"));
  });

  it("active transfers show progress; finished ones drop off", async () => {
    const t = mountTray();
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    const list: Transfers = {
      active_count: 1,
      terminal_count: 0,
      transfers: [transfer({})],
      stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
    };
    t.emit({ id: 2, type: "transfers.changed", data: list });
    await waitFor(() => expect(screen.getByText("report.pdf")).toBeTruthy());
    expect(screen.getByText("62%")).toBeTruthy();

    t.emit({
      id: 3,
      type: "transfers.changed",
      data: {
        active_count: 0,
        terminal_count: 1,
        transfers: [transfer({ phase: "completed" })],
        stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
      },
    });
    await waitFor(() => expect(screen.getByText("没有进行中的传输")).toBeTruthy());
  });

  it("pause toggle PATCHes advertise and emits the tray action", async () => {
    const t = new MockTransport((method, path, body) =>
      method === "PATCH" && path === "/api/v1/settings" ? body : {},
    );
    location.hash = "#tray";
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    await waitFor(() => expect(screen.getByTestId("tray-toggle")).toBeTruthy());

    screen.getByTestId("tray-toggle").click();
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/settings",
        body: { advertise: false },
      }),
    );
  });

  // §225: the daemon's native menubar panel opens `#tray&token=…`. The route
  // must still mount the compact view, the token must leave the URL (kept
  // only in sessionStorage) and `#tray` must survive so a reload stays in
  // panel mode.
  it("daemon handoff #tray&token= mounts the panel and strips the token", async () => {
    sessionStorage.removeItem("tetherly_token");
    location.hash = "#tray&token=abc%2Fdef";
    const t = new MockTransport();
    render(App, { transport: t });
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    await waitFor(() => expect(screen.getByTestId("tray-panel")).toBeTruthy());
    expect(location.hash).toBe("#tray");
    expect(sessionStorage.getItem("tetherly_token")).toBe("abc/def");
    expect(document.documentElement.dataset.tray).toBe("panel");
  });

  // §225: inside the native panel, actions go to the WKWebView script-message
  // handler (`webkit.messageHandlers.tetherlyTray`) as a JSON string.
  it("footer actions post JSON to the native tetherlyTray bridge when present", async () => {
    const posted: string[] = [];
    (globalThis as { webkit?: unknown }).webkit = {
      messageHandlers: { tetherlyTray: { postMessage: (m: string) => posted.push(m) } },
    };
    try {
      location.hash = "#tray";
      const t = new MockTransport();
      render(App, { transport: t });
      t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
      await waitFor(() => expect(screen.getByTestId("tray-open")).toBeTruthy());
      screen.getByTestId("tray-open").click();
      screen.getByTestId("tray-quit").click();
      expect(posted.map((m) => JSON.parse(m).action)).toEqual(["open-main", "quit"]);
    } finally {
      delete (globalThis as { webkit?: unknown }).webkit;
    }
  });

  it("isolates action busy flags so reclaim stays enabled while toggleShare is pending", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "PATCH" && path === "/api/v1/settings") {
        return new Promise(() => {});
      }
      return {};
    });
    location.hash = "#tray";
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([device("d1", "DESKTOP")], {
        seat: "remote",
        channel_open: true,
        peer: "d1",
        role: "controller",
        cursor_here: false,
      }),
    });

    await waitFor(() => expect(screen.getByTestId("tray-reclaim")).toBeTruthy());
    const toggleBtn = screen.getByTestId("tray-toggle") as HTMLButtonElement;
    const reclaimBtn = screen.getByTestId("tray-reclaim") as HTMLButtonElement;

    toggleBtn.click();
    await waitFor(() => expect(toggleBtn.getAttribute("aria-busy")).toBe("true"));
    expect(reclaimBtn.disabled).toBe(false);

    reclaimBtn.click();
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/input/release",
        body: undefined,
      }),
    );
  });

  it("remote button in device row emits open-main remote action via tetherlyTray", async () => {
    const posted: string[] = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const t = mountTray();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });

    await waitFor(() => expect(screen.getByTestId("tray-remote")).toBeTruthy());
    screen.getByTestId("tray-remote").click();
    expect(posted.map((m) => JSON.parse(m))).toContainEqual({
      action: "open-main",
      route: "remote",
      peer: "d1",
    });
  });

  it("isTauri window-visibility skips redundant hydration while SSE is live and re-hydrates when resyncing", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const apiCalls: Array<{ method: string; path: string; body: unknown }> = [];
    const snap = snapshot([device("d1", "DESKTOP")]);
    const validLayout = { display: { width: 1920, height: 1080 }, edges: [], config: {}, policy: {} };
    const validSettings = {
      general: { name: "mac", advertise: true, reconnect: true, loopback_only: true, overlay_enabled: true, tray_owner: "daemon" },
      transfer: { auto_accept: false },
    };
    const validTransfers = {
      active_count: 0,
      terminal_count: 0,
      transfers: [],
      stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
    };
    const validInbox = { count: 0, files: [] };
    const validActivity = { candidates: [], replies: [], messages: [], handoffs: [] };
    const bridge: TauriBridge = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "api") {
            const method = String(args?.method ?? "GET");
            const path = String(args?.path ?? "");
            apiCalls.push({ method, path, body: args?.body ?? null });
            if (path === "/api/v1/system") return { status: 200, body: snap.system } as T;
            if (path === "/api/v1/devices") return { status: 200, body: snap.devices } as T;
            if (path === "/api/v1/pairing") return { status: 200, body: snap.pairing } as T;
            if (path === "/api/v1/input") return { status: 200, body: snap.input } as T;
            if (path === "/api/v1/layout") return { status: 200, body: validLayout } as T;
            if (path === "/api/v1/settings") return { status: 200, body: validSettings } as T;
            if (path === "/api/v1/transfers") return { status: 200, body: validTransfers } as T;
            if (path === "/api/v1/inbox") return { status: 200, body: validInbox } as T;
            if (path === "/api/v1/activity") return { status: 200, body: validActivity } as T;
            if (path === "/api/v1/remote/session") return { status: 200, body: { active: false } } as T;
            if (path === "/api/v1/remote/session/start") {
              return { status: 200, body: { active: true, peer_id: "d1", preset: "smooth", rx_bytes: 0 } } as T;
            }
            return { status: 200, body: {} } as T;
          }
          return {} as T;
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
    const emit = (channel: string, payload: unknown) => {
      for (const h of listeners.get(channel) ?? []) h({ payload });
    };
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;
    location.hash = "";

    render(App);
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(1));

    // SSE is live and freshly synced: tray/window open must NOT re-fire 7 hydration GETs.
    const countBeforeWake = apiCalls.length;
    emit("tetherly://window-visibility", { visible: true });
    await new Promise((r) => setTimeout(r, 30));
    expect(apiCalls.length).toBe(countBeforeWake);
    expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(1);

    // When SSE is not live (e.g. resyncing), window-visibility DOES trigger re-hydration.
    emit("tetherly://link", "resyncing");
    emit("tetherly://window-visibility", { visible: true });
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(2));

    // When main window becomes hidden, lastSyncMs resets so next wake re-hydrates even if live.
    emit("tetherly://link", "live");
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(2));
    emit("tetherly://window-visibility", { visible: false });
    await new Promise((r) => setTimeout(r, 260));
    emit("tetherly://window-visibility", { visible: true });
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(3));

    emit("tetherly://navigate", { route: "remote", peer: "d1" });
    await waitFor(() => expect(screen.getByRole("heading", { name: "远程桌面" })).toBeTruthy());
    await waitFor(() =>
      expect(apiCalls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/start",
        body: { peer: "d1", preset: "smooth", embedded_viewer: true },
      }),
    );
  });

  it("tray panel uses fast wake on tray-shown when live with sections loaded, and re-hydrates on failed section or disconnect", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const apiCalls: Array<{ method: string; path: string }> = [];
    const snap = snapshot([device("d1", "DESKTOP")]);
    let failTransfers = true;
    const validSettings = {
      general: { name: "mac", advertise: true, reconnect: true, loopback_only: true, overlay_enabled: true, tray_owner: "daemon" },
      transfer: { auto_accept: false },
    };
    const validTransfers = {
      active_count: 0,
      terminal_count: 0,
      transfers: [],
      stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
    };
    const bridge: TauriBridge = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "api") {
            const method = String(args?.method ?? "GET");
            const path = String(args?.path ?? "");
            apiCalls.push({ method, path });
            if (path === "/api/v1/system") return { status: 200, body: snap.system } as T;
            if (path === "/api/v1/devices") return { status: 200, body: snap.devices } as T;
            if (path === "/api/v1/pairing") return { status: 200, body: snap.pairing } as T;
            if (path === "/api/v1/input") return { status: 200, body: snap.input } as T;
            if (path === "/api/v1/settings") return { status: 200, body: validSettings } as T;
            if (path === "/api/v1/transfers") {
              return (failTransfers ? { status: 500, body: {} } : { status: 200, body: validTransfers }) as T;
            }
            return { status: 200, body: {} } as T;
          }
          return {} as T;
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
    const emit = (channel: string, payload: unknown) => {
      for (const h of listeners.get(channel) ?? []) h({ payload });
    };
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;
    location.hash = "#tray";

    render(App);
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/transfers")).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 30));

    // Because transfers hydration failed on mount, tray-shown must re-hydrate even while live.
    failTransfers = false;
    emit("tetherly://tray-shown", null);
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/transfers")).toHaveLength(2));
    await new Promise((r) => setTimeout(r, 270));

    // Now all required sections are loaded and SSE stayed live -> fast wake skips REST GETs.
    const countBeforeFastWake = apiCalls.length;
    emit("tetherly://tray-shown", null);
    await new Promise((r) => setTimeout(r, 30));
    expect(apiCalls.length).toBe(countBeforeFastWake);

    // If SSE went offline and returned to live without a snapshot, tray-shown re-hydrates.
    emit("tetherly://link", "offline");
    emit("tetherly://link", "live");
    await new Promise((r) => setTimeout(r, 270));
    emit("tetherly://tray-shown", null);
    await waitFor(() => expect(apiCalls.filter((c) => c.path === "/api/v1/system")).toHaveLength(3));
  });

  it("Tray measureTraySize works when document.hidden is true and tray-shown triggers resize", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const bridge: TauriBridge = {
      core: {
        invoke: async <T,>() => "live" as T,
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
    const posted: string[] = [];
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const hiddenSpy = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    const offsetSpy = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(120);
    const rafSpy = vi.spyOn(globalThis, "requestAnimationFrame").mockImplementation((cb) => {
      return setTimeout(() => cb(0), 0) as unknown as number;
    });
    try {
      const t = mountTray();
      t.setLinkState("live");
      t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
      for (const h of listeners.get("tetherly://tray-shown") ?? []) h({ payload: null });
      await waitFor(() =>
        expect(posted.map((m) => JSON.parse(m))).toContainEqual({ action: "resize", height: 360 }),
      );
    } finally {
      hiddenSpy.mockRestore();
      offsetSpy.mockRestore();
      rafSpy.mockRestore();
    }
  });

  it("shouldWakeHydrate skips when SSE is live and fresh, and hydrates when disconnected or stale", () => {
    const base = {
      linkState: "live" as const,
      hydratedOnce: true,
      lastSyncMs: 10_000,
      lastWakeMs: 0,
    };

    // Live and within 15s -> skip redundant fetch.
    expect(shouldWakeHydrate({ ...base, nowMs: 15_000 })).toBe(false);
    expect(shouldWakeHydrate({ ...base, nowMs: 10_000 + WAKE_HYDRATE_STALE_MS })).toBe(false);

    // Stale (>15s since last sync) -> hydrate.
    expect(shouldWakeHydrate({ ...base, nowMs: 10_000 + WAKE_HYDRATE_STALE_MS + 1 })).toBe(true);

    // Disconnected / resyncing -> hydrate even if recent.
    expect(shouldWakeHydrate({ ...base, linkState: "offline", nowMs: 11_000 })).toBe(true);
    expect(shouldWakeHydrate({ ...base, linkState: "resyncing", nowMs: 11_000 })).toBe(true);

    // Never hydrated yet -> hydrate.
    expect(shouldWakeHydrate({ ...base, hydratedOnce: false, nowMs: 11_000 })).toBe(true);

    // Debounced within 250ms -> skip.
    expect(shouldWakeHydrate({ ...base, linkState: "offline", lastWakeMs: 10_900, nowMs: 11_000 })).toBe(false);
  });

  it("createTrayResizeCoalescer batches rAF callbacks and suppresses duplicate / <=1px jitter", () => {
    const queued: Array<() => void> = [];
    const canceled: number[] = [];
    let nextId = 1;
    let currentSize = { width: 380, height: 320 };
    const emitted: number[] = [];

    const coalescer = createTrayResizeCoalescer({
      measure: () => currentSize,
      emit: (h) => emitted.push(h),
      scheduleFrame: (cb) => {
        queued.push(cb);
        return nextId++;
      },
      cancelFrame: (id) => {
        canceled.push(id);
      },
    });

    // Multiple ResizeObserver notifications in the same frame coalesce to 1 rAF.
    coalescer.schedule();
    coalescer.schedule();
    coalescer.schedule();
    expect(queued).toHaveLength(1);
    queued.shift()!();
    expect(emitted).toEqual([320]);

    // Identical size -> suppressed.
    coalescer.schedule();
    queued.shift()!();
    expect(emitted).toEqual([320]);

    // Sub-pixel / 1px jitter -> suppressed.
    currentSize = { width: 380, height: 321 };
    coalescer.schedule();
    queued.shift()!();
    expect(emitted).toEqual([320]);

    // Meaningful height change (>1px) -> emitted once.
    currentSize = { width: 380, height: 368 };
    coalescer.schedule();
    queued.shift()!();
    expect(emitted).toEqual([320, 368]);

    // Dispose cancels any pending frame and blocks further emission.
    coalescer.schedule();
    expect(queued).toHaveLength(1);
    coalescer.dispose();
    expect(canceled).toEqual([5]);
    vi.fn();
    queued.shift()!();
    expect(emitted).toEqual([320, 368]);
  });

  it("filters out blocked peers and disables discovery toggle when link is not live", async () => {
    const t = mountTray();
    t.setLinkState("offline");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([
        device("d1", "GOOD"),
        device("d2", "BLOCKED_PEER", { blocked: true }),
      ]),
    });

    await waitFor(() => expect(screen.getByText("GOOD")).toBeTruthy());
    expect(screen.queryByText("BLOCKED_PEER")).toBeNull();
    expect((screen.getByTestId("tray-toggle") as HTMLButtonElement).disabled).toBe(true);

    t.setLinkState("live");
    await waitFor(() => expect((screen.getByTestId("tray-toggle") as HTMLButtonElement).disabled).toBe(false));
  });

  it("shows active remote session live bar with 查看画面 & 断开远程 and transient feedback", async () => {
    const posted: string[] = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return {
          ok: true,
          active: true,
          phase: "streaming",
          peer_id: "d1",
          preset: "smooth",
          rtt_ms: 4,
          rx_frames: 12,
          rx_bytes: 4096,
          message: "ok",
          timestamp_ms: 1,
        };
      }
      if (method === "POST" && path === "/api/v1/remote/session/stop") {
        return {
          ok: true,
          active: false,
          phase: "idle",
          rx_frames: 0,
          rx_bytes: 0,
          message: "stopped",
          timestamp_ms: 2,
        };
      }
      return {};
    });
    location.hash = "#tray";
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([device("d1", "WIN_HOST", { alias: "主力机" })]),
    });

    await waitFor(() => expect(screen.getByTestId("tray-remote-bar")).toBeTruthy());
    expect(screen.getByTestId("tray-remote-bar").textContent).toContain("主力机");

    screen.getByTestId("tray-remote-view").click();
    expect(posted.map((m) => JSON.parse(m))).toContainEqual({
      action: "open-main",
      route: "remote",
      peer: "d1",
    });

    screen.getByLabelText("同步剪贴板").click();
    await waitFor(() => expect(screen.getByTestId("tray-status").textContent).toContain("剪贴板"));

    screen.getByTestId("tray-remote-stop").click();
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/stop",
        body: { reason: "tray disconnect" },
      }),
    );
    await waitFor(() => expect(screen.queryByTestId("tray-remote-bar")).toBeNull());
  });

  it("supports click-to-rename in tray panel, ignores placeholder tdev_* aliases, guards Escape/IME, and clears back to hostname", async () => {
    const posted: string[] = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const devId = "tdev_cqaz7chymgle7krr";
    let curDev = device(devId, "bc1f9b33EKV81LW", { alias: devId });
    const t = new MockTransport((method, path, body) => {
      if (method === "PATCH" && path === `/api/v1/devices/${encodeURIComponent(devId)}`) {
        const nextAlias = (body as { alias?: string }).alias ?? "";
        curDev = { ...curDev, alias: nextAlias.trim() ? nextAlias.trim() : null };
        return curDev;
      }
      return {};
    });
    location.hash = "#tray";
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([curDev]),
    });

    // Placeholder alias equal to raw tdev_* ID must not show; real hostname renders instead.
    const headingBtn = await screen.findByRole("button", { name: "重命名 bc1f9b33EKV81LW" });
    expect(headingBtn.textContent).toContain("bc1f9b33EKV81LW");

    // Click to enter inline edit -> row hides 远程/切入 so input fits comfortably.
    await fireEvent.click(headingBtn);
    const input = (await screen.findByLabelText("重命名 bc1f9b33EKV81LW")) as HTMLInputElement;
    expect(input.value).toBe("bc1f9b33EKV81LW");
    expect(screen.queryByTestId("tray-remote")).toBeNull();

    // IME composing Enter must NOT submit early.
    await fireEvent.compositionStart(input);
    await fireEvent.input(input, { target: { value: "liantong" } });
    await fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    expect(t.calls.filter((c) => c.method === "PATCH")).toHaveLength(0);
    await fireEvent.compositionEnd(input);

    // Escape cancels editing WITHOUT closing the tray popover.
    await fireEvent.keyDown(input, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
    expect(posted.filter((m) => JSON.parse(m).action === "close")).toHaveLength(0);
    expect(screen.getByTestId("tray-remote")).toBeTruthy();

    // Reject >64-byte UTF-8 name cleanly while keeping edit open.
    await fireEvent.click(screen.getByRole("button", { name: "重命名 bc1f9b33EKV81LW" }));
    const inputErr = (await screen.findByRole("textbox")) as HTMLInputElement;
    await fireEvent.input(inputErr, { target: { value: "汉".repeat(22) } }); // 66 UTF-8 bytes
    await fireEvent.keyDown(inputErr, { key: "Enter" });
    await waitFor(() => expect(screen.getByTestId("tray-error").textContent).toContain("64 字节"));
    expect(screen.queryByRole("textbox")).toBeTruthy();

    // Commit valid UTF-8 Chinese name via Enter -> PATCH sent & immediately updated.
    await fireEvent.input(inputErr, { target: { value: "联通云Win" } });
    await fireEvent.keyDown(inputErr, { key: "Enter" });
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: `/api/v1/devices/${encodeURIComponent(devId)}`,
        body: { alias: "联通云Win" },
      }),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "重命名 联通云Win" })).toBeTruthy());
    expect(screen.getByTestId("tray-status").textContent).toContain("已重命名为 联通云Win");

    // Clearing alias back to empty restores hostname.
    await fireEvent.click(screen.getByRole("button", { name: "重命名 联通云Win" }));
    const inputClear = (await screen.findByRole("textbox")) as HTMLInputElement;
    await fireEvent.input(inputClear, { target: { value: "" } });
    await fireEvent.keyDown(inputClear, { key: "Enter" });
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: `/api/v1/devices/${encodeURIComponent(devId)}`,
        body: { alias: "" },
      }),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "重命名 bc1f9b33EKV81LW" })).toBeTruthy());
    expect(screen.getByTestId("tray-status").textContent).toContain("已恢复默认名称 bc1f9b33EKV81LW");

    // Escape outside editing still closes the tray popover.
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(posted.map((m) => JSON.parse(m))).toContainEqual({ action: "close" });
  });

  it("shows offline recovery banner, disables stale actions when offline, and supports local machine rename", async () => {
    const posted: string[] = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return {
          ok: true,
          active: true,
          phase: "streaming",
          peer_id: "d1",
          preset: "smooth",
          rtt_ms: 4,
          rx_frames: 12,
          rx_bytes: 4096,
          message: "ok",
          timestamp_ms: 1,
        };
      }
      return undefined;
    });
    location.hash = "#tray";
    render(App, { transport: t });

    t.setLinkState("live");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([device("d1", "WIN-PEER", { caps: ["screen"] })]),
    });

    // Local machine inline rename PATCHes /api/v1/settings
    const localBtn = await screen.findByRole("button", { name: "重命名本机 mac" });
    await fireEvent.click(localBtn);
    const localInput = (await screen.findByDisplayValue("mac")) as HTMLInputElement;
    await fireEvent.keyDown(localInput, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
    expect(posted.filter((m) => JSON.parse(m).action === "close")).toHaveLength(0);

    await fireEvent.click(screen.getByRole("button", { name: "重命名本机 mac" }));
    const localInput2 = (await screen.findByDisplayValue("mac")) as HTMLInputElement;
    await fireEvent.input(localInput2, { target: { value: "主力Mac" } });
    await fireEvent.keyDown(localInput2, { key: "Enter" });
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/settings",
        body: { name: "主力Mac" },
      }),
    );

    // Drop link offline -> recovery banner appears, remote session bar hidden, device action buttons disabled
    t.setLinkState("offline");
    const offlineBanner = await screen.findByTestId("tray-offline-banner");
    expect(offlineBanner.textContent).toContain("后台服务未连接");
    expect(screen.getByTestId("tray-restart-daemon")).toBeTruthy();
    expect(screen.getByTestId("tray-reconnect")).toBeTruthy();
    expect(screen.queryByTestId("tray-remote-bar")).toBeNull();
    expect((screen.getByTestId("tray-remote") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "切入" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("inline quick-pair card opens QR/PIN, handles Escape without closing tray, and closes on new peer arrival", async () => {
    const posted: string[] = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => posted.push(m),
    };
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
        return {
          pin: "91827364",
          expires_in_secs: 180,
          pair_uri: "tetherly://pair?addrs=192.168.1.50&port=45717&pin=91827364&name=mac&relay_token=tray-test-token",
          addrs: ["192.168.1.50"],
          port: 45717,
        };
      }
      return {};
    });
    location.hash = "#tray";
    render(App, { transport: t });

    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });

    const emptyPairBtn = await screen.findByTestId("tray-empty-pair");
    await fireEvent.click(emptyPairBtn);

    await waitFor(() => expect(screen.getByTestId("tray-pair-card")).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId("tray-pair-qr")).toBeTruthy());
    expect(screen.getByTestId("tray-pair-pin").textContent).toBe("91827364");
    expect(screen.getByTestId("tray-pair-relay-token-warning").textContent).toContain("共享 relay token");
    expect(screen.queryByText("tray-test-token")).toBeNull();

    // First Escape collapses inline pair card without emitting close action.
    await fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("tray-pair-card")).toBeNull());
    expect(posted.filter((m) => JSON.parse(m).action === "close")).toHaveLength(0);

    // Reopen via topbar QR toggle and simulate paired peer arriving online.
    await fireEvent.click(screen.getByTestId("tray-pair-toggle"));
    await waitFor(() => expect(screen.getByTestId("tray-pair-card")).toBeTruthy());
    t.emit({ id: 2, type: "device.updated", data: device("d_new", "Pixel", { platform: "android" }) });

    await waitFor(() => expect(screen.queryByTestId("tray-pair-card")).toBeNull());
    expect(screen.getByTestId("tray-status").textContent).toContain("已成功配对：Pixel");
  });

  it("ignores an already-paired offline trusted device coming online while tray quick-pair card is open", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
        return {
          pin: "44556677",
          expires_in_secs: 180,
          pair_uri: "tetherly://pair?pin=44556677",
        };
      }
      return {};
    });
    location.hash = "#tray";
    render(App, { transport: t });

    t.setLinkState("live");
    const offlineLaptop = device("d_offline_laptop", "MacBook-Air", { online: false, trusted: true });
    t.emit({ id: 1, type: "snapshot", data: snapshot([offlineLaptop]) });

    const toggle = await screen.findByTestId("tray-pair-toggle");
    await fireEvent.click(toggle);
    await waitFor(() => expect(screen.getByTestId("tray-pair-card")).toBeTruthy());

    // Previously paired offline laptop wakes up -> NOT a new pairing!
    t.emit({
      id: 2,
      type: "device.updated",
      data: device("d_offline_laptop", "MacBook-Air", { online: true, trusted: true }),
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.getByTestId("tray-pair-card")).toBeTruthy();
    expect(screen.queryByTestId("tray-status")?.textContent ?? "").not.toContain("已成功配对");

    // Brand-new peer arriving triggers paired confirmation and collapses card.
    t.emit({
      id: 3,
      type: "device.updated",
      data: device("d_new_phone", "OnePlus", { online: true, trusted: true }),
    });
    await waitFor(() => expect(screen.queryByTestId("tray-pair-card")).toBeNull());
    expect(screen.getByTestId("tray-status").textContent).toContain("已成功配对：OnePlus");
  });

  it("renders active transfer bytes/speed and cancels via api.cancelTransfer in Tray panel", async () => {
    const t = new MockTransport(() => ({ ok: true }));
    location.hash = "#tray";
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({
      id: 1,
      type: "snapshot",
      data: snapshot([device("d1", "WIN-PEER", { online: true, trusted: true })]),
    });
    t.emit({
      id: 2,
      type: "transfers.changed",
      data: {
        active_count: 1,
        terminal_count: 0,
        transfers: [
          {
            transfer_id: "tr_live_1",
            peer: "d1",
            direction: "outbound",
            filename: "bundle.zip",
            total: 2048,
            transferred: 1024,
            speed_bps: 1024,
            phase: "transferring",
            error: null,
            started_ms: 1,
            updated_ms: 2,
          },
        ],
        stats: { bytes_sent: 1024, bytes_received: 0, completed_count: 0, failed_count: 0 },
      },
    });

    const row = await screen.findByTestId("tray-transfer");
    expect(row.textContent).toContain("bundle.zip");
    expect(row.textContent).toContain("1.0 KB / 2.0 KB");
    expect(row.textContent).toContain("1.0 KB/s");
    expect(row.textContent).toContain("50%");

    const cancelBtn = screen.getByTestId("tray-transfer-cancel");
    await fireEvent.click(cancelBtn);
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/transfers/tr_live_1/cancel",
        body: undefined,
      }),
    );
  });

  it("gates remoteSession and resize IPC while Tauri tray is hidden and flushes coalesced refresh + tray-dirty on show", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const trayActions: Array<Record<string, unknown>> = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => trayActions.push(JSON.parse(m) as Record<string, unknown>),
    };
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: <T>(cmd: string): Promise<T> => {
          if (cmd === "link_state") return Promise.resolve("live" as T);
          if (cmd === "daemon_link_detail") {
            return Promise.resolve({ state: "live", reason: null, last_error: null, since_ms: 1 } as T);
          }
          return Promise.resolve({} as T);
        },
      },
      event: {
        listen(event: string, handler: (e: { payload: unknown }) => void) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => set!.delete(handler));
        },
      },
    };
    const emitTauri = (event: string, payload: unknown) => {
      for (const h of listeners.get(event) ?? []) h({ payload });
    };

    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { active: false };
        }
        return {};
      });
      location.hash = "#tray";
      const { container } = render(App, { transport: t });

      for (const sel of [".tp-top", ".tp-stack", ".tp-foot"]) {
        const el = container.querySelector(sel) as HTMLElement | null;
        if (el) Object.defineProperty(el, "offsetHeight", { value: 120, configurable: true });
      }

      t.setLinkState("live");
      t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "PC")]) });
      await new Promise((r) => setTimeout(r, 40));

      // While panel is hidden in Tauri: ZERO /api/v1/remote/session fetches & ZERO resize IPCs
      expect(t.calls.filter((c) => c.path === "/api/v1/remote/session")).toHaveLength(0);
      expect(trayActions.filter((a) => a.action === "resize")).toHaveLength(0);

      // Role transition + tray-dirty while hidden still triggers zero work immediately
      t.emit({
        id: 2,
        type: "input.changed",
        data: { seat: "remote", channel_open: true, peer: "d1", role: "driver", cursor_here: false },
      });
      emitTauri("tray-dirty", {});
      await new Promise((r) => setTimeout(r, 40));
      expect(t.calls.filter((c) => c.path === "/api/v1/remote/session")).toHaveLength(0);
      expect(trayActions.filter((a) => a.action === "resize")).toHaveLength(0);

      // Becoming visible via tray-visibility triggers one coalesced refresh + resize IPC
      emitTauri("tray-visibility", { visible: true });
      await waitFor(() => expect(trayActions.filter((a) => a.action === "resize")).toHaveLength(1));
      await waitFor(() => expect(t.calls.filter((c) => c.path === "/api/v1/remote/session")).toHaveLength(1));

      // Hiding again re-gates role changes until shown again
      emitTauri("tray-visibility", { visible: false });
      t.emit({
        id: 3,
        type: "input.changed",
        data: { seat: "local", channel_open: false, peer: null, role: "free", cursor_here: true },
      });
      await new Promise((r) => setTimeout(r, 40));
      expect(t.calls.filter((c) => c.path === "/api/v1/remote/session")).toHaveLength(1);
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("renders degraded-injection banner when input.inject_degraded is true and opens Diagnostics Input tab", async () => {
    const actions: Array<Record<string, unknown>> = [];
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = {
      postMessage: (m: string) => actions.push(JSON.parse(m) as Record<string, unknown>),
    };
    const t = mountTray();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([], { ...localInput, inject_degraded: true }) });

    const banner = await screen.findByTestId("tray-inject-degraded-banner");
    expect(banner.textContent).toContain("SendInput");
    expect(banner.textContent).toContain("SetCursorPos");

    await fireEvent.click(screen.getByTestId("tray-inject-diag-btn"));
    expect(actions).toContainEqual({ action: "open-main", route: "diagnostics?tab=input" });
  });

  it("ignores window blur and document visibilitychange in Tauri mode, honoring tray-visibility instead", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: <T>(cmd: string): Promise<T> => {
          if (cmd === "link_state") return Promise.resolve("live" as T);
          if (cmd === "daemon_link_detail") {
            return Promise.resolve({ state: "live", reason: null, last_error: null, since_ms: 1 } as T);
          }
          return Promise.resolve({} as T);
        },
      },
      event: {
        listen(event: string, handler: (e: { payload: unknown }) => void) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => set!.delete(handler));
        },
      },
    };
    const emitTauri = (event: string, payload: unknown) => {
      for (const h of listeners.get(event) ?? []) h({ payload });
    };
    const hiddenSpy = vi.spyOn(document, "hidden", "get").mockReturnValue(true);

    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { active: false };
        }
        return {};
      });
      location.hash = "#tray";
      render(App, { transport: t });
      t.setLinkState("live");
      t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "WIN-PC")]) });

      emitTauri("tray-visibility", { visible: true });
      const renameBtn = await screen.findByRole("button", { name: "重命名 WIN-PC" });
      await fireEvent.click(renameBtn);
      await screen.findByRole("textbox");

      // Transient WebView2 / NonactivatingPanel blur or hidden state must NOT cancel inline rename in Tauri mode
      await fireEvent(window, new Event("blur"));
      await fireEvent(document, new Event("visibilitychange"));
      expect(screen.getByRole("textbox")).toBeTruthy();

      // Authoritative Tauri tray-visibility false DOES cancel inline rename
      emitTauri("tray-visibility", { visible: false });
      await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
    } finally {
      hiddenSpy.mockRestore();
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("surfaces restartDaemonService failures visibly in tray popover and routes Tauri tray actions through tray_panel_action command", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    const prevBridge = (globalThis as { tetherlyTray?: unknown }).tetherlyTray;
    const invoked: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    const emitSpy = vi.fn();
    (globalThis as { tetherlyTray?: unknown }).tetherlyTray = undefined;
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          invoked.push({ cmd, args });
          if (cmd === "link_state") return "offline" as T;
          if (cmd === "daemon_link_detail") {
            return { state: "offline", reason: "refused", last_error: "connection refused", since_ms: 1 } as T;
          }
          if (cmd === "restart_daemon_service") {
            return {
              ok: false,
              method: "schtasks:access_denied",
              message: "需要管理员 UAC 权限重启系统服务",
            } as T;
          }
          return {} as T;
        },
      },
      event: {
        emit: emitSpy,
        listen: async () => () => {},
      },
    };
    try {
      const t = new MockTransport();
      location.hash = "#tray";
      render(App, { transport: t });
      t.setLinkState("offline");

      const restartBtn = await screen.findByTestId("tray-restart-daemon");
      await fireEvent.click(restartBtn);
      const errBanner = await screen.findByTestId("tray-error");
      expect(errBanner.textContent).toContain("需要管理员 UAC 权限重启系统服务");
      expect(invoked.some((c) => c.cmd === "restart_daemon_service")).toBe(true);

      await fireEvent.click(screen.getByTestId("tray-quit"));
      await waitFor(() =>
        expect(invoked).toContainEqual({
          cmd: "tray_panel_action",
          args: { payload: { action: "quit" } },
        }),
      );
      expect(emitSpy).not.toHaveBeenCalled();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
      (globalThis as { tetherlyTray?: unknown }).tetherlyTray = prevBridge;
    }
  });

  it("clears expired PIN and relay_token QR immediately when countdown hits 0", async () => {
    vi.useFakeTimers();
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/pairing/pin") {
          return {
            pin: "11223344",
            expires_in_secs: 2,
            pair_uri: "tetherly://pair?addrs=10.0.0.2&port=45717&pin=11223344&relay_token=tok_secret",
          };
        }
        return {};
      });
      location.hash = "#tray";
      render(App, { transport: t });
      t.setLinkState("live");
      t.emit({
        id: 1,
        type: "snapshot",
        data: {
          ...snapshot([]),
          pairing: { pin_active: true, pin_expires_in_secs: 2 },
        },
      });
      await vi.advanceTimersByTimeAsync(10);

      await fireEvent.click(screen.getByTestId("tray-pair-toggle"));
      await vi.advanceTimersByTimeAsync(10);
      expect(screen.getByTestId("tray-pair-pin").textContent).toContain("11223344");
      expect(screen.getByTestId("tray-pair-qr")).toBeTruthy();

      await vi.advanceTimersByTimeAsync(2000);
      expect(screen.queryByTestId("tray-pair-pin")).toBeNull();
      expect(screen.queryByTestId("tray-pair-qr")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});
