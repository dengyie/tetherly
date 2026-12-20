// Typed bridge helpers for Tauri shell daemon lifecycle, link diagnostics, and local logs.
// Provides safe browser fallbacks when running outside the Tauri WebView.
import { isTauri, type TauriBridge } from "../transport/tauri";
import type { LinkState } from "../transport/transport";

export { isTauri };

export type OfflineReason = "refused" | "auth_failed" | "timed_out" | "disconnected";

export type LinkDetail = {
  state: string;
  reason: OfflineReason | null;
  last_error: string | null;
  since_ms: number;
};

export type RestartDaemonResult = {
  ok: boolean;
  method: string;
  message: string;
};

export type LocalLogsPayload = {
  shell_log: string[];
  daemon_log: string[];
  last_crash: Record<string, unknown> | null;
};

function getTauriBridge(): TauriBridge | null {
  if (!isTauri()) return null;
  const bridge = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
  return bridge?.core?.invoke ? bridge : null;
}

function isOfflineReason(v: unknown): v is OfflineReason {
  return v === "refused" || v === "auth_failed" || v === "timed_out" || v === "disconnected";
}

export function normalizeLinkDetail(raw: unknown): LinkDetail | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.state !== "string") return null;
  return {
    state: obj.state,
    reason: isOfflineReason(obj.reason) ? obj.reason : null,
    last_error: typeof obj.last_error === "string" && obj.last_error.trim() ? obj.last_error : null,
    since_ms: typeof obj.since_ms === "number" ? obj.since_ms : 0,
  };
}

export async function daemonLinkDetail(): Promise<LinkDetail | null> {
  const bridge = getTauriBridge();
  if (!bridge) return null;
  try {
    const res = await bridge.core.invoke<unknown>("daemon_link_detail");
    return normalizeLinkDetail(res);
  } catch {
    return null;
  }
}

export async function getLinkState(): Promise<LinkState | null> {
  const bridge = getTauriBridge();
  if (!bridge) return null;
  try {
    const res = await bridge.core.invoke<unknown>("link_state");
    if (res === "connecting" || res === "live" || res === "resyncing" || res === "offline") {
      return res;
    }
    return null;
  } catch {
    return null;
  }
}

export async function reconnectDaemon(): Promise<LinkDetail | null> {
  const bridge = getTauriBridge();
  if (!bridge) return null;
  try {
    const res = await bridge.core.invoke<unknown>("reconnect_daemon");
    return normalizeLinkDetail(res);
  } catch {
    return null;
  }
}

export async function restartDaemonService(): Promise<RestartDaemonResult> {
  const bridge = getTauriBridge();
  if (!bridge) {
    return {
      ok: false,
      method: "browser",
      message: "浏览器模式下无法直接拉起本机服务，请通过系统服务或托盘重启 Daemon。",
    };
  }
  try {
    const res = await bridge.core.invoke<Partial<RestartDaemonResult>>("restart_daemon_service");
    return {
      ok: Boolean(res?.ok),
      method: typeof res?.method === "string" ? res.method : "unknown",
      message: typeof res?.message === "string" ? res.message : res?.ok ? "后台服务已拉起" : "重启后台服务失败",
    };
  } catch (err) {
    return {
      ok: false,
      method: "error",
      message: err instanceof Error ? err.message : String(err),
    };
  }
}

export async function readLocalLogs(maxLines = 120): Promise<LocalLogsPayload> {
  const bridge = getTauriBridge();
  if (!bridge) {
    return { shell_log: [], daemon_log: [], last_crash: null };
  }
  try {
    const res = await bridge.core.invoke<Partial<LocalLogsPayload>>("read_local_logs", { maxLines });
    return {
      shell_log: Array.isArray(res?.shell_log) ? res.shell_log.filter((l): l is string => typeof l === "string") : [],
      daemon_log: Array.isArray(res?.daemon_log) ? res.daemon_log.filter((l): l is string => typeof l === "string") : [],
      last_crash:
        res?.last_crash && typeof res.last_crash === "object" && !Array.isArray(res.last_crash)
          ? (res.last_crash as Record<string, unknown>)
          : null,
    };
  } catch {
    return { shell_log: [], daemon_log: [], last_crash: null };
  }
}

export function listenLinkDetail(cb: (detail: LinkDetail) => void): () => void {
  const bridge = getTauriBridge();
  if (!bridge?.event?.listen) return () => {};
  let active = true;
  let sawPush = false;
  let unlisten: (() => void) | null = null;
  void bridge.event
    .listen("tetherly://link-detail", (e) => {
      if (!active) return;
      const parsed = normalizeLinkDetail(e.payload);
      if (parsed) {
        sawPush = true;
        cb(parsed);
      }
    })
    .then((u) => {
      if (!active) {
        u();
        return;
      }
      unlisten = u;
    })
    .catch(() => {});

  void daemonLinkDetail().then((detail) => {
    if (active && !sawPush && detail) {
      cb(detail);
    }
  });

  return () => {
    if (!active) return;
    active = false;
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  };
}

export type PhoneMirrorOpenOptions = {
  peerId: string;
  peerName?: string;
  width?: number;
  height?: number;
  autoAttach?: boolean;
};

export type MirrorPeerEvent = {
  peer_id: string;
  peer_name?: string | null;
  auto_attach: boolean;
};

function buildPhoneMirrorHash(opts: PhoneMirrorOpenOptions): string {
  return (
    `#phone-mirror&peer=${encodeURIComponent(opts.peerId)}` +
    `&name=${encodeURIComponent(opts.peerName ?? "")}` +
    `&attach=${opts.autoAttach ? "1" : "0"}`
  );
}

export async function openPhoneMirrorWindow(opts: PhoneMirrorOpenOptions): Promise<boolean> {
  if (!opts.peerId) return false;
  const bridge = getTauriBridge();
  if (bridge) {
    try {
      await bridge.core.invoke("open_phone_mirror", {
        peerId: opts.peerId,
        peerName: opts.peerName ?? null,
        width: opts.width ?? null,
        height: opts.height ?? null,
        autoAttach: opts.autoAttach ?? false,
      });
      return true;
    } catch {
      return false;
    }
  }
  if (typeof window === "undefined") return false;
  const hash = buildPhoneMirrorHash(opts);
  const w = Math.max(240, Math.round(opts.width ?? 360));
  const h = Math.max(320, Math.round(opts.height ?? 824));
  const url = `${location.pathname}${location.search}${hash}`;
  const popup = window.open(url, "tetherly-phone-mirror", `popup=yes,width=${w},height=${h},resizable=yes`);
  if (popup) {
    try {
      popup.focus();
    } catch {
      // ignore focus restrictions
    }
    return true;
  }
  location.hash = hash;
  return true;
}

export async function resizePhoneMirrorWindow(width: number, height: number): Promise<void> {
  const w = Math.round(width);
  const h = Math.round(height);
  const bridge = getTauriBridge();
  if (bridge) {
    try {
      await bridge.core.invoke("resize_phone_mirror", { width: w, height: h });
    } catch {
      // ignore resize error when window is unavailable
    }
    return;
  }
  if (typeof window !== "undefined" && window.opener && typeof window.resizeTo === "function") {
    try {
      window.resizeTo(w, h);
    } catch {
      // ignore browser popup resize restrictions
    }
  }
}

export async function setPhoneMirrorAlwaysOnTop(alwaysOnTop: boolean): Promise<void> {
  const bridge = getTauriBridge();
  if (!bridge) return;
  try {
    await bridge.core.invoke("set_phone_mirror_always_on_top", { alwaysOnTop });
  } catch {
    // ignore when mirror window is unavailable
  }
}

export async function closePhoneMirrorWindow(): Promise<void> {
  const bridge = getTauriBridge();
  if (bridge) {
    try {
      await bridge.core.invoke("close_phone_mirror");
    } catch {
      // ignore close error
    }
    return;
  }
  if (typeof window !== "undefined") {
    if (window.opener) {
      window.close();
    } else {
      location.hash = "";
    }
  }
}

export async function listenMirrorPeer(fn: (payload: MirrorPeerEvent) => void): Promise<() => void> {
  const bridge = getTauriBridge();
  if (!bridge?.event?.listen) return () => {};
  try {
    return await bridge.event.listen("tetherly://mirror-peer", (e) => {
      const raw = e.payload as Record<string, unknown> | null;
      if (!raw || typeof raw !== "object" || typeof raw.peer_id !== "string" || !raw.peer_id) return;
      fn({
        peer_id: raw.peer_id,
        peer_name: typeof raw.peer_name === "string" ? raw.peer_name : null,
        auto_attach: Boolean(raw.auto_attach),
      });
    });
  } catch {
    return () => {};
  }
}

export type DropPosition = {
  x: number;
  y: number;
};

export type StagedSendFile = {
  name: string;
  staged_rel: string;
  size: number;
};

type TauriDragDropPayload = {
  type: string;
  paths?: string[];
  position?: { x?: number; y?: number };
};

type TauriWebviewBridge = TauriBridge & {
  webview?: {
    getCurrentWebview(): {
      onDragDropEvent(handler: (e: { payload: TauriDragDropPayload }) => void): Promise<() => void>;
    };
  };
};

function normalizeDropPosition(raw: unknown): DropPosition | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as { x?: unknown; y?: unknown };
  if (typeof obj.x !== "number" || typeof obj.y !== "number") return null;
  if (!Number.isFinite(obj.x) || !Number.isFinite(obj.y)) return null;
  const dpr = typeof window !== "undefined" && window.devicePixelRatio > 0 ? window.devicePixelRatio : 1;
  return { x: obj.x / dpr, y: obj.y / dpr };
}

/**
 * Subscribe to Tauri native drag-and-drop events with viewport CSS coordinates.
 * Safe no-op in browser mode.
 */
export function listenFileDrops(
  onPaths: (paths: string[], position: DropPosition | null) => void,
  onHover: (over: boolean, position: DropPosition | null) => void,
): () => void {
  const wv = (globalThis as { __TAURI__?: TauriWebviewBridge }).__TAURI__?.webview;
  if (!wv) return () => {};
  let unlisten: (() => void) | null = null;
  let stopped = false;
  void wv
    .getCurrentWebview()
    .onDragDropEvent(({ payload }) => {
      const pos = normalizeDropPosition(payload.position);
      if (payload.type === "enter" || payload.type === "over") {
        onHover(true, pos);
      } else if (payload.type === "leave") {
        onHover(false, null);
      } else if (payload.type === "drop") {
        onHover(false, pos);
        const paths = (payload.paths ?? []).filter((p) => typeof p === "string" && p.length > 0);
        if (paths.length > 0) onPaths(paths, pos);
      }
    })
    .then((u) => {
      if (stopped) u();
      else unlisten = u;
    })
    .catch(() => {});
  return () => {
    stopped = true;
    unlisten?.();
  };
}

/** Open the native OS file picker and pre-authorize selected paths in the shell allowlist. */
export async function pickSendFiles(): Promise<string[]> {
  const bridge = getTauriBridge();
  if (!bridge) return [];
  const res = await bridge.core.invoke<unknown>("pick_send_files");
  return Array.isArray(res) ? res.filter((p): p is string => typeof p === "string" && p.trim().length > 0) : [];
}

/** Stage local files (previously authorized by native drop or file picker) for `sendClientFile`. */
export async function stageSendFiles(paths: string[]): Promise<StagedSendFile[]> {
  const bridge = getTauriBridge();
  if (!bridge) {
    throw new Error("Tauri shell required to stage local files");
  }
  const res = await bridge.core.invoke<unknown>("stage_send_files", { paths });
  return Array.isArray(res) ? (res as StagedSendFile[]) : [];
}

/** Remove previously staged files inside `<data_dir>/send/ui/` after cancellation or unmount. */
export async function unstageSendFiles(stagedRels: string[]): Promise<void> {
  if (stagedRels.length === 0) return;
  const bridge = getTauriBridge();
  if (!bridge) return;
  try {
    await bridge.core.invoke<number>("unstage_send_files", { stagedRels });
  } catch {
    // Best-effort cleanup: ignore if already removed or window is closing.
  }
}

export type ParsedNavTarget = {
  route: string;
  peer?: string;
  tab?: string;
  addrs?: string;
  port?: string;
  pin?: string;
  name?: string;
  relay?: string;
  device_id?: string;
};

function extractNavQueryFields(params: URLSearchParams): Omit<ParsedNavTarget, "route"> {
  const out: Omit<ParsedNavTarget, "route"> = {};
  const peer = params.get("peer")?.trim();
  const tab = params.get("tab")?.trim().toLowerCase();
  const addrs = params.get("addrs")?.trim();
  const port = params.get("port")?.trim();
  const pin = params.get("pin")?.trim();
  const name = params.get("name")?.trim();
  const relay = params.get("relay")?.trim();
  const deviceId = params.get("device_id")?.trim();
  if (peer) out.peer = peer;
  if (tab) out.tab = tab;
  if (addrs) out.addrs = addrs;
  if (port) out.port = port;
  if (pin) out.pin = pin;
  if (name) out.name = name;
  if (relay) out.relay = relay;
  if (deviceId) out.device_id = deviceId;
  return out;
}

/**
 * Parse a pending navigation route or `tetherly://` deep link returned by
 * `takePendingNav()` or `tetherly://navigate` into a normalized target object
 * (including `tab`/`addrs`/`port`/`pin`/`name`/`relay`/`device_id` query params),
 * returning `null` for empty or unrecognized inputs.
 */
export function parseNavTarget(
  raw:
    | string
    | {
        route?: unknown;
        peer?: unknown;
        tab?: unknown;
        addrs?: unknown;
        port?: unknown;
        pin?: unknown;
        name?: unknown;
        relay?: unknown;
        device_id?: unknown;
      }
    | null
    | undefined,
): ParsedNavTarget | null {
  if (!raw) return null;
  if (typeof raw === "object") {
    if (typeof raw.route !== "string" || !raw.route.trim()) return null;
    const nested = parseNavTarget(raw.route.trim());
    if (!nested) return null;
    const merged: ParsedNavTarget = { ...nested };
    for (const key of ["peer", "tab", "addrs", "port", "pin", "name", "relay", "device_id"] as const) {
      const val = raw[key];
      if (typeof val === "string" && val.trim() && !merged[key]) {
        merged[key] = key === "tab" ? val.trim().toLowerCase() : val.trim();
      }
    }
    return merged;
  }
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("{")) {
    try {
      return parseNavTarget(JSON.parse(trimmed) as Record<string, unknown>);
    } catch {
      return null;
    }
  }
  if (/^tetherly:\/\//i.test(trimmed)) {
    const withoutScheme = trimmed.replace(/^tetherly:\/\//i, "");
    const qIdx = withoutScheme.indexOf("?");
    const pathPart = (qIdx >= 0 ? withoutScheme.slice(0, qIdx) : withoutScheme).replace(/^\/+/, "");
    const queryPart = qIdx >= 0 ? withoutScheme.slice(qIdx + 1) : "";
    const params = new URLSearchParams(queryPart);
    const segments = pathPart.split("/").filter(Boolean);
    const first = (segments[0] ?? "").toLowerCase();
    if (!first) return null;
    if (first === "navigate" || first === "open") {
      const routeParam = params.get("route")?.trim() || (segments[1] ? decodeURIComponent(segments[1]).trim() : "");
      if (routeParam) {
        return parseNavTarget({
          route: routeParam,
          peer: params.get("peer") ?? undefined,
          tab: params.get("tab") ?? undefined,
          addrs: params.get("addrs") ?? undefined,
          port: params.get("port") ?? undefined,
          pin: params.get("pin") ?? undefined,
          name: params.get("name") ?? undefined,
          relay: params.get("relay") ?? undefined,
          device_id: params.get("device_id") ?? undefined,
        });
      }
      if (first === "open") {
        return { route: "overview", ...extractNavQueryFields(params) };
      }
      return null;
    }
    const route = first === "dial" ? "pair-dial" : first;
    const fields = extractNavQueryFields(params);
    const peerSeg = segments[1] ? decodeURIComponent(segments[1]).trim() : "";
    if (!fields.peer && peerSeg) fields.peer = peerSeg;
    return { route, ...fields };
  }
  const qIdx = trimmed.indexOf("?");
  if (qIdx >= 0) {
    const route = trimmed.slice(0, qIdx).trim();
    if (!route) return null;
    const fields = extractNavQueryFields(new URLSearchParams(trimmed.slice(qIdx + 1)));
    return { route, ...fields };
  }
  const colonIdx = trimmed.indexOf(":");
  if (colonIdx > 0) {
    const route = trimmed.slice(0, colonIdx).trim();
    const peer = trimmed.slice(colonIdx + 1).trim();
    return peer ? { route, peer } : { route };
  }
  const slashIdx = trimmed.indexOf("/");
  if (slashIdx > 0) {
    const route = trimmed.slice(0, slashIdx).trim();
    const peer = trimmed.slice(slashIdx + 1).trim();
    return peer ? { route, peer } : { route };
  }
  return { route: trimmed };
}

export async function takePendingNav(): Promise<string | null> {
  const bridge = getTauriBridge();
  if (!bridge) return null;
  try {
    const res = await bridge.core.invoke<unknown>("take_pending_nav");
    if (typeof res === "string") {
      const trimmed = res.trim();
      return trimmed ? trimmed : null;
    }
    if (res && typeof res === "object") {
      const obj = res as { route?: unknown; peer?: unknown; tab?: unknown };
      if (typeof obj.route === "string" && obj.route.trim()) {
        const route = obj.route.trim();
        const extra = new URLSearchParams();
        if (typeof obj.peer === "string" && obj.peer.trim()) extra.set("peer", obj.peer.trim());
        if (typeof obj.tab === "string" && obj.tab.trim()) extra.set("tab", obj.tab.trim().toLowerCase());
        const qs = extra.toString();
        const sep = route.includes("?") ? "&" : "?";
        return qs ? `${route}${sep}${qs}` : route;
      }
    }
    return null;
  } catch {
    return null;
  }
}

export async function getNativeFullscreen(): Promise<boolean> {
  const bridge = getTauriBridge();
  if (!bridge) return false;
  try {
    const res = await bridge.core.invoke<unknown>("get_fullscreen");
    return res === true;
  } catch {
    return false;
  }
}

export async function listenNativeFullscreen(cb: (fullscreen: boolean) => void): Promise<() => void> {
  const bridge = getTauriBridge();
  if (!bridge?.event?.listen) return () => {};
  try {
    return await bridge.event.listen("tetherly://fullscreen", (e) => {
      const raw = e.payload;
      if (typeof raw === "boolean") {
        cb(raw);
      } else if (raw && typeof raw === "object" && typeof (raw as { fullscreen?: unknown }).fullscreen === "boolean") {
        cb((raw as { fullscreen: boolean }).fullscreen);
      }
    });
  } catch {
    return () => {};
  }
}

/** Persist a base64-encoded PNG screenshot into Downloads/Pictures via Tauri shell. Returns null outside Tauri. */
export async function saveSnapshotPng(filename: string, dataBase64: string): Promise<string | null> {
  const bridge = getTauriBridge();
  if (!bridge) return null;
  return await bridge.core.invoke<string>("save_snapshot_png", { filename, dataBase64 });
}

/** Open a verified `https://` external URL via Tauri shell (falls back to `window.open` outside Tauri). */
export async function openExternalUrl(url: string): Promise<void> {
  const bridge = getTauriBridge();
  if (bridge) {
    await bridge.core.invoke<void>("open_external_url", { url });
    return;
  }
  if (typeof window !== "undefined") {
    const parsed = new URL(url);
    if (parsed.protocol !== "https:") {
      throw new Error("仅支持打开 HTTPS 外部链接");
    }
    window.open(parsed.toString(), "_blank", "noopener,noreferrer");
  }
}

/** Reveal a received inbox file in the OS file manager via Tauri shell. */
export async function revealInboxFile(name: string): Promise<void> {
  const bridge = getTauriBridge();
  if (!bridge) {
    throw new Error("仅桌面客户端支持在文件管理器中定位收件箱文件");
  }
  await bridge.core.invoke<void>("reveal_inbox_file", { name });
}
