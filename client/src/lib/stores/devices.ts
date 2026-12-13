// Devices store: state lives ONLY here and changes ONLY through
// applySnapshot / applyEvent (pure reducers, unit-tested). Pages never
// poll; the event stream is the single writer (ADR-139 §5.3).
import type { Device, Snapshot } from "../api/gen/api";
import type { ServerEvent } from "../transport/transport";

export type DevicesState = {
  byId: Map<string, Device>;
  loaded: boolean;
};

const utf8Encoder = new TextEncoder();

/**
 * Validate a local node name or peer alias against the daemon's UTF-8 64-byte limit
 * and control-character rules. Returns an error message string, or `null` if valid.
 */
export function validateDisplayName(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return "名称不能为空";
  }
  if (utf8Encoder.encode(trimmed).length > 64) {
    return "名称过长（最多 64 字节）";
  }
  if (/[\u0000-\u001F\u007F]/.test(trimmed)) {
    return "名称不能包含控制字符";
  }
  return null;
}

/** Effective user-set alias, ignoring empty strings and raw `tdev_...` ID placeholders. */
export function effectiveAlias(d: { id: string; alias?: string | null }): string | null {
  const a = d.alias?.trim();
  if (!a || a === d.id) return null;
  return a;
}

/** Friendly display name for a device: effective alias, else hostname/name, else raw device ID. */
export function deviceDisplayName(d: { id: string; name: string; alias?: string | null }): string {
  return effectiveAlias(d) || d.name.trim() || d.id;
}

export function initialDevices(): DevicesState {
  return { byId: new Map(), loaded: false };
}

export function applySnapshot(state: DevicesState, snap: Snapshot): DevicesState {
  const byId = new Map<string, Device>();
  for (const d of snap.devices) byId.set(d.id, d);
  return { byId, loaded: true };
}

export function applyEvent(state: DevicesState, ev: ServerEvent): DevicesState {
  switch (ev.type) {
    case "snapshot":
      return applySnapshot(state, ev.data as Snapshot);
    case "devices.changed": {
      const list = Array.isArray(ev.data) ? (ev.data as Device[]) : null;
      if (!list) return state;
      const byId = new Map<string, Device>();
      for (const d of list) byId.set(d.id, d);
      return { byId, loaded: true };
    }
    case "device.updated": {
      const payload = ev.data as Device | { device?: Device };
      const d = (payload && "device" in payload && payload.device ? payload.device : payload) as Device;
      if (!d?.id) return state;
      const byId = new Map(state.byId);
      byId.set(d.id, d);
      return { ...state, byId };
    }
    case "device.removed": {
      const id = (ev.data as { id: string }).id;
      const byId = new Map(state.byId);
      byId.delete(id);
      return { ...state, byId };
    }
    default:
      return state;
  }
}
