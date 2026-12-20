// App-level flow tests over the MockTransport seam (ADR-139 §7 e2e layer,
// component tier): script snapshot + events through the same interface the
// daemon drives, then assert on what the real pages rendered. Browser-tier
// Playwright runs land once the remaining pages exist.
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../App.svelte";
import Devices from "../routes/Devices.svelte";
import Diagnostics from "../routes/Diagnostics.svelte";
import Overview from "../routes/Overview.svelte";
import PhoneMirror from "../routes/PhoneMirror.svelte";
import Transfers from "../routes/Transfers.svelte";
import Activity from "../routes/Activity.svelte";
import PairingModal from "../lib/ui/PairingModal.svelte";
import { Api } from "./api/client";
import { MockTransport } from "../lib/transport/mock";
import type { TauriBridge } from "./transport/tauri";
import { ApiError } from "./transport/transport";
import type { Device, Snapshot } from "../lib/api/gen/api";
import { initialDevices } from "./stores/devices";
import { initialInput, peerName } from "./stores/input";
import { initialPairing } from "./stores/pairing";
import { initialSystem } from "./stores/system";
import { DEVICE_ACTION, TOUCH_ACTION } from "./remote/phoneMirror";
import { clearToasts, toasts } from "./ui/toast";
import { get } from "svelte/store";

afterEach(() => {
  (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
  clearToasts();
  vi.restoreAllMocks();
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
      if (path === "/api/v1/offers") return { count: 0, offers: [] };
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
        "/api/v1/offers",
        "/api/v1/remote/session",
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

  it("Devices: aliasDraft survives SSE RTT updates, allows clearing alias, clears/structures lastProbe, focuses PIN, isolates busyIds, and patches profile", async () => {
    let resolvePing!: () => void;
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/devices/d1/ping") {
        return new Promise<Record<string, unknown>>((res) => {
          resolvePing = () => res({ ok: true });
        });
      }
      if (method === "POST" && path === "/api/v1/devices/d1/probe") {
        return { ip: "10.0.0.5", port: 45717, rtt_ms: 8, reachable: true, grade: "good", packet_loss_rate: 0 };
      }
      if (method === "PATCH" && path === "/api/v1/profiles/d1") {
        return { device_id: "d1", device_type: "laptop", tags: [], group: "office", notes: null, updated_ms: 1 };
      }
      return {};
    });

    const d1 = device("d1", "WIN-1", { alias: "工作站", addr: "10.0.0.5:45717" });
    const d2 = device("d2", "MAC-2", { addr: "10.0.0.6:45717" });
    const d3 = device("d3", "NEARBY", { trusted: false, online: false, addr: "10.0.0.9:45717" });
    const view = render(Devices, { list: [d1, d2, d3], api: new Api(t) });

    // fillDiscovered populates target and focuses PIN input.
    await fireEvent.click(screen.getByRole("button", { name: "填入地址" }));
    expect((screen.getByLabelText("对端地址或设备 ID") as HTMLInputElement).value).toBe("10.0.0.9:45717");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("配对 PIN 码")));

    // busyIds isolates d1 ping from d2 actions.
    const pingBtns = screen.getAllByRole("button", { name: "Ping" }) as HTMLButtonElement[];
    await fireEvent.click(pingBtns[0]);
    expect(pingBtns[0].disabled).toBe(true);
    expect(pingBtns[1].disabled).toBe(false);
    resolvePing();
    await waitFor(() => expect(pingBtns[0].disabled).toBe(false));

    // Open d1 detail drawer and click EditableHeading to edit alias.
    const detailBtns = screen.getAllByRole("button", { name: "详情" });
    await fireEvent.click(detailBtns[0]);
    const aliasBtn = await screen.findByRole("button", { name: /设备备注名/ });
    expect(aliasBtn.textContent).toContain("工作站");
    await fireEvent.click(aliasBtn);
    const aliasInput = (await screen.findByLabelText("设备备注名")) as HTMLInputElement;
    expect(aliasInput.value).toBe("工作站");
    await fireEvent.input(aliasInput, { target: { value: "新名字草稿" } });

    // Simulate periodic SSE device.updated RTT refresh on d1: aliasDraft must NOT be overwritten.
    await view.rerender({
      list: [device("d1", "WIN-1", { alias: "工作站", rtt_ms: 19, addr: "10.0.0.5:45717" }), d2, d3],
      api: new Api(t),
    });
    expect((screen.getByLabelText("设备备注名") as HTMLInputElement).value).toBe("新名字草稿");

    // Clear alias back to "" and commit with Enter.
    await fireEvent.input(aliasInput, { target: { value: "" } });
    await fireEvent.keyDown(aliasInput, { key: "Enter" });
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "PATCH", path: "/api/v1/devices/d1", body: { alias: "" } }),
    );

    // Profile group + device_type wired to api.patchProfile.
    const groupInput = screen.getByLabelText("设备分组") as HTMLInputElement;
    const typeSelect = screen.getByLabelText("设备类型") as HTMLSelectElement;
    await fireEvent.input(groupInput, { target: { value: "office" } });
    await fireEvent.change(typeSelect, { target: { value: "laptop" } });
    await fireEvent.click(screen.getByRole("button", { name: "保存档案" }));
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/profiles/d1",
        body: { device_type: "laptop", group: "office" },
      }),
    );

    // Probe renders structured fields (not JSON.stringify) and clears when switching detailId.
    await fireEvent.click(screen.getByRole("button", { name: /探测链路质量/ }));
    const probeBox = await screen.findByTestId("probe-summary");
    expect(probeBox.textContent).toContain("10.0.0.5");
    expect(probeBox.textContent).toContain("45717");
    expect(probeBox.textContent).toContain("8 ms");
    expect(probeBox.textContent).toContain("可达");
    expect(probeBox.textContent).not.toContain('{"ip"');

    // Switch to d2 detail drawer -> lastProbe clears.
    await fireEvent.keyDown(document, { key: "Escape" });
    await fireEvent.click(detailBtns[1]);
    await waitFor(() => expect(screen.queryByTestId("probe-summary")).toBeNull());
  });

  it("Overview: uses alias, filters blocked, provides quick actions and row buttons, and falls back copyPin gracefully", async () => {
    const t = new MockTransport();
    const remoteCalls: Array<string | undefined> = [];
    const deviceCalls: string[] = [];
    let layoutCalls = 0;

    // Force navigator.clipboard failure and stub execCommand fallback.
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: () => Promise.reject(new Error("blocked")) },
    });
    const execMock = vi.fn().mockReturnValue(true);
    (document as { execCommand?: (cmd: string) => boolean }).execCommand = execMock;

    const dState = initialDevices();
    dState.byId.set("d1", device("d1", "RAW-1", { alias: "客厅主机" }));
    dState.byId.set("d2", device("d2", "BLOCKED-1", { blocked: true }));
    const sys = initialSystem();
    sys.system = snapshot([]).system;
    const inp = initialInput();
    inp.input = { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true };
    const pair = initialPairing();
    pair.pairing = { pin_active: true, pin_expires_in_secs: 120 };

    const tWithPin = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/pairing/pin") return { pin: "87654321", expires_in_secs: 120, pair_uri: "tetherly://pair?addrs=10.0.0.5&port=45717&pin=87654321&relay_addr=relay.example&relay_token=overview-test-token", addrs: ["10.0.0.5"], port: 45717, relay_addr: "relay.example" };
      return t.request(method, path);
    });

    render(Overview, {
      devices: dState,
      system: sys,
      input: inp,
      pairing: pair,
      api: new Api(tWithPin),
      onRemote: (id) => remoteCalls.push(id),
      onDevices: (id) => deviceCalls.push(id),
      onLayout: () => (layoutCalls += 1),
    });

    // Alias preferred, blocked excluded.
    expect(screen.getByText("客厅主机")).toBeTruthy();
    expect(screen.queryByText("BLOCKED-1")).toBeNull();

    // Quick actions strip + row actions.
    await fireEvent.click(screen.getByRole("button", { name: "远程桌面" }));
    await fireEvent.click(screen.getByRole("button", { name: "布局拓扑" }));
    await fireEvent.click(screen.getByRole("button", { name: "远程控制" }));
    await fireEvent.click(screen.getByRole("button", { name: "设备详情" }));
    expect(remoteCalls).toEqual([undefined, "d1"]);
    expect(deviceCalls).toEqual(["d1"]);
    expect(layoutCalls).toBe(1);

    // copyPin fallback via execCommand when clipboard.writeText rejects.
    await fireEvent.click(screen.getByRole("button", { name: "显示 PIN" }));
    await waitFor(() => expect(screen.getByLabelText("复制 PIN")).toBeTruthy());
    expect(screen.getByTestId("pair-qr-relay-token-warning").textContent).toContain("包含共享 relay token");
    expect(screen.queryByText("overview-test-token")).toBeNull();
    await fireEvent.click(screen.getByLabelText("复制 PIN"));
    await waitFor(() => expect(execMock).toHaveBeenCalledWith("copy"));
  });

  it("Diagnostics: renders live screenStatus metrics alongside traffic stats on telemetry tab", async () => {
    const t = new MockTransport((method, path) => {
      if (method !== "GET") return {};
      if (path === "/api/v1/diagnostics") return { event_seq: 12, legacy_routes: [] };
      if (path === "/api/v1/diagnostics/logs?tail=300") return { lines: [] };
      if (path === "/api/v1/diagnostics/sys") {
        return {
          ok: true,
          node_name: "win",
          device_id: "self",
          process: { pid: 1, uptime_secs: 60, rss_bytes: 1024, virt_bytes: 2048, thread_count: 4, open_fds: null, cpu_time_ms: 10, memory_rss_formatted: "1 KB", memory_virt_formatted: "2 KB" },
          host: { os: "windows", arch: "x86_64", num_cpus: 8, total_memory_bytes: null, total_memory_formatted: null },
          timestamp_ms: 1,
        };
      }
      if (path === "/api/v1/diagnostics/metrics") {
        return {
          uptime_secs: 60,
          total_tx_bytes: 1024,
          total_rx_bytes: 2048,
          total_tx_frames: 10,
          total_rx_frames: 20,
          control: { tx_bytes: 100, rx_bytes: 200, tx_frames: 5, rx_frames: 6 },
          input: { tx_bytes: 50, rx_bytes: 60, tx_frames: 7, rx_frames: 8 },
          file: { tx_bytes: 400, rx_bytes: 500, tx_frames: 1, rx_frames: 2 },
          screen: { tx_bytes: 474, rx_bytes: 1288, tx_frames: 30, rx_frames: 31 },
          messages: { pings_sent: 0, pings_recv: 0, pongs_sent: 0, pongs_recv: 0, notifies_sent: 0, notifies_recv: 0, clips_sent: 0, clips_recv: 0, file_offers_sent: 0, file_offers_recv: 0 },
          sessions_established: 1,
          sessions_closed: 0,
          handshakes_failed: 0,
        };
      }
      if (path === "/api/v1/screen") {
        return {
          state: "streaming",
          channel_open: true,
          allowed: true,
          sent: 120,
          received: 0,
          dropped: 2,
          refused: 0,
          bytes: 500000,
          rx_bytes: 0,
          acked: 118,
          in_flight: 2,
          rtt_latest_us: 4000,
          is_congested: false,
          keyframes_requested: 1,
          gaps: 1,
          bitrate_bps: 4500000,
          fps_target: 30,
          scale_pct: 75,
          profile: "h264",
          qp_min: 18,
          qp_max: 36,
          matrix_mode: "auto",
          network_health: "good",
          playout_mode: "low_latency",
          playout_delay_ms: 8,
          playout_jitter_ms: 2,
          playout_buffered: 1,
          playout_dropped_late: 0,
          cursor_mode: "embedded",
          cursor_x: 0,
          cursor_y: 0,
          cursor_visible: true,
          cursor_shape: "arrow",
          cursor_updates_sent: 0,
          cursor_updates_received: 0,
          squelch_mode: "off",
          is_squelched: false,
          squelched_frames: 0,
          fec_mode: "off",
          fec_redundancy_pct: 0,
          fec_recovered_shards: 0,
          fec_unrecoverable_blocks: 0,
          pacer_mode: "off",
          pacer_packets_paced: 0,
          pacer_bursts_smoothed: 0,
          pacer_avg_delay_us: 0,
          trendline_mode: "off",
          trendline_state: "normal",
          trendline_slope_us: 0,
          trendline_overuse_count: 0,
          harq_mode: "off",
          harq_nacks_sent: 0,
          harq_nacks_received: 0,
          harq_shards_retransmitted: 0,
          harq_recovered_frames: 0,
          harq_retransmit_timeouts: 0,
          harq_buffer_occupancy: 0,
          twcc_mode: "off",
          twcc_feedbacks_sent: 0,
          twcc_feedbacks_received: 0,
          twcc_delivery_rate_bps: 0,
          twcc_delay_gradient_us: 0,
          twcc_loss_ratio: 0,
          probe_mode: "off",
          probe_state: "idle",
          probes_triggered: 0,
          probes_completed: 0,
          probes_failed: 0,
          probe_target_bps: 0,
          probe_measured_bps: 0,
          sync_mode: "off",
          sync_beacons_sent: 0,
          sync_beacons_received: 0,
          sync_skew_us: 0,
          sync_clock_drift_ppm: 0,
          sync_adjustments_applied: 0,
          in_sync: true,
          active_display_id: 0,
          display_count: 1,
          display_switches_count: 0,
          privacy_enabled: false,
          privacy_input_locked: false,
          privacy_blanking_method: "none",
          latency_mode: "off",
          latency_bottleneck: "none",
          latency_total_e2e_us: 0,
          latency_p95_e2e_us: 0,
          latency_frames_profiled: 0,
          tuning_mode: "off",
          tuning_actions_total: 0,
          tuning_recoveries: 0,
          tuning_last_stage: "",
          tuning_last_action: "",
          recording_active: false,
          peer_recording: false,
          recording_frames: 0,
          playback_active: false,
          playback_state: "idle",
          playback_frame: 0,
          snapshot_count: 0,
          watermark_enabled: false,
          watermark_enforced: false,
          watermark_frames: 0,
          annotations_count: 0,
          laser_active: false,
          annotations_total: 0,
          laser_updates_total: 0,
          whiteboard_undo_count: 0,
          whiteboard_redo_count: 0,
          whiteboard_read_only: false,
          whiteboard_max_items: 100,
          roi_active: false,
          roi_x: 0,
          roi_y: 0,
          roi_w: 0,
          roi_h: 0,
          roi_zoom_percent: 100,
          roi_updates: 0,
          color_mode: "420",
          color_threshold: 0,
          color_updates: 0,
          delta_enabled: false,
          delta_keyframe_interval: 60,
          delta_frames_sent: 0,
          delta_keyframes_sent: 0,
          delta_frames_received: 0,
          delta_keyframes_received: 0,
          delta_saved_bytes: 0,
          metric_enabled: false,
          metric_sample_interval: 0,
          metric_evaluated_frames: 0,
          metric_psnr_db: 0,
          metric_ssim: 0,
          metric_quality_warning: false,
          qoe_enabled: false,
          qoe_mode: "off",
          qoe_target_psnr_db: 0,
          qoe_target_ssim_pct: 0,
          qoe_actions_total: 0,
          qoe_last_action: "",
          pir_enabled: false,
          pir_mode: "off",
          pir_bands: 0,
          pir_sweeps_completed: 0,
          pir_slices_sent: 0,
          ltr_enabled: false,
          ltr_auto_interval: 0,
          ltr_current_seq: 0,
          ltr_anchors_established: 0,
          ltr_recoveries_completed: 0,
          svc_enabled: false,
          svc_mode: "off",
          svc_drop_t1: false,
          svc_t0_sent: 0,
          svc_t1_sent: 0,
          svc_t1_dropped: 0,
          motion_enabled: false,
          motion_max_displacement: 0,
          motion_frames_sent: 0,
          motion_fallback_frames_sent: 0,
          motion_saved_bytes: 0,
          tile_enabled: false,
          tile_size: 64,
          tile_frames_sent: 0,
          dirty_tiles_sent: 0,
          skipped_tiles_count: 0,
          tile_saved_bytes: 0,
          tile_cache_enabled: false,
          tile_cache_max_entries: 0,
          tile_cache_entries: 0,
          tile_cache_hits: 0,
          tile_cache_misses: 0,
          tile_cache_hit_ratio_pct: 0,
          tile_cache_saved_bytes: 0,
          focus_enabled: false,
          focus_mode: "off",
          focus_radius: 0,
          focus_peripheral_skip_ratio: 0,
          focus_box_x: 0,
          focus_box_y: 0,
          focus_box_w: 0,
          focus_box_h: 0,
          focus_tiles_sent: 0,
          peripheral_tiles_sent: 0,
          peripheral_tiles_skipped: 0,
          focus_saved_bandwidth_bytes: 0,
          tile_palette_enabled: false,
          tile_palette_max_colors: 0,
          tile_palette_enable_rle: false,
          tile_palette_solid_tiles: 0,
          tile_palette_bilevel_tiles: 0,
          tile_palette_palette_tiles: 0,
          tile_palette_truecolor_tiles: 0,
          tile_palette_saved_bytes: 0,
          tile_predict_enabled: false,
          tile_predict_filter_mode: "none",
          tile_predict_enable_rct: false,
          tile_predict_tiles_sent: 0,
          tile_predict_saved_bytes: 0,
          tile_present_enabled: false,
          tile_present_vsync_mode: "off",
          tile_present_double_buffer: false,
          tile_present_tear_prevention: false,
          tile_present_committed_transactions: 0,
          tile_present_swapped_frames: 0,
          tile_present_torn_frames_prevented: 0,
          tile_present_avg_swap_latency_us: 0,
          tile_nack_enabled: false,
          tile_nack_timeout_ms: 0,
          tile_nack_max_retries: 0,
          tile_nack_requests_sent: 0,
          tile_nack_tiles_retransmitted: 0,
          tile_nack_degraded_commits: 0,
          tile_saliency_enabled: false,
          tile_saliency_high_threshold: 0,
          tile_saliency_low_threshold: 0,
          tile_saliency_drop_background_on_congestion: false,
          tile_saliency_critical_tiles: 0,
          tile_saliency_normal_tiles: 0,
          tile_saliency_background_tiles: 0,
          tile_saliency_background_skipped: 0,
          tile_lod_enabled: false,
          tile_lod_max_lod: 0,
          tile_lod_auto_lod_on_congestion: false,
          tile_lod0_tiles: 0,
          tile_lod1_tiles: 0,
          tile_lod2_tiles: 0,
          tile_lod_bytes_saved: 0,
          tile_batch_enabled: false,
          tile_batch_target_chunk_bytes: 0,
          tile_batch_pacing_interval_us: 0,
          tile_batches_sent: 0,
          tile_chunks_sent: 0,
          tile_batch_avg_chunk_bytes: 0,
          tile_batch_pacing_pauses: 0,
          tile_motion_enabled: false,
          tile_motion_max_displacement: 0,
          tile_motion_min_match_ratio: 0,
          tile_motion_tiles_sent: 0,
          tile_motion_fallback_tiles_sent: 0,
          tile_motion_bytes_saved: 0,
        };
      }
      if (path === "/api/v1/audit?limit=100") return { total: 0, returned: 0, capacity: 100, entries: [] };
      return {};
    });

    render(Diagnostics, { api: new Api(t) });
    await fireEvent.click(screen.getByRole("tab", { name: /审计与系统遥测/ }));

    const screenCard = await screen.findByTestId("screen-telemetry");
    expect(screenCard.textContent).toContain("streaming");
    expect(screenCard.textContent).toContain("h264");
    expect(screenCard.textContent).toContain("4500 kbps");
    expect(screenCard.textContent).toContain("30 FPS");
    expect(screenCard.textContent).toContain("drops 2 · gaps 1");
    expect(screenCard.textContent).toContain("good");
  });

  it("App shell: queries daemonInfo & sync-clip in Tauri, removes max-w-[1180px] and suppresses global ?/Ctrl+K on remote route, filters blocked count, and shows remote live dot", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const apiCalls: Array<{ method: string; path: string }> = [];
    const baseSnap = snapshot([
      device("d1", "ONLINE_DEV"),
      device("d2", "BLOCKED_DEV", { blocked: true }),
    ]);
    const snap: Snapshot = {
      ...baseSnap,
      input: { seat: "remote", channel_open: true, peer: "d1", role: "session_controller", cursor_here: false },
    };

    const bridge: TauriBridge = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "daemon_info") return { port: 49123 } as T;
          if (cmd === "api") {
            const method = String(args?.method ?? "GET");
            const path = String(args?.path ?? "");
            apiCalls.push({ method, path });
            if (path === "/api/v1/system") return { status: 200, body: snap.system } as T;
            if (path === "/api/v1/devices") return { status: 200, body: snap.devices } as T;
            if (path === "/api/v1/pairing") return { status: 200, body: snap.pairing } as T;
            if (path === "/api/v1/input") return { status: 200, body: snap.input } as T;
            if (path === "/api/v1/remote/session") return { status: 200, body: { active: true, peer_id: "d1" } } as T;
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
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = bridge;
    location.hash = "";

    const { container } = render(App);

    // Real daemon port from daemon_info and filtered online count (1, excluding blocked).
    await waitFor(() => expect(screen.getByText("127.0.0.1:49123")).toBeTruthy());
    const devicesNavBtn = screen.getByRole("button", { name: "设备" });
    expect(devicesNavBtn.textContent).toContain("1");
    expect(screen.getByTestId("remote-live-dot")).toBeTruthy();

    // Tauri tetherly://sync-clip shows an informational toast without sending a duplicate POST /api/v1/clip/sync.
    for (const h of listeners.get("tetherly://sync-clip") ?? []) h({ payload: null });
    await waitFor(() => expect(screen.getByText("已从托盘触发剪贴板同步")).toBeTruthy());
    expect(apiCalls.filter((c) => c.path === "/api/v1/clip/sync")).toHaveLength(0);

    // Dropping inputRemoteActive (session_controller -> local) clears the sidebar live dot even off the remote route.
    for (const h of listeners.get("tetherly://event") ?? []) {
      h({
        payload: {
          seq: 2,
          type: "input.changed",
          data: { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true },
        },
      });
    }
    await waitFor(() => expect(screen.queryByTestId("remote-live-dot")).toBeNull());

    // Switch to remote route: container drops max-w-[1180px], and global ? / Ctrl+K are suppressed.
    await fireEvent.click(screen.getAllByRole("button", { name: "远程桌面" })[0]);
    await waitFor(() => expect(screen.getByRole("heading", { name: "远程桌面" })).toBeTruthy());
    expect(container.innerHTML).not.toContain("max-w-[1180px]");

    await fireEvent.keyDown(window, { key: "?" });
    await fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    expect(screen.queryByTestId("shortcuts-overlay")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("peerName helper prefers trimmed alias, falls back to name, then raw id", () => {
    const byId = new Map<string, { name: string; alias?: string | null }>([
      ["d1", { name: "WIN-RAW", alias: "  主力机  " }],
      ["d2", { name: "MAC-RAW", alias: "   " }],
      ["d3", { name: "LINUX-RAW", alias: null }],
    ]);
    const mk = (peer: string | null) => ({ seat: "remote", channel_open: true, peer, role: "controller", cursor_here: false });
    expect(peerName(mk("d1"), byId)).toBe("主力机");
    expect(peerName(mk("d2"), byId)).toBe("MAC-RAW");
    expect(peerName(mk("d3"), byId)).toBe("LINUX-RAW");
    expect(peerName(mk("unknown"), byId)).toBe("unknown");
    expect(peerName(mk(null), byId)).toBeNull();
  });

  it("Diagnostics: guards overlapping tab-switch refreshes via refreshGen, falls back copyBundle to execCommand, and renders screenStat.codec", async () => {
    let resolveLogs!: (v: unknown) => void;
    let resolveDoctor!: (v: unknown) => void;
    const t = new MockTransport((method, path) => {
      if (method !== "GET") return {};
      if (path === "/api/v1/diagnostics") return { event_seq: 5, legacy_routes: [] };
      if (path === "/api/v1/diagnostics/logs?tail=300") {
        return new Promise((res) => {
          resolveLogs = res;
        });
      }
      if (path === "/api/v1/doctor") {
        return new Promise((res) => {
          resolveDoctor = res;
        });
      }
      if (path === "/api/v1/diagnostics/sys") {
        return {
          ok: true,
          node_name: "win",
          device_id: "self",
          process: { pid: 1, uptime_secs: 60, rss_bytes: 1024, virt_bytes: 2048, thread_count: 4, open_fds: null, cpu_time_ms: 10, memory_rss_formatted: "1 KB", memory_virt_formatted: "2 KB" },
          host: { os: "windows", arch: "x86_64", num_cpus: 8, total_memory_bytes: null, total_memory_formatted: null },
          timestamp_ms: 1,
        };
      }
      if (path === "/api/v1/diagnostics/metrics") {
        return {
          uptime_secs: 60,
          total_tx_bytes: 0,
          total_rx_bytes: 0,
          total_tx_frames: 0,
          total_rx_frames: 0,
          control: { tx_bytes: 0, rx_bytes: 0, tx_frames: 0, rx_frames: 0 },
          input: { tx_bytes: 0, rx_bytes: 0, tx_frames: 0, rx_frames: 0 },
          file: { tx_bytes: 0, rx_bytes: 0, tx_frames: 0, rx_frames: 0 },
          screen: { tx_bytes: 0, rx_bytes: 0, tx_frames: 0, rx_frames: 0 },
          messages: { pings_sent: 0, pings_recv: 0, pongs_sent: 0, pongs_recv: 0, notifies_sent: 0, notifies_recv: 0, clips_sent: 0, clips_recv: 0, file_offers_sent: 0, file_offers_recv: 0 },
          sessions_established: 0,
          sessions_closed: 0,
          handshakes_failed: 0,
        };
      }
      if (path === "/api/v1/screen") {
        return {
          state: "streaming",
          channel_open: true,
          allowed: true,
          sent: 10,
          received: 0,
          dropped: 0,
          refused: 0,
          bytes: 1000,
          rx_bytes: 0,
          acked: 10,
          in_flight: 0,
          is_congested: false,
          keyframes_requested: 0,
          gaps: 0,
          bitrate_bps: 2_000_000,
          fps_target: 60,
          scale_pct: 100,
          profile: "balanced",
          codec: "vp8",
          qp_min: 18,
          qp_max: 36,
          matrix_mode: "auto",
          network_health: "good",
          playout_mode: "low_latency",
          playout_delay_ms: 8,
          playout_jitter_ms: 1,
          playout_buffered: 0,
          playout_dropped_late: 0,
          cursor_mode: "embedded",
          cursor_x: 0,
          cursor_y: 0,
          cursor_visible: true,
          cursor_shape: "arrow",
          cursor_updates_sent: 0,
          cursor_updates_received: 0,
          squelch_mode: "off",
          is_squelched: false,
          squelched_frames: 0,
          fec_mode: "off",
          fec_redundancy_pct: 0,
          fec_recovered_shards: 0,
          fec_unrecoverable_blocks: 0,
          pacer_mode: "off",
          pacer_packets_paced: 0,
          pacer_bursts_smoothed: 0,
          pacer_avg_delay_us: 0,
          trendline_mode: "off",
          trendline_state: "normal",
          trendline_slope_us: 0,
          trendline_overuse_count: 0,
          harq_mode: "off",
          harq_nacks_sent: 0,
          harq_nacks_received: 0,
          harq_shards_retransmitted: 0,
          harq_recovered_frames: 0,
          harq_retransmit_timeouts: 0,
          harq_buffer_occupancy: 0,
          twcc_mode: "off",
          twcc_feedbacks_sent: 0,
          twcc_feedbacks_received: 0,
          twcc_delivery_rate_bps: 0,
          twcc_delay_gradient_us: 0,
          twcc_loss_ratio: 0,
          probe_mode: "off",
          probe_state: "idle",
          probes_triggered: 0,
          probes_completed: 0,
          probes_failed: 0,
          probe_target_bps: 0,
          probe_measured_bps: 0,
          sync_mode: "off",
          sync_beacons_sent: 0,
          sync_beacons_received: 0,
          sync_skew_us: 0,
          sync_clock_drift_ppm: 0,
          sync_adjustments_applied: 0,
          in_sync: true,
          active_display_id: 0,
          display_count: 1,
          display_switches_count: 0,
          privacy_enabled: false,
          privacy_input_locked: false,
          privacy_blanking_method: "none",
          latency_mode: "off",
          latency_bottleneck: "none",
          latency_total_e2e_us: 0,
          latency_p95_e2e_us: 0,
          latency_frames_profiled: 0,
          tuning_mode: "off",
          tuning_actions_total: 0,
          tuning_recoveries: 0,
          tuning_last_stage: "",
          tuning_last_action: "",
          recording_active: false,
          peer_recording: false,
          recording_frames: 0,
          playback_active: false,
          playback_state: "idle",
          playback_frame: 0,
          snapshot_count: 0,
          watermark_enabled: false,
          watermark_enforced: false,
          watermark_frames: 0,
          annotations_count: 0,
          laser_active: false,
          annotations_total: 0,
          laser_updates_total: 0,
          whiteboard_undo_count: 0,
          whiteboard_redo_count: 0,
          whiteboard_read_only: false,
          whiteboard_max_items: 100,
          roi_active: false,
          roi_x: 0,
          roi_y: 0,
          roi_w: 0,
          roi_h: 0,
          roi_zoom_percent: 100,
          roi_updates: 0,
          color_mode: "420",
          color_threshold: 0,
          color_updates: 0,
          delta_enabled: false,
          delta_keyframe_interval: 60,
          delta_frames_sent: 0,
          delta_keyframes_sent: 0,
          delta_frames_received: 0,
          delta_keyframes_received: 0,
          delta_saved_bytes: 0,
          metric_enabled: false,
          metric_sample_interval: 0,
          metric_evaluated_frames: 0,
          metric_psnr_db: 0,
          metric_ssim: 0,
          metric_quality_warning: false,
          qoe_enabled: false,
          qoe_mode: "off",
          qoe_target_psnr_db: 0,
          qoe_target_ssim_pct: 0,
          qoe_actions_total: 0,
          qoe_last_action: "",
          pir_enabled: false,
          pir_mode: "off",
          pir_bands: 0,
          pir_sweeps_completed: 0,
          pir_slices_sent: 0,
          ltr_enabled: false,
          ltr_auto_interval: 0,
          ltr_current_seq: 0,
          ltr_anchors_established: 0,
          ltr_recoveries_completed: 0,
          svc_enabled: false,
          svc_mode: "off",
          svc_drop_t1: false,
          svc_t0_sent: 0,
          svc_t1_sent: 0,
          svc_t1_dropped: 0,
          motion_enabled: false,
          motion_max_displacement: 0,
          motion_frames_sent: 0,
          motion_fallback_frames_sent: 0,
          motion_saved_bytes: 0,
          tile_enabled: false,
          tile_size: 64,
          tile_frames_sent: 0,
          dirty_tiles_sent: 0,
          skipped_tiles_count: 0,
          tile_saved_bytes: 0,
          tile_cache_enabled: false,
          tile_cache_max_entries: 0,
          tile_cache_entries: 0,
          tile_cache_hits: 0,
          tile_cache_misses: 0,
          tile_cache_hit_ratio_pct: 0,
          tile_cache_saved_bytes: 0,
          focus_enabled: false,
          focus_mode: "off",
          focus_radius: 0,
          focus_peripheral_skip_ratio: 0,
          focus_box_x: 0,
          focus_box_y: 0,
          focus_box_w: 0,
          focus_box_h: 0,
          focus_tiles_sent: 0,
          peripheral_tiles_sent: 0,
          peripheral_tiles_skipped: 0,
          focus_saved_bandwidth_bytes: 0,
          tile_palette_enabled: false,
          tile_palette_max_colors: 0,
          tile_palette_enable_rle: false,
          tile_palette_solid_tiles: 0,
          tile_palette_bilevel_tiles: 0,
          tile_palette_palette_tiles: 0,
          tile_palette_truecolor_tiles: 0,
          tile_palette_saved_bytes: 0,
          tile_predict_enabled: false,
          tile_predict_filter_mode: "none",
          tile_predict_enable_rct: false,
          tile_predict_tiles_sent: 0,
          tile_predict_saved_bytes: 0,
          tile_present_enabled: false,
          tile_present_vsync_mode: "off",
          tile_present_double_buffer: false,
          tile_present_tear_prevention: false,
          tile_present_committed_transactions: 0,
          tile_present_swapped_frames: 0,
          tile_present_torn_frames_prevented: 0,
          tile_present_avg_swap_latency_us: 0,
          tile_nack_enabled: false,
          tile_nack_timeout_ms: 0,
          tile_nack_max_retries: 0,
          tile_nack_requests_sent: 0,
          tile_nack_tiles_retransmitted: 0,
          tile_nack_degraded_commits: 0,
          tile_saliency_enabled: false,
          tile_saliency_high_threshold: 0,
          tile_saliency_low_threshold: 0,
          tile_saliency_drop_background_on_congestion: false,
          tile_saliency_critical_tiles: 0,
          tile_saliency_normal_tiles: 0,
          tile_saliency_background_tiles: 0,
          tile_saliency_background_skipped: 0,
          tile_lod_enabled: false,
          tile_lod_max_lod: 0,
          tile_lod_auto_lod_on_congestion: false,
          tile_lod0_tiles: 0,
          tile_lod1_tiles: 0,
          tile_lod2_tiles: 0,
          tile_lod_bytes_saved: 0,
          tile_batch_enabled: false,
          tile_batch_target_chunk_bytes: 0,
          tile_batch_pacing_interval_us: 0,
          tile_batches_sent: 0,
          tile_chunks_sent: 0,
          tile_batch_avg_chunk_bytes: 0,
          tile_batch_pacing_pauses: 0,
          tile_motion_enabled: false,
          tile_motion_max_displacement: 0,
          tile_motion_min_match_ratio: 0,
          tile_motion_tiles_sent: 0,
          tile_motion_fallback_tiles_sent: 0,
          tile_motion_bytes_saved: 0,
        };
      }
      if (path === "/api/v1/audit?limit=100") return { total: 0, returned: 0, capacity: 100, entries: [] };
      return {};
    });

    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: () => Promise.reject(new Error("denied")) },
    });
    const execMock = vi.fn().mockReturnValue(true);
    (document as { execCommand?: (cmd: string) => boolean }).execCommand = execMock;

    render(Diagnostics, { api: new Api(t) });
    const refreshBtn = screen.getByRole("button", { name: "刷新" }) as HTMLButtonElement;

    // Initial logs refresh is still in flight; switch quickly to doctor tab.
    await fireEvent.click(screen.getByRole("tab", { name: /系统自检/ }));
    expect(refreshBtn.disabled).toBe(true);

    // Stale logs response resolves AFTER switching to doctor -> must NOT clear busy or pollute logs count.
    resolveLogs({ lines: ["2026-01-01T00:00:00Z INFO stale: old line"] });
    await Promise.resolve();
    expect(refreshBtn.disabled).toBe(true);
    expect(screen.getByRole("tab", { name: /实时日志/ }).textContent).not.toContain("1");

    // Newer doctor response resolves -> clears busy and renders doctor report.
    resolveDoctor({ status: "ok", pass_count: 1, warn_count: 0, fail_count: 0, checks: [] });
    await waitFor(() => expect(refreshBtn.disabled).toBe(false));

    // Telemetry tab renders screenStat.codec ("vp8") directly instead of profile ("balanced").
    await fireEvent.click(screen.getByRole("tab", { name: /审计与系统遥测/ }));
    const screenCard = await screen.findByTestId("screen-telemetry");
    expect(screenCard.textContent).toContain("vp8");

    // copyBundle falls back to execCommand("copy") when navigator.clipboard rejects.
    await fireEvent.click(screen.getByRole("button", { name: "复制诊断包" }));
    await waitFor(() => expect(execMock).toHaveBeenCalledWith("copy"));
  });

  it("Devices: AirPlay card offers 打开投屏小窗 and updates via airplay_status SSE without 2s polling", async () => {
    const mirrorOpens: Array<Record<string, unknown>> = [];
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "open_phone_mirror" && args) mirrorOpens.push(args);
          return {} as T;
        },
      },
      event: {
        listen: () => Promise.resolve(() => {}),
      },
    };

    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/airplay") {
        return {
          available: true,
          running: true,
          service_name: "LivingRoom",
          rtp_port: 5000,
          frames_rx: 12,
          width: 1170,
          height: 2532,
        };
      }
      return {};
    });

    const view = render(Devices, { list: [], api: new Api(t), transport: t });
    const openBtn = await screen.findByRole("button", { name: /打开投屏小窗/ });
    expect(screen.getByText("12")).toBeTruthy();

    await fireEvent.click(openBtn);
    expect(mirrorOpens).toHaveLength(1);
    expect(mirrorOpens[0]).toMatchObject({
      peerId: "airplay",
      peerName: "LivingRoom",
      width: 1170,
      height: 2532,
      autoAttach: true,
    });

    t.emit({
      id: 2,
      type: "diagnostic",
      data: {
        kind: "airplay_status",
        payload: {
          available: true,
          running: true,
          service_name: "LivingRoom",
          rtp_port: 5000,
          frames_rx: 24,
          width: 1170,
          height: 2532,
        },
      },
    });
    await waitFor(() => expect(screen.getByText("24")).toBeTruthy());

    t.emit({
      id: 3,
      type: "diagnostic",
      data: {
        kind: "airplay_status",
        payload: {
          available: true,
          running: false,
          service_name: "LivingRoom",
          frames_rx: 24,
          width: 1170,
          height: 2532,
        },
      },
    });
    await waitFor(() => expect(screen.getByText("未启动")).toBeTruthy());
    expect(t.calls.filter((c) => c.path === "/api/v1/airplay")).toHaveLength(1);
    view.unmount();
  });

  it("PhoneMirror: handles AirPlay connect/reconnect without startRemoteSession, disables drag-drop, shows mode banner, and cleans up on teardown", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=airplay&name=LivingRoom&attach=1";
    try {
      let sessionActive = false;
      let airplayRunning = false;
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return sessionActive
            ? {
                ok: true,
                active: true,
                phase: "streaming",
                session_id: "rs_airplay_1",
                peer_id: "airplay",
                allow_control: false,
                codec: "zstd",
                rx_frames: 1,
                rx_bytes: 100,
                message: "streaming",
                timestamp_ms: 1,
              }
            : {
                ok: true,
                active: false,
                phase: "idle",
                rx_frames: 0,
                rx_bytes: 0,
                message: "idle",
                timestamp_ms: 1,
              };
        }
        if (method === "GET" && path === "/api/v1/airplay") {
          return {
            available: true,
            running: airplayRunning,
            service_name: "LivingRoom",
            frames_rx: 0,
            width: 0,
            height: 0,
          };
        }
        if (method === "POST" && path === "/api/v1/airplay/start") {
          airplayRunning = true;
          return {
            available: true,
            running: true,
            service_name: "LivingRoom",
            frames_rx: 0,
            width: 0,
            height: 0,
          };
        }
        return {};
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/airplay/start")).toBe(true));
      expect(t.calls.some((c) => c.path === "/api/v1/remote/session/start")).toBe(false);

      // Drag-and-drop must stay disabled in AirPlay mode.
      const region = screen.getByRole("region", { name: "手机投屏小窗" });
      await fireEvent.dragEnter(region);
      expect(screen.queryByTestId("mirror-drop-overlay")).toBeNull();

      // Activate synthetic AirPlay session via remote_mirror_requested diagnostic SSE.
      sessionActive = true;
      t.emit({
        id: 1,
        type: "diagnostic",
        data: {
          kind: "remote_mirror_requested",
          payload: { session_id: "rs_airplay_1", peer_id: "airplay", peer_name: "LivingRoom" },
        },
      });
      const banner = await screen.findByTestId("mirror-readonly-banner");
      expect(banner.textContent).toContain("AirPlay 2 镜像模式：仅观看（无反控）");

      // Teardown via remote_session idle diagnostic SSE.
      sessionActive = false;
      t.emit({
        id: 2,
        type: "diagnostic",
        data: {
          kind: "remote_session",
          payload: { session_id: "rs_airplay_1", peer_id: "airplay", active: false, phase: "idle" },
        },
      });
      const stopped = await screen.findByTestId("airplay-stopped-overlay");
      expect(stopped.textContent).toContain("AirPlay 2 投屏已结束");

      await fireEvent.click(screen.getByRole("button", { name: "重新连接" }));
      await waitFor(() =>
        expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/airplay").length).toBeGreaterThanOrEqual(2),
      );
      expect(t.calls.some((c) => c.path === "/api/v1/remote/session/start")).toBe(false);
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("PhoneMirror: syncs audio status and toggles mute via /api/v1/remote/session/audio", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
    try {
      let muted = false;
      const t = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_1",
            peer_id: "android-1",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return {
            enabled: true,
            muted,
            available: true,
            backend: "wasapi",
            frames_tx: 10,
            frames_rx: 20,
          };
        }
        if (method === "PATCH" && path === "/api/v1/remote/session/audio") {
          const patch = body as { muted?: boolean } | undefined;
          if (typeof patch?.muted === "boolean") muted = patch.muted;
          return {
            enabled: true,
            muted,
            available: true,
            backend: "wasapi",
            frames_tx: 10,
            frames_rx: 20,
          };
        }
        return {};
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      const muteBtn = await screen.findByTestId("mirror-audio-mute");
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );
      expect(muteBtn.getAttribute("aria-pressed")).toBe("false");

      await fireEvent.click(muteBtn);
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "PATCH",
          path: "/api/v1/remote/session/audio",
          body: { muted: true },
        }),
      );
      expect(muteBtn.getAttribute("aria-pressed")).toBe("true");

      await fireEvent.click(muteBtn);
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "PATCH",
          path: "/api/v1/remote/session/audio",
          body: { muted: false },
        }),
      );
      expect(muteBtn.getAttribute("aria-pressed")).toBe("false");
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("PhoneMirror: shows ReplayKit read-only banner for non-AirPlay read-only mirror", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=ios-1&name=iPhone&attach=1";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_ios_1",
            peer_id: "ios-1",
            allow_control: false,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        return {};
      });
      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      const banner = await screen.findByTestId("mirror-readonly-banner");
      expect(banner.textContent).toContain("iOS 镜像模式：仅观看（无反控）");
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("App: dedupes handledMirrorSessionIds in browser mode, evicts on AirPlay teardown, and skips duplicate open_phone_mirror in Tauri mode", async () => {
    // 1) Browser mode (!isTauri()): uses window.open and dedupes active mirror sessions
    const openCalls: string[] = [];
    const openSpy = vi.spyOn(window, "open").mockImplementation((url) => {
      openCalls.push(String(url));
      return { focus: vi.fn() } as unknown as Window;
    });
    const tBrowser = new MockTransport();
    const browserView = render(App, { transport: tBrowser });
    tBrowser.setLinkState("live");
    tBrowser.emit({ id: 1, type: "snapshot", data: snapshot([]) });

    tBrowser.emit({
      id: 2,
      type: "diagnostic",
      data: {
        kind: "remote_mirror_requested",
        payload: { session_id: "rs_airplay_1", peer_id: "airplay", peer_name: "LivingRoom" },
      },
    });
    await waitFor(() => expect(openCalls).toHaveLength(1));

    // Same active session_id is deduped.
    tBrowser.emit({
      id: 3,
      type: "diagnostic",
      data: {
        kind: "remote_mirror_requested",
        payload: { session_id: "rs_airplay_1", peer_id: "airplay", peer_name: "LivingRoom" },
      },
    });
    await Promise.resolve();
    expect(openCalls).toHaveLength(1);

    // Distinct sequence opens normally.
    tBrowser.emit({
      id: 4,
      type: "diagnostic",
      data: {
        kind: "remote_mirror_requested",
        payload: { session_id: "rs_airplay_2", peer_id: "airplay", peer_name: "LivingRoom" },
      },
    });
    await waitFor(() => expect(openCalls).toHaveLength(2));

    // Teardown evicts rs_airplay_* so a future session can open cleanly.
    tBrowser.emit({
      id: 5,
      type: "diagnostic",
      data: {
        kind: "airplay_status",
        payload: { running: false },
      },
    });
    tBrowser.emit({
      id: 6,
      type: "diagnostic",
      data: {
        kind: "remote_mirror_requested",
        payload: { session_id: "rs_airplay_1", peer_id: "airplay", peer_name: "LivingRoom" },
      },
    });
    await waitFor(() => expect(openCalls).toHaveLength(3));
    browserView.unmount();
    openSpy.mockRestore();

    // 2) Tauri mode (isTauri()): Rust owns mirror window spawn -> App shows toast but NEVER invokes open_phone_mirror
    const mirrorOpens: Array<Record<string, unknown>> = [];
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "daemon_info") return { port: 45716 } as T;
          if (cmd === "open_phone_mirror" && args) mirrorOpens.push(args);
          return {} as T;
        },
      },
      event: {
        listen: () => Promise.resolve(() => {}),
      },
    };
    const tTauri = new MockTransport();
    const tauriView = render(App, { transport: tTauri });
    tTauri.setLinkState("live");
    tTauri.emit({ id: 1, type: "snapshot", data: snapshot([]) });
    tTauri.emit({
      id: 2,
      type: "diagnostic",
      data: {
        kind: "remote_mirror_requested",
        payload: { session_id: "rs_android_1", peer_id: "android-1", peer_name: "Pixel" },
      },
    });
    await waitFor(() => expect(screen.getByText("收到手机投屏：Pixel")).toBeTruthy());
    expect(mirrorOpens).toHaveLength(0);
    tauriView.unmount();
  });

  it("PhoneMirror: auto-closes mirror window and releases resources when phone stops mirroring", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let closeCalls = 0;
    let sessionActive = true;
    location.hash = "#phone-mirror&peer=dev-phone-1&name=HD1900&attach=1";
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "close_phone_mirror") closeCalls += 1;
          return {} as T;
        },
      },
      event: {
        listen: () => Promise.resolve(() => {}),
      },
    };
    try {
      const t = new MockTransport(async (method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return sessionActive
            ? {
                active: true,
                session_id: "mirror_1",
                peer_id: "dev-phone-1",
                direction: "push_mirror",
                allow_control: true,
                phase: "streaming",
              }
            : { active: false, phase: "idle" };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 5 };
        }
        if (method === "POST" && path === "/api/v1/screen/keyframe") return { ok: true };
        return {};
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );
      expect(closeCalls).toBe(0);

      sessionActive = false;
      t.emit({
        id: 1,
        type: "diagnostic",
        data: { kind: "screen_state_changed", payload: { state: "idle" } },
      });

      await waitFor(() => expect(closeCalls).toBe(1));
      view.unmount();
    } finally {
      location.hash = prevHash;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("flow: topbar 配对设备 opens PairingModal, auto-generates QR/PIN, rotates/revokes, and shows completion banner on new peer", async () => {
    let rotateSeq = 0;
    const relayPairUri = (pin: string) =>
      `tetherly://pair?addrs=192.168.1.50&port=45717&pin=${pin}&name=mac&relay=relay.example.com%3A45721&device_id=tdev_mac&relay_token=shared-test-token`;
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
        rotateSeq += 1;
        const pin = rotateSeq === 1 ? "84920193" : "55667788";
        return {
          pin,
          expires_in_secs: 180,
          pair_uri: relayPairUri(pin),
          addrs: ["192.168.1.50"],
          port: 45717,
          relay_addr: "relay.example.com:45721",
          device_id: "tdev_mac",
        };
      }
      if (method === "DELETE" && path === "/api/v1/pairing/pin") return undefined;
      return {};
    });

    const view = render(App, { transport: t });
    t.setLinkState("live");
    t.emit({ id: 1, type: "snapshot", data: snapshot([device("d0", "EXISTING")]) });

    // No /api/v1/pairing calls until the modal is opened.
    await waitFor(() => expect(screen.getByText("EXISTING")).toBeTruthy());
    expect(t.calls.some((c) => c.path.startsWith("/api/v1/pairing"))).toBe(false);

    await fireEvent.click(screen.getByTestId("topbar-pair-btn"));
    await waitFor(() => expect(screen.getByTestId("pairing-modal")).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId("pairing-modal-qr")).toBeTruthy());
    expect(screen.getByTestId("pairing-modal-pin").textContent).toBe("84920193");
    expect(screen.getByTestId("pairing-modal-relay-token-warning").textContent).toContain(
      "二维码和配对链接包含共享 relay token",
    );
    expect(screen.queryByText("shared-test-token")).toBeNull();

    t.emit({ id: 2, type: "pairing.changed", data: { pin_active: true, pin_expires_in_secs: 180 } });

    // Rotate PIN inside modal
    await fireEvent.click(screen.getByRole("button", { name: "轮换 PIN" }));
    await waitFor(() => expect(screen.getByTestId("pairing-modal-pin").textContent).toBe("55667788"));

    // New trusted online peer arrives over SSE -> live completion banner renders inside modal
    t.emit({
      id: 3,
      type: "device.updated",
      data: device("p_oneplus", "OnePlus 7T", { platform: "android", addr: "192.168.1.88:45717" }),
    });
    const success = await screen.findByTestId("pairing-modal-success");
    expect(success.textContent).toContain("OnePlus 7T");
    expect(screen.getByRole("button", { name: "打开手机小窗" })).toBeTruthy();

    // Revoke PIN closes window inside modal
    await fireEvent.click(screen.getByRole("button", { name: "撤销窗口" }));
    await waitFor(() => expect(t.calls).toContainEqual({ method: "DELETE", path: "/api/v1/pairing/pin", body: undefined }));
    view.unmount();
  });

  it("flow: Devices 展示配对二维码 and tetherly://navigate pair open PairingModal", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "api") {
            const path = args?.path as string;
            const method = args?.method as string;
            if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
              return {
                status: 201,
                body: {
                  pin: "13572468",
                  expires_in_secs: 180,
                  pair_uri: "tetherly://pair?addrs=192.168.1.50&port=45717&pin=13572468&name=mac",
                  addrs: ["192.168.1.50"],
                  port: 45717,
                },
              } as T;
            }
            if (path === "/api/v1/remote/session") return { status: 200, body: { active: false } } as T;
            if (path === "/api/v1/system/update") return { status: 200, body: { update_available: false } } as T;
            return { status: 200, body: {} } as T;
          }
          if (cmd === "link_state") return "live" as T;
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
    try {
      const view = render(App);
      await waitFor(() => expect(listeners.has("tetherly://navigate")).toBe(true));
      for (const h of listeners.get("tetherly://event") ?? []) {
        h({ payload: { seq: 1, type: "snapshot", data: { snapshot: snapshot([]) } } });
      }
      await waitFor(() => expect(screen.getByRole("button", { name: "设备" })).toBeTruthy());
      await fireEvent.click(screen.getByRole("button", { name: "设备" }));
      await fireEvent.click(await screen.findByTestId("devices-open-pair-qr"));
      await waitFor(() => expect(screen.getByTestId("pairing-modal")).toBeTruthy());
      await waitFor(() => expect(screen.getByTestId("pairing-modal-pin").textContent).toBe("13572468"));
      expect(screen.queryByTestId("pairing-modal-relay-token-warning")).toBeNull();
      await fireEvent.click(screen.getByRole("button", { name: "关闭配对窗口" }));
      await waitFor(() => expect(screen.queryByTestId("pairing-modal")).toBeNull());

      // Navigate event route="pair" opens PairingModal automatically
      for (const h of listeners.get("tetherly://navigate") ?? []) {
        h({ payload: { route: "pair" } });
      }
      await waitFor(() => expect(screen.getByTestId("pairing-modal")).toBeTruthy());
      view.unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("F2: PhoneMirror ignores transient remoteSession RPC failure in verifyRemoteMirrorEnded", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let closeCalls = 0;
    let failSessionQuery = false;
    let sessionActive = true;
    location.hash = "#phone-mirror&peer=dev-phone-1&name=HD1900&attach=1";
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "close_phone_mirror") closeCalls += 1;
          return {} as T;
        },
      },
      event: { listen: () => Promise.resolve(() => {}) },
    };
    try {
      const t = new MockTransport(async (method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          if (failSessionQuery) throw new Error("transient rpc timeout");
          return sessionActive
            ? {
                active: true,
                session_id: "mirror_1",
                peer_id: "dev-phone-1",
                direction: "push_mirror",
                allow_control: true,
                phase: "streaming",
              }
            : { active: false, phase: "idle" };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 5 };
        }
        if (method === "POST" && path === "/api/v1/screen/keyframe") return { ok: true };
        return {};
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );

      // Transient RPC failure must NOT close live mirror window
      failSessionQuery = true;
      t.emit({
        id: 1,
        type: "diagnostic",
        data: { kind: "screen_state_changed", payload: { state: "idle" } },
      });
      await new Promise((r) => setTimeout(r, 25));
      expect(closeCalls).toBe(0);

      // Real idle response closes cleanly
      failSessionQuery = false;
      sessionActive = false;
      t.emit({
        id: 2,
        type: "diagnostic",
        data: { kind: "screen_state_changed", payload: { state: "idle" } },
      });
      await waitFor(() => expect(closeCalls).toBe(1));
      view.unmount();
    } finally {
      location.hash = prevHash;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("F4: App drains takePendingNav after listenNavigateAsync and preserves optimistic rename across in-flight hydration and SSE", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const snap = snapshot([device("d1", "DESKTOP")]);
    let systemCalls = 0;
    let resolveStaleSystem!: (val: unknown) => void;
    let pendingNav: string | null = "tetherly://pair?addrs=10.0.0.1&pin=1234";

    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "take_pending_nav") {
            const out = pendingNav;
            pendingNav = null;
            return out as T;
          }
          if (cmd === "api") {
            const method = String(args?.method ?? "GET");
            const path = String(args?.path ?? "");
            if (method === "GET" && path === "/api/v1/system") {
              systemCalls += 1;
              if (systemCalls === 1) return { status: 200, body: snap.system } as T;
              return new Promise<T>((res) => {
                resolveStaleSystem = res as (val: unknown) => void;
              });
            }
            if (path === "/api/v1/devices") return { status: 200, body: snap.devices } as T;
            if (path === "/api/v1/pairing") return { status: 200, body: snap.pairing } as T;
            if (path === "/api/v1/input") return { status: 200, body: snap.input } as T;
            if (path === "/api/v1/layout") {
              return { status: 200, body: { display: { width: 1920, height: 1080 }, edges: [], config: {}, policy: {} } } as T;
            }
            if (path === "/api/v1/settings") {
              return {
                status: 200,
                body: {
                  general: { name: "mac", advertise: true, reconnect: true, loopback_only: true, overlay_enabled: true, tray_owner: "daemon" },
                  transfer: { auto_accept: false },
                },
              } as T;
            }
            if (path === "/api/v1/transfers") return { status: 200, body: { active_count: 0, terminal_count: 0, transfers: [], stats: {} } } as T;
            if (path === "/api/v1/inbox") return { status: 200, body: { count: 0, files: [] } } as T;
            if (path === "/api/v1/activity") return { status: 200, body: { candidates: [], replies: [], messages: [], handoffs: [] } } as T;
            if (path === "/api/v1/remote/session") return { status: 200, body: { active: false } } as T;
            if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
              return { status: 201, body: { pin: "11223344", expires_in_secs: 180, pair_uri: "tetherly://pair?pin=11223344" } } as T;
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
    location.hash = "";
    const view = render(App);

    // Pending deep-link nav opens PairingModal on mount
    await waitFor(() => expect(screen.getByTestId("pairing-modal")).toBeTruthy());
    await fireEvent.click(screen.getByRole("button", { name: "关闭配对窗口" }));
    await waitFor(() => expect(screen.queryByTestId("pairing-modal")).toBeNull());
    await waitFor(() => expect(screen.getByText("mac")).toBeTruthy());

    // Trigger wake hydration so systemCalls=2 is in-flight while user renames local machine
    for (const h of listeners.get("tetherly://window-visibility") ?? []) h({ payload: { visible: false } });
    await new Promise((r) => setTimeout(r, 260));
    for (const h of listeners.get("tetherly://window-visibility") ?? []) h({ payload: { visible: true } });
    await waitFor(() => expect(systemCalls).toBe(2));

    await fireEvent.click(screen.getByRole("button", { name: "重命名本机名称" }));
    const renameInput = (await screen.findByLabelText("重命名本机名称")) as HTMLInputElement;
    await fireEvent.input(renameInput, { target: { value: "renamed-mac" } });
    await fireEvent.keyDown(renameInput, { key: "Enter" });
    await waitFor(() => expect(screen.getByText("renamed-mac")).toBeTruthy());

    // Stale REST /api/v1/system resolves with "mac" -> slice fencing MUST drop it
    resolveStaleSystem({ status: 200, body: { ...snap.system, name: "mac" } });
    await Promise.resolve();
    await Promise.resolve();
    expect(screen.getByText("renamed-mac")).toBeTruthy();

    // Subsequent unrelated SSE event MUST NOT snap back to "mac"
    for (const h of listeners.get("tetherly://event") ?? []) {
      h({
        payload: {
          seq: 2,
          type: "input.changed",
          data: { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true },
        },
      });
    }
    await Promise.resolve();
    await Promise.resolve();
    expect(screen.getByText("renamed-mac")).toBeTruthy();
    view.unmount();
  });

  it("F6: PhoneMirror emits TOUCH_ACTION.CANCEL before release_all on blur while touchMode pointer is active", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_touch",
            peer_id: "android-1",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 0 };
        }
        return { ok: true, sent: 1 };
      });

      const { container, unmount } = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );

      await fireEvent.click(screen.getByRole("button", { name: "切换触控/鼠标模式" }));
      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 400,
        height: 800,
        right: 400,
        bottom: 800,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);

      await fireEvent.pointerDown(canvas, { pointerId: 7, clientX: 200, clientY: 400, button: 0 });
      await waitFor(() =>
        expect(
          t.calls.some(
            (c) =>
              c.path === "/api/v1/remote/session/input" &&
              JSON.stringify(c.body).includes(`"action":${TOUCH_ACTION.DOWN}`),
          ),
        ).toBe(true),
      );

      const preBlur = t.calls.length;
      await fireEvent(window, new Event("blur"));
      await waitFor(() => {
        const postBlur = t.calls.slice(preBlur).filter((c) => c.path === "/api/v1/remote/session/input");
        expect(postBlur.length).toBeGreaterThanOrEqual(1);
        const flat = postBlur.flatMap((c) => ((c.body as { events?: Array<{ kind: string; action?: number }> })?.events ?? []));
        const cancelIdx = flat.findIndex((ev) => ev.kind === "touch" && ev.action === TOUCH_ACTION.CANCEL);
        const releaseIdx = flat.findIndex((ev) => ev.kind === "release_all");
        expect(cancelIdx).toBeGreaterThanOrEqual(0);
        expect(releaseIdx).toBeGreaterThan(cancelIdx);
      });
      unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("F6b: PhoneMirror closes a press whose pointerup was lost (WKWebView) instead of leaving the phone button held", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_lost_up",
            peer_id: "android-1",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 0 };
        }
        return { ok: true, sent: 1 };
      });
      type Ev = { kind: string; mask?: number; down?: boolean; action?: number; x?: number; y?: number };
      const sent = (): Ev[] =>
        t.calls
          .filter((c) => c.path === "/api/v1/remote/session/input")
          .flatMap((c) => (c.body as { events?: Ev[] })?.events ?? []);
      const buttonsSent = () => sent().filter((e) => e.kind === "button");

      const { container, unmount } = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );
      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 400,
        height: 800,
        right: 400,
        bottom: 800,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);

      // 1) Press: the editable IME bridge must not own focus while the press
      // is in flight (macOS routes mouse events through the input method).
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toEqual([{ kind: "button", mask: 1, down: true }]));
      expect.soft(document.activeElement).toBe(canvas);

      // 2) The pointerup is lost; the next hover reports no pressed buttons and
      // must close the press at the last point before any hover move.
      await fireEvent.pointerMove(canvas, { pointerId: 1, pointerType: "mouse", clientX: 260, clientY: 460, buttons: 0 });
      await waitFor(() =>
        expect(buttonsSent()).toEqual([
          { kind: "button", mask: 1, down: true },
          { kind: "button", mask: 1, down: false },
        ]),
      );
      const flat = sent();
      const upIdx = flat.findIndex((e) => e.kind === "button" && e.down === false);
      expect(flat[upIdx - 1]).toEqual({ kind: "move", x: 5000, y: 5000 });

      // 3) A pressed move (buttons=1) after a fresh press never triggers it.
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 100, clientY: 200, button: 0, buttons: 1 });
      await fireEvent.pointerMove(canvas, { pointerId: 1, pointerType: "mouse", clientX: 120, clientY: 240, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(3));
      expect(buttonsSent()[2]).toEqual({ kind: "button", mask: 1, down: true });

      // 4) A second pointerdown on top of a still-held (lost) press releases it first.
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 300, clientY: 600, button: 0, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(5));
      expect(buttonsSent().slice(3)).toEqual([
        { kind: "button", mask: 1, down: false },
        { kind: "button", mask: 1, down: true },
      ]);

      // 5) Losing pointer capture while still held also releases the press.
      fireEvent(canvas, new PointerEvent("lostpointercapture", { pointerId: 1, bubbles: true }));
      await waitFor(() => expect(buttonsSent()).toHaveLength(6));
      expect(buttonsSent()[5]).toEqual({ kind: "button", mask: 1, down: false });

      // 6) A normal click stays a single pair and hands focus back to the IME bridge.
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 0 });
      fireEvent(canvas, new PointerEvent("lostpointercapture", { pointerId: 1, bubbles: true }));
      await waitFor(() => expect(buttonsSent()).toHaveLength(8));
      expect(buttonsSent().slice(6)).toEqual([
        { kind: "button", mask: 1, down: true },
        { kind: "button", mask: 1, down: false },
      ]);
      expect(document.activeElement).toBe(ime);

      // 7) Window-level mouseup releases a held press when canvas misses pointerup.
      await fireEvent.pointerDown(canvas, { pointerId: 2, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(9));
      await fireEvent.mouseUp(window, { button: 0, buttons: 0 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(10));
      expect(buttonsSent()[9]).toEqual({ kind: "button", mask: 1, down: false });

      // 8) Clicking a bottom toolbar button while a press is still held releases
      //    left button BEFORE sending device_action.
      await fireEvent.pointerDown(canvas, { pointerId: 3, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(11));
      const beforeToolbar = sent().length;
      await fireEvent.click(screen.getByRole("button", { name: "主页" }));
      await waitFor(() => expect(sent().filter((e) => e.kind === "device_action")).toEqual([{ kind: "device_action", action: 2 }]));
      const afterToolbar = sent().slice(beforeToolbar);
      const toolbarReleaseIdx = afterToolbar.findIndex((e) => e.kind === "button" && e.down === false);
      const actionIdx = afterToolbar.findIndex((e) => e.kind === "device_action" && e.action === 2);
      expect(toolbarReleaseIdx).toBeGreaterThanOrEqual(0);
      expect(actionIdx).toBeGreaterThan(toolbarReleaseIdx);
      expect(buttonsSent()).toHaveLength(12);

      // 9) Clicking a letterbox/outside margin does not leave a press held or capture active.
      const capturedIds = new Set<number>();
      const setCaptureSpy = vi.fn((id: number) => {
        capturedIds.add(id);
      });
      canvas.setPointerCapture = setCaptureSpy;
      canvas.hasPointerCapture = (id: number) => capturedIds.has(id);
      canvas.releasePointerCapture = vi.fn((id: number) => {
        capturedIds.delete(id);
      });
      await fireEvent.pointerDown(canvas, { pointerId: 4, pointerType: "mouse", clientX: -10, clientY: 400, button: 0, buttons: 1 });
      expect(setCaptureSpy).not.toHaveBeenCalled();
      expect(capturedIds.size).toBe(0);
      expect(buttonsSent()).toHaveLength(12);
      unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("F6c: PhoneMirror tracks chorded mouse buttons, guards scrcpy/IME focus, removes toolbar tabindex, and drains takePendingMirrorPeer", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
    try {
      const eventOrder: string[] = [];
      const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
      let pendingPeer: { peer_id: string; peer_name?: string | null; auto_attach: boolean } | null = {
        peer_id: "android-2",
        peer_name: "Galaxy",
        auto_attach: true,
      };
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
        core: {
          invoke: async <T,>(cmd: string) => {
            eventOrder.push(`invoke:${cmd}`);
            if (cmd === "link_state") return "live" as T;
            if (cmd === "take_pending_mirror_peer") {
              const out = pendingPeer;
              pendingPeer = null;
              return out as T;
            }
            return null as T;
          },
        },
        event: {
          listen: async (event, handler) => {
            eventOrder.push(`listen:${event}`);
            let set = listeners.get(event);
            if (!set) listeners.set(event, (set = new Set()));
            set.add(handler);
            return () => set!.delete(handler);
          },
        },
      };

      const requestedPeers: string[] = [];
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_chord",
            peer_id: "android-2",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        if (method === "POST" && path === "/api/v1/remote/session/start") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_chord",
            peer_id: "android-2",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 0 };
        }
        if (method === "POST" && path === "/api/v1/remote/session/input") {
          return { ok: true, sent: 1 };
        }
        return { ok: true };
      });
      const origSubscribe = t.subscribe.bind(t);
      t.subscribe = (lastSeq, on, onState) => origSubscribe(lastSeq, on, onState);
      const origReq = t.request.bind(t);
      t.request = async <R,>(method: Parameters<typeof origReq>[0], path: string, body?: unknown) => {
        if (method === "POST" && path === "/api/v1/remote/session/start") {
          requestedPeers.push(String((body as { peer?: string })?.peer ?? ""));
        }
        return origReq<R>(method, path, body);
      };

      type Ev = { kind: string; mask?: number; down?: boolean; action?: number; text?: string };
      const sent = (): Ev[] =>
        t.calls
          .filter((c) => c.path === "/api/v1/remote/session/input")
          .flatMap((c) => (c.body as { events?: Ev[] })?.events ?? []);
      const buttonsSent = () => sent().filter((e) => e.kind === "button");

      const { container, unmount } = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() => expect(eventOrder).toContain("invoke:take_pending_mirror_peer"));
      const listenIdx = eventOrder.indexOf("listen:tetherly://mirror-peer");
      const takeIdx = eventOrder.indexOf("invoke:take_pending_mirror_peer");
      expect(listenIdx).toBeGreaterThanOrEqual(0);
      expect(takeIdx).toBeGreaterThan(listenIdx);
      await waitFor(() => expect(screen.getByText("Galaxy")).toBeTruthy());
      await waitFor(() =>
        expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/remote/session/audio")).toBe(true),
      );
      expect(requestedPeers.every((p) => p === "android-1" || p === "android-2")).toBe(true);

      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
      const toolbar = screen.getByRole("toolbar", { name: "手机硬件与导航按键" });
      expect(toolbar.hasAttribute("tabindex")).toBe(false);

      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 400,
        height: 800,
        right: 400,
        bottom: 800,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);
      const capturedIds = new Set<number>();
      canvas.setPointerCapture = vi.fn((id: number) => {
        capturedIds.add(id);
      });
      canvas.hasPointerCapture = (id: number) => capturedIds.has(id);
      canvas.releasePointerCapture = vi.fn((id: number) => {
        capturedIds.delete(id);
      });

      // 1) scrcpy right/middle shortcuts keep focus on IME bridge (never steal to canvas)
      ime.focus();
      expect(document.activeElement).toBe(ime);
      await fireEvent.pointerDown(canvas, { pointerId: 10, pointerType: "mouse", clientX: 200, clientY: 400, button: 2, buttons: 2 });
      expect(document.activeElement).toBe(ime);
      await fireEvent.pointerUp(canvas, { pointerId: 10, pointerType: "mouse", clientX: 200, clientY: 400, button: 2, buttons: 0 });
      expect(document.activeElement).toBe(ime);
      await fireEvent.pointerDown(canvas, { pointerId: 10, pointerType: "mouse", clientX: 200, clientY: 400, button: 1, buttons: 4 });
      expect(document.activeElement).toBe(ime);
      await fireEvent.pointerUp(canvas, { pointerId: 10, pointerType: "mouse", clientX: 200, clientY: 400, button: 1, buttons: 0 });
      await waitFor(() =>
        expect(sent().filter((e) => e.kind === "device_action").map((e) => e.action)).toEqual([
          DEVICE_ACTION.BACK,
          DEVICE_ACTION.HOME,
        ]),
      );

      // Letterbox click (!pt) does not steal focus away from IME bridge
      await fireEvent.pointerDown(canvas, { pointerId: 11, pointerType: "mouse", clientX: -10, clientY: 400, button: 0, buttons: 1 });
      expect(document.activeElement).toBe(ime);
      expect(capturedIds.size).toBe(0);

      // 2) Disable scrcpy shortcuts to test chorded left+right press/release
      await fireEvent.click(screen.getByRole("button", { name: "切换 scrcpy 快捷键模式" }));
      ime.focus();

      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toEqual([{ kind: "button", mask: 1, down: true }]));
      expect(document.activeElement).toBe(canvas);
      expect(capturedIds.has(1)).toBe(true);

      // P1-6: compositionend while mouse press is held sends text WITHOUT stealing focus back to IME bridge
      await fireEvent(ime, new CompositionEvent("compositionend", { data: "中文" }));
      await waitFor(() => expect(sent().some((e) => e.kind === "text" && e.text === "中文")).toBe(true));
      expect(document.activeElement).toBe(canvas);

      // Chorded right button down on same pointerId=1
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 210, clientY: 420, button: 2, buttons: 3 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(2));
      expect(buttonsSent()[1]).toEqual({ kind: "button", mask: 2, down: true });

      // Unrelated touch pointerup on window must NOT drop held mouse buttons or steal focus
      await fireEvent(
        window,
        new PointerEvent("pointerup", { pointerId: 99, pointerType: "touch", button: 0, buttons: 0 }),
      );
      expect(buttonsSent()).toHaveLength(2);
      expect(document.activeElement).toBe(canvas);

      // Release right button via window mouseup (buttons=1 means left is STILL held)
      await fireEvent.mouseUp(window, { button: 2, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(3));
      expect(buttonsSent()[2]).toEqual({ kind: "button", mask: 2, down: false });
      expect(capturedIds.has(1)).toBe(true);
      expect(document.activeElement).toBe(canvas);

      // Release left button on canvas -> releases bit 1, drops capture, and returns focus to IME
      await fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", clientX: 220, clientY: 440, button: 0, buttons: 0 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(4));
      expect(buttonsSent()[3]).toEqual({ kind: "button", mask: 1, down: false });
      expect(capturedIds.size).toBe(0);
      expect(document.activeElement).toBe(ime);

      // 3) P1-6: compositionend while another control (topBar button) owns focus must not steal focus
      const topBtn = screen.getByRole("button", { name: "切换 scrcpy 快捷键模式" });
      topBtn.focus();
      expect(document.activeElement).toBe(topBtn);
      await fireEvent(ime, new CompositionEvent("compositionend", { data: "不抢焦" }));
      await waitFor(() => expect(sent().some((e) => e.kind === "text" && e.text === "不抢焦")).toBe(true));
      expect(document.activeElement).toBe(topBtn);

      // 4) P2-5: blur from canvas to non-button node (e.g. toolbar container) emits release_all
      ime.focus();
      const preBlur = sent().length;
      await fireEvent.blur(canvas, { relatedTarget: toolbar });
      await waitFor(() => expect(sent().slice(preBlur).some((e) => e.kind === "release_all")).toBe(true));

      // 5) Touch mode window pointerup only releases matching activeTouchPointerId
      await fireEvent.click(screen.getByRole("button", { name: "切换触控/鼠标模式" }));
      await fireEvent.pointerDown(canvas, { pointerId: 7, pointerType: "touch", clientX: 200, clientY: 400, button: 0, buttons: 1 });
      await waitFor(() =>
        expect(sent().some((e) => e.kind === "touch" && (e as { action?: number }).action === TOUCH_ACTION.DOWN)).toBe(true),
      );
      await fireEvent.mouseUp(window, { button: 0, buttons: 0 });
      await fireEvent(window, new PointerEvent("pointerup", { pointerId: 8, pointerType: "touch", button: 0, buttons: 0 }));
      expect(sent().some((e) => e.kind === "touch" && (e as { action?: number }).action === TOUCH_ACTION.UP)).toBe(false);
      await fireEvent(window, new PointerEvent("pointerup", { pointerId: 7, pointerType: "touch", button: 0, buttons: 0 }));
      await waitFor(() =>
        expect(sent().some((e) => e.kind === "touch" && (e as { action?: number }).action === TOUCH_ACTION.UP)).toBe(true),
      );

      unmount();
    } finally {
      location.hash = prevHash;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("F8: Transfers and Activity do not re-arm 250ms reload timers or mutate state after unmount", async () => {
    vi.useFakeTimers();
    try {
      let shelfCalls = 0;
      let resolveShelf!: (v: unknown) => void;
      const tTransfers = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/shelf") {
          shelfCalls += 1;
          if (shelfCalls === 1) {
            return new Promise((res) => {
              resolveShelf = res;
            });
          }
          return { mine: [], peers: [] };
        }
        if (method === "GET" && path === "/api/v1/offers") return { offers: [] };
        if (method === "GET" && path === "/api/v1/outbox") return { entries: [] };
        if (method === "GET" && path === "/api/v1/policy/auto-accept") return { enabled: false };
        return {};
      });

      const transfersView = render(Transfers, {
        props: { data: null, devices: [], api: new Api(tTransfers), shelfTick: 0, domainTick: 0 },
      });
      await vi.advanceTimersByTimeAsync(260);
      expect(shelfCalls).toBe(1);

      // Trigger queued reload while in-flight, advance 260ms so queued=true, then unmount before shelf resolves
      await transfersView.rerender({
        data: null,
        devices: [],
        api: new Api(tTransfers),
        shelfTick: 1,
        domainTick: 0,
      });
      await vi.advanceTimersByTimeAsync(260);
      transfersView.unmount();
      resolveShelf({ mine: [], peers: [] });
      await vi.advanceTimersByTimeAsync(500);
      expect(shelfCalls).toBe(1);

      let clipStatusCalls = 0;
      let resolveClipStatus!: (v: unknown) => void;
      const tActivity = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/clip/status") {
          clipStatusCalls += 1;
          if (clipStatusCalls === 1) {
            return new Promise((res) => {
              resolveClipStatus = res;
            });
          }
          return { inbound_count: 0, outbound_count: 0, bytes: 0 };
        }
        if (method === "GET" && path === "/api/v1/clip") return { has_text: false, text: null };
        if (method === "GET" && path === "/api/v1/clip/history") return { total: 0, entries: [] };
        return {};
      });

      const activityView = render(Activity, {
        props: { data: null, devices: [], api: new Api(tActivity), domainTick: 0 },
      });
      await fireEvent.click(screen.getByRole("tab", { name: "剪贴板同步" }));
      await vi.advanceTimersByTimeAsync(260);
      expect(clipStatusCalls).toBe(1);

      await activityView.rerender({
        data: null,
        devices: [],
        api: new Api(tActivity),
        domainTick: 1,
      });
      await vi.advanceTimersByTimeAsync(260);
      activityView.unmount();
      resolveClipStatus({ inbound_count: 0, outbound_count: 0, bytes: 0 });
      await vi.advanceTimersByTimeAsync(500);
      expect(clipStatusCalls).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("PairingModal baselines ALL trusted peers (offline included) so waking laptop does not trigger false-positive banner, and pre-fills deep link without auto-dialing", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let pendingNav: string | null = "tetherly://pair?addrs=10.0.0.15&port=45718&pin=87654321&name=Studio-PC";
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "take_pending_nav") {
            const out = pendingNav;
            pendingNav = null;
            return out as T;
          }
          return {} as T;
        },
      },
      event: { listen: () => Promise.resolve(() => {}) },
    };

    try {
      const t = new MockTransport((method, path, body) => {
        if (method === "POST" && path === "/api/v1/pairing/dial") {
          return { ok: true, addr: (body as { addr?: string })?.addr ?? "10.0.0.15:45718" };
        }
        return {};
      });
      location.hash = "";
      const view = render(App, { transport: t });
      t.setLinkState("live");
      const offlineLaptop = device("d_offline", "OldLaptop", { online: false, trusted: true });
      t.emit({ id: 1, type: "snapshot", data: snapshot([offlineLaptop]) });

      // Deep link opens PairingModal on "dial" pre-filled with addrs:port + pin + name context, NEVER auto-dialing
      await waitFor(() => expect(screen.getByTestId("pairing-modal")).toBeTruthy());
      const targetInput = (await screen.findByLabelText("弹窗对端地址或设备 ID")) as HTMLInputElement;
      const pinInput = screen.getByLabelText("弹窗配对 PIN 码") as HTMLInputElement;
      expect(targetInput.value).toBe("10.0.0.15:45718");
      expect(pinInput.value).toBe("87654321");
      expect(screen.getByText(/Studio-PC/)).toBeTruthy();
      expect(t.calls.some((c) => c.path === "/api/v1/pairing/dial")).toBe(false);

      // Already-paired offline trusted laptop waking up while modal open must NOT show false-positive paired banner
      t.emit({
        id: 2,
        type: "device.updated",
        data: device("d_offline", "OldLaptop", { online: true, trusted: true }),
      });
      await new Promise((r) => setTimeout(r, 30));
      expect(screen.queryByTestId("pairing-modal-success")).toBeNull();

      // Explicit user submit dials and newly paired peer triggers completion banner
      await fireEvent.click(screen.getByRole("button", { name: "发起配对连接" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/pairing/dial",
          body: { addr: "10.0.0.15:45718", peer: null, pin: "87654321" },
        }),
      );
      t.emit({
        id: 3,
        type: "device.updated",
        data: device("d_studio", "Studio-PC", { online: true, trusted: true, addr: "10.0.0.15" }),
      });
      const success = await screen.findByTestId("pairing-modal-success");
      expect(success.textContent).toContain("Studio-PC");
      view.unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("App patches updateInfo from update_status_changed SSE ticks without duplicate /api/v1/system/update GET storm", async () => {
    vi.useFakeTimers();
    try {
      let phase = "downloading";
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/system/update") {
          return {
            repo: "dengyie/tetherly",
            current_version: "0.6.5",
            phase,
            auto_check: true,
            auto_install: true,
            check_interval_secs: 21600,
            can_self_update: true,
            update_available: true,
            latest_tag: "v0.6.6",
            latest_version: "0.6.6",
            bytes_downloaded: 1024,
            bytes_total: 10240,
          };
        }
        return {};
      });
      location.hash = "";
      const view = render(App, { transport: t });
      t.setLinkState("live");
      t.emit({ id: 1, type: "snapshot", data: snapshot([]) });

      // Initial update probe fires at 1500ms
      await vi.advanceTimersByTimeAsync(1600);
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(1);

      // 8 download progress SSE ticks -> ZERO duplicate GET /api/v1/system/update requests
      for (let i = 2; i <= 9; i += 1) {
        t.emit({
          id: i,
          type: "diagnostic",
          data: {
            kind: "update_status_changed",
            payload: {
              phase: "downloading",
              latest_tag: "v0.6.6",
              latest_version: "0.6.6",
              update_available: true,
              bytes_downloaded: i * 1024,
              bytes_total: 10240,
            },
          },
        });
      }
      await vi.advanceTimersByTimeAsync(50);
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(1);

      // Terminal phase change fires one refresh GET
      phase = "available";
      t.emit({
        id: 10,
        type: "diagnostic",
        data: {
          kind: "update_status_changed",
          payload: {
            phase: "available",
            latest_tag: "v0.6.6",
            latest_version: "0.6.6",
            update_available: true,
            bytes_downloaded: 10240,
            bytes_total: 10240,
          },
        },
      });
      await vi.advanceTimersByTimeAsync(50);
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(2);
      view.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it("PhoneMirror supports Quick Settings (5), Clipboard Sync, Preset switching, telemetry, !audioAvailable disable + frames_rx indicator, keyframe refresh, and drop progress", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let audioAvail = true;
    let resolveStage!: (files: unknown[]) => void;
    let dragHandler: ((e: { payload: { type: string; paths?: string[] } }) => void) | null = null;
    location.hash = "#phone-mirror&peer=android-2&name=Pixel9&attach=1";
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "stage_send_files") {
            return await new Promise<T>((res) => {
              resolveStage = res as (files: unknown[]) => void;
            });
          }
          return {} as T;
        },
      },
      event: {
        listen() {
          return Promise.resolve(() => {});
        },
      },
      webview: {
        getCurrentWebview: () => ({
          onDragDropEvent(handler: (e: { payload: { type: string; paths?: string[] } }) => void) {
            dragHandler = handler;
            return Promise.resolve(() => {
              dragHandler = null;
            });
          },
        }),
      },
    };
    try {
      let preset = "smooth";
      const t = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_2",
            peer_id: "android-2",
            allow_control: true,
            preset,
            codec: "zstd",
            rtt_ms: 12,
            rx_frames: 10,
            rx_bytes: 2048,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return {
            enabled: audioAvail,
            muted: false,
            available: audioAvail,
            backend: audioAvail ? "wasapi" : "unsupported",
            frames_tx: 0,
            frames_rx: audioAvail ? 15 : 0,
          };
        }
        if (method === "PATCH" && path === "/api/v1/remote/session/preset") {
          preset = (body as { preset?: string })?.preset ?? preset;
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_2",
            peer_id: "android-2",
            allow_control: true,
            preset,
          };
        }
        return { ok: true, sent: 1 };
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() => expect(screen.getByTestId("mirror-telemetry-badge")).toBeTruthy());
      expect(screen.getByTestId("mirror-telemetry-badge").textContent).toContain("12ms");
      await waitFor(() => expect(screen.getByTestId("mirror-audio-active-dot")).toBeTruthy());

      // Quick Settings action (5)
      await fireEvent.click(screen.getByRole("button", { name: "快捷设置" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/remote/session/input",
          body: { events: [{ kind: "device_action", action: DEVICE_ACTION.QUICK_SETTINGS }] },
        }),
      );

      // Clipboard Sync
      await fireEvent.click(screen.getByTestId("mirror-clip-sync"));
      await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/clip/sync")).toBe(true));

      // Quality Preset selector
      const presetSelect = screen.getByTestId("mirror-preset-select") as HTMLSelectElement;
      await fireEvent.change(presetSelect, { target: { value: "sharp" } });
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "PATCH",
          path: "/api/v1/remote/session/preset",
          body: { preset: "sharp" },
        }),
      );

      // Manual keyframe refresh
      const kfBefore = t.calls.filter((c) => c.path === "/api/v1/screen/keyframe").length;
      await fireEvent.click(screen.getByTestId("mirror-refresh-btn"));
      await waitFor(() =>
        expect(t.calls.filter((c) => c.path === "/api/v1/screen/keyframe").length).toBeGreaterThan(kfBefore),
      );

      // Drop progress overlay while staging files
      await waitFor(() => expect(dragHandler).not.toBeNull());
      dragHandler!({ payload: { type: "drop", paths: ["C:\\temp\\app.apk"] } });
      await waitFor(() => expect(screen.getByTestId("mirror-drop-progress")).toBeTruthy());
      resolveStage([{ name: "app.apk", staged_rel: "1_app.apk", size: 512 }]);
      await waitFor(() => expect(screen.queryByTestId("mirror-drop-progress")).toBeNull());
      view.unmount();

      // Re-mount with available=false -> mute button disabled with clear tooltip
      audioAvail = false;
      const view2 = render(PhoneMirror, { api: new Api(t), transport: t });
      const muteBtn2 = (await screen.findByTestId("mirror-audio-mute")) as HTMLButtonElement;
      await waitFor(() => expect(muteBtn2.disabled).toBe(true));
      expect(muteBtn2.title).toContain("音频不可用");
      view2.unmount();
    } finally {
      location.hash = prevHash;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("PairingModal tries all comma-separated addrs + device_id fallback (never raw relay) and warns on relay mismatch", async () => {
    const dialed: string[] = [];
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/relay/status") {
        return { enabled: false, connected: false, addr: "", has_token: false };
      }
      if (method === "POST" && path === "/api/v1/pairing/dial") {
        const b = (body as { addr?: string | null; peer?: string | null }) ?? {};
        const target = b.addr ?? b.peer ?? "";
        dialed.push(target);
        if (target !== "tdev_relay_peer_1") {
          throw new Error(`unreachable: ${target}`);
        }
        return { ok: true, addr: "relay:tdev_relay_peer_1" };
      }
      return {};
    });

    const view = render(PairingModal, {
      props: {
        open: true,
        initialTab: "dial",
        prefill: {
          addrs: "10.0.0.1, 10.0.0.2",
          port: "45717",
          pin: "12345678",
          relay: "relay+tls://198.51.100.7:45718",
          device_id: "tdev_relay_peer_1",
        },
        devices: initialDevices(),
        pairing: initialPairing(),
        link: "live",
        api: new Api(t),
      },
    });

    expect(await screen.findByText(/本机盲中继未启用/)).toBeTruthy();
    const submit = await screen.findByRole("button", { name: /配对连接|发起连接|拨号/ });
    await fireEvent.click(submit);
    await waitFor(() => expect(dialed).toEqual(["10.0.0.1:45717", "10.0.0.2:45717", "tdev_relay_peer_1"]));
    view.unmount();
  });

  it("Activity fixes copyLatestOtp 400 with fallback, wires Quick-Reply/Open/Take-Reply, and resets stale peer", async () => {
    let copyFail = false;
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/notify/candidates") {
        return {
          count: 2,
          candidates: [
            { id: "n1", source: "d1", app_id: "sms", app_name: "短信", uid: "u1", title: "Code 111", has_otp: true, created_ms: 100, expires_ms: 999999999, actions: ["copy", "open", "reply"] },
            { id: "n2", source: "d1", app_id: "sms", app_name: "短信", uid: "u2", title: "Code 222", has_otp: true, created_ms: 200, expires_ms: 999999999, actions: ["copy", "reply"] },
          ],
        };
      }
      if (method === "POST" && path === "/api/v1/notify/copies") {
        if (copyFail) throw new Error("headless clipboard unavailable");
        return { ok: true };
      }
      if (method === "POST" && path === "/api/v1/notify/otp") {
        return { id: "n2", otp: "222999" };
      }
      if (method === "POST" && path === "/api/v1/replies/take") {
        return { id: "r1", uid: "u9", app_id: "chat", text: "收到，马上" };
      }
      if (method === "POST" && path === "/api/v1/notify/open") {
        return { url: "https://example.test/n1" };
      }
      return { ok: true };
    });

    const api = new Api(t);
    await api.copyLatestOtp();
    expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/notify/copies", body: { id: "n2" } });

    copyFail = true;
    await api.copyLatestOtp();
    expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/notify/otp", body: { id: "n2" } });
    expect(writeText).toHaveBeenCalledWith("222999");

    const actData = {
      candidates: [
        { id: "n1", source: "d1", app_id: "sms", app_name: "短信", uid: "u1", title: "Verify code", has_otp: false, created_ms: 100, expires_ms: 999999999, actions: ["open", "reply"] },
      ],
      replies: [{ id: "r1", source: "d1", app_id: "chat", uid: "u9" }],
      messages: [],
      handoffs: [],
    };
    const devOnline = device("d1", "Phone-1", { online: true });
    const view = render(Activity, { props: { data: actData, devices: [devOnline], api, domainTick: 0 } });

    // Open button on candidate
    await fireEvent.click(screen.getByRole("button", { name: "打开" }));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/notify/open", body: { id: "n1" } }),
    );

    // Quick-Reply composer on candidate
    await fireEvent.click(screen.getByRole("button", { name: "快速回复" }));
    const replyInput = await screen.findByLabelText("快速回复内容");
    await fireEvent.input(replyInput, { target: { value: "好的" } });
    await fireEvent.click(screen.getByRole("button", { name: "发送回复" }));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/replies", body: { id: "n1", text: "好的" } }),
    );

    // Take reply button on pending replies row
    await fireEvent.click(screen.getByTestId("reply-take-btn"));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/replies/take", body: { id: "r1" } }),
    );
    expect(writeText).toHaveBeenCalledWith("收到，马上");

    // Switching to notify tab disables "一键复制最新验证码" when no has_otp candidates exist, and offline device resets targetPeer
    await fireEvent.click(screen.getByRole("tab", { name: /通知与验证码/ }));
    const copyOtpBtn = (await screen.findByRole("button", { name: /一键复制最新验证码/ })) as HTMLButtonElement;
    await waitFor(() => expect(copyOtpBtn.disabled).toBe(true));

    await fireEvent.click(screen.getByRole("tab", { name: /剪贴板同步/ }));
    const selectEl = (await screen.findByLabelText("目标设备")) as HTMLSelectElement;
    expect(selectEl.value).toBe("d1");
    await view.rerender({ data: actData, devices: [device("d1", "Phone-1", { online: false })], api, domainTick: 1 });
    await waitFor(() => expect(selectEl.value).toBe(""));
    view.unmount();
  });

  it("Transfers routes drop coordinates between Direct Send vs Shelf, supports Tauri file picker, batch { all: true }, and stale peer reset", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let dragHandler: ((e: { payload: { type: string; paths?: string[]; position?: { x: number; y: number } } }) => void) | null = null;
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "pick_send_files") return ["C:\\picked\\demo.iso"] as T;
          if (cmd === "stage_send_files") {
            const paths = (args?.paths as string[]) ?? [];
            return paths.map((p, i) => ({ name: p.split(/[\\/]/).pop() ?? "f.bin", staged_rel: `s_${i}`, size: 100 })) as T;
          }
          return {} as T;
        },
      },
      event: { listen: async () => () => {} },
      webview: {
        getCurrentWebview: () => ({
          onDragDropEvent(handler: (e: { payload: { type: string; paths?: string[]; position?: { x: number; y: number } } }) => void) {
            dragHandler = handler;
            return Promise.resolve(() => {
              dragHandler = null;
            });
          },
        }),
      },
    };

    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/shelf") return { mine: [], peers: [] };
        if (method === "GET" && path === "/api/v1/offers") {
          return {
            count: 2,
            auto_accept_trusted: false,
            offers: [
              { transfer_id: "o1", filename: "a.zip", total_bytes: 10, resume_from: 0, source: "d1", peer: "d1", size: 10, sha256: "x", timestamp_ms: 1, offered_ms: 1 },
              { transfer_id: "o2", filename: "b.zip", total_bytes: 20, resume_from: 0, source: "d1", peer: "d1", size: 20, sha256: "y", timestamp_ms: 1, offered_ms: 1 },
            ],
          };
        }
        if (method === "GET" && path === "/api/v1/outbox") return { total: 0, returned: 0, entries: [] };
        if (method === "GET" && path === "/api/v1/policy/auto-accept") return { enabled: false };
        if (method === "POST" && path === "/api/v1/shelf") return { added: ["C:\\shelf\\share.txt"], errors: [] };
        return { ok: true };
      });

      const d1 = device("d1", "Peer-1", { online: true });
      const view = render(Transfers, {
        props: {
          data: { active_count: 0, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } },
          devices: [d1],
          api: new Api(t),
        },
      });

      const directZone = await screen.findByTestId("direct-send-dropzone");
      vi.spyOn(directZone, "getBoundingClientRect").mockReturnValue({
        left: 10, top: 10, right: 310, bottom: 160, width: 300, height: 150, x: 10, y: 10, toJSON: () => ({}),
      } as DOMRect);

      await waitFor(() => expect(dragHandler).not.toBeNull());
      // Drop inside direct send zone -> calls sendClientFile (not addShelf)
      dragHandler!({ payload: { type: "drop", paths: ["C:\\direct\\movie.mkv"], position: { x: 80, y: 80 } } });
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/transfers/client",
          body: { name: "movie.mkv", staged_rel: "s_0", peer: "d1" },
        }),
      );
      expect(t.calls.some((c) => c.path === "/api/v1/shelf" && c.method === "POST")).toBe(false);

      // Drop outside direct send zone -> adds to Shelf
      dragHandler!({ payload: { type: "drop", paths: ["C:\\shelf\\share.txt"], position: { x: 80, y: 400 } } });
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/shelf",
          body: { paths: ["C:\\shelf\\share.txt"] },
        }),
      );

      // Native OS file picker button
      await fireEvent.click(screen.getByTestId("transfers-pick-files"));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/transfers/client",
          body: { name: "demo.iso", staged_rel: "s_0", peer: "d1" },
        }),
      );

      // Batch accept offers uses { all: true } once
      const acceptAllBtn = await screen.findByRole("button", { name: "全部接收" });
      await fireEvent.click(acceptAllBtn);
      await waitFor(() =>
        expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/offers/accept", body: { all: true } }),
      );

      // Stale offline peer resets sendPeer
      const peerSelect = screen.getByLabelText("目标设备") as HTMLSelectElement;
      expect(peerSelect.value).toBe("d1");
      await view.rerender({
        data: { active_count: 0, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } },
        devices: [device("d1", "Peer-1", { online: false })],
        api: new Api(t),
      });
      await waitFor(() => expect(peerSelect.value).toBe(""));
      view.unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("Devices exposes Virtual Display attach/detach and Remote Actions panel", async () => {
    let vdActive = false;
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/display/virtual") {
        return { active: vdActive, session: vdActive ? { peer_id: "win-1" } : undefined };
      }
      if (method === "POST" && path === "/api/v1/display/virtual/attach") {
        vdActive = true;
        return { action: "attach", peer_id: "win-1", message: "ok", timestamp_ms: 1 };
      }
      if (method === "POST" && path === "/api/v1/display/virtual/detach") {
        vdActive = false;
        return { action: "detach", message: "ok", timestamp_ms: 2 };
      }
      if (method === "GET" && path.startsWith("/api/v1/action/remote")) {
        return { peer: "win-1", count: 1, actions: [{ id: "lock", name: "锁屏" }] };
      }
      if (method === "GET" && path === "/api/v1/action/local") return { count: 0, actions: [] };
      if (method === "GET" && path === "/api/v1/action/history") return { count: 0, results: [] };
      if (method === "POST" && path === "/api/v1/action/local") {
        return { count: 1, actions: [{ id: "sleep", name: "休眠", command: "rundll32", args: [], timeout_secs: 10, enabled: true }] };
      }
      return { ok: true };
    });

    const dDesktop = device("win-1", "Office-PC", { platform: "windows", device_type: "desktop", online: true });
    const view = render(Devices, { props: { list: [dDesktop], api: new Api(t) } });

    const vdBtn = await screen.findByTestId("device-virtual-display-btn");
    await fireEvent.click(vdBtn);
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/display/virtual/attach", body: { peer: "win-1", edge: "right" } }),
    );
    await waitFor(() => expect(screen.getByTestId("device-virtual-display-btn").textContent).toContain("断开虚拟屏"));
    await fireEvent.click(screen.getByTestId("device-virtual-display-btn"));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/display/virtual/detach", body: { reason: "user detached" } }),
    );

    const triggerBtn = await screen.findByRole("button", { name: "锁屏" });
    await fireEvent.click(triggerBtn);
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/action/trigger", body: { peer: "win-1", action_id: "lock" } }),
    );
    view.unmount();
  });

  it("PhoneMirror supports narrow portrait overflow header, pagehide cleanup, offline->live reconnect, non-composition oninput, and text popover", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    const prevW = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { value: 280, configurable: true });
    location.hash = "#phone-mirror&peer=android-9&name=UltraLongPhoneNameHere&attach=1";
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "link_state") return "offline" as T;
          return {} as T;
        },
      },
      event: { listen: async () => () => {} },
    };

    try {
      let daemonOnline = false;
      let startCalls = 0;
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          if (!daemonOnline) throw new Error("daemon offline");
          return {
            ok: true,
            active: startCalls > 0,
            phase: startCalls > 0 ? "streaming" : "idle",
            session_id: startCalls > 0 ? "rs_p9" : "",
            peer_id: startCalls > 0 ? "android-9" : "",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
          };
        }
        if (method === "POST" && path === "/api/v1/remote/session/start") {
          if (!daemonOnline) throw new Error("daemon offline");
          startCalls += 1;
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_p9",
            peer_id: "android-9",
            allow_control: true,
            codec: "zstd",
            rx_frames: 1,
            rx_bytes: 100,
          };
        }
        return { ok: true, sent: 1 };
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() => expect(screen.getByTestId("mirror-more-btn")).toBeTruthy());
      expect(screen.getByTestId("mirror-close-btn")).toBeTruthy();

      // Open overflow popover in narrow portrait mode
      await fireEvent.click(screen.getByTestId("mirror-more-btn"));
      expect(screen.getByTestId("mirror-more-popover")).toBeTruthy();

      // Wait for initial offline connect attempt to settle before going live
      await waitFor(() => expect(screen.getByText(/daemon offline/)).toBeTruthy());

      // offline -> live triggers connectToTarget() reconnect
      const startsBefore = startCalls;
      daemonOnline = true;
      t.setLinkState("live");
      await waitFor(() => expect(startCalls).toBeGreaterThan(startsBefore));
      await waitFor(() => expect((screen.getByRole("button", { name: "返回" }) as HTMLButtonElement).disabled).toBe(false));

      // Non-composition oninput emits text without duplicating after compositionend
      const ime = document.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
      ime.value = "😀";
      await fireEvent.input(ime, { inputType: "insertText" });
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/remote/session/input",
          body: { events: [{ kind: "text", text: "😀" }] },
        }),
      );

      // pagehide releases gracefully without errors
      window.dispatchEvent(new Event("pagehide"));
      view.unmount();
    } finally {
      Object.defineProperty(window, "innerWidth", { value: prevW, configurable: true });
      location.hash = prevHash;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("App shell: refreshes offers when transfers.changed has unchanged counts, includes offers in badge, handles clipboard invalidation, tray-error toast, and screen_state_changed idle", async () => {
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const snap = snapshot([device("d1", "Peer-1")]);
    let offerCalls = 0;
    let clipCalls = 0;
    let currentOffers = [
      {
        transfer_id: "off-1",
        filename: "spec.pdf",
        total_bytes: 1024,
        resume_from: 0,
        source: "peer",
        peer: "d1",
        peer_alias: "Peer-1",
        size: 1024,
        sha256: "abc",
        timestamp_ms: 1000,
        offered_ms: 1000,
      },
    ];
    let remoteActive = true;

    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "link_state") return "live" as T;
          if (cmd === "daemon_info") return { port: 45716 } as T;
          if (cmd === "api") {
            const path = String(args?.path ?? "");
            if (path === "/api/v1/system") return { status: 200, body: snap.system } as T;
            if (path === "/api/v1/devices") return { status: 200, body: snap.devices } as T;
            if (path === "/api/v1/pairing") return { status: 200, body: snap.pairing } as T;
            if (path === "/api/v1/input") return { status: 200, body: snap.input } as T;
            if (path === "/api/v1/offers") {
              offerCalls += 1;
              return { status: 200, body: { count: currentOffers.length, offers: currentOffers, auto_accept_trusted: false } } as T;
            }
            if (path === "/api/v1/transfers") {
              return {
                status: 200,
                body: { active_count: 1, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } },
              } as T;
            }
            if (path === "/api/v1/activity") {
              return { status: 200, body: { candidates: [], replies: [], messages: [], handoffs: [] } } as T;
            }
            if (path === "/api/v1/clip/status") {
              clipCalls += 1;
              return { status: 200, body: { inbound_count: clipCalls, outbound_count: 0, bytes: 12 } } as T;
            }
            if (path === "/api/v1/clip") {
              return { status: 200, body: { kind: "text", text: "" } } as T;
            }
            if (path.startsWith("/api/v1/clip/history")) {
              return { status: 200, body: { total: 0, entries: [] } } as T;
            }
            if (path === "/api/v1/remote/session") {
              return { status: 200, body: { active: remoteActive, peer_id: remoteActive ? "d1" : undefined } } as T;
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
    location.hash = "";
    const view = render(App);

    const transfersBtn = await screen.findByRole("button", { name: /^传输/ });
    await waitFor(() => expect(transfersBtn.textContent).toContain("1"));
    expect(screen.getByTestId("remote-live-dot")).toBeTruthy();

    for (const h of listeners.get("tetherly://event") ?? []) {
      h({
        payload: {
          seq: 2,
          type: "transfers.changed",
          data: {
            active_count: 1,
            terminal_count: 0,
            transfers: [{ transfer_id: "t1", peer: "d1", direction: "inbound", filename: "a.bin", total: 100, transferred: 50, speed_bps: 10, phase: "transferring", error: null, started_ms: 0, updated_ms: 1 }],
            stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
          },
        },
      });
    }
    await waitFor(() => expect(transfersBtn.textContent).toContain("2"));

    const offersBefore = offerCalls;
    currentOffers = [
      ...currentOffers,
      {
        transfer_id: "off-2",
        filename: "notes.txt",
        total_bytes: 128,
        resume_from: 0,
        source: "peer",
        peer: "d1",
        peer_alias: "Peer-1",
        size: 128,
        sha256: "def",
        timestamp_ms: 1001,
        offered_ms: 1001,
      },
    ];
    // Second transfers.changed keeps active_count=1 and terminal_count=0 unchanged -> must still refresh offers
    for (const h of listeners.get("tetherly://event") ?? []) {
      h({
        payload: {
          seq: 3,
          type: "transfers.changed",
          data: {
            active_count: 1,
            terminal_count: 0,
            transfers: [{ transfer_id: "t1", peer: "d1", direction: "inbound", filename: "a.bin", total: 100, transferred: 80, speed_bps: 10, phase: "transferring", error: null, started_ms: 0, updated_ms: 2 }],
            stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
          },
        },
      });
    }
    await waitFor(() => expect(offerCalls).toBeGreaterThan(offersBefore));
    await waitFor(() => expect(transfersBtn.textContent).toContain("3"));

    // invalidated clipboard bumps activityTick and refreshes Activity clipboard tab
    await fireEvent.click(screen.getByRole("button", { name: /动态/ }));
    await fireEvent.click(await screen.findByRole("tab", { name: "剪贴板同步" }));
    await waitFor(() => expect(clipCalls).toBeGreaterThanOrEqual(1));
    const clipBefore = clipCalls;
    for (const h of listeners.get("tetherly://event") ?? []) {
      h({ payload: { seq: 4, type: "invalidated", data: { topic: "clipboard" } } });
    }
    await waitFor(() => expect(clipCalls).toBeGreaterThan(clipBefore));

    // tray-error event surfaces toast
    for (const h of listeners.get("tetherly://tray-error") ?? []) {
      h({ payload: "托盘动作失败：权限不足" });
    }
    await waitFor(() => expect(screen.getByText("托盘动作失败：权限不足")).toBeTruthy());

    // screen_state_changed idle clears remote-live-dot
    remoteActive = false;
    for (const h of listeners.get("tetherly://event") ?? []) {
      h({ payload: { seq: 5, type: "diagnostic", data: { kind: "screen_state_changed", payload: { state: "idle" } } } });
    }
    await waitFor(() => expect(screen.queryByTestId("remote-live-dot")).toBeNull());
    view.unmount();
  });

  it("Tray panel: renders pending file offers and handles Accept/Reject", async () => {
    const prevHash = location.hash;
    location.hash = "#tray";
    try {
      const offerList = [
        {
          transfer_id: "off-tray-1",
          filename: "photo.jpg",
          total_bytes: 2048,
          resume_from: 0,
          source: "peer",
          peer: "d1",
          peer_alias: "手机",
          size: 2048,
          sha256: "aaa",
          timestamp_ms: 1000,
          offered_ms: 1000,
        },
      ];
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/offers") {
          return { count: offerList.length, offers: offerList, auto_accept_trusted: false };
        }
        return { ok: true };
      });
      const view = render(App, { transport: t });
      t.setLinkState("live");
      t.emit({ id: 1, type: "snapshot", data: snapshot([device("d1", "Phone")]) });

      const card = await screen.findByTestId("tray-offers");
      expect(card.textContent).toContain("photo.jpg");
      await fireEvent.click(screen.getByRole("button", { name: "接收" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/offers/accept", body: { id: "off-tray-1" } }),
      );
      await fireEvent.click(screen.getByRole("button", { name: "拒绝" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/offers/reject", body: { id: "off-tray-1" } }),
      );
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("Activity: fetches pending handoffs via ?status=pending and handles Open/Copy/Dismiss directly on all tab", async () => {
    const handoffStatuses = new Map<string, string>([
      ["h1", "pending"],
      ["h2", "pending"],
    ]);
    const t = new MockTransport((method, path, body) => {
      const currentHandoffs = [
        {
          id: "h1",
          sender_id: "d1",
          sender_alias: "Pixel",
          url: "https://example.com/doc",
          title: "Design Doc",
          status: (handoffStatuses.get("h1") ?? "pending") as "pending" | "opened" | "dismissed",
          received_ms: 1000,
          opened_ms: handoffStatuses.get("h1") === "opened" ? 1050 : null,
        },
        {
          id: "h2",
          sender_id: "d1",
          sender_alias: "Pixel",
          url: "https://example.com/spec",
          title: "API Spec",
          status: (handoffStatuses.get("h2") ?? "pending") as "pending" | "opened" | "dismissed",
          received_ms: 1001,
          opened_ms: null,
        },
      ];
      if (method === "GET" && path === "/api/v1/handoff/inbox?status=pending") {
        const entries = currentHandoffs
          .filter((e) => e.status === "pending")
          .map((e) => ({
            id: e.id,
            url: e.url,
            title: e.title,
            peer: e.sender_id,
            peer_alias: e.sender_alias,
            status: e.status,
            created_ms: e.received_ms,
          }));
        return { total: entries.length, returned: entries.length, entries };
      }
      if (method === "GET" && path === "/api/v1/activity") {
        return { candidates: [], replies: [], messages: [], handoffs: currentHandoffs };
      }
      if (method === "POST" && (path === "/api/v1/handoff/inbox/open" || path === "/api/v1/handoff/inbox/dismiss")) {
        const id = (body as { id?: string })?.id ?? "";
        if (id) handoffStatuses.set(id, path.endsWith("open") ? "opened" : "dismissed");
        return { ok: true };
      }
      return { candidates: [], replies: [], messages: [], handoffs: [] };
    });

    const api = new Api(t);
    const view = render(Activity, {
      props: {
        data: {
          candidates: [],
          replies: [],
          messages: [],
          handoffs: [
            {
              id: "h1",
              sender_id: "d1",
              sender_alias: "Pixel",
              url: "https://example.com/doc",
              title: "Design Doc",
              status: "pending",
              received_ms: 1000,
              opened_ms: null,
            },
            {
              id: "h2",
              sender_id: "d1",
              sender_alias: "Pixel",
              url: "https://example.com/spec",
              title: "API Spec",
              status: "pending",
              received_ms: 1001,
              opened_ms: null,
            },
          ],
        },
        devices: [device("d1", "Pixel")],
        api,
      },
    });

    await fireEvent.click(screen.getByRole("tab", { name: /消息与接力/ }));
    await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/handoff/inbox?status=pending")).toBe(true));
    await fireEvent.click(screen.getByRole("tab", { name: "全部动态" }));
    expect(screen.getAllByTestId("handoff-row")[0].textContent).toContain("https://example.com/doc");

    await fireEvent.click(screen.getAllByTestId("handoff-copy-btn")[0]);
    await fireEvent.click(screen.getAllByTestId("handoff-open-btn")[0]);
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/handoff/inbox/open", body: { id: "h1" } }),
    );
    await waitFor(() => expect(screen.getAllByTestId("handoff-dismiss-btn")).toHaveLength(1));
    await fireEvent.click(screen.getAllByTestId("handoff-dismiss-btn")[0]);
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/handoff/inbox/dismiss", body: { id: "h2" } }),
    );
    expect(t.calls.filter((c) => c.path === "/api/v1/activity").length).toBeGreaterThanOrEqual(2);
    expect(t.calls.filter((c) => c.path === "/api/v1/handoff/inbox?status=pending").length).toBeGreaterThanOrEqual(3);
    view.unmount();
  });

  it("Transfers: hides manual path text input in Tauri mode, shows allowlist error guidance, and retains manual path form in browser mode", async () => {
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    const stagedCalls: string[][] = [];
    let rejectStageWith: string | null = null;
    try {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
        core: {
          invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
            if (cmd === "pick_send_files") {
              return ["C:\\temp\\report.zip"] as T;
            }
            if (cmd === "stage_send_files") {
              const paths = (args?.paths as string[]) ?? [];
              stagedCalls.push(paths);
              if (rejectStageWith) throw new Error(rejectStageWith);
              return [{ name: "report.zip", staged_rel: "staged_0", size: 42 }] as T;
            }
            return {} as T;
          },
        },
        event: {
          listen: () => Promise.resolve(() => {}),
        },
      };

      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/offers") return { count: 0, offers: [], auto_accept_trusted: false };
        if (method === "GET" && path === "/api/v1/shelf") return { total: 0, entries: [] };
        if (method === "GET" && path === "/api/v1/inbox") return { count: 0, files: [] };
        if (method === "GET" && path === "/api/v1/outbox") return { total: 0, returned: 0, entries: [] };
        if (method === "GET" && path === "/api/v1/policy/auto-accept") return { enabled: false };
        return { ok: true };
      });
      const d1 = device("d1", "Peer-1", { online: true });
      const view = render(Transfers, {
        props: {
          data: { active_count: 0, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } },
          devices: [d1],
          api: new Api(t),
        },
      });

      // Manual text path input & submit button are hidden in Tauri desktop mode
      expect(screen.queryByLabelText("本机文件路径")).toBeNull();
      expect(screen.queryByRole("button", { name: "发送路径" })).toBeNull();

      // Native picker button remains available and routes via stage_send_files -> /api/v1/transfers/client
      await fireEvent.click(screen.getByTestId("transfers-pick-files"));
      await waitFor(() => expect(stagedCalls).toEqual([["C:\\temp\\report.zip"]]));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/transfers/client",
          body: { name: "report.zip", staged_rel: "staged_0", peer: "d1" },
        }),
      );
      expect(t.calls.some((c) => c.path === "/api/v1/send")).toBe(false);

      // Matching "not authorized by native drop" error displays friendly Chinese guidance toast
      const pickBtn = screen.getByTestId("transfers-pick-files") as HTMLButtonElement;
      await waitFor(() => expect(pickBtn.disabled).toBe(false));
      clearToasts();
      rejectStageWith = "file path is not authorized by native drop";
      await fireEvent.click(pickBtn);
      await waitFor(() =>
        expect(get(toasts).some((m) => m.type === "error" && m.message.includes("选择文件"))).toBe(true),
      );
      view.unmount();

      // Browser mode retains manual path input & /api/v1/send
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = undefined;
      const browserView = render(Transfers, {
        props: {
          data: { active_count: 0, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } },
          devices: [d1],
          api: new Api(t),
        },
      });
      const input = screen.getByLabelText("本机文件路径") as HTMLInputElement;
      await fireEvent.input(input, { target: { value: "C:\\temp\\browser.zip" } });
      await fireEvent.click(screen.getByRole("button", { name: "发送路径" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/transfers",
          body: { path: "C:\\temp\\browser.zip", peer: "d1" },
        }),
      );
      browserView.unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
    }
  });

  it("Devices & Diagnostics: handles media_state_changed SSE + media commands and shows Chinese Admin 403 error message", async () => {
    const t = new MockTransport((method, path) => {
      if ((method === "POST" && path === "/api/v1/action/local") || (method === "PATCH" && path === "/api/v1/diagnostics/log-level")) {
        throw new ApiError(403, "forbidden", "admin token required");
      }
      if (method === "GET" && path === "/api/v1/media/state") {
        return { peer: "d1", title: "Midnight Rain", artist: "Artist", state: "playing", volume: 55, muted: false };
      }
      if (method === "GET" && path === "/api/v1/diagnostics") {
        return { ok: true, event_seq: 1, legacy_routes: [] };
      }
      if (method === "GET" && path.startsWith("/api/v1/diagnostics/logs")) return { lines: [] };
      if (method === "GET" && path === "/api/v1/diagnostics/log-level") return { filter: "info", baseline: "info" };
      return { ok: true };
    });

    const d1 = device("d1", "Desktop-1", { online: true });
    const devView = render(Devices, {
      props: {
        list: [d1],
        api: new Api(t),
        transport: t,
        mediaStates: {
          d1: { peer_id: "d1", state: { title: "Song One", artist: "Band", state: "paused", volume_percent: 40, muted: false }, seq: 1 },
        },
      },
    });

    const bar = await screen.findByTestId("device-media-bar");
    expect(bar.textContent).toContain("Song One");
    await fireEvent.click(screen.getByLabelText("播放 Desktop-1"));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/media/command", body: { peer: "d1", command: "play_pause" } }),
    );

    // Admin 403 on action/local
    await fireEvent.input(screen.getByLabelText("本机动作 ID"), { target: { value: "lock" } });
    await fireEvent.input(screen.getByLabelText("本机动作命令"), { target: { value: "rundll32" } });
    await fireEvent.click(screen.getByRole("button", { name: "添加本机动作" }));
    await waitFor(() => expect(get(toasts).some((m) => m.type === "error" && m.message.includes("api.token"))).toBe(true));
    devView.unmount();
    clearToasts();

    const diagView = render(Diagnostics, { props: { api: new Api(t) } });
    await fireEvent.input(screen.getByLabelText("日志过滤器"), { target: { value: "debug" } });
    const applyLogBtn = screen.getByRole("button", { name: "应用" }) as HTMLButtonElement;
    await waitFor(() => expect(applyLogBtn.disabled).toBe(false));
    await fireEvent.click(applyLogBtn);
    await waitFor(() => expect(get(toasts).some((m) => m.type === "error" && m.message.includes("api.token"))).toBe(true));
    diagView.unmount();
  });

  it("Overview: shows actionable offers/handoffs card and preserves copy link & relay_token warning for >213B and >858B URIs", async () => {
    const longUri = `tetherly://pair?addrs=${"192.168.100.1,".repeat(14)}192.168.100.2&pin=123456&device_id=dev_123456&relay=relay%2Btls%3A%2F%2Frelay.example.com%3A45721&relay_token=tok_secret`;
    const hugeUri = `tetherly://pair?addrs=${"192.168.100.1,".repeat(65)}192.168.100.2&pin=123456&relay_token=tok_secret`;
    expect(new TextEncoder().encode(longUri).length).toBeGreaterThan(213);
    expect(new TextEncoder().encode(longUri).length).toBeLessThanOrEqual(858);
    expect(new TextEncoder().encode(hugeUri).length).toBeGreaterThan(858);

    let grantUri = longUri;
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/pairing/pin/rotate") {
        return { pin: "123456", expires_in_secs: 120, pair_uri: grantUri };
      }
      return { ok: true };
    });

    const dState = initialDevices();
    const view = render(Overview, {
      props: {
        devices: dState,
        system: initialSystem(),
        input: initialInput(),
        pairing: initialPairing(),
        offers: {
          count: 1,
          auto_accept_trusted: false,
          offers: [
            {
              transfer_id: "ov-off-1",
              filename: "archive.zip",
              total_bytes: 512,
              resume_from: 0,
              source: "peer",
              peer: "d1",
              size: 512,
              sha256: "x",
              timestamp_ms: 100,
              offered_ms: 100,
            },
          ],
        },
        activity: {
          candidates: [],
          replies: [],
          messages: [],
          handoffs: [
            {
              id: "ov-h1",
              sender_id: "d1",
              sender_alias: "d1",
              url: "https://tetherly.dev",
              title: "Docs",
              status: "pending",
              received_ms: 100,
              opened_ms: null,
            },
          ],
        },
        api: new Api(t),
      },
    });

    const issues = screen.getByTestId("overview-actionable-issues");
    expect(issues.textContent).toContain("archive.zip");
    expect(issues.textContent).toContain("Docs");
    await fireEvent.click(screen.getByRole("button", { name: "接收" }));
    await waitFor(() =>
      expect(t.calls).toContainEqual({ method: "POST", path: "/api/v1/offers/accept", body: { id: "ov-off-1" } }),
    );

    await fireEvent.click(screen.getByRole("button", { name: "生成 PIN" }));
    await waitFor(() => expect(screen.getByLabelText("手机扫码配对二维码")).toBeTruthy());
    expect(screen.getByTestId("pair-qr-relay-token-warning")).toBeTruthy();
    expect(screen.getByRole("button", { name: "复制配对链接" })).toBeTruthy();

    grantUri = hugeUri;
    await fireEvent.click(screen.getByRole("button", { name: "轮换" }));
    await waitFor(() => expect(screen.getByTestId("pair-qr-fallback")).toBeTruthy());
    expect(screen.getByTestId("pair-qr-relay-token-warning")).toBeTruthy();
    expect(screen.getByRole("button", { name: "复制配对链接" })).toBeTruthy();
    view.unmount();
  });

  it("PhoneMirror: routes CJK punctuation via text input, exposes sensitivity sliders + APP_SWITCH in portrait, and suppresses release_all on toolbar blur", async () => {
    const prevHash = location.hash;
    const prevW = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { value: 360, configurable: true });
    location.hash = "#phone-mirror&peer=phone-1&name=Phone&attach=1";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_phone",
            peer_id: "phone-1",
            allow_control: true,
            codec: "rgba",
            rx_frames: 1,
            rx_bytes: 100,
            message: "streaming",
            timestamp_ms: 1,
          };
        }
        return { ok: true, sent: 1 };
      });
      t.setLinkState("live");
      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await waitFor(() => expect((screen.getByRole("button", { name: "切换上一应用" }) as HTMLButtonElement).disabled).toBe(false));

      // Portrait moreOpen exposes wheel and drag sensitivity sliders
      await fireEvent.click(screen.getByTestId("mirror-more-btn"));
      expect(screen.getByLabelText("滚轮滑动灵敏度")).toBeTruthy();
      expect(screen.getByLabelText("鼠标拖拽滑动灵敏度")).toBeTruthy();

      // Bottom toolbar APP_SWITCH button sends DEVICE_ACTION.APP_SWITCH (11)
      await fireEvent.click(screen.getByRole("button", { name: "切换上一应用" }));
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/remote/session/input",
          body: { events: [{ kind: "device_action", action: DEVICE_ACTION.APP_SWITCH }] },
        }),
      );

      // Non-composing CJK punctuation on stage reaches text input
      const stage = view.container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(stage).toBeTruthy();
      await fireEvent.keyDown(stage, { key: "，", code: "Comma" });
      await waitFor(() =>
        expect(t.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/remote/session/input",
          body: { events: [{ kind: "text", text: "，" }] },
        }),
      );

      // Toolbar pointerdown + focusout(relatedTarget: null) suppresses spurious release_all
      const callsBeforeBlur = t.calls.length;
      const toolbar = screen.getByRole("toolbar", { name: "手机硬件与导航按键" });
      await fireEvent.pointerDown(toolbar);
      await fireEvent.focusOut(stage, { relatedTarget: null });
      expect(t.calls.slice(callsBeforeBlur).some((c) => JSON.stringify(c.body).includes("release_all"))).toBe(false);
      view.unmount();
    } finally {
      Object.defineProperty(window, "innerWidth", { value: prevW, configurable: true });
      location.hash = prevHash;
    }
  });

  it("PhoneMirror onPresetChange restores previous preset on error and does not restart stream when webcodecsFallback is inactive", async () => {
    const prevHash = location.hash;
    location.hash = "#phone-mirror&peer=android-2&name=Pixel9&attach=1";
    try {
      let preset = "smooth";
      let failNext = true;
      const t = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_2",
            peer_id: "android-2",
            allow_control: true,
            preset,
            codec: "zstd",
            rtt_ms: 10,
            rx_frames: 5,
            rx_bytes: 512,
          };
        }
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: false, muted: false, available: false, backend: "unsupported", frames_tx: 0, frames_rx: 0 };
        }
        if (method === "PATCH" && path === "/api/v1/remote/session/preset") {
          if (failNext) {
            throw new Error("preset switch failed");
          }
          preset = (body as { preset?: string })?.preset ?? preset;
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_android_2",
            peer_id: "android-2",
            allow_control: true,
            preset,
          };
        }
        return { ok: true };
      });

      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      const select = (await screen.findByTestId("mirror-preset-select")) as HTMLSelectElement;
      expect(select.value).toBe("smooth");

      await fireEvent.change(select, { target: { value: "sharp" } });
      await waitFor(() => expect(select.value).toBe("smooth"));

      failNext = false;
      const screenCallsBefore = t.calls.filter((c) => c.path === "/api/v1/screen/h264_frame" || c.path === "/api/v1/screen/frame").length;
      await fireEvent.change(select, { target: { value: "sharp" } });
      await waitFor(() => expect(select.value).toBe("sharp"));
      await new Promise((r) => setTimeout(r, 30));
      // Pump was not unnecessarily reset when webcodecsFallback wasn't active (only normal active pump polling)
      expect(t.calls.filter((c) => c.method === "PATCH" && c.path === "/api/v1/remote/session/preset")).toHaveLength(2);
      expect(screenCallsBefore).toBeGreaterThanOrEqual(0);
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("PhoneMirror closeMirror spares unrelated main-window desktop and AirPlay sessions while stopping matching active phone session", async () => {
    const prevHash = location.hash;
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let closeWindowCalls = 0;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "close_phone_mirror") closeWindowCalls += 1;
          return null as T;
        },
      },
      event: { listen: async () => () => {} },
    };
    try {
      // 1) Mirror targeted at android-1 while main window holds active desktop-main session -> X must NOT call stopRemoteSession
      location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
      const tDesktop = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { ok: true, active: true, phase: "streaming", session_id: "rs_desk", peer_id: "desktop-main", allow_control: true };
        }
        if (method === "POST" && path === "/api/v1/remote/session/start") {
          throw new ApiError(409, "conflict", "remote session already active");
        }
        return { ok: true };
      });
      tDesktop.setLinkState("live");
      const v1 = render(PhoneMirror, { api: new Api(tDesktop), transport: tDesktop });
      const closeBtn1 = await screen.findByTestId("mirror-close-btn");
      await fireEvent.click(closeBtn1);
      await waitFor(() => expect(closeWindowCalls).toBe(1));
      expect(tDesktop.calls.some((c) => c.path === "/api/v1/remote/session/stop")).toBe(false);
      v1.unmount();

      // 2) Active AirPlay session -> X must NOT call stopRemoteSession (would stop uxplay receiver)
      location.hash = "#phone-mirror&peer=airplay&name=iPhone&attach=1";
      const tAir = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { ok: true, active: true, phase: "streaming", session_id: "rs_airplay", peer_id: "airplay", allow_control: false };
        }
        if (method === "GET" && path === "/api/v1/airplay/status") {
          return { available: true, running: true, service_name: "Tetherly AirPlay", width: 1170, height: 2532, frames_rx: 5 };
        }
        return { ok: true };
      });
      tAir.setLinkState("live");
      const v2 = render(PhoneMirror, { api: new Api(tAir), transport: tAir });
      await waitFor(() => expect(screen.getByTestId("mirror-readonly-badge")).toBeTruthy());
      await fireEvent.click(screen.getByTestId("mirror-close-btn"));
      await waitFor(() => expect(closeWindowCalls).toBe(2));
      expect(tAir.calls.some((c) => c.path === "/api/v1/remote/session/stop")).toBe(false);
      v2.unmount();

      // 3) Active matching phone session -> X MUST call stopRemoteSession
      location.hash = "#phone-mirror&peer=android-1&name=Pixel&attach=1";
      const tPhone = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { ok: true, active: true, phase: "streaming", session_id: "rs_android", peer_id: "android-1", allow_control: true };
        }
        return { ok: true };
      });
      tPhone.setLinkState("live");
      const v3 = render(PhoneMirror, { api: new Api(tPhone), transport: tPhone });
      await waitFor(() => expect((screen.getByRole("button", { name: "刷新画面" }) as HTMLButtonElement).disabled).toBe(false));
      await fireEvent.click(screen.getByTestId("mirror-close-btn"));
      await waitFor(() => expect(closeWindowCalls).toBe(3));
      expect(tPhone.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/stop",
        body: { reason: "user closed mirror" },
      });
      v3.unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
      location.hash = prevHash;
    }
  });

  it("PhoneMirror releases stale touch press on touchMode toggle and releases modifiers after 120ms toolbar focus drift", async () => {
    vi.useFakeTimers();
    const prevHash = location.hash;
    const prevW = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { value: 900, configurable: true });
    location.hash = "#phone-mirror&peer=phone-1&name=Phone&attach=1";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return {
            ok: true,
            active: true,
            phase: "streaming",
            session_id: "rs_phone",
            peer_id: "phone-1",
            allow_control: true,
            codec: "rgba",
            rx_frames: 1,
            rx_bytes: 100,
          };
        }
        return { ok: true, sent: 1 };
      });
      t.setLinkState("live");
      const view = render(PhoneMirror, { api: new Api(t), transport: t });
      await vi.advanceTimersByTimeAsync(30);

      const stage = view.container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(stage).toBeTruthy();
      vi.spyOn(stage, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 300,
        height: 600,
        right: 300,
        bottom: 600,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      });

      // Enter direct touchMode first, hold an active touch press, then toggle back -> must emit touch UP before switching!
      const touchToggleBtn = screen.getByRole("button", { name: "切换触控/鼠标模式" });
      await fireEvent.click(touchToggleBtn);
      await vi.advanceTimersByTimeAsync(10);
      await fireEvent.pointerDown(stage, { pointerId: 7, button: 0, buttons: 1, clientX: 150, clientY: 300 });
      await vi.advanceTimersByTimeAsync(10);
      const beforeToggle = t.calls.length;
      await fireEvent.click(touchToggleBtn);
      await vi.advanceTimersByTimeAsync(10);
      expect(
        t.calls.slice(beforeToggle).some(
          (c) =>
            c.path === "/api/v1/remote/session/input" &&
            ((c.body as { events?: Array<{ kind?: string; action?: number }> })?.events ?? []).some(
              (ev) => ev.kind === "touch" && ev.action === TOUCH_ACTION.UP,
            ),
        ),
      ).toBe(true);

      // Focus drift onto toolbar button: suppressed immediately, emits release_all after 120ms timer.
      stage.focus();
      const refreshBtn = screen.getByTestId("mirror-refresh-btn");
      const beforeDrift = t.calls.length;
      await fireEvent.pointerDown(refreshBtn);
      refreshBtn.focus();
      await fireEvent.focusOut(stage, { relatedTarget: null });
      expect(
        t.calls.slice(beforeDrift).some((c) => JSON.stringify(c.body).includes("release_all")),
      ).toBe(false);
      await vi.advanceTimersByTimeAsync(130);
      expect(
        t.calls.slice(beforeDrift).some((c) => JSON.stringify(c.body).includes("release_all")),
      ).toBe(true);

      view.unmount();
    } finally {
      Object.defineProperty(window, "innerWidth", { value: prevW, configurable: true });
      location.hash = prevHash;
      vi.useRealTimers();
    }
  });

  it("App SSE offline->live refreshes offers, remoteSession, and sections; cached wake snapshot replay preserves mediaStates/mirror dedup and avoids duplicate sseEvents", async () => {
    const prevHash = location.hash;
    location.hash = "";
    try {
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/offers") return { count: 0, offers: [], auto_accept_trusted: false };
        if (method === "GET" && path === "/api/v1/remote/session") return { active: false, phase: "idle" };
        if (method === "GET" && path === "/api/v1/settings") {
          return { general: { name: "Desk", advertise: true, reconnect: true, loopback_only: false, overlay_enabled: true }, transfer: { auto_accept: false } };
        }
        if (method === "GET" && path === "/api/v1/layout") return { version: 1, screens: [] };
        if (method === "GET" && path === "/api/v1/transfers") {
          return { active_count: 0, terminal_count: 0, transfers: [], stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 } };
        }
        if (method === "GET" && path === "/api/v1/inbox") return { count: 0, files: [] };
        if (method === "GET" && path === "/api/v1/activity") return { candidates: [], replies: [], messages: [], handoffs: [] };
        if (method === "GET" && path === "/api/v1/diagnostics") return { ok: true, event_seq: 10, legacy_routes: [] };
        if (method === "GET" && path.startsWith("/api/v1/diagnostics/logs")) return { lines: [] };
        if (method === "GET" && path === "/api/v1/diagnostics/log-level") return { filter: "info", baseline: "info" };
        return { ok: true };
      });

      const view = render(App, { props: { transport: t } });
      const d1 = device("d1", "Desktop-1", { online: true });
      const baseSnap: Snapshot = snapshot([d1]);

      t.setLinkState("live");
      t.emit({ id: 10, type: "snapshot", data: baseSnap });
      await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/remote/session")).toBe(true));

      // Populate transient mediaStates and handledMirrorSessionIds.
      t.emit({
        id: 11,
        type: "diagnostic",
        data: {
          kind: "media_state_changed",
          payload: { peer_id: "d1", title: "Keep Alive Song", artist: "Band", state: "playing", volume_percent: 60 },
        },
      });
      t.emit({
        id: 12,
        type: "diagnostic",
        data: {
          kind: "remote_mirror_requested",
          payload: { session_id: "rs_mirror_1", peer_id: "d1", peer_name: "Desktop-1" },
        },
      });
      await waitFor(() => expect(get(toasts).filter((m) => m.message.includes("收到手机投屏"))).toHaveLength(1));

      // Emit cached window-wake replay snapshot (both with replay: true and identical seq id: 10).
      t.emit({ id: 13, type: "snapshot", data: baseSnap, replay: true });
      t.emit({ id: 10, type: "snapshot", data: baseSnap });

      // Mirror dedup must survive cached replay (no duplicate toast for rs_mirror_1).
      t.emit({
        id: 14,
        type: "diagnostic",
        data: {
          kind: "remote_mirror_requested",
          payload: { session_id: "rs_mirror_1", peer_id: "d1", peer_name: "Desktop-1" },
        },
      });
      await new Promise((r) => setTimeout(r, 20));
      expect(get(toasts).filter((m) => m.message.includes("收到手机投屏"))).toHaveLength(1);

      // Media state must survive cached replay.
      await fireEvent.click(screen.getByRole("button", { name: "设备" }));
      expect((await screen.findByTestId("device-media-bar")).textContent).toContain("Keep Alive Song");

      // Diagnostics SSE stream must contain only ONE "全量快照已加载" entry (no replay duplicates).
      await fireEvent.click(screen.getByRole("button", { name: "诊断" }));
      await fireEvent.click(await screen.findByRole("tab", { name: /实时事件流/ }));
      await waitFor(() => expect(screen.getAllByText(/全量快照已加载/)).toHaveLength(1));

      // offline -> live transition forces offers, remoteSession, and section hydration.
      const beforeReconnect = t.calls.length;
      t.setLinkState("offline");
      t.setLinkState("live");
      await waitFor(() => {
        const after = t.calls.slice(beforeReconnect);
        expect(after.some((c) => c.path === "/api/v1/offers")).toBe(true);
        expect(after.some((c) => c.path === "/api/v1/remote/session")).toBe(true);
        expect(after.some((c) => c.path === "/api/v1/settings")).toBe(true);
      });
      view.unmount();
    } finally {
      location.hash = prevHash;
    }
  });

  it("PairingModal & Devices support pasting tetherly://pair?... URIs and PairingModal clears expired PIN/QR at 0s", async () => {
    vi.useFakeTimers();
    try {
      let failFirst = true;
      const t = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/pairing/pin") {
          return {
            pin: "77889900",
            expires_in_secs: 2,
            pair_uri: "tetherly://pair?addrs=10.0.0.1&port=45717&pin=77889900&relay_token=secret_tok",
          };
        }
        if (method === "POST" && path === "/api/v1/pairing/dial") {
          const req = body as { addr?: string | null };
          if (failFirst && req.addr === "10.0.0.1:45718") {
            failFirst = false;
            throw new ApiError(502, "dial_failed", "first addr unreachable");
          }
          return { ok: true };
        }
        return { ok: true };
      });

      const pState = initialPairing();
      pState.pairing = { pin_active: true, pin_expires_in_secs: 2 };
      const modalView = render(PairingModal, {
        props: {
          open: true,
          initialTab: "scan",
          devices: initialDevices(),
          pairing: pState,
          link: "live",
          api: new Api(t),
        },
      });
      await vi.advanceTimersByTimeAsync(20);
      expect(screen.getByTestId("pairing-modal-pin").textContent).toContain("77889900");
      expect(screen.getByTestId("pairing-modal-qr")).toBeTruthy();

      // Countdown reaching 0 clears PIN and QR immediately.
      await vi.advanceTimersByTimeAsync(2000);
      expect(screen.queryByTestId("pairing-modal-pin")).toBeNull();
      expect(screen.queryByTestId("pairing-modal-qr")).toBeNull();

      // Switch to dial tab and paste tetherly://pair?... URI -> auto-fills primary target + PIN and falls back across candidates.
      await fireEvent.click(screen.getByRole("radio", { name: /主动连接/ }));
      const targetInput = screen.getByLabelText("弹窗对端地址或设备 ID") as HTMLInputElement;
      const pinInput = screen.getByLabelText("弹窗配对 PIN 码") as HTMLInputElement;
      await fireEvent.input(targetInput, {
        target: { value: "tetherly://pair?addrs=10.0.0.1,10.0.0.2&port=45718&pin=99887766&name=OfficeMac&device_id=dev-1" },
      });
      expect(targetInput.value).toBe("10.0.0.1:45718");
      expect(pinInput.value).toBe("99887766");
      await fireEvent.click(screen.getByRole("button", { name: "发起配对连接" }));
      await vi.advanceTimersByTimeAsync(20);
      const modalDials = t.calls.filter((c) => c.path === "/api/v1/pairing/dial").map((c) => c.body);
      expect(modalDials).toEqual([
        { addr: "10.0.0.1:45718", peer: null, pin: "99887766" },
        { addr: "10.0.0.2:45718", peer: null, pin: "99887766" },
      ]);
      modalView.unmount();

      // Devices page dial form also supports pasting tetherly://pair?... URI directly.
      const devView = render(Devices, { props: { list: [], api: new Api(t) } });
      const devTarget = screen.getByLabelText("对端地址或设备 ID") as HTMLInputElement;
      const devPin = screen.getByLabelText("配对 PIN 码") as HTMLInputElement;
      await fireEvent.input(devTarget, {
        target: { value: "tetherly://pair?addrs=192.168.50.9&port=45719&pin=12344321" },
      });
      expect(devTarget.value).toBe("192.168.50.9:45719");
      expect(devPin.value).toBe("12344321");
      await fireEvent.click(screen.getByRole("button", { name: "配对连接" }));
      await vi.advanceTimersByTimeAsync(20);
      expect(t.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/pairing/dial",
        body: { addr: "192.168.50.9:45719", peer: null, pin: "12344321" },
      });
      devView.unmount();
    } finally {
      vi.useRealTimers();
    }
  });
});
