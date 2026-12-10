import type { DialRequest } from "./api/gen/api";

export function normalizeDialRequest(rawTarget: string, rawPin: string): DialRequest {
  const t = rawTarget.trim();
  const cleanedPin = rawPin.replace(/\s+/g, "");
  const pin = cleanedPin.length > 0 ? cleanedPin : null;
  if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(t)) {
    return { addr: `${t}:45717`, peer: null, pin };
  }
  if (t.includes(":")) {
    return { addr: t, peer: null, pin };
  }
  return { addr: null, peer: t, pin };
}

/** Return whether a pairing URI embeds the shared relay credential. */
export function pairUriContainsRelayToken(uri: string | null | undefined): boolean {
  if (!uri) return false;
  try {
    return new URL(uri).searchParams.has("relay_token");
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
