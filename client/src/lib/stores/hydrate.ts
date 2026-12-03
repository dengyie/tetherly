// Section + core snapshot hydration (§220). The daemon's subscribe burst is
// the Snapshot alone; in the Tauri shell (and lazy #tray window), listeners can
// mount after the initial SSE snapshot frame already passed. Hydrating both the
// core snapshot slices (system/devices/pairing/input) and the 5 event-fed
// sections closes both startup & #tray races cleanly.
import type { Api } from "../api/client";
import type { Input, InputStatus, InputTunnelStatus, Snapshot } from "../api/gen/api";
import type { ServerEvent } from "../transport/transport";

export const HYDRATED_SECTIONS = ["layout", "settings", "transfers", "inbox", "activity"] as const;
export type HydratedSection = (typeof HYDRATED_SECTIONS)[number];

const isObj = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object";

/** Minimal shape guards: the fields each page dereferences unconditionally. */
export const SECTION_SHAPE: Record<HydratedSection, (v: unknown) => boolean> = {
  layout: (v) => isObj(v) && isObj(v.display) && Array.isArray(v.edges) && isObj(v.config) && isObj(v.policy),
  settings: (v) => isObj(v) && isObj(v.general) && isObj(v.transfer),
  transfers: (v) => isObj(v) && Array.isArray(v.transfers),
  inbox: (v) => isObj(v) && Array.isArray(v.files),
  activity: (v) =>
    isObj(v) && Array.isArray(v.candidates) && Array.isArray(v.replies) && Array.isArray(v.messages) && Array.isArray(v.handoffs),
};

export type SectionApi = Pick<Api, HydratedSection>;
export type CoreSnapshotApi = Pick<Api, "system" | "devices" | "pairing" | "input"> & {
  inputTunnel?: () => Promise<InputTunnelStatus>;
};

export function normalizeRestInput(raw: unknown, tunnel: InputTunnelStatus | null): Input {
  if (isObj(raw) && typeof raw.cursor_here === "boolean") {
    return raw as unknown as Input;
  }
  const st = (isObj(raw) ? raw : {}) as Partial<InputStatus>;
  const seat = typeof st.seat === "string" ? st.seat : "local";
  const channel_open = Boolean(st.channel_open);
  const peer = typeof st.active_peer === "string" ? st.active_peer : tunnel?.session?.peer_id ?? null;
  const role = tunnel?.session?.role ?? null;
  const receiving = role === "target" || role === "session_target";
  const remote = seat === "remote";
  const cursor_here = role ? (receiving ? remote : !remote) : !remote;
  return { seat, channel_open, peer, role, cursor_here };
}

/**
 * Fetch the four Snapshot sections (`system`, `devices`, `pairing`, `input`) over
 * REST when a window missed the initial SSE Snapshot frame (Tauri main or lazy `#tray`).
 * Never throws; drops result if a real Snapshot arrived while fetching.
 */
export async function hydrateCoreSnapshot(
  api: CoreSnapshotApi,
  isStale: () => boolean,
  apply: (ev: ServerEvent) => void,
  seq: number,
): Promise<boolean> {
  try {
    const [system, devices, pairing, rawInput, tunnel] = await Promise.all([
      api.system(),
      api.devices(),
      api.pairing(),
      api.input(),
      api.inputTunnel ? api.inputTunnel().catch(() => null) : Promise.resolve(null),
    ]);
    if (isStale()) return false;
    if (
      !isObj(system) ||
      typeof system.device_id !== "string" ||
      !Array.isArray(devices) ||
      !isObj(pairing) ||
      typeof pairing.pin_active !== "boolean"
    ) {
      return false;
    }
    const input = normalizeRestInput(rawInput, tunnel);
    const snap: Snapshot = {
      system: system as Snapshot["system"],
      devices: devices as Snapshot["devices"],
      pairing: pairing as Snapshot["pairing"],
      input,
    };
    apply({ id: seq, type: "snapshot", data: snap });
    return true;
  } catch (err) {
    console.warn("[hydrate] core snapshot:", err);
    return false;
  }
}

/**
 * Fetch every hydrated section in parallel and hand each valid, still-fresh
 * result to `apply` as a `<section>.changed` event. Never throws: a failed
 * or malformed section is logged and skipped (the page keeps its
 * placeholder; the next real event or hydration fills it).
 */
export async function hydrateSections(
  api: SectionApi,
  isStale: (section: HydratedSection) => boolean,
  apply: (ev: ServerEvent) => void,
  seq: number,
  sections: readonly HydratedSection[] = HYDRATED_SECTIONS,
): Promise<HydratedSection[]> {
  const applied: HydratedSection[] = [];
  await Promise.all(
    sections.map(async (section) => {
      let data: unknown;
      try {
        data = await api[section]();
      } catch (err) {
        console.warn(`[hydrate] ${section}:`, err);
        return;
      }
      if (isStale(section)) return;
      if (!SECTION_SHAPE[section](data)) {
        console.warn(`[hydrate] ${section}: unexpected shape, skipped`);
        return;
      }
      apply({ id: seq, type: `${section}.changed`, data });
      applied.push(section);
    }),
  );
  return applied;
}

/** `layout.changed` → `layout`; anything else → null. */
export function sectionOf(type: string): HydratedSection | null {
  const i = type.indexOf(".changed");
  if (i < 0) return null;
  const s = type.slice(0, i);
  return (HYDRATED_SECTIONS as readonly string[]).includes(s) ? (s as HydratedSection) : null;
}
