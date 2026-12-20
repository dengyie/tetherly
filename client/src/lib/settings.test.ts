// Settings page over the MockTransport-backed Api: switches and the name
// form must become the exact PATCH the daemon expects, and controls stay
// focusable while a save is in flight (aria-busy, never `disabled`).
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { describe, expect, it } from "vitest";
import Settings from "../routes/Settings.svelte";
import { Api } from "./api/client";
import { classifyRelayEndpoint, hasRelayTokenConfigured, toggleRelayTlsAddr } from "./relay";
import { isUpdateTerminalTransition, patchUpdateStatusFromEvent } from "./updateStatus";
import { MockTransport } from "./transport/mock";
import type { Settings as SettingsData } from "./api/gen/api";
import type { Transport } from "./transport/transport";

const settings = (over: Partial<SettingsData> = {}): SettingsData => ({
  general: { name: "mac-studio", advertise: true, reconnect: true, loopback_only: false, overlay_enabled: true, tray_owner: "daemon" },
  transfer: { auto_accept: false },
  ...over,
});

function mount(data: SettingsData | null = settings(), responder?: () => unknown) {
  const t = new MockTransport(responder);
  render(Settings, { data, api: new Api(t) });
  return t;
}

describe("settings page", () => {
  it("PATCHes switches and the trimmed node name, skipping a no-op save", async () => {
    const t = mount();
    await fireEvent.click(screen.getByRole("switch", { name: "mDNS 广播" }));
    await fireEvent.click(screen.getByRole("switch", { name: "自动接收文件" }));
    const name = screen.getByLabelText("节点名称") as HTMLInputElement;
    await fireEvent.submit(name.closest("form")!);
    await fireEvent.input(name, { target: { value: "  studio-2  " } });
    await fireEvent.submit(name.closest("form")!);
    expect(t.calls).toEqual([
      { method: "GET", path: "/api/v1/input/gesture", body: undefined },
      { method: "PATCH", path: "/api/v1/settings", body: { advertise: false } },
      { method: "PATCH", path: "/api/v1/settings", body: { auto_accept: true } },
      { method: "PATCH", path: "/api/v1/settings", body: { name: "studio-2" } },
    ]);
  });

  it("PATCHes a remapped gesture binding and echoes the map back", async () => {
    const t = mount();
    // The gesture map self-fetches on mount; flush before the selects exist.
    await new Promise((r) => setTimeout(r, 0));
    const sel = screen.getByRole("combobox", { name: "四指左滑动作" }) as HTMLSelectElement;
    sel.value = "app_switch_next";
    await fireEvent.change(sel);
    expect(t.calls).toEqual([
      { method: "GET", path: "/api/v1/input/gesture", body: undefined },
      { method: "PATCH", path: "/api/v1/input/gesture", body: { swipe4_left: "app_switch_next" } },
    ]);
  });

  it("keeps a focused switch enabled while its PATCH is pending", async () => {
    const t = mount(settings(), () => new Promise(() => {}));
    const sw = screen.getByRole("switch", { name: "自动重连" }) as HTMLButtonElement;
    sw.focus();
    await fireEvent.click(sw);
    expect(t.calls.filter((c) => c.method === "PATCH")).toHaveLength(1);
    expect(sw.disabled).toBe(false);
    expect(sw.getAttribute("aria-busy")).toBe("true");
    expect(document.activeElement).toBe(sw);
  });

  it("shows a waiting state before the first settings.changed", () => {
    mount(null);
    // One placeholder per card (常规 + 传输) until the store fills.
    expect(screen.getAllByText("等待设置数据…")).toHaveLength(2);
  });

  it("renders 开机自启 toggle when transport provides autostartGet/Set and updates state", async () => {
    let autostartState = false;
    const setCalls: boolean[] = [];
    const base = new MockTransport();
    const t: Transport = {
      request: (m, p, b) => base.request(m, p, b),
      subscribe: (l, o, s) => base.subscribe(l, o, s),
      autostartGet: async () => autostartState,
      autostartSet: async (enabled: boolean) => {
        setCalls.push(enabled);
        autostartState = enabled;
        return autostartState;
      },
    };
    render(Settings, { data: settings(), api: new Api(t), transport: t });

    const sw = await screen.findByRole("switch", { name: "开机自启" });
    expect(sw.getAttribute("aria-checked")).toBe("false");
    await fireEvent.click(sw);
    await waitFor(() => expect(setCalls).toEqual([true]));
    expect(sw.getAttribute("aria-checked")).toBe("true");
  });

  it("exposes accessible policy selects, auto_clear_timeout_secs, and autoAccept.max_file_size", async () => {
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/policy/auto-accept") {
        return {
          enabled: true,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          max_file_size: 10 * 1024 * 1024,
          auto_accepted_count: 3,
        };
      }
      if (method === "PATCH" && path === "/api/v1/policy/auto-accept") {
        return {
          enabled: true,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          max_file_size: (body as { max_file_size: number | null }).max_file_size ?? undefined,
          auto_accepted_count: 3,
        };
      }
      if (method === "GET" && path === "/api/v1/clip/policy") {
        return {
          mode: "auto",
          sensitive_guard: true,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          max_payload_bytes: 65536,
          auto_clear_timeout_secs: 60,
          auto_synced_out_count: 1,
          auto_synced_in_count: 2,
          sensitive_blocked_count: 0,
        };
      }
      if (method === "PATCH" && path === "/api/v1/clip/policy") {
        return {
          mode: "auto",
          sensitive_guard: true,
          allowed_groups: [],
          allowed_tags: [],
          allowed_types: [],
          max_payload_bytes: 65536,
          auto_clear_timeout_secs: 60,
          auto_synced_out_count: 1,
          auto_synced_in_count: 2,
          sensitive_blocked_count: 0,
          ...(body as Record<string, unknown>),
        };
      }
      if (method === "GET" && path === "/api/v1/notify/config") {
        return {
          config: { banners_enabled: true, dnd_mode: "off", sound_enabled: true, mask_otp: true, allow_otp_in_dnd: false },
          totals: { dispatched: 0, suppressed: 0 },
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t) });
    await fireEvent.click(screen.getByRole("tab", { name: /同步与通知策略/ }));

    const clipSelect = await screen.findByLabelText("剪贴板同步模式");
    const dndSelect = screen.getByLabelText("免打扰模式");
    expect((clipSelect as HTMLSelectElement).value).toBe("auto");
    expect((dndSelect as HTMLSelectElement).value).toBe("off");

    const autoClearInput = screen.getByLabelText("剪贴板自动清除秒数") as HTMLInputElement;
    expect(autoClearInput.value).toBe("60");
    await fireEvent.input(autoClearInput, { target: { value: "120" } });
    await fireEvent.submit(autoClearInput.closest("form")!);

    const maxFileInput = screen.getByLabelText("自动接收单文件大小上限（MB）") as HTMLInputElement;
    expect(maxFileInput.value).toBe("10");
    await fireEvent.input(maxFileInput, { target: { value: "25" } });
    await fireEvent.submit(maxFileInput.closest("form")!);

    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/clip/policy",
      body: { auto_clear_timeout_secs: 120 },
    });
    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/policy/auto-accept",
      body: { max_file_size: 25 * 1024 * 1024 },
    });

    await fireEvent.click(screen.getByRole("button", { name: "不限制" }));
    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/policy/auto-accept",
      body: { max_file_size: null },
    });
  });

  it("defers /api/v1/relay until network tab and refreshes on relay_status diagnostic SSE", async () => {
    let connected = false;
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/relay") {
        return {
          enabled: true,
          connected,
          addr: "relay.example.com:45721",
          has_token: false,
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await new Promise((r) => setTimeout(r, 0));
    expect(t.calls.some((c) => c.path === "/api/v1/relay")).toBe(false);

    await fireEvent.click(screen.getByRole("tab", { name: /网络与中继/ }));
    expect(await screen.findByText("未连接")).toBeTruthy();
    expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/relay")).toHaveLength(1);

    connected = true;
    t.emit({
      id: 10,
      type: "diagnostic",
      data: { kind: "relay_status", payload: { enabled: true, connected: true } },
    });

    await waitFor(() => expect(screen.getByText("已连接")).toBeTruthy());
    expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/relay")).toHaveLength(2);
  });

  it("defers /api/v1/system/update until maintenance tab and handles check/config/apply + ProgressBar", async () => {
    let phase = "available";
    let autoCheck = true;
    let autoInstall = true;
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/system/update") {
        return {
          repo: "dengyie/tetherly",
          current_version: "0.6.5",
          phase,
          auto_check: autoCheck,
          auto_install: autoInstall,
          check_interval_secs: 21600,
          can_self_update: true,
          update_available: phase !== "up_to_date",
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          release_url: "https://github.com/dengyie/tetherly/releases/tag/v0.6.6",
          active_asset: phase === "downloading" ? "tetherly-windows-x86_64.exe" : undefined,
          bytes_downloaded: phase === "downloading" ? 10 * 1024 * 1024 : 0,
          bytes_total: phase === "downloading" ? 20 * 1024 * 1024 : 0,
        };
      }
      if (method === "PATCH" && path === "/api/v1/system/update") {
        const p = body as { auto_check?: boolean; auto_install?: boolean };
        if (typeof p.auto_check === "boolean") autoCheck = p.auto_check;
        if (typeof p.auto_install === "boolean") autoInstall = p.auto_install;
        return {
          repo: "dengyie/tetherly",
          current_version: "0.6.5",
          phase,
          auto_check: autoCheck,
          auto_install: autoInstall,
          check_interval_secs: 21600,
          can_self_update: true,
          update_available: true,
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          bytes_downloaded: 0,
          bytes_total: 0,
        };
      }
      if (method === "POST" && path === "/api/v1/system/update/check") {
        return {
          repo: "dengyie/tetherly",
          current_version: "0.6.5",
          phase: "available",
          auto_check: autoCheck,
          auto_install: autoInstall,
          check_interval_secs: 21600,
          can_self_update: true,
          update_available: true,
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          bytes_downloaded: 0,
          bytes_total: 0,
        };
      }
      if (method === "POST" && path === "/api/v1/system/update/apply") {
        phase = "downloading";
        return {
          repo: "dengyie/tetherly",
          current_version: "0.6.5",
          phase: "downloading",
          auto_check: autoCheck,
          auto_install: autoInstall,
          check_interval_secs: 21600,
          can_self_update: true,
          update_available: true,
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          active_asset: "tetherly-windows-x86_64.exe",
          bytes_downloaded: 10 * 1024 * 1024,
          bytes_total: 20 * 1024 * 1024,
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await new Promise((r) => setTimeout(r, 0));
    expect(t.calls.some((c) => c.path === "/api/v1/system/update")).toBe(false);

    await fireEvent.click(screen.getByRole("tab", { name: /维护与更新/ }));
    expect(await screen.findByText(/v0\.6\.5/)).toBeTruthy();
    expect(screen.getByText(/最新 v0\.6\.6/)).toBeTruthy();

    // Release URL must be rendered as a button (never <a href>) so middle-click/Ctrl-click cannot bypass HTTPS validation.
    const releaseBtn = screen.getByRole("button", { name: /GitHub Release/ });
    expect(releaseBtn.tagName).toBe("BUTTON");
    expect(document.querySelector('a[href*="github.com/dengyie/tetherly"]')).toBeNull();
    const prevTauri = (globalThis as { __TAURI__?: unknown }).__TAURI__;
    const openedUrls: string[] = [];
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async (cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "open_external_url" && typeof args?.url === "string") {
            openedUrls.push(args.url);
          }
          return null;
        },
      },
      event: { listen: async () => () => {} },
    };
    try {
      await fireEvent.click(releaseBtn);
      await waitFor(() =>
        expect(openedUrls).toEqual(["https://github.com/dengyie/tetherly/releases/tag/v0.6.6"]),
      );
    } finally {
      (globalThis as { __TAURI__?: unknown }).__TAURI__ = prevTauri;
    }

    await fireEvent.click(screen.getByRole("switch", { name: "自动检查更新" }));
    expect(t.calls).toContainEqual({
      method: "PATCH",
      path: "/api/v1/system/update",
      body: { auto_check: false },
    });

    await fireEvent.click(screen.getByRole("button", { name: "检查更新" }));
    expect(t.calls).toContainEqual({
      method: "POST",
      path: "/api/v1/system/update/check",
      body: {},
    });

    await fireEvent.click(screen.getByRole("button", { name: /立即更新/ }));
    await fireEvent.click(await screen.findByRole("button", { name: "立即更新" }));
    expect(t.calls).toContainEqual({
      method: "POST",
      path: "/api/v1/system/update/apply",
      body: { tag: "v0.6.6" },
    });

    await waitFor(() => expect(screen.getByRole("progressbar")).toBeTruthy());
  });

  it("classifies relay TLS vs plaintext TCP, warns when plaintext uses a token, and converts to relay+tls://", async () => {
    expect(classifyRelayEndpoint("relay.example.com:45721")).toEqual({
      configured: true,
      transport: "plaintext",
      hostPort: "relay.example.com:45721",
    });
    expect(classifyRelayEndpoint("relay+tls://relay.example.com:45722")).toEqual({
      configured: true,
      transport: "tls",
      scheme: "relay+tls",
      hostPort: "relay.example.com:45722",
    });
    expect(toggleRelayTlsAddr("relay.example.com:45721")).toBe("relay+tls://relay.example.com:45722");
    expect(toggleRelayTlsAddr("relay+tls://relay.example.com:45722")).toBe("relay.example.com:45721");
    expect(toggleRelayTlsAddr("http://bad.example.com:45721")).toBe("relay+tls://bad.example.com:45722");
    expect(hasRelayTokenConfigured({ has_token: false }, "  ")).toBe(false);
    expect(hasRelayTokenConfigured({ has_token: true }, "")).toBe(true);

    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/relay") {
        return {
          enabled: true,
          addr: "relay.example.com:45721",
          has_token: true,
          connected: true,
          last_error: null,
        };
      }
      if (method === "PATCH" && path === "/api/v1/relay") {
        const p = body as { addr?: string };
        return {
          enabled: true,
          addr: p.addr ?? "relay+tls://relay.example.com:45722",
          has_token: true,
          connected: true,
          last_error: null,
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await fireEvent.click(screen.getByRole("tab", { name: /网络与中继/ }));

    expect(await screen.findByTestId("relay-transport-badge")).toBeTruthy();
    expect(screen.getByTestId("relay-transport-badge").textContent?.trim()).toBe("明文 TCP");
    expect(screen.getByTestId("relay-plaintext-token-warning")).toBeTruthy();

    await fireEvent.click(screen.getByTestId("relay-tls-toggle"));
    const addrInput = screen.getByLabelText("中继服务器地址") as HTMLInputElement;
    expect(addrInput.value).toBe("relay+tls://relay.example.com:45722");
    expect(screen.getByTestId("relay-transport-badge").textContent?.trim()).toBe("TLS 1.3");
    expect(screen.queryByTestId("relay-plaintext-token-warning")).toBeNull();

    await fireEvent.click(screen.getByRole("button", { name: "保存配置" }));
    await waitFor(() =>
      expect(t.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/relay",
        body: { addr: "relay+tls://relay.example.com:45722" },
      }),
    );
  });

  it("patches update status directly from update_status_changed SSE without GET storm during download", async () => {
    expect(isUpdateTerminalTransition("downloading", "downloading")).toBe(false);
    expect(isUpdateTerminalTransition("downloading", "verifying")).toBe(false);
    expect(isUpdateTerminalTransition("downloading", "up_to_date")).toBe(true);
    expect(isUpdateTerminalTransition("downloading", "error")).toBe(true);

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
          update_available: phase !== "up_to_date",
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          active_asset: "tetherly-windows-x86_64.exe",
          bytes_downloaded: 1024 * 1024,
          bytes_total: 10 * 1024 * 1024,
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await fireEvent.click(screen.getByRole("tab", { name: /维护与更新/ }));
    await waitFor(() => expect(screen.getByRole("progressbar")).toBeTruthy());
    expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(1);

    // Emit 10 rapid 250ms-style download progress SSE ticks
    for (let i = 2; i <= 10; i += 1) {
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
            bytes_downloaded: i * 1024 * 1024,
            bytes_total: 10 * 1024 * 1024,
          },
        },
      });
    }
    await waitFor(() => expect(screen.getByText(/10\.0 MB \/ 10\.0 MB/)).toBeTruthy());
    // Still only the initial 1 GET!
    expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(1);

    // Terminal transition triggers exactly 1 refresh GET for full metadata
    phase = "up_to_date";
    t.emit({
      id: 11,
      type: "diagnostic",
      data: {
        kind: "update_status_changed",
        payload: {
          phase: "up_to_date",
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          update_available: false,
          bytes_downloaded: 10 * 1024 * 1024,
          bytes_total: 10 * 1024 * 1024,
        },
      },
    });
    await waitFor(() =>
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(2),
    );
    expect(patchUpdateStatusFromEvent(null, { phase: "downloading" })).toBeNull();
  });

  it("loads & patches handoff/media policies, warns on plaintext relay without token, and explains Admin 403", async () => {
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/clip/policy") {
        return { mode: "auto", sensitive_guard: false, allowed_groups: [], allowed_tags: [], allowed_types: [], max_payload_bytes: 1048576, auto_synced_out_count: 0, auto_synced_in_count: 0, sensitive_blocked_count: 0 };
      }
      if (method === "GET" && path === "/api/v1/notify/config") {
        return { config: { banners_enabled: true, dnd_mode: "off", mask_otp: true, allowed_apps: [], blocked_apps: [] }, dnd: null };
      }
      if (method === "GET" && path === "/api/v1/handoff/policy") {
        return { action: "prompt_only", allowed_groups: [], allowed_tags: [], allowed_types: [], max_inbox_entries: 32 };
      }
      if (method === "PATCH" && path === "/api/v1/handoff/policy") {
        return { action: "prompt_only", allowed_groups: [], allowed_tags: [], allowed_types: [], max_inbox_entries: 32, ...(body as Record<string, unknown>) };
      }
      if (method === "GET" && path === "/api/v1/media/policy") {
        return { mode: "allow", allowed_groups: [], allowed_tags: [], allowed_types: [], max_volume_limit: 80, allow_seek: true };
      }
      if (method === "PATCH" && path === "/api/v1/media/policy") {
        return { mode: "allow", allowed_groups: [], allowed_tags: [], allowed_types: [], max_volume_limit: 80, allow_seek: true, ...(body as Record<string, unknown>) };
      }
      if (method === "GET" && path === "/api/v1/relay") {
        return { enabled: true, addr: "relay.example.com:45721", has_token: false, connected: true, last_error: null };
      }
      if (method === "POST" && path === "/api/v1/system/restart") {
        throw Object.assign(new Error("forbidden"), { status: 403, code: "forbidden" });
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await fireEvent.click(screen.getByRole("tab", { name: /同步与通知策略/ }));
    const handoffSel = (await screen.findByLabelText("接力到达处理方式")) as HTMLSelectElement;
    expect(handoffSel.value).toBe("prompt_only");
    handoffSel.value = "auto_open";
    await fireEvent.change(handoffSel);
    expect(t.calls).toContainEqual({ method: "PATCH", path: "/api/v1/handoff/policy", body: { action: "auto_open" } });

    const mediaModeSel = screen.getByLabelText("远端媒体控制权限") as HTMLSelectElement;
    mediaModeSel.value = "disabled";
    await fireEvent.change(mediaModeSel);
    expect(t.calls).toContainEqual({ method: "PATCH", path: "/api/v1/media/policy", body: { mode: "disabled" } });

    await fireEvent.click(screen.getByRole("tab", { name: /网络与中继/ }));
    expect(await screen.findByTestId("relay-plaintext-warning")).toBeTruthy();

    await fireEvent.click(screen.getByRole("tab", { name: /维护与更新/ }));
    await fireEvent.click(await screen.findByRole("button", { name: "重启 Daemon" }));
    await fireEvent.click(await screen.findByRole("button", { name: "立即重启" }));
    await waitFor(() => expect(t.calls.some((c) => c.path === "/api/v1/system/restart")).toBe(true));
    const { toasts } = await import("./ui/toast");
    const { get } = await import("svelte/store");
    await waitFor(() => expect(get(toasts).some((m) => m.type === "error" && m.message.includes("api.token"))).toBe(true));
  });

  it("queues a follow-up update GET when update_status_changed arrives while initial fetch is in flight", async () => {
    let resolveInitial!: (v: unknown) => void;
    let callCount = 0;
    const t = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/system/update") {
        callCount += 1;
        if (callCount === 1) {
          return new Promise((resolve) => {
            resolveInitial = resolve;
          });
        }
        return {
          repo: "dengyie/tetherly",
          current_version: "0.6.5",
          phase: "ready",
          auto_check: true,
          auto_install: true,
          check_interval_secs: 21600,
          can_self_update: true,
          update_available: true,
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          active_asset: "tetherly-windows-x86_64.exe",
        };
      }
      return {};
    });

    render(Settings, { data: settings(), api: new Api(t), transport: t });
    await fireEvent.click(screen.getByRole("tab", { name: /维护与更新/ }));
    await waitFor(() =>
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(1),
    );

    // Event arrives BEFORE initial GET finishes (updateStatus is still null & updateLoading is true)
    t.emit({
      id: 1,
      type: "diagnostic",
      data: {
        kind: "update_status_changed",
        payload: {
          phase: "downloading",
          latest_tag: "v0.6.6",
          latest_version: "0.6.6",
          update_available: true,
        },
      },
    });

    // Resolve initial GET with stale state -> pendingUpdateRefresh must fire follow-up GET!
    resolveInitial({
      repo: "dengyie/tetherly",
      current_version: "0.6.5",
      phase: "idle",
      auto_check: true,
      auto_install: true,
      check_interval_secs: 21600,
      can_self_update: true,
      update_available: false,
    });

    await waitFor(() =>
      expect(t.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/system/update")).toHaveLength(2),
    );
    expect(await screen.findByText("最新 v0.6.6")).toBeTruthy();
    expect(screen.getByRole("button", { name: /立即更新到 v0\.6\.6/ })).toBeTruthy();
  });
});
