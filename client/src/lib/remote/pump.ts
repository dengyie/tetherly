import type { DecodedBinaryFrame } from "./keymap";
import { parseH264Packet, type ParsedH264Packet, type WebCodecsH264Player } from "./webcodecs";
import { ApiError } from "../transport/transport";

export const STREAM_STALL_MS = 6000;
const IDLE_BACKOFF_MS = [50, 150, 500];
const H264_PROBE_BACKOFF_MS = [10, 25];
const ERROR_BACKOFF_MS = [150, 300, 600, 1500];
const DEFAULT_KEYFRAME_DEBOUNCE_MS = 500;

export type RemoteErrorBanner = {
  title: string;
  detail: string;
  peerId: string;
};

/**
 * Decide whether a user-facing diagnostic error banner with a Reconnect
 * action should be shown over/above the remote desktop stage.
 */
export function deriveRemoteErrorBanner(params: {
  active: boolean;
  busy: boolean;
  streamError?: string | null;
  stalled: boolean;
  unexpectedDisconnect: boolean;
  peerId: string;
}): RemoteErrorBanner | null {
  if (params.busy) return null;
  const trimmed = params.streamError?.trim() ?? "";
  if (trimmed) {
    return {
      title: params.active ? "远程画面流异常" : "远程桌面会话已中断",
      detail: trimmed,
      peerId: params.peerId,
    };
  }
  if (params.active && params.stalled) {
    return {
      title: "暂未收到远端画面",
      detail: "已连接会话但长时间未收到视频帧，可尝试重新连接。",
      peerId: params.peerId,
    };
  }
  if (!params.active && params.unexpectedDisconnect) {
    return {
      title: "远程桌面连接意外断开",
      detail: "与远端主机的画面会话已结束，可点击重新连接恢复。",
      peerId: params.peerId,
    };
  }
  return null;
}

function isAbortError(err: unknown): boolean {
  return (
    (err instanceof DOMException || (typeof err === "object" && err !== null && "name" in err)) &&
    (err as { name?: string }).name === "AbortError"
  );
}

/**
 * Drive the binary RGBA8 frame pump loop. Always paints the decoded frame BEFORE
 * advancing `cursorSeq` or reporting updated `seq` / FPS counters.
 */
export async function runScreenFramePump(opts: {
  initialSeq: number;
  fetchFrame: (afterSeq: number, timeoutMs: number, signal?: AbortSignal) => Promise<Uint8Array | null>;
  parseFrame: (bytes: Uint8Array) => DecodedBinaryFrame | null;
  paintFrame: (decoded: DecodedBinaryFrame) => boolean;
  onPainted: (decoded: DecodedBinaryFrame, fps: number | null) => void;
  onError?: (err: unknown) => void;
  onTransportError?: (err: unknown, errStreak: number) => void;
  isCancelled: () => boolean;
  signal: AbortSignal;
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
}): Promise<void> {
  const now = opts.now ?? (() => performance.now());
  const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  let cursorSeq = opts.initialSeq;
  let windowCount = 0;
  let windowStart = now();
  let spinStreak = 0;
  let errStreak = 0;

  while (!opts.isCancelled() && !opts.signal.aborted) {
    try {
      const fetchStart = now();
      const pkt = await opts.fetchFrame(cursorSeq, 250, opts.signal);
      if (opts.isCancelled() || opts.signal.aborted) break;
      if (!pkt) {
        if (now() - fetchStart < 10) {
          await sleep(IDLE_BACKOFF_MS[Math.min(spinStreak, IDLE_BACKOFF_MS.length - 1)]);
          spinStreak += 1;
        } else {
          spinStreak = 0;
        }
        continue;
      }
      const decoded = opts.parseFrame(pkt);
      if (!decoded) {
        await sleep(IDLE_BACKOFF_MS[Math.min(spinStreak, IDLE_BACKOFF_MS.length - 1)]);
        spinStreak += 1;
        continue;
      }

      // Paint before updating reactive seq/FPS counters so UI never claims
      // a frame is displayed before putImageData actually ran.
      if (!opts.paintFrame(decoded)) {
        await sleep(16);
        continue;
      }

      spinStreak = 0;
      errStreak = 0;
      cursorSeq = decoded.seq;
      windowCount += 1;
      const t = now();
      let fps: number | null = null;
      if (t - windowStart >= 1000) {
        fps = Math.round((windowCount * 1000) / (t - windowStart));
        windowCount = 0;
        windowStart = t;
      }
      opts.onPainted(decoded, fps);
    } catch (err) {
      if (opts.isCancelled() || opts.signal.aborted || isAbortError(err)) break;
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        opts.onError?.(err);
        break;
      }
      const delay = ERROR_BACKOFF_MS[Math.min(errStreak, ERROR_BACKOFF_MS.length - 1)];
      errStreak += 1;
      opts.onTransportError?.(err, errStreak);
      await sleep(delay);
    }
  }
}

/**
 * Drive the H.264 Annex-B WebCodecs pass-through pump loop. Falls back cleanly
 * to RGBA polling if the transport has no H.264 endpoint, delivers non-H.264
 * frames, or the WebCodecs decoder reports an error. Detects packet gaps /
 * discontinuity flags and consecutive non-IDR waits to reset the decoder and
 * request a fresh IDR keyframe without stalling the stream.
 */
export async function runH264FramePump(opts: {
  initialGen: number;
  fetchH264Frame: (afterSeq: number, timeoutMs: number, signal?: AbortSignal) => Promise<ArrayBuffer | null>;
  player: Pick<WebCodecsH264Player, "submitPacket" | "reset" | "isWaitingForKeyframe">;
  onPacketSubmitted?: (pkt: ParsedH264Packet) => void;
  onNeedKeyframe?: () => void;
  onFallback?: (reason: string) => void;
  onError?: (err: unknown) => void;
  onTransportError?: (err: unknown, errStreak: number) => void;
  isCancelled: () => boolean;
  signal: AbortSignal;
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
  maxFastNullStreak?: number;
  needKeyframeDebounceMs?: number;
}): Promise<void> {
  const now = opts.now ?? (() => performance.now());
  const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  const maxFastNullStreak = opts.maxFastNullStreak ?? 3;
  const needKeyframeDebounceMs = opts.needKeyframeDebounceMs ?? DEFAULT_KEYFRAME_DEBOUNCE_MS;

  let cursorGen = opts.initialGen;
  let lastGen = opts.initialGen;
  let lastSeq = 0;
  let waitingNonIdrStreak = 0;
  let lastNeedKeyframeAt = -Infinity;
  let spinStreak = 0;
  let fastNullStreak = 0;
  let errStreak = 0;

  const triggerNeedKeyframe = () => {
    if (!opts.onNeedKeyframe) return;
    const t = now();
    if (t - lastNeedKeyframeAt < needKeyframeDebounceMs) return;
    lastNeedKeyframeAt = t;
    opts.onNeedKeyframe();
  };

  while (!opts.isCancelled() && !opts.signal.aborted) {
    try {
      const fetchStart = now();
      const buf = await opts.fetchH264Frame(cursorGen, 250, opts.signal);
      if (opts.isCancelled() || opts.signal.aborted) break;
      if (!buf) {
        if (now() - fetchStart < 10) {
          fastNullStreak += 1;
          if (cursorGen === 0 && fastNullStreak >= maxFastNullStreak) {
            opts.onFallback?.("h264_unavailable");
            break;
          }
          await sleep(H264_PROBE_BACKOFF_MS[Math.min(spinStreak, H264_PROBE_BACKOFF_MS.length - 1)]);
          spinStreak += 1;
        } else {
          spinStreak = 0;
          fastNullStreak = 0;
        }
        continue;
      }
      fastNullStreak = 0;
      const pkt = parseH264Packet(buf);
      if (!pkt) {
        await sleep(IDLE_BACKOFF_MS[Math.min(spinStreak, IDLE_BACKOFF_MS.length - 1)]);
        spinStreak += 1;
        continue;
      }
      if (!pkt.isH264) {
        opts.onFallback?.("non_h264_packet");
        break;
      }
      spinStreak = 0;
      errStreak = 0;

      const gapDetected =
        !pkt.isIdr &&
        lastGen > 0 &&
        (pkt.gen > lastGen + 1 || (pkt.seq > 0 && lastSeq > 0 && pkt.seq > lastSeq + 1));

      if (pkt.discontinuity || gapDetected) {
        opts.player.reset();
        triggerNeedKeyframe();
      }

      cursorGen = pkt.gen;
      lastGen = pkt.gen;
      if (pkt.seq > 0) {
        lastSeq = pkt.seq;
      }

      opts.player.submitPacket(pkt);
      opts.onPacketSubmitted?.(pkt);

      if (opts.player.isWaitingForKeyframe && !pkt.isIdr) {
        waitingNonIdrStreak += 1;
        if (waitingNonIdrStreak >= 2) {
          triggerNeedKeyframe();
        }
      } else {
        waitingNonIdrStreak = 0;
      }
    } catch (err) {
      if (opts.isCancelled() || opts.signal.aborted || isAbortError(err)) break;
      if (err instanceof ApiError) {
        if (err.status === 401 || err.status === 403) {
          opts.onError?.(err);
          break;
        }
        if (err.status === 404 || err.status === 501) {
          opts.onFallback?.("h264_unsupported");
          break;
        }
      }
      const delay = ERROR_BACKOFF_MS[Math.min(errStreak, ERROR_BACKOFF_MS.length - 1)];
      errStreak += 1;
      opts.onTransportError?.(err, errStreak);
      await sleep(delay);
    }
  }
}
