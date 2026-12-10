// Layout editor over the MockTransport-backed Api: every edit must become
// exactly the topology request the daemon expects; the page itself stays
// store-driven (no local mutation of `data`).
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { describe, expect, it, vi } from "vitest";
import Layout from "../routes/Layout.svelte";
import { Api } from "./api/client";
import { MockTransport } from "./transport/mock";
import type { Device, Layout as LayoutData } from "./api/gen/api";
import type { DevicesState } from "./stores/devices";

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

const layout = (over: Partial<LayoutData> = {}): LayoutData => ({
  display: { width: 2560, height: 1440, scale_factor: 2 },
  display_auto: true,
  edges: [
    { edge: "left", peer: null },
    { edge: "right", peer: "d1" },
    { edge: "top", peer: null },
    { edge: "bottom", peer: null },
  ],
  config: {
    resistance_px: 40,
    delay_ms: 150,
    corner_lock_size_px: 20,
    wrap_around: false,
    redundancy_band_px: 6,
    slow_dwell_ms: 200,
    fast_push_delta_px: 30,
    entry_return_grace_ms: 300,
    remote_speed_percent: 100,
  },
  policy: { enabled: true, allow_inbound_control: true, auto_link_paired_peers: false },
  ...over,
});

function mountLayout(data: LayoutData | null = layout(), responder?: () => unknown) {
  const t = new MockTransport(responder);
  const devices: DevicesState = {
    byId: new Map([
      ["d1", device("d1", "WIN")],
      ["d2", device("d2", "PAD", { online: false })],
      ["d3", device("d3", "BAD", { blocked: true, trusted: false })],
    ]),
    loaded: true,
  };
  render(Layout, { data, devices, api: new Api(t) });
  return t;
}

describe("layout editor", () => {
  it("resolves edge peers to device names and shows the display", () => {
    mountLayout();
    expect(screen.getByTestId("layout-display").textContent).toContain("2560 × 1440");
    expect(screen.getByTestId("layout-display").textContent).toContain("缩放 200%");
    expect(screen.getByTestId("layout-display").textContent).toContain("自动检测");
    expect(screen.queryByRole("button", { name: /恢复自动/ })).toBeNull();
    const right = screen.getByRole("group", { name: "右侧" });
    expect(right.textContent).toContain("WIN");
    expect(screen.getByRole("group", { name: "左侧" }).textContent).toContain("未配置");
    expect(screen.getByText(/已连接 1 \/ 4/)).toBeTruthy();
  });

  it("picks a device for an empty edge and POSTs topology/links", async () => {
    const t = mountLayout();
    await fireEvent.click(screen.getByRole("button", { name: /左侧 · 未配置/ }));
    const menu = screen.getByRole("menu");
    // Blocked devices are not offered.
    expect(menu.textContent).not.toContain("BAD");
    await fireEvent.click(screen.getByRole("menuitem", { name: /PAD/ }));
    expect(t.calls).toEqual([{ method: "POST", path: "/api/v1/topology/links", body: { edge: "left", peer: "d2" } }]);
  });

  it("unlinks an edge via POST topology/unlinks", async () => {
    const t = mountLayout();
    await fireEvent.click(screen.getByRole("button", { name: "断开右侧" }));
    expect(t.calls).toEqual([{ method: "POST", path: "/api/v1/topology/unlinks", body: { edge: "right" } }]);
  });

  it("drops a dragged device chip onto an edge", async () => {
    const t = mountLayout();
    const top = screen.getByRole("group", { name: "上侧" });
    const dt = { getData: () => "d1", setData: () => {}, effectAllowed: "" };
    await fireEvent.drop(top, { dataTransfer: dt });
    expect(t.calls).toEqual([{ method: "POST", path: "/api/v1/topology/links", body: { edge: "top", peer: "d1" } }]);
  });

  it("commits config sliders on change and policy switches via PATCH", async () => {
    const t = mountLayout();
    const slider = screen.getByLabelText("推动阻力") as HTMLInputElement;
    slider.value = "80";
    await fireEvent.change(slider);
    await fireEvent.click(screen.getByRole("switch", { name: "边缘环绕" }));
    await fireEvent.click(screen.getByRole("switch", { name: "允许被远端控制" }));
    expect(t.calls).toEqual([
      { method: "PATCH", path: "/api/v1/topology/config", body: { resistance_px: 80 } },
      { method: "PATCH", path: "/api/v1/topology/config", body: { wrap_around: true } },
      { method: "PATCH", path: "/api/v1/topology/policy", body: { allow_inbound_control: false } },
    ]);
  });

  it("keeps sliders and switches focusable while a PATCH is in flight", async () => {
    // A pending request must not `disabled` the control the user is on:
    // Chrome blurs disabled elements, so the next ArrowLeft/Space would be lost.
    const t = mountLayout(layout(), () => new Promise(() => {}));
    const slider = screen.getByLabelText("推动阻力") as HTMLInputElement;
    slider.focus();
    slider.value = "45";
    await fireEvent.change(slider);
    expect(t.calls).toHaveLength(1);
    expect(slider.disabled).toBe(false);
    expect(slider.getAttribute("aria-busy")).toBe("true");
    expect(document.activeElement).toBe(slider);
    const sw = screen.getByRole("switch", { name: "边缘环绕" }) as HTMLButtonElement;
    expect(sw.disabled).toBe(false);
    // Buttons that trigger whole-page operations still lock while busy.
    expect((screen.getByRole("button", { name: /同步到对端/ }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("offers 恢复自动 for a manually pinned display and PATCHes display_auto (§221)", async () => {
    const t = mountLayout(layout({ display_auto: false }));
    expect(screen.getByTestId("layout-display").textContent).toContain("手动设置");
    await fireEvent.click(screen.getByRole("button", { name: /恢复自动/ }));
    expect(t.calls).toEqual([{ method: "PATCH", path: "/api/v1/topology/config", body: { display_auto: true } }]);
  });

  it("syncs topology to peers", async () => {
    const t = mountLayout();
    await fireEvent.click(screen.getByRole("button", { name: /同步到对端/ }));
    expect(t.calls).toEqual([{ method: "POST", path: "/api/v1/topology/sync", body: undefined }]);
  });

  it("shows a waiting state before the first layout.changed", () => {
    mountLayout(null);
    expect(screen.getByText("等待布局数据…")).toBeTruthy();
  });

  it("prefers d.alias || d.name everywhere and closes edge picker on Escape and outside click", async () => {
    const t = new MockTransport();
    const devices: DevicesState = {
      byId: new Map([
        ["d1", device("d1", "WIN-RAW", { alias: "办公台式机" })],
        ["d2", device("d2", "PAD-RAW", { alias: "客厅平板" })],
      ]),
      loaded: true,
    };
    render(Layout, { data: layout(), devices, api: new Api(t) });

    expect(screen.getByRole("group", { name: "右侧" }).textContent).toContain("办公台式机");
    const chip = document.querySelector('[data-device-chip="d2"]');
    expect(chip?.textContent).toContain("客厅平板");

    // Canvas is responsive full-width rather than fixed 560px max width.
    const canvas = screen.getByTestId("spatial-canvas");
    expect(canvas.className).toContain("max-w-full");

    await fireEvent.click(screen.getByRole("button", { name: /左侧 · 未配置/ }));
    expect(screen.getByRole("menu").textContent).toContain("客厅平板");

    // Escape closes dropdown.
    await fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("menu")).toBeNull();

    // Outside click closes dropdown.
    await fireEvent.click(screen.getByRole("button", { name: /左侧 · 未配置/ }));
    expect(screen.getByRole("menu")).toBeTruthy();
    await fireEvent.click(document.body);
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("renders input policy keymap and hotkey_release_enabled controls and PATCHes /api/v1/input/policy", async () => {
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/input/policy") {
        return {
          enabled: true,
          allow_inbound_control: true,
          allow_keyboard: true,
          allow_mouse: true,
          hotkey_release_enabled: true,
          idle_timeout_secs: 0,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          keymap: "auto",
          wheel_speed: 1.0,
          lock_mode: "outbound_only",
          crossing_modifier: "none",
          auto_lock_fullscreen: false,
        };
      }
      if (method === "PATCH" && path === "/api/v1/input/policy") {
        return {
          enabled: true,
          allow_inbound_control: true,
          allow_keyboard: true,
          allow_mouse: true,
          hotkey_release_enabled: true,
          idle_timeout_secs: 0,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          keymap: "auto",
          wheel_speed: 1.0,
          lock_mode: "outbound_only",
          crossing_modifier: "none",
          auto_lock_fullscreen: false,
          ...(body as Record<string, unknown>),
        };
      }
      return {};
    });
    const devices: DevicesState = {
      byId: new Map([["d1", device("d1", "WIN")]]),
      loaded: true,
    };
    const system = {
      system: {
        device_id: "self",
        name: "mac",
        platform: "macos",
        version: "0.6.4",
        api: 1,
        pid: 1,
        uptime_secs: 10,
        ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
        peers: { live: 1, trusted: 1 },
        caps: [],
        features: [],
        lan_only: false,
      },
    };
    render(Layout, { data: layout(), devices, system, api: new Api(t) });

    const keymapSelect = await screen.findByLabelText("按键映射策略");
    expect((keymapSelect as HTMLSelectElement).value).toBe("auto");
    await fireEvent.change(keymapSelect, { target: { value: "mac_to_windows" } });

    const hotkeySwitch = screen.getByRole("switch", { name: "快捷键紧急收回" });
    await fireEvent.click(hotkeySwitch);

    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/input/policy",
      body: { keymap: "mac_to_windows" },
    });
    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/input/policy",
      body: { hotkey_release_enabled: false },
    });
  });

  it("aborts drag on pointercancel without linking, and flushes pendingClientPt on pointerup before rAF", async () => {
    const rafSpy = vi.spyOn(globalThis, "requestAnimationFrame").mockImplementation(() => 1 as unknown as number);
    const cancelSpy = vi.spyOn(globalThis, "cancelAnimationFrame").mockImplementation(() => {});
    try {
      const t = mountLayout();
      const canvas = screen.getByTestId("spatial-canvas");
      const peerNode = screen.getByRole("region", { name: "WIN 屏幕节点" });

      // 1) pointercancel aborts without committing a link.
      await fireEvent.pointerDown(peerNode, { clientX: 100, clientY: 100, pointerId: 1 });
      await fireEvent.pointerMove(canvas, { clientX: 250, clientY: 100 });
      await fireEvent.pointerCancel(canvas);
      expect(t.calls.filter((c) => c.path === "/api/v1/topology/links")).toHaveLength(0);

      // 2) pointermove + immediate pointerup before rAF flushes pendingClientPt and commits link.
      await fireEvent.pointerDown(peerNode, { clientX: 100, clientY: 100, pointerId: 2 });
      await fireEvent.pointerMove(canvas, { clientX: 220, clientY: 100 });
      await fireEvent.pointerUp(canvas);
      await waitFor(() =>
        expect(t.calls.filter((c) => c.path === "/api/v1/topology/links")).toHaveLength(1),
      );
      expect(cancelSpy).toHaveBeenCalled();
    } finally {
      rafSpy.mockRestore();
      cancelSpy.mockRestore();
    }
  });

  it("preserves edge tuning drafts across domainTick updates and stops refreshSpatial timers after unmount", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/topology") {
        return {
          display: { width: 2560, height: 1440, scale_factor: 2 },
          neighbors: [{ peer_id: "d1", peer_edge: "left", offset: 15 }],
          neighbor_edges: ["right"],
          config: layout().config,
          peer_count: 1,
        };
      }
      return {};
    });
    const devices: DevicesState = {
      byId: new Map([["d1", device("d1", "WIN")]]),
      loaded: true,
    };
    const system = {
      system: {
        device_id: "self",
        name: "mac",
        platform: "macos",
        version: "0.6.4",
        api: 1,
        pid: 1,
        uptime_secs: 10,
        ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
        peers: { live: 1, trusted: 1 },
        caps: [],
        features: [],
        lan_only: false,
      },
    };
    const view = render(Layout, { data: layout(), devices, system, api: new Api(t), domainTick: 1 });

    const offsetInput = screen.getByLabelText("边缘像素偏移") as HTMLInputElement;
    const peerEdgeSelect = screen.getByLabelText("对端对接边") as HTMLSelectElement;
    await fireEvent.input(offsetInput, { target: { value: "120" } });
    await fireEvent.change(peerEdgeSelect, { target: { value: "top" } });

    // domainTick bumps -> neighborMeta recomputes, but selectedEdge + peer_id are unchanged -> drafts stay intact.
    await view.rerender({ data: layout(), devices, system, api: new Api(t), domainTick: 2 });
    expect((screen.getByLabelText("边缘像素偏移") as HTMLInputElement).value).toBe("120");
    expect((screen.getByLabelText("对端对接边") as HTMLSelectElement).value).toBe("top");

    // Unmount immediately after domainTick schedules a 250ms timer -> no /topology call fires after unmount.
    const callsBeforeUnmount = t.calls.length;
    view.unmount();
    await new Promise((r) => setTimeout(r, 300));
    expect(t.calls.length).toBe(callsBeforeUnmount);
  });

  it("allows dragging the local screen node in 2D canvas and unlinks old neighbor when attaching to another peer", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/topology") {
        return {
          display: { width: 1470, height: 956, scale_factor: 1 },
          neighbor_edges: ["top"],
          neighbors: [{ peer_id: "d1", peer_edge: "bottom", offset: 0 }],
          config: layout().config,
          peer_count: 2,
        };
      }
      if (method === "GET" && path === "/api/v1/topology/peers") {
        return {
          ok: true,
          count: 2,
          peers: [
            {
              peer_id: "d1",
              peer_alias: "WIN1",
              display: { width: 1920, height: 1080, scale_factor: 1 },
              config: layout().config,
              timestamp_ms: 1,
              neighbors_count: 1,
              neighbor_edges: ["bottom", "right"],
              neighbors: [
                { peer_id: "self", peer_edge: "top", offset: 0 },
                { peer_id: "d2", peer_edge: "left", offset: 0 },
              ],
            },
            {
              peer_id: "d2",
              peer_alias: "WIN2",
              display: { width: 1920, height: 1080, scale_factor: 1 },
              config: layout().config,
              timestamp_ms: 1,
              neighbors_count: 1,
              neighbor_edges: ["left"],
              neighbors: [{ peer_id: "d1", peer_edge: "right", offset: 0 }],
            },
          ],
        };
      }
      return {};
    });
    const devices: DevicesState = {
      byId: new Map([
        ["d1", device("d1", "WIN1")],
        ["d2", device("d2", "WIN2")],
      ]),
      loaded: true,
    };
    const system = {
      system: {
        device_id: "self",
        name: "mac-local",
        platform: "macos",
        version: "0.6.4",
        api: 1,
        pid: 1,
        uptime_secs: 10,
        ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
        peers: { live: 2, trusted: 2 },
        caps: [],
        features: [],
        lan_only: false,
      },
    };
    render(
      Layout,
      {
        data: layout({
          display: { width: 1470, height: 956, scale_factor: 1 },
          edges: [
            { edge: "left", peer: null },
            { edge: "right", peer: null },
            { edge: "top", peer: "d1" },
            { edge: "bottom", peer: null },
          ],
        }),
        devices,
        system,
        api: new Api(t),
      },
    );

    // Wait for debounced refreshSpatial (250ms) so d2 (hop 2 on right of d1) is placed via /topology/peers.
    await waitFor(() =>
      expect(t.calls.some((c) => c.path === "/api/v1/topology/peers")).toBe(true),
    );
    const localNode = await screen.findByRole("region", { name: "mac-local 屏幕节点" });
    await screen.findByRole("region", { name: "WIN2 屏幕节点" });
    expect(localNode.className).toContain("cursor-grab");

    const canvas = screen.getByTestId("spatial-canvas");
    // WIN2 sits top-right (2nd hop); drag local screen right & up alongside WIN2 (`dy = -140, dx = +360`).
    await fireEvent.pointerDown(localNode, { clientX: 100, clientY: 200, pointerId: 11 });
    await fireEvent.pointerMove(canvas, { clientX: 460, clientY: 60 });
    await waitFor(() => expect(screen.getByTestId("snap-preview")).toBeTruthy());
    expect(localNode.textContent).toContain("WIN2");
    await fireEvent.pointerUp(canvas);

    await waitFor(() =>
      expect(
        t.calls.some(
          (c) =>
            c.path === "/api/v1/topology/links" &&
            (c.body as { peer?: string; replace_other_edges?: boolean }).peer === "d2" &&
            (c.body as { replace_other_edges?: boolean }).replace_other_edges === true,
        ),
      ).toBe(true),
    );
    expect(t.calls.some((c) => c.path === "/api/v1/topology/unlinks")).toBe(false);
  });

  it("snaps a wide Windows desktop dragged above Mac with small horizontal shift to top instead of right", async () => {
    const t = new MockTransport();
    const devices: DevicesState = {
      byId: new Map([["d1", device("d1", "DESKTOP-VST7EIE", { alias: "家用台式机" })]]),
      loaded: true,
    };
    const system = {
      system: {
        device_id: "self",
        name: "mac-local",
        platform: "macos",
        version: "0.6.4",
        api: 1,
        pid: 1,
        uptime_secs: 10,
        ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 },
        peers: { live: 1, trusted: 1 },
        caps: [],
        features: [],
        lan_only: false,
      },
    };
    render(Layout, {
      data: layout({
        display: { width: 1470, height: 956, scale_factor: 1 },
        edges: [
          { edge: "left", peer: null },
          { edge: "right", peer: "d1" },
          { edge: "top", peer: null },
          { edge: "bottom", peer: null },
        ],
      }),
      devices,
      system,
      api: new Api(t),
    });

    const canvas = screen.getByTestId("spatial-canvas");
    const winNode = await screen.findByRole("region", { name: "家用台式机 屏幕节点" });
    // Stage width fallback is 760 -> stageScale ~= 0.18; WIN starts right of mac (~+360 stage px).
    // Drag left onto mac's top edge with a moderate horizontal shift (+40px right of center): normalized math keeps it on `top`.
    await fireEvent.pointerDown(winNode, { clientX: 500, clientY: 160, pointerId: 21 });
    await fireEvent.pointerMove(canvas, { clientX: 200, clientY: 60 });
    await fireEvent.pointerUp(canvas);

    await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/topology/links")).toBe(true));
    const linkCall = t.calls.find((c) => c.path === "/api/v1/topology/links")!;
    expect((linkCall.body as { edge: string; peer: string; peer_edge: string })).toMatchObject({
      edge: "top",
      peer: "d1",
      peer_edge: "bottom",
    });

    // Clicking "撤销上次调整" restores the pre-move layout via PUT /api/v1/topology/layout.
    const undoBtn = await screen.findByTestId("undo-layout-btn");
    await fireEvent.click(undoBtn);
    await waitFor(() => expect(t.calls.some((c) => c.method === "PUT" && c.path === "/api/v1/topology/layout")).toBe(true));
  });

  it("shows a warning toast when topology link returns a conflict", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/topology/links") {
        return { ok: true, applied: true, conflict: "右侧邻接与多跳链路冲突" };
      }
      return undefined;
    });
    render(Layout, {
      data: layout(),
      devices: {
        byId: new Map([
          ["d1", device("d1", "WIN")],
          ["d2", device("d2", "PAD", { online: false })],
        ]),
        loaded: true,
      },
      api: new Api(t),
    });

    await fireEvent.click(screen.getByRole("button", { name: /左侧 · 未配置/ }));
    await fireEvent.click(screen.getByRole("menuitem", { name: /PAD/ }));

    await waitFor(() =>
      expect(t.calls.some((c) => c.method === "POST" && c.path === "/api/v1/topology/links")).toBe(true),
    );
    const { toasts } = await import("./ui/toast");
    const { get } = await import("svelte/store");
    expect(get(toasts).some((item) => item.message.includes("右侧邻接与多跳链路冲突"))).toBe(true);
  });
});
