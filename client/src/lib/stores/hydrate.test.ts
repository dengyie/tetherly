import { describe, expect, it, vi } from "vitest";
import { hydrateCoreSnapshot, hydrateSections, normalizeRestInput, sectionOf, type CoreSnapshotApi, type SectionApi } from "./hydrate";
import type { ServerEvent } from "../transport/transport";

const layout = { display: { width: 1, height: 1, scale_factor: 1 }, edges: [], config: {}, policy: {} };
const settings = { general: { name: "n" }, transfer: {} };
const transfers = { active_count: 0, terminal_count: 0, transfers: [], stats: {} };
const inbox = { count: 0, total_bytes: 0, files: [] };
const activity = { candidates: [], replies: [], messages: [], handoffs: [] };

function api(over: Partial<Record<keyof SectionApi, () => Promise<unknown>>> = {}): SectionApi {
  return {
    layout: async () => layout,
    settings: async () => settings,
    transfers: async () => transfers,
    inbox: async () => inbox,
    activity: async () => activity,
    ...over,
  } as unknown as SectionApi;
}

describe("hydrateSections", () => {
  it("applies every section as a synthetic *.changed event with the given seq", async () => {
    const events: ServerEvent[] = [];
    const applied = await hydrateSections(api(), () => false, (e) => events.push(e), 42);
    expect(applied.sort()).toEqual(["activity", "inbox", "layout", "settings", "transfers"]);
    expect(events.map((e) => e.type).sort()).toEqual([
      "activity.changed",
      "inbox.changed",
      "layout.changed",
      "settings.changed",
      "transfers.changed",
    ]);
    expect(events.every((e) => e.id === 42)).toBe(true);
    expect(events.find((e) => e.type === "settings.changed")?.data).toBe(settings);
  });

  it("drops a result when a real event for that section landed meanwhile", async () => {
    const events: ServerEvent[] = [];
    await hydrateSections(api(), (s) => s === "layout", (e) => events.push(e), 1);
    expect(events.some((e) => e.type === "layout.changed")).toBe(false);
    expect(events.length).toBe(4);
  });

  it("skips failed and malformed sections without throwing", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const events: ServerEvent[] = [];
    const applied = await hydrateSections(
      api({
        settings: async () => ({}), // MockTransport default responder shape
        inbox: async () => {
          throw new Error("boom");
        },
      }),
      () => false,
      (e) => events.push(e),
      1,
    );
    expect(applied.sort()).toEqual(["activity", "layout", "transfers"]);
    expect(events.some((e) => e.type === "settings.changed" || e.type === "inbox.changed")).toBe(false);
    expect(warn).toHaveBeenCalledTimes(2);
    warn.mockRestore();
  });

  it("hydrates only requested subset when sections scope is given (#tray fast path)", async () => {
    const events: ServerEvent[] = [];
    const layoutSpy = vi.fn(async () => layout);
    const inboxSpy = vi.fn(async () => inbox);
    const activitySpy = vi.fn(async () => activity);
    const applied = await hydrateSections(
      api({ layout: layoutSpy, inbox: inboxSpy, activity: activitySpy }),
      () => false,
      (e) => events.push(e),
      9,
      ["settings", "transfers"],
    );
    expect(applied.sort()).toEqual(["settings", "transfers"]);
    expect(layoutSpy).not.toHaveBeenCalled();
    expect(inboxSpy).not.toHaveBeenCalled();
    expect(activitySpy).not.toHaveBeenCalled();
  });
});

describe("sectionOf", () => {
  it("maps hydrated change events and ignores the rest", () => {
    expect(sectionOf("layout.changed")).toBe("layout");
    expect(sectionOf("activity.changed")).toBe("activity");
    expect(sectionOf("input.changed")).toBeNull();
    expect(sectionOf("snapshot")).toBeNull();
    expect(sectionOf("device.updated")).toBeNull();
  });
});

describe("hydrateCoreSnapshot", () => {
  const sys = { device_id: "tdev_self", name: "win", platform: "windows", version: "0.4.6", api: 1, pid: 1, uptime_secs: 5, ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 45716 }, peers: { live: 1, trusted: 1 }, caps: [], features: [], lan_only: false };
  const pairing = { pin_active: true, pin_expires_in_secs: 90 };

  it("normalizes REST InputStatus + InputTunnelStatus and emits synthetic snapshot", async () => {
    const events: ServerEvent[] = [];
    const coreApi: CoreSnapshotApi = {
      system: async () => sys,
      devices: async () => [],
      pairing: async () => pairing,
      input: async () => ({ channel_open: true, seat: "remote", active_peer: "tdev_mac", applied: 1, dropped: 0, rx_buttons: 0, rx_wheel: 0, rx_keys: 0, tx_buttons: 0 }),
      inputTunnel: async () => ({ active: true, session: { session_id: "s1", peer_id: "tdev_mac", role: "target", requested_edge: "bottom", capture_width: 1920, capture_height: 1080, started_at_ms: 1, last_activity_ms: 1 }, policy: { enabled: true, allow_outbound: true, allow_inbound: true, allow_keyboard: true, allow_mouse: true, require_trusted: true, release_hotkey: "Ctrl+Alt+Esc", edge_threshold_px: 2, release_delay_ms: 200, inactivity_timeout_secs: 600, max_capture_rate_hz: 120, allowed_groups: [], allowed_tags: [], allowed_types: [] }, accessibility_trusted: true, capture_active: false, timestamp_ms: 1 }),
    } as unknown as CoreSnapshotApi;

    const ok = await hydrateCoreSnapshot(coreApi, () => false, (e) => events.push(e), 99);
    expect(ok).toBe(true);
    expect(events).toHaveLength(1);
    expect(events[0].type).toBe("snapshot");
    expect((events[0].data as { input: { cursor_here: boolean; role: string; peer: string } }).input).toMatchObject({
      cursor_here: true,
      role: "target",
      peer: "tdev_mac",
    });
  });

  it("drops core hydration when stale (real SSE snapshot landed first)", async () => {
    const events: ServerEvent[] = [];
    const coreApi: CoreSnapshotApi = {
      system: async () => sys,
      devices: async () => [],
      pairing: async () => pairing,
      input: async () => ({ seat: "local", channel_open: false, peer: null, role: null, cursor_here: true }),
    };
    const ok = await hydrateCoreSnapshot(coreApi, () => true, (e) => events.push(e), 0);
    expect(ok).toBe(false);
    expect(events).toHaveLength(0);
    expect(normalizeRestInput({ seat: "remote", channel_open: true, active_peer: "p1" }, null).cursor_here).toBe(false);
  });

  it("applies only non-stale core slices when a slice mutated while REST hydration was in flight", async () => {
    const events: ServerEvent[] = [];
    const devList = [{ id: "d1", name: "PEER" }];
    const inp = { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true };
    const coreApi: CoreSnapshotApi = {
      system: async () => sys,
      devices: async () => devList as never,
      pairing: async () => pairing,
      input: async () => inp,
    };

    const ok = await hydrateCoreSnapshot(
      coreApi,
      (slice) => slice === "system" || slice === "devices",
      (e) => events.push(e),
      77,
    );
    expect(ok).toBe(true);
    expect(events.map((e) => e.type)).toEqual(["pairing.changed", "input.changed"]);
    expect(events[0]?.data).toBe(pairing);

    // When every slice mutated in flight, emits nothing and returns false
    const events2: ServerEvent[] = [];
    const ok2 = await hydrateCoreSnapshot(coreApi, (slice) => slice !== undefined, (e) => events2.push(e), 78);
    expect(ok2).toBe(false);
    expect(events2).toHaveLength(0);
  });
});
