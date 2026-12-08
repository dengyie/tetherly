// Typed bridge helpers for Tauri shell daemon lifecycle, link diagnostics, and local logs.
// Provides safe browser fallbacks when running outside the Tauri WebView.
import { isTauri, type TauriBridge } from "../transport/tauri";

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
