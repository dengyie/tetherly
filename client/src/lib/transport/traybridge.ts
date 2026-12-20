// Tray bridge: typed channel between the tray panel window (SPA /tray
// route) and the shell's Rust side. In the Tauri shell, outbound actions invoke
// the `tray_panel_action` command (strictly restricted to `"tray-panel"` via
// capability ACL so `"phone-mirror"` cannot spoof quit/open-main events);
// inbound state arrives via `tetherly://event` / `tetherly://link`, which
// TauriTransport already unwraps — the tray window runs the full App so it
// needs no extra wiring for those.
//
// Non-Tauri environments (browser tab, vitest) degrade to a no-op sink so
// the component renders everywhere.

type TrayAction =
  | { action: "open-main"; route?: string; peer?: string }
  | { action: "close" }
  | { action: "quit" }
  | { action: "resize"; height: number }
  | { action: "toggled"; value: boolean }
  | { action: "error"; message: string };

// Daemon menubar panel (§225): the native macOS panel hosts this route in a
// WKWebView and registers a `tetherlyTray` script-message handler. Tauri's
// own WebKit bridge never exposes that name, so this probe is unambiguous.
type WebKitBridge = { messageHandlers?: { tetherlyTray?: { postMessage(message: string): void } } };

type TrayBridge = { postMessage(message: string): void };

// Daemon tray panel on Windows (§226): the WebView2 host installs a
// `globalThis.tetherlyTray` shim (over `chrome.webview.postMessage`) before
// any document script runs. Probed first because the Tauri shell on Windows
// also runs in WebView2 and uses `chrome.webview` for its own IPC — only the
// daemon panel defines this global.
function globalBridge(): TrayBridge | null {
  const b = (globalThis as { tetherlyTray?: Partial<TrayBridge> }).tetherlyTray;
  return b && typeof b.postMessage === "function" ? (b as TrayBridge) : null;
}

function webkitBridge(): TrayBridge | null {
  return (globalThis as { webkit?: WebKitBridge }).webkit?.messageHandlers?.tetherlyTray ?? null;
}

type TauriInvokeApi = {
  core?: {
    invoke<T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  };
};

function tauriInvoke(): NonNullable<TauriInvokeApi["core"]> | null {
  const t = (globalThis as { __TAURI__?: TauriInvokeApi }).__TAURI__;
  return t?.core && typeof t.core.invoke === "function" ? t.core : null;
}

export const TRAY_ACTION_COMMAND = "tray_panel_action";

export const emitter = {
  send(action: string, extra: Record<string, unknown> = {}): void {
    const bridge = globalBridge() ?? webkitBridge();
    const payload = { action, ...extra };
    if (bridge) {
      try {
        bridge.postMessage(JSON.stringify(payload));
      } catch {
        /* handler torn down mid-flight */
      }
    } else {
      const core = tauriInvoke();
      if (core) {
        void core.invoke(TRAY_ACTION_COMMAND, { payload }).catch(() => {});
      } else if (typeof console !== "undefined") {
        // Browser/vitest: keep the path observable without a shell.
        console.debug("[tray-action]", payload);
      }
    }
  },
};

export type { TrayAction };
