import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import HotkeyRecorder from "./ui/HotkeyRecorder.svelte";
import Tray from "../routes/Tray.svelte";
import Layout from "../routes/Layout.svelte";
import Settings from "../routes/Settings.svelte";
import { Api } from "./api/client";
import { MockTransport } from "./transport/mock";
import type {
  Device,
  HotkeysConfigDto,
  InputPolicyDto,
  Layout as LayoutData,
  Settings as SettingsData,
} from "./api/gen/api";

const makeDevice = (id: string, name: string, over: Partial<Device> = {}): Device => ({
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
  rtt_ms: 4,
  last_seen_ms: null,
  caps: [],
  features: [],
  tags: [],
  group: null,
  ...over,
});

const makeInputPolicy = (over: Partial<InputPolicyDto> = {}): InputPolicyDto => ({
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
  edge: "right",
  wheel_speed: 1,
  lock_mode: "outbound_only",
  crossing_modifier: "none",
  auto_lock_fullscreen: false,
  ...over,
});

const makeHotkeysDto = (over: Partial<HotkeysConfigDto> = {}): HotkeysConfigDto => ({
  toggle_lock: "ctrl+alt+l",
  emergency_reclaim: "ctrl+alt+escape",
  switch_next_peer: undefined,
  sync_clipboard: undefined,
  peer_jumps: [],
  conflicts: [],
  secure_input_holder: undefined,
  hooks_active: true,
  ...over,
});

const makeLayoutData = (): LayoutData => ({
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
});

const makeSettings = (): SettingsData => ({
  general: {
    name: "mac-local",
    advertise: true,
    reconnect: true,
    loopback_only: false,
    overlay_enabled: true,
    tray_owner: "daemon",
  },
  transfer: { auto_accept: false },
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("HotkeyRecorder component", () => {
  it("suspends global hotkeys during capture, ignores IME & bare keys, and emits normalized chord", async () => {
    const t = new MockTransport(() => ({ suspended: true }));
    const api = new Api(t);
    const changes: string[] = [];

    render(HotkeyRecorder, {
      value: "ctrl+alt+l",
      api,
      platform: "macos",
      ariaLabel: "锁定热键",
      onchange: (c) => {
        changes.push(c);
      },
    });

    const recordBtn = screen.getByTestId("hotkey-record-btn");
    expect(recordBtn.textContent).toContain("Ctrl");
    expect(recordBtn.textContent).toContain("Option");
    expect(recordBtn.textContent).toContain("L");

    await fireEvent.click(recordBtn);
    expect(t.calls.some((c) => c.path === "/api/v1/input/hotkeys/suspend" && (c.body as { suspend_ms: number }).suspend_ms === 15000)).toBe(true);

    const captureBtn = await screen.findByTestId("hotkey-capture");

    // Ignore IME composition events
    await fireEvent.keyDown(captureBtn, { key: "k", code: "KeyK", ctrlKey: true, isComposing: true });
    expect(changes).toEqual([]);

    // Reject bare letter key without modifier
    await fireEvent.keyDown(captureBtn, { key: "k", code: "KeyK" });
    expect(screen.getByRole("alert").textContent).toContain("修饰键");
    expect(changes).toEqual([]);

    // Escape cancels capture and resumes hotkeys
    await fireEvent.keyDown(captureBtn, { key: "Escape", code: "Escape" });
    await waitFor(() => expect(screen.getByTestId("hotkey-record-btn")).toBeTruthy());
    expect(t.calls.some((c) => c.path === "/api/v1/input/hotkeys/suspend" && (c.body as { suspend_ms: number }).suspend_ms === 0)).toBe(true);

    // Re-open and capture Ctrl+Alt+L
    await fireEvent.click(screen.getByTestId("hotkey-record-btn"));
    const captureBtn2 = await screen.findByTestId("hotkey-capture");
    await fireEvent.keyDown(captureBtn2, { key: "l", code: "KeyL", ctrlKey: true, altKey: true });

    expect(changes).toEqual(["ctrl+alt+l"]);
    expect(t.calls.filter((c) => c.path === "/api/v1/input/hotkeys/suspend" && (c.body as { suspend_ms: number }).suspend_ms === 0).length).toBeGreaterThanOrEqual(2);
  });
});

describe("Tray lock status & controls", () => {
  it("renders manual and fullscreen locked states and posts /api/v1/input/lock requests", async () => {
    const t = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/input/lock") {
        return {
          locked: true,
          manual_locked: true,
          fullscreen_locked: false,
          lock_mode: "outbound_only",
          lock_reason: "manual",
          timestamp_ms: 1,
        };
      }
      if (method === "GET" && path === "/api/v1/remote/session") {
        return { active: false };
      }
      return {};
    });
    const api = new Api(t);

    const { rerender } = render(Tray, {
      devices: { byId: new Map([["d1", makeDevice("d1", "WIN")]]), loaded: true },
      input: {
        input: {
          seat: "local",
          channel_open: false,
          peer: null,
          role: null,
          cursor_here: true,
          locked: true,
          lock_mode: "outbound_only",
          lock_reason: "manual",
        },
        loaded: true,
      },
      transfers: { transfers: null, loaded: true },
      settings: { settings: makeSettings(), loaded: true },
      link: "live",
      api,
    });

    expect(screen.getByTestId("tray-state").textContent).toBe("键鼠已锁定本机");
    expect(screen.getByTestId("tray-lock-toggle").textContent).toContain("解锁跨屏");
    await fireEvent.click(screen.getByTestId("tray-lock-toggle"));
    expect(
      t.calls.some(
        (c) => c.method === "POST" && c.path === "/api/v1/input/lock" && (c.body as { toggle?: boolean }).toggle === true,
      ),
    ).toBe(true);

    // Fullscreen lock state
    await rerender({
      devices: { byId: new Map([["d1", makeDevice("d1", "WIN")]]), loaded: true },
      input: {
        input: {
          seat: "local",
          channel_open: false,
          peer: null,
          role: null,
          cursor_here: true,
          locked: true,
          lock_mode: "both",
          lock_reason: "fullscreen",
        },
        loaded: true,
      },
      transfers: { transfers: null, loaded: true },
      settings: { settings: makeSettings(), loaded: true },
      link: "live",
      api,
    });
    expect(screen.getByTestId("tray-state").textContent).toBe("全屏自动锁定");

    // Unlocked state exposes timed lock buttons (15m = 900s)
    await rerender({
      devices: { byId: new Map([["d1", makeDevice("d1", "WIN")]]), loaded: true },
      input: {
        input: {
          seat: "local",
          channel_open: false,
          peer: null,
          role: null,
          cursor_here: true,
          locked: false,
        },
        loaded: true,
      },
      transfers: { transfers: null, loaded: true },
      settings: { settings: makeSettings(), loaded: true },
      link: "live",
      api,
    });
    expect(screen.getByTestId("tray-state").textContent).toBe("键鼠在本机");
    await fireEvent.click(screen.getByTestId("tray-lock-15m"));
    expect(
      t.calls.some(
        (c) =>
          c.method === "POST" &&
          c.path === "/api/v1/input/lock" &&
          (c.body as { locked?: boolean; duration_secs?: number }).locked === true &&
          (c.body as { duration_secs?: number }).duration_secs === 900,
      ),
    ).toBe(true);
  });
});

describe("Layout lock, crossing_modifier & auto_lock_fullscreen controls", () => {
  it("PATCHes lock_mode, crossing_modifier, and auto_lock_fullscreen via /api/v1/input/policy", async () => {
    let policyState = makeInputPolicy();
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/input/policy") return policyState;
      if (method === "PATCH" && path === "/api/v1/input/policy") {
        policyState = { ...policyState, ...(body as Partial<InputPolicyDto>) };
        return policyState;
      }
      return undefined;
    });

    render(Layout, {
      data: makeLayoutData(),
      devices: { byId: new Map([["d1", makeDevice("d1", "WIN")]]), loaded: true },
      system: {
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
      },
      api: new Api(t),
    });

    const fullscreenSwitch = await screen.findByRole("switch", { name: "全屏应用自动锁定" });
    await fireEvent.click(fullscreenSwitch);

    const bothRadio = screen.getByRole("radio", { name: "双向全锁" });
    await fireEvent.click(bothRadio);

    const ctrlRadio = screen.getByRole("radio", { name: "Ctrl" });
    await fireEvent.click(ctrlRadio);

    await waitFor(() => {
      const patches = t.calls.filter((c) => c.method === "PATCH" && c.path === "/api/v1/input/policy");
      expect(patches.map((p) => p.body)).toEqual([
        { auto_lock_fullscreen: true },
        { lock_mode: "both" },
        { crossing_modifier: "ctrl" },
      ]);
    });
  });
});

describe("Settings hotkeys tab", () => {
  it("does not fetch /api/v1/input/hotkeys on mount, loads lazily on tab click, shows banners, and resets defaults", async () => {
    const t = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/input/gesture") {
        return {
          swipe4_left: "desktop_left",
          swipe4_right: "desktop_right",
          swipe4_up: "overview_toggle",
          swipe4_down: "show_desktop",
          app_switch_mode: "per_swipe",
        };
      }
      if (method === "GET" && path === "/api/v1/input/hotkeys") {
        return makeHotkeysDto({
          secure_input_holder: "loginwindow",
          conflicts: [{ action: "toggle_lock", chord: "ctrl+alt+l", reason: "occupied by OS" }],
        });
      }
      if (method === "PATCH" && path === "/api/v1/input/hotkeys") {
        if ((body as { reset_defaults?: boolean }).reset_defaults) {
          return makeHotkeysDto();
        }
        return makeHotkeysDto(body as Partial<HotkeysConfigDto>);
      }
      return {};
    });

    render(Settings, {
      data: makeSettings(),
      api: new Api(t),
      devices: [makeDevice("d1", "WIN-PC")],
      platform: "macos",
    });

    await new Promise((r) => setTimeout(r, 0));
    expect(t.calls.some((c) => c.path === "/api/v1/input/hotkeys")).toBe(false);

    await fireEvent.click(screen.getByRole("tab", { name: "快捷键" }));

    await waitFor(() => {
      expect(t.calls.some((c) => c.method === "GET" && c.path === "/api/v1/input/hotkeys")).toBe(true);
    });

    expect(await screen.findByText(/loginwindow/)).toBeTruthy();
    expect(screen.getByText(/occupied by OS/)).toBeTruthy();
    expect(screen.getByText("WIN-PC")).toBeTruthy();

    await fireEvent.click(screen.getByTestId("hotkeys-reset-btn"));
    await waitFor(() => {
      expect(
        t.calls.some(
          (c) =>
            c.method === "PATCH" &&
            c.path === "/api/v1/input/hotkeys" &&
            (c.body as { reset_defaults?: boolean }).reset_defaults === true,
        ),
      ).toBe(true);
    });
  });
});
