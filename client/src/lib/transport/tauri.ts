// Tauri shell transport (ADR-139 §5.2): requests go through
// invoke("api", …) — the Rust side attaches the bearer token, which never
// enters the WebView's JS context — and events arrive on the ONE SSE
// connection the Rust side owns, forwarded as `tetherly://event` /
// `tetherly://link` emits. Uses window.__TAURI__ (withGlobalTauri), so no
// npm dependency is needed.

import { ApiError, type LinkState, type Method, type ServerEvent, type Transport, unwrapEventData } from "./transport";

type TauriApi = {
  core: {
    invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  };
  event: {
    listen(event: string, handler: (e: { payload: unknown }) => void): Promise<() => void>;
  };
};

// Exported for tests, which stub this shape onto globalThis.__TAURI__.
export type { TauriApi as TauriBridge };

function tauri(): TauriApi {
  const t = (globalThis as { __TAURI__?: TauriApi }).__TAURI__;
  if (!t) throw new Error("TauriTransport used outside the Tauri shell");
  return t;
}

export function isTauri(): boolean {
  return (globalThis as { __TAURI__?: unknown }).__TAURI__ !== undefined;
}

export type TrayClickAction = "panel" | "window";
export type ShellPrefs = { tray_click: TrayClickAction };
export type NavigatePayload = { route: string; peer?: string };
export type PendingMirrorPeer = {
  peer_id: string;
  peer_name?: string | null;
  auto_attach: boolean;
};

function listenChannel<T>(channel: string, parse: (raw: unknown) => T | null, cb: (val: T) => void): () => void {
  let active = true;
  let unlisten: (() => void) | null = null;
  void tauri()
    .event.listen(channel, (e) => {
      if (!active) return;
      const parsed = parse(e.payload);
      if (parsed !== null) cb(parsed);
    })
    .then((u) => {
      if (!active) {
        u();
        return;
      }
      unlisten = u;
    })
    .catch(() => {});
  return () => {
    if (!active) return;
    active = false;
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  };
}

export function listenWindowVisibility(cb: (visible: boolean) => void): () => void {
  return listenChannel(
    "tetherly://window-visibility",
    (raw) => {
      const p = raw as { visible?: unknown } | null;
      return p && typeof p === "object" && typeof p.visible === "boolean" ? p.visible : null;
    },
    cb,
  );
}

export function listenTrayShown(cb: () => void): () => void {
  return listenChannel(
    "tetherly://tray-shown",
    () => true,
    () => cb(),
  );
}

export function listenTrayError(cb: (message: string) => void): () => void {
  return listenChannel(
    "tetherly://tray-error",
    (raw) => {
      if (typeof raw === "string" && raw.trim()) return raw.trim();
      if (raw && typeof raw === "object" && typeof (raw as { message?: unknown }).message === "string") {
        const msg = (raw as { message: string }).message.trim();
        return msg || null;
      }
      return null;
    },
    cb,
  );
}

export function listenSyncClip(cb: () => void): () => void {
  return listenChannel(
    "tetherly://sync-clip",
    () => true,
    () => cb(),
  );
}

function parseNavigatePayload(raw: unknown): NavigatePayload | null {
  const p = raw as { route?: unknown; peer?: unknown } | null;
  if (!p || typeof p !== "object" || typeof p.route !== "string" || !p.route) return null;
  return typeof p.peer === "string" ? { route: p.route, peer: p.peer } : { route: p.route };
}

export function listenNavigate(cb: (nav: NavigatePayload) => void): () => void {
  return listenChannel("tetherly://navigate", parseNavigatePayload, cb);
}

/**
 * Subscribe to `"tetherly://navigate"` and resolve only once Tauri's event listener
 * registration completes, so callers can safely drain `takePendingNav()` immediately
 * afterward without missing events emitted right around mount.
 */
export async function listenNavigateAsync(cb: (nav: NavigatePayload) => void): Promise<() => void> {
  if (!isTauri()) return () => {};
  let active = true;
  try {
    const unlisten = await tauri().event.listen("tetherly://navigate", (e) => {
      if (!active) return;
      const parsed = parseNavigatePayload(e.payload);
      if (parsed !== null) cb(parsed);
    });
    return () => {
      if (!active) return;
      active = false;
      unlisten();
    };
  } catch {
    return () => {};
  }
}

export async function takePendingMirrorPeer(): Promise<PendingMirrorPeer | null> {
  if (!isTauri()) return null;
  const bridge = (globalThis as { __TAURI__?: TauriApi }).__TAURI__;
  if (!bridge?.core?.invoke) return null;
  try {
    const raw = await bridge.core.invoke<unknown>("take_pending_mirror_peer");
    if (!raw || typeof raw !== "object") return null;
    const obj = raw as Record<string, unknown>;
    if (typeof obj.peer_id !== "string" || !obj.peer_id) return null;
    return {
      peer_id: obj.peer_id,
      peer_name: typeof obj.peer_name === "string" ? obj.peer_name : null,
      auto_attach: Boolean(obj.auto_attach),
    };
  } catch {
    return null;
  }
}

export async function getShellPrefs(): Promise<ShellPrefs> {
  return tauri().core.invoke<ShellPrefs>("get_shell_prefs");
}

export async function setShellPrefs(prefs: ShellPrefs): Promise<ShellPrefs> {
  return tauri().core.invoke<ShellPrefs>("set_shell_prefs", { prefs });
}

type ProxyReply = { status: number; body: unknown };

function parseInvokeErrorString(raw: string): ApiError {
  const trimmed = raw.trim();
  if (trimmed.startsWith("{")) {
    try {
      const parsed = JSON.parse(trimmed) as { status?: unknown; code?: unknown; message?: unknown };
      if (parsed && typeof parsed === "object" && typeof parsed.status === "number") {
        return new ApiError(
          parsed.status,
          typeof parsed.code === "string" && parsed.code ? parsed.code : "internal",
          typeof parsed.message === "string" ? parsed.message : raw,
        );
      }
    } catch {
      // Non-JSON payload; fall back to plain-string ApiError below.
    }
  }
  return new ApiError(500, "internal", raw || "frame command failed");
}

function parseInvokeError(err: unknown): ApiError {
  if (err instanceof ApiError) return err;
  if (err && typeof err === "object") {
    const obj = err as { status?: unknown; code?: unknown; message?: unknown };
    if (typeof obj.status === "number" && typeof obj.code === "string" && typeof obj.message === "string") {
      return new ApiError(obj.status, obj.code, obj.message);
    }
    if (err instanceof Error) {
      return parseInvokeErrorString(err.message);
    }
  }
  if (typeof err === "string") {
    return parseInvokeErrorString(err);
  }
  return new ApiError(500, "internal", String(err));
}

export class TauriTransport implements Transport {
  async request<T>(method: Method, path: string, body?: unknown): Promise<T> {
    const reply = await tauri().core.invoke<ProxyReply>("api", {
      method,
      path,
      // invoke serializes undefined poorly; send null and let Rust unwrap.
      body: body === undefined ? null : body,
    });
    if (reply.status >= 300 || reply.status === 204) {
      if (reply.status === 204) return undefined as T;
      const err = (reply.body as { error?: { code: string; message: string } })?.error;
      throw new ApiError(reply.status, err?.code ?? "internal", err?.message ?? `status ${reply.status}`);
    }
    return reply.body as T;
  }

  private async invokeFrameCommand(
    cmd: string,
    afterSeq: number,
    timeoutMs: number,
    signal?: AbortSignal,
  ): Promise<ArrayBuffer | Uint8Array | null> {
    if (signal?.aborted) return null;
    const inv = tauri()
      .core.invoke<ArrayBuffer | Uint8Array>(cmd, { afterSeq, timeoutMs })
      .catch((err) => {
        throw parseInvokeError(err);
      });
    if (!signal) return inv;
    return new Promise((resolve, reject) => {
      const onAbort = () => resolve(null);
      signal.addEventListener("abort", onAbort, { once: true });
      inv.then(
        (v) => {
          signal.removeEventListener("abort", onAbort);
          resolve(v);
        },
        (e) => {
          signal.removeEventListener("abort", onAbort);
          reject(e);
        },
      );
    });
  }

  async fetchFrame(afterSeq: number, timeoutMs = 200, signal?: AbortSignal): Promise<Uint8Array | null> {
    const buf = await this.invokeFrameCommand("screen_frame", afterSeq, timeoutMs, signal);
    if (!buf) return null;
    const bytes =
      buf instanceof ArrayBuffer
        ? new Uint8Array(buf)
        : ArrayBuffer.isView(buf)
          ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
          : new Uint8Array(0);
    return bytes.byteLength === 0 ? null : bytes;
  }

  async fetchH264Frame(afterSeq: number, timeoutMs = 200, signal?: AbortSignal): Promise<ArrayBuffer | null> {
    const buf = await this.invokeFrameCommand("screen_h264", afterSeq, timeoutMs, signal);
    if (!buf) return null;
    if (buf instanceof ArrayBuffer) {
      return buf.byteLength === 0 ? null : buf;
    }
    if (ArrayBuffer.isView(buf)) {
      if (buf.byteLength === 0) return null;
      if (buf.byteOffset === 0 && buf.byteLength === buf.buffer.byteLength && buf.buffer instanceof ArrayBuffer) {
        return buf.buffer;
      }
      const copy = new Uint8Array(buf.byteLength);
      copy.set(new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength));
      return copy.buffer;
    }
    return null;
  }

  daemonInfo(): Promise<{ port: number }> {
    return tauri().core.invoke<{ port: number }>("daemon_info");
  }

  autostartGet(): Promise<boolean> {
    return tauri().core.invoke<boolean>("autostart_status");
  }

  autostartSet(enabled: boolean): Promise<boolean> {
    return tauri().core.invoke<boolean>("set_autostart", { enabled });
  }

  setFullscreen(fullscreen: boolean): Promise<void> {
    return tauri().core.invoke<void>("set_fullscreen", { fullscreen });
  }

  subscribe(
    _lastSeq: number | null,
    on: (e: ServerEvent) => void,
    onState: (s: LinkState) => void,
  ): () => void {
    // The Rust side keeps lastSeq; the JS value is ignored (§5.2).
    let active = true;
    let sawPush = false;
    const unsubs: Array<() => void> = [];
    const registerListen = (channel: string, handler: (e: { payload: unknown }) => void) => {
      void tauri()
        .event.listen(channel, (e) => {
          if (!active) return;
          handler(e);
        })
        .then((u) => {
          if (!active) {
            u();
            return;
          }
          unsubs.push(u);
        })
        .catch(() => {});
    };

    registerListen("tetherly://event", (e) => {
      // Rust forwards the WireEvent `{seq, type, data, replay?}`; the SPA's
      // ServerEvent names the cursor `id` (what `lastSeq` is fed from).
      const ev = e.payload as { seq?: unknown; type?: unknown; data?: unknown; replay?: unknown } | null;
      if (!ev || typeof ev !== "object" || typeof ev.seq !== "number" || typeof ev.type !== "string") return;
      const sev: ServerEvent = {
        id: ev.seq,
        type: ev.type,
        data: unwrapEventData(ev.type, ev.data),
        ...(ev.replay === true ? { replay: true } : {}),
      };
      on(sev);
    });
    registerListen("tetherly://link", (e) => {
      const s = e.payload as LinkState;
      if (s === "connecting" || s === "live" || s === "resyncing" || s === "offline") {
        sawPush = true;
        onState(s);
      }
    });
    // Tauri emits are broadcast-and-forget and the Rust SSE task handshakes
    // in milliseconds — the opening Connecting→Live pair lands BEFORE this
    // WebView's listeners exist, and the SPA would sit on "连接中" forever
    // (production 2026-11-23). Pull the current state once; the push
    // listeners above own every later transition.
    void tauri()
      .core.invoke<string>("link_state")
      .then((s) => {
        if (!active || sawPush) return;
        if (s === "connecting" || s === "live" || s === "resyncing" || s === "offline") onState(s);
      })
      .catch(() => {});
    return () => {
      if (!active) return;
      active = false;
      for (const u of unsubs.splice(0)) {
        try {
          u();
        } catch {
          // ignore unlisten error
        }
      }
    };
  }
}
