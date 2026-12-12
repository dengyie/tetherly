export const RD_PREFS_KEY = "tetherly-rd-prefs";
export const RD_ZOOM_MIN = 50;
export const RD_ZOOM_MAX = 200;
export const RD_ZOOM_DEFAULT = 100;
export const RD_DEFAULT_KEYMAP = "auto";

export type RdPrefs = {
  autoReconnect?: boolean;
  hideLocalCursor?: boolean;
  fitToContainer?: boolean;
  zoomPct?: number;
  keymap?: string;
};

export type ResolvedRdPrefs = {
  autoReconnect: boolean;
  hideLocalCursor: boolean;
  fitToContainer: boolean;
  zoomPct: number;
  keymap: string;
};

/**
 * Load raw remote-desktop UI preferences from storage, returning `{}` when
 * storage is unavailable, empty, or contains corrupt/non-object JSON.
 */
export function loadRdPrefs(storage?: Pick<Storage, "getItem"> | null): RdPrefs {
  const store =
    storage !== undefined ? storage : typeof localStorage !== "undefined" ? localStorage : null;
  if (!store) return {};
  try {
    const raw = store.getItem(RD_PREFS_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as RdPrefs;
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch {
    return {};
  }
}

/**
 * Resolve raw stored preferences into concrete defaults and validated bounds
 * matching RemoteDesktop initial `$state` values.
 */
export function resolveRdPrefs(raw?: RdPrefs | null): ResolvedRdPrefs {
  const prefs = raw && typeof raw === "object" ? raw : {};
  return {
    autoReconnect: Boolean(prefs.autoReconnect),
    hideLocalCursor: Boolean(prefs.hideLocalCursor),
    fitToContainer: prefs.fitToContainer !== undefined ? Boolean(prefs.fitToContainer) : true,
    zoomPct:
      typeof prefs.zoomPct === "number" &&
      prefs.zoomPct >= RD_ZOOM_MIN &&
      prefs.zoomPct <= RD_ZOOM_MAX
        ? prefs.zoomPct
        : RD_ZOOM_DEFAULT,
    keymap: typeof prefs.keymap === "string" ? prefs.keymap : RD_DEFAULT_KEYMAP,
  };
}

/**
 * Persist remote-desktop UI preferences to storage, silently ignoring quota
 * or restricted-storage errors.
 */
export function saveRdPrefs(prefs: RdPrefs, storage?: Pick<Storage, "setItem"> | null): void {
  const store =
    storage !== undefined ? storage : typeof localStorage !== "undefined" ? localStorage : null;
  if (!store) return;
  try {
    store.setItem(RD_PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // ignore quota / restricted storage
  }
}
