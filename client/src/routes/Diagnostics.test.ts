import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../App.svelte";
import Diagnostics from "./Diagnostics.svelte";
import { Api } from "../lib/api/client";
import type { InputStatus, Snapshot } from "../lib/api/gen/api";
import { MockTransport } from "../lib/transport/mock";
import type { TauriBridge } from "../lib/transport/tauri";

afterEach(() => {
  location.hash = "";
  (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
});

function baseSnapshot(): Snapshot {
  return {
    system: {
      device_id: "self",
      name: "win-host",
      platform: "windows",
      version: "0.6.17",
      api: 1,
      pid: 1,
      uptime_secs: 60,
      ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
      peers: { live: 0, trusted: 0 },
      caps: [],
      features: [],
      lan_only: false,
    },
    devices: [],
    pairing: { pin_active: false, pin_expires_in_secs: 0 },
    input: { seat: "local", channel_open: true, peer: null, role: "free", cursor_here: true, inject_degraded: true },
  };
}

describe("Diagnostics input injection observability", () => {
  it("fetches /api/v1/input with /api/v1/input/trace, displays degraded WH_MOUSE_LL telemetry, and exports input_status", async () => {
    const statusPayload: InputStatus = {
      channel_open: true,
      seat: "local",
      active_peer: "peer-1",
      applied: 320,
      dropped: 2,
      rx_buttons: 5,
      rx_wheel: 1,
      rx_keys: 12,
      tx_buttons: 0,
      rx_moves_coalesced: 42,
      rx_burst_max: 19,
      rx_apply_last_us: 350,
      rx_apply_max_us: 1400,
      tx_moves_coalesced: 0,
      capture_coalesced: 15,
      inject_degraded: true,
      inject_last_us: 1250,
      inject_max_us: 8400,
      inject_coalesced: 27,
    };

    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/input") return statusPayload;
      if (method === "GET" && path === "/api/v1/input/trace") {
        return { channel_open: true, seat: "local", entries: [] };
      }
      return {};
    });

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    render(Diagnostics, {
      props: {
        api: new Api(t),
        initialTab: "input",
        input: {
          input: { seat: "local", channel_open: true, peer: null, role: "free", cursor_here: true, inject_degraded: true },
          loaded: true,
        },
      },
    });

    expect((await screen.findByTestId("input-inject-mode")).textContent).toContain("降级优化中 (SetCursorPos)");
    expect(screen.getByTestId("input-inject-latency").textContent).toContain("1.25 ms / 8.40 ms");
    expect(screen.getByTestId("input-inject-coalesced").textContent).toContain("27 / 42");
    expect(screen.getByTestId("input-inject-capture").textContent).toContain("15 / 19");
    expect(screen.getByTestId("input-inject-callout").textContent).toContain("WH_MOUSE_LL");

    expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/input")).toBe(true);
    expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/input/trace")).toBe(true);

    await fireEvent.click(screen.getByRole("button", { name: "复制诊断包" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    const exported = JSON.parse(writeText.mock.calls[0][0] as string) as { input_status?: InputStatus };
    expect(exported.input_status).toEqual(statusPayload);
  });

  it("falls back cleanly to rx_apply latency when inject_*_us is 0 and hides callout when healthy", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/input") {
        return {
          channel_open: true,
          seat: "local",
          applied: 10,
          dropped: 0,
          rx_buttons: 0,
          rx_wheel: 0,
          rx_keys: 0,
          tx_buttons: 0,
          rx_moves_coalesced: 4,
          rx_burst_max: 6,
          rx_apply_last_us: 350,
          rx_apply_max_us: 1400,
          tx_moves_coalesced: 0,
          capture_coalesced: 2,
          inject_degraded: false,
          inject_last_us: 0,
          inject_max_us: 0,
          inject_coalesced: 0,
        } satisfies InputStatus;
      }
      if (method === "GET" && path === "/api/v1/input/trace") {
        return { channel_open: true, seat: "local", entries: [] };
      }
      return {};
    });

    render(Diagnostics, {
      props: { api: new Api(t), initialTab: "input" },
    });

    expect((await screen.findByTestId("input-inject-mode")).textContent).toContain("正常 (SendInput)");
    expect(screen.getByTestId("input-inject-latency").textContent).toContain("0.35 ms / 1.40 ms");
    expect(screen.queryByTestId("input-inject-callout")).toBeNull();
  });

  it("opens Diagnostics Input tab from diagnostics?tab=input nav route and refreshes clipboard activity on invalidated topic=clipboard", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: <T>(cmd: string): Promise<T> => {
          if (cmd === "link_state") return Promise.resolve("live" as T);
          if (cmd === "take_pending_nav") return Promise.resolve('{"route":"diagnostics?tab=input"}' as T);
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

    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/input") {
        return {
          channel_open: true,
          seat: "local",
          applied: 1,
          dropped: 0,
          rx_buttons: 0,
          rx_wheel: 0,
          rx_keys: 0,
          tx_buttons: 0,
          rx_moves_coalesced: 0,
          rx_burst_max: 0,
          rx_apply_last_us: 100,
          rx_apply_max_us: 200,
          tx_moves_coalesced: 0,
          capture_coalesced: 0,
          inject_degraded: true,
          inject_last_us: 1500,
          inject_max_us: 2500,
          inject_coalesced: 3,
        };
      }
      if (method === "GET" && path === "/api/v1/input/trace") {
        return { channel_open: true, seat: "local", entries: [] };
      }
      if (method === "GET" && path === "/api/v1/clip/history") {
        return { entries: [] };
      }
      return {};
    });

    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: baseSnapshot() });

    await waitFor(() => expect(screen.getByTestId("input-inject-mode")).toBeTruthy());

    await fireEvent.click(screen.getByRole("button", { name: /动态|消息与动态/ }));
    await fireEvent.click(screen.getByRole("tab", { name: /剪贴板/ }));
    await waitFor(() =>
      expect(t.calls.filter((c) => c.path === "/api/v1/clip/history").length).toBeGreaterThanOrEqual(1),
    );
    const beforeClipCount = t.calls.filter((c) => c.path === "/api/v1/clip/history").length;

    t.emit({ id: 2, type: "invalidated", data: { topic: "clipboard" } });
    await waitFor(
      () =>
        expect(t.calls.filter((c) => c.path === "/api/v1/clip/history").length).toBeGreaterThan(beforeClipCount),
      { timeout: 2000 },
    );
  });

  it("ignores invalid initialTab values and stays on logs tab while still calling onInitialTabConsumed", async () => {
    const onInitialTabConsumed = vi.fn();
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/diagnostics") {
        return { event_seq: 7, legacy_routes: [] };
      }
      if (method === "GET" && path.startsWith("/api/v1/diagnostics/logs")) {
        return { lines: [] };
      }
      if (method === "GET" && path === "/api/v1/doctor") {
        return { status: "ok", pass_count: 1, warn_count: 0, fail_count: 0, checks: [] };
      }
      return {};
    });

    render(Diagnostics, {
      props: {
        api: new Api(t),
        initialTab: 'input"}',
        onInitialTabConsumed,
      },
    });

    await waitFor(() => expect(onInitialTabConsumed).toHaveBeenCalledTimes(1));
    expect(screen.getByRole("tab", { name: /实时日志/ }).getAttribute("aria-selected")).toBe("true");
    expect(screen.queryByTestId("input-inject-mode")).toBeNull();
  });
});
