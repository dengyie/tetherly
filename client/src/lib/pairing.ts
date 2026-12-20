import type { DialRequest } from "./api/gen/api";

export type PairingDialPrefill = {
  addrs?: string;
  port?: string;
  pin?: string;
  name?: string;
  relay?: string;
  device_id?: string;
};

export type ParsedPairingUri = {
  targets: string[];
  primaryTarget: string;
  addrs?: string;
  port?: string;
  pin?: string;
  name?: string;
  relay?: string;
  device_id?: string;
};

/**
 * Parse a pasted `tetherly://pair?...` or `tetherly://dial?...` URI into
 * ordered dial candidates (`addrs` + `port` + `device_id` fallback), optional
 * `pin`, `name`, and `relay`. Returns `null` for regular host/IP/peer inputs.
 */
export function parsePairingUri(raw: string): ParsedPairingUri | null {
  const trimmed = raw.trim();
  if (!/^tetherly:\/\//i.test(trimmed)) return null;
  const withoutScheme = trimmed.replace(/^tetherly:\/\//i, "").split("#")[0];
  const qIdx = withoutScheme.indexOf("?");
  const pathPart = (qIdx >= 0 ? withoutScheme.slice(0, qIdx) : withoutScheme).replace(/^\/+/, "");
  const head = (pathPart.split("/")[0] ?? "").toLowerCase();
  if (head !== "pair" && head !== "dial" && head !== "pair-dial") return null;
  const params = new URLSearchParams(qIdx >= 0 ? withoutScheme.slice(qIdx + 1) : "");
  const addrs = params.get("addrs")?.trim() || undefined;
  const port = params.get("port")?.trim() || undefined;
  const pin = params.get("pin")?.trim().replace(/\s+/g, "") || undefined;
  const name = params.get("name")?.trim() || undefined;
  const relay = params.get("relay")?.trim() || undefined;
  const device_id = params.get("device_id")?.trim() || undefined;
  const targets = parsePairDialTargets(addrs, port, device_id);
  const primaryTarget = targets[0] ?? "";
  if (!primaryTarget && !pin && !device_id) return null;
  return {
    targets,
    primaryTarget,
    ...(addrs ? { addrs } : {}),
    ...(port ? { port } : {}),
    ...(pin ? { pin } : {}),
    ...(name ? { name } : {}),
    ...(relay ? { relay } : {}),
    ...(device_id ? { device_id } : {}),
  };
}

export function normalizeDialRequest(rawTarget: string, rawPin: string): DialRequest {
  const parsedUri = parsePairingUri(rawTarget);
  const cleanedPin = rawPin.replace(/\s+/g, "");
  if (parsedUri) {
    const pin = cleanedPin.length > 0 ? cleanedPin : (parsedUri.pin ?? null);
    const t = (parsedUri.primaryTarget || parsedUri.device_id || "").trim();
    if (!t) {
      return { addr: null, peer: "", pin };
    }
    if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(t)) {
      return { addr: `${t}:45717`, peer: null, pin };
    }
    if (t.includes(":")) {
      return { addr: t, peer: null, pin };
    }
    return { addr: null, peer: t, pin };
  }
  const t = rawTarget.trim();
  const pin = cleanedPin.length > 0 ? cleanedPin : null;
  if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(t)) {
    return { addr: `${t}:45717`, peer: null, pin };
  }
  if (t.includes(":")) {
    return { addr: t, peer: null, pin };
  }
  return { addr: null, peer: t, pin };
}

/**
 * Format a single IP/host candidate with an optional port without losing IPv6 brackets
 * or existing explicit ports.
 */
export function formatPairAddress(addr: string, port?: string | null): string {
  const first = addr.trim();
  if (!first) return "";
  const cleanPort = (port ?? "").trim().replace(/[^\d]/g, "");
  if (!cleanPort) return first;
  // Already bracketed IPv6 with port `[::1]:45717`
  if (/^\[[^\]]+\]:\d+$/.test(first)) return first;
  // Already IPv4 / host with explicit port `host:45717` (only one colon)
  if (!first.startsWith("[") && /^[^:\s]+:\d+$/.test(first)) return first;
  // Bare IPv6 address (multiple colons, not bracketed)
  if (!first.startsWith("[") && first.includes(":")) {
    return `[${first}]:${cleanPort}`;
  }
  // Bracketed IPv6 without port
  if (/^\[[^\]]+\]$/.test(first)) {
    return `${first}:${cleanPort}`;
  }
  return `${first}:${cleanPort}`;
}

/**
 * Parse all comma-separated candidate `addrs` (+ optional `port` and `deviceId` fallback)
 * into deduplicated dial targets in preference order.
 * Raw relay server URLs (`relay+tls://...`) are intentionally excluded because
 * `/api/v1/pairing/dial` dials a peer's `DeviceId` via the relay rather than the relay URL itself.
 */
export function parsePairDialTargets(
  addrs?: string | null,
  port?: string | null,
  deviceId?: string | null,
): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const pushUnique = (raw: string, candidatePort?: string | null) => {
    const formatted = formatPairAddress(raw, candidatePort);
    if (formatted && !seen.has(formatted)) {
      seen.add(formatted);
      out.push(formatted);
    }
  };
  for (const part of (addrs ?? "").split(",")) {
    pushUnique(part, port);
  }
  if (deviceId && deviceId.trim()) {
    pushUnique(deviceId, null);
  }
  return out;
}

/**
 * Format deep-link `addrs` (comma-separated candidates) + optional `port` / `deviceId`
 * into a pre-filled manual dial target without losing IPv6 brackets or explicit ports.
 */
export function buildPairDialTarget(
  addrs?: string | null,
  port?: string | null,
  deviceId?: string | null,
): string {
  return parsePairDialTargets(addrs, port, deviceId)[0] ?? "";
}

/** Return whether a pairing URI embeds a non-empty shared relay credential. */
export function pairUriContainsRelayToken(uri: string | null | undefined): boolean {
  if (!uri) return false;
  try {
    const tok = new URL(uri).searchParams.get("relay_token");
    return Boolean(tok && tok.trim().length > 0);
  } catch {
    return false;
  }
}

export async function copyToClipboard(text: string): Promise<boolean> {
  if (!text) return false;
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to execCommand fallback.
    }
  }
  if (typeof document !== "undefined") {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    try {
      ta.select();
      ta.setSelectionRange(0, text.length);
      return typeof document.execCommand === "function" && document.execCommand("copy");
    } catch {
      return false;
    } finally {
      ta.remove();
    }
  }
  return false;
}
