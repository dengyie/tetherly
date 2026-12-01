// App-level flow tests over the MockTransport seam (ADR-139 §7 e2e layer,
// component tier): script snapshot + events through the same interface the
// daemon drives, then assert on what the real pages rendered. Browser-tier
// Playwright runs land once the remaining pages exist.
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { describe, expect, it } from "vitest";
import App from "../App.svelte";
import { MockTransport } from "../lib/transport/mock";
import type { Device, Snapshot } from "../lib/api/gen/api";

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

const snapshot = (devices: Device[]): Snapshot => ({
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
  input: { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true },
});

function mountApp() {
  const t = new MockTransport();
  render(App, { transport: t });
  return t;
}

describe("app flows over MockTransport", () => {
  it("flow: snapshot renders the overview with real data", async () => {
    const t = mountApp();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });

    await waitFor(() => expect(screen.getByText("DESKTOP")).toBeTruthy());
    expect(screen.getByText(/0\.2\.58/)).toBeTruthy();
    expect(screen.getByText("mac")).toBeTruthy();
    // input seat starts local
    expect(screen.getAllByText("本机").length).toBeGreaterThan(0);
  });

  it("flow: overview seat card follows the physical cursor on the target side (§229)", async () => {
    const t = mountApp();
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "MAC", { platform: "macos" })]) });
    await waitFor(() => expect(screen.getByText("MAC")).toBeTruthy());

    // Target node, controller's cursor at home on the Mac.
    t.emit({
      id: 2,
      type: "input.changed",
      data: { seat: "local", channel_open: false, peer: "d1", role: "target", cursor_here: false },
    });
    await waitFor(() => expect(screen.getAllByText("对端 MAC").length).toBeGreaterThan(0));
    expect(screen.queryByRole("button", { name: "收回" })).toBeNull();

    // Controller node whose cursor crossed to the peer: 收回 is offered.
    t.emit({
      id: 3,
      type: "input.changed",
      data: { seat: "remote", channel_open: true, peer: "d1", role: "controller", cursor_here: false },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "收回" })).toBeTruthy());
    expect(screen.getAllByText("对端 MAC").length).toBeGreaterThan(0);
  });

  it("flow: PIN card generates when inactive and shows when active (§223)", async () => {
    const t = new MockTransport((method, path) => {
      if (path === "/api/v1/pairing/pin/rotate") return { pin: "482913", expires_in_secs: 180 };
      if (method === "GET" && path === "/api/v1/pairing/pin") return { pin: "482913", expires_in_secs: 120 };
      return {};
    });
    render(App, { transport: t });
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });
    await waitFor(() => expect(screen.getByText("DESKTOP")).toBeTruthy());

    // Inactive: no GET (it would 404); the primary action generates, and
    // rotate/revoke have nothing to act on.
    expect((screen.getByRole("button", { name: "轮换" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "撤销" }) as HTMLButtonElement).disabled).toBe(true);
    await fireEvent.click(screen.getByRole("button", { name: "生成 PIN" }));
    await waitFor(() => expect(screen.getByText("482913")).toBeTruthy());
    expect(t.calls.filter((c) => c.path.startsWith("/api/v1/pairing"))).toEqual([
      { method: "POST", path: "/api/v1/pairing/pin/rotate", body: undefined },
    ]);

    // Active (daemon pushed pairing.changed): the same button reads the grant.
    t.emit({ id: 2, type: "pairing.changed", data: { pin_active: true, pin_expires_in_secs: 180 } });
    await waitFor(() => expect(screen.getByRole("button", { name: "显示 PIN" })).toBeTruthy());
    expect((screen.getByRole("button", { name: "撤销" }) as HTMLButtonElement).disabled).toBe(false);
    await fireEvent.click(screen.getByRole("button", { name: "显示 PIN" }));
    await waitFor(() => expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/pairing/pin")).toBe(true));
    expect(screen.getByText("482913")).toBeTruthy();

    // Window closed elsewhere: digits disappear and the card returns to 生成.
    t.emit({ id: 3, type: "pairing.changed", data: { pin_active: false, pin_expires_in_secs: 0 } });
    await waitFor(() => expect(screen.queryByText("482913")).toBeNull());
    expect(screen.getByRole("button", { name: "生成 PIN" })).toBeTruthy();
  });

  it("flow: snapshot triggers REST hydration of the event-fed sections", async () => {
    // Real daemon: the burst is the Snapshot alone, so 设置/布局 would stay on
    // "等待…" forever without the GET fallback (§220).
    const settings = {
      general: { name: "hydrated-node", advertise: true, reconnect: true, loopback_only: false, overlay_enabled: false, tray_owner: "client" },
      transfer: { auto_accept: false },
    };
    const layout = {
      display: { width: 2560, height: 1664, scale_factor: 2 },
      display_auto: true,
      edges: [
        { edge: "left", peer: null },
        { edge: "right", peer: "d1" },
        { edge: "top", peer: null },
        { edge: "bottom", peer: null },
      ],
      config: {},
      policy: { enabled: true, allow_inbound_control: true, auto_link_paired_peers: false },
    };
    const t = new MockTransport((method, path) => {
      if (method !== "GET") return {};
      if (path === "/api/v1/settings") return settings;
      if (path === "/api/v1/layout") return layout;
      if (path === "/api/v1/transfers") return { active_count: 0, terminal_count: 0, transfers: [], stats: {} };
      if (path === "/api/v1/inbox") return { count: 0, total_bytes: 0, files: [] };
      if (path === "/api/v1/activity") return { candidates: [], replies: [], messages: [], handoffs: [] };
      return {};
    });
    render(App, { transport: t });
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });
    await waitFor(() =>
      expect(t.calls.filter((c) => c.method === "GET").map((c) => c.path).sort()).toEqual([
        "/api/v1/activity",
        "/api/v1/inbox",
        "/api/v1/layout",
        "/api/v1/settings",
        "/api/v1/transfers",
      ]),
    );
    await fireEvent.click(screen.getByRole("button", { name: "设置" }));
    await waitFor(() => expect(screen.getByDisplayValue("hydrated-node")).toBeTruthy());
    expect(screen.queryByText("等待设置数据…")).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "布局" }));
    await waitFor(() => expect(screen.getByRole("group", { name: "右侧" }).textContent).toContain("DESKTOP"));
  });

  it("flow: device.updated and device.removed update the live list", async () => {
    const t = mountApp();
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "DESKTOP")]) });
    await waitFor(() => expect(screen.getByText("DESKTOP")).toBeTruthy());
    await waitFor(() => expect(screen.getAllByText("在线设备（1）").length).toBeGreaterThan(0));

    t.emit({ id: 2, type: "device.updated", data: device("d1", "DESKTOP", { online: false }) });
    // Overview only lists online+trusted devices; dropping the link empties it.
    await waitFor(() => expect(screen.getAllByText("在线设备（0）").length).toBeGreaterThan(0));
  });

  it("flow: link drop shows the reconnect banner, resync recovers", async () => {
    const t = mountApp();
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    await waitFor(() => expect(screen.getByText("没有在线设备")).toBeTruthy());

    t.setLinkState("offline");
    await waitFor(() => expect(screen.getByText("连接中断，正在重连")).toBeTruthy());

    t.setLinkState("resyncing");
    await waitFor(() => expect(screen.getByText("重新同步…")).toBeTruthy());

    t.setLinkState("live");
    await waitFor(() => expect(screen.getByText("没有在线设备")).toBeTruthy());
  });

  it("flow: navigating to devices and clicking 连接 calls the api", async () => {
    const t = new MockTransport((method, path) =>
      path === "/api/v1/devices" ? [device("d1", "WIN")] : {},
    );
    render(App, { transport: t });
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "WIN", { online: false })]) });

    const devBtn = screen.getByRole("button", { name: "设备" });
    devBtn.click();
    await waitFor(() => expect(screen.getByText("WIN")).toBeTruthy());

    const connect = screen.getByRole("button", { name: "连接" });
    connect.click();
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/devices/d1/connect", body: {} }),
    );
  });

  it("flow: outbound pairing form on devices page posts to /api/v1/pairing/dial", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/pairing/dial") {
        return { ok: true, addr: "10.144.144.11:45717" };
      }
      return {};
    });
    render(App, { transport: t });
    t.emit({ id: 1, type: "snapshot", data: snapshot([]) });

    await fireEvent.click(screen.getByRole("button", { name: "设备" }));
    const targetInput = await waitFor(() => screen.getByLabelText("对端地址或设备 ID"));
    const pinInput = screen.getByLabelText("配对 PIN 码");
    await fireEvent.input(targetInput, { target: { value: "10.144.144.11" } });
    await fireEvent.input(pinInput, { target: { value: "1234 5678" } });
    await fireEvent.click(screen.getByRole("button", { name: "配对连接" }));

    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/pairing/dial",
        body: { addr: "10.144.144.11:45717", peer: null, pin: "12345678" },
      }),
    );
  });
});
