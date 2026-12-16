export type RelayTransportKind = "none" | "tls" | "plaintext" | "unsupported";

export type RelayEndpointClassification = {
  configured: boolean;
  transport: RelayTransportKind;
  scheme?: string;
  hostPort: string;
};

/**
 * Classify a relay endpoint string (`host:45721` vs `relay+tls://host:45722`)
 * matching `tetherly-net::relay` transport rules.
 */
export function classifyRelayEndpoint(rawAddr: string | null | undefined): RelayEndpointClassification {
  const t = (rawAddr ?? "").trim();
  if (!t) {
    return { configured: false, transport: "none", hostPort: "" };
  }
  const idx = t.indexOf("://");
  if (idx >= 0) {
    const scheme = t.slice(0, idx).toLowerCase();
    const hostPort = t.slice(idx + 3).replace(/\/+$/, "").trim();
    if (scheme === "relay+tls") {
      return { configured: true, transport: "tls", scheme: "relay+tls", hostPort };
    }
    return { configured: true, transport: "unsupported", scheme, hostPort };
  }
  return { configured: true, transport: "plaintext", hostPort: t };
}

/** Normalize an accidental uppercase `RELAY+TLS://` prefix to lowercase before saving. */
export function normalizeRelayAddrForSave(rawAddr: string): string {
  const t = rawAddr.trim();
  if (/^relay\+tls:\/\//i.test(t)) {
    return `relay+tls://${t.slice("relay+tls://".length).replace(/\/+$/, "").trim()}`;
  }
  return t;
}

function splitHostPort(hostPort: string): { host: string; port: string | null } {
  const hp = hostPort.trim();
  const bracketPort = /^(\[[^\]]+\]):(\d+)$/.exec(hp);
  if (bracketPort) {
    return { host: bracketPort[1], port: bracketPort[2] };
  }
  const bracketOnly = /^(\[[^\]]+\])$/.exec(hp);
  if (bracketOnly) {
    return { host: bracketOnly[1], port: null };
  }
  const hostColonPort = /^([^:\s]+):(\d+)$/.exec(hp);
  if (hostColonPort) {
    return { host: hostColonPort[1], port: hostColonPort[2] };
  }
  // Bare IPv6 address (contains multiple colons without brackets)
  if (hp.includes(":")) {
    return { host: `[${hp}]`, port: null };
  }
  return { host: hp, port: null };
}

/**
 * Convert a relay endpoint between plaintext TCP (`host:45721`) and TLS 1.3
 * (`relay+tls://host:45722`). Empty inputs remain empty.
 */
export function toggleRelayTlsAddr(rawAddr: string, enableTls?: boolean): string {
  const info = classifyRelayEndpoint(rawAddr);
  if (!info.configured || !info.hostPort) {
    return (rawAddr ?? "").trim();
  }
  const wantTls = enableTls ?? info.transport !== "tls";
  const { host, port } = splitHostPort(info.hostPort);
  if (!host) return "";
  if (wantTls) {
    const nextPort = !port || port === "45721" ? "45722" : port;
    return `relay+tls://${host}:${nextPort}`;
  }
  const bareHost = host.startsWith("[") && host.endsWith("]") && !host.slice(1, -1).includes(":")
    ? host.slice(1, -1)
    : host;
  const nextPort = !port || port === "45722" ? "45721" : port;
  return `${bareHost}:${nextPort}`;
}

/** Return true if a relay token is saved on the node or currently entered in draft. */
export function hasRelayTokenConfigured(
  relay: { has_token?: boolean } | null | undefined,
  tokenDraft: string,
): boolean {
  return Boolean(relay?.has_token) || tokenDraft.trim().length > 0;
}
