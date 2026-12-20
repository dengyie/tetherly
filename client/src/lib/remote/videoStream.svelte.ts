import type { Api } from "../api/client";
import { parseBinaryFrame } from "./keymap";
import { runH264FramePump, runScreenFramePump } from "./pump";
import { WebCodecsH264Player } from "./webcodecs";
import { isTauri, saveSnapshotPng } from "../shell/bridge";
import { pushToast } from "../ui/toast";

export type VideoStreamApi = Pick<
  Api,
  "fetchScreenFrame" | "fetchScreenH264Frame" | "screenKeyframe" | "screenSnapshot"
>;

export type RemoteVideoStreamOptions = {
  getApi: () => VideoStreamApi;
};

export type StartVideoPumpOptions = {
  canvas: HTMLCanvasElement;
  peerId: string;
  useH264: boolean;
  isActive: () => boolean;
  onFrame?: (info: { width: number; height: number }) => void;
  onError?: (err: unknown) => void;
  onTransportError?: (err: unknown, streak: number) => void;
  onTeardown?: () => void;
};

export type CaptureSnapshotOptions = {
  canvas: HTMLCanvasElement | null;
  peerId: string;
  active: boolean;
  filenamePrefix?: string;
  canvasFirst?: "always" | "webcodecs";
  canvasToast?: string;
  serverToast?: string;
  emptyWarning?: string;
};

function triggerDownloadUrl(url: string, filename: string): void {
  if (typeof document === "undefined") return;
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
}

function base64ToBlob(b64: string, mime: string): Blob {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) {
    bytes[i] = bin.charCodeAt(i);
  }
  return new Blob([bytes], { type: mime });
}

/**
 * Shared Svelte 5 controller for remote video stream state, WebCodecs H.264 +
 * RGBA frame pumps, canvas painting, keyframe requests, and PNG/BMP snapshots.
 */
export function createRemoteVideoStream(opts: RemoteVideoStreamOptions) {
  let frameSeq = $state(0);
  let frameWidth = $state(0);
  let frameHeight = $state(0);
  let measuredFps = $state(0);
  let decoderMode = $state<"HW/WebCodecs" | "RGBA">("RGBA");
  let webcodecsFallback = $state(false);
  let frameFreezeRecovering = $state(false);
  let lastFreezeKeyframeAtMs = 0;
  let freezeRetryCount = 0;
  let freezeEpoch = 0;
  let freezeKeyframeInFlight = false;
  let lastFrameAtMs = 0;
  let pumpStartedAtMs = 0;
  let activeWcPlayer: WebCodecsH264Player | null = null;
  let imageDataCache: { w: number; h: number; img: ImageData } | null = null;

  function paintFrame(
    canvas: HTMLCanvasElement,
    width: number,
    height: number,
    rgba: Uint8ClampedArray<ArrayBuffer>,
  ): boolean {
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
      imageDataCache = null;
    }
    const ctx = canvas.getContext("2d", { alpha: false });
    if (!ctx) return false;
    if (!imageDataCache || imageDataCache.w !== width || imageDataCache.h !== height) {
      imageDataCache = { w: width, h: height, img: ctx.createImageData(width, height) };
    }
    imageDataCache.img.data.set(rgba);
    ctx.putImageData(imageDataCache.img, 0, 0);
    return true;
  }

  function resetFreezeState(): void {
    freezeEpoch += 1;
    frameFreezeRecovering = false;
    lastFreezeKeyframeAtMs = 0;
    freezeRetryCount = 0;
    freezeKeyframeInFlight = false;
  }

  function resetMetrics(options?: { resetWebcodecsFallback?: boolean }): void {
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    measuredFps = 0;
    lastFrameAtMs = 0;
    pumpStartedAtMs = 0;
    resetFreezeState();
    imageDataCache = null;
    if (options?.resetWebcodecsFallback) {
      webcodecsFallback = false;
    }
  }

  function clearFreezeRecovery(): void {
    resetFreezeState();
  }

  function clearFps(): void {
    measuredFps = 0;
  }

  function clearFallback(): void {
    webcodecsFallback = false;
  }

  function resetDecoder(): void {
    activeWcPlayer?.reset();
  }

  function release(canvas?: HTMLCanvasElement | null, mode: "zero" | "clear" = "zero"): void {
    if (activeWcPlayer) {
      activeWcPlayer.dispose();
      activeWcPlayer = null;
    }
    imageDataCache = null;
    if (canvas) {
      if (mode === "clear") {
        const ctx = canvas.getContext("2d", { alpha: false });
        ctx?.clearRect(0, 0, canvas.width, canvas.height);
      } else {
        canvas.width = 0;
        canvas.height = 0;
      }
    }
  }

  async function requestKeyframe(): Promise<void> {
    activeWcPlayer?.reset();
    await opts.getApi().screenKeyframe();
  }

  function startFreezeWatchdog(watchOpts?: {
    thresholdMs?: number;
    intervalMs?: number;
    retryIntervalMs?: number;
    maxRetries?: number;
  }): () => void {
    const thresholdMs = watchOpts?.thresholdMs ?? 4000;
    const intervalMs = watchOpts?.intervalMs ?? 1000;
    const retryIntervalMs = watchOpts?.retryIntervalMs ?? 4500;
    const maxRetries = watchOpts?.maxRetries ?? 5;
    const id = setInterval(() => {
      const now = Date.now();
      const baselineMs = lastFrameAtMs > 0 ? lastFrameAtMs : pumpStartedAtMs;
      if (baselineMs > 0 && now - baselineMs > thresholdMs) {
        measuredFps = 0;
        frameFreezeRecovering = true;
        if (
          !freezeKeyframeInFlight &&
          freezeRetryCount < maxRetries &&
          (lastFreezeKeyframeAtMs === 0 || now - lastFreezeKeyframeAtMs >= retryIntervalMs)
        ) {
          lastFreezeKeyframeAtMs = now;
          freezeRetryCount += 1;
          freezeKeyframeInFlight = true;
          const epoch = freezeEpoch;
          void opts
            .getApi()
            .screenKeyframe()
            .catch(() => {
              if (freezeEpoch === epoch) {
                lastFreezeKeyframeAtMs = 0;
              }
            })
            .finally(() => {
              if (freezeEpoch === epoch) {
                freezeKeyframeInFlight = false;
              }
            });
        }
      }
    }, intervalMs);
    return () => {
      clearInterval(id);
      resetFreezeState();
    };
  }

  async function captureSnapshot(snapOpts: CaptureSnapshotOptions): Promise<boolean> {
    if (!snapOpts.active) return false;
    const prefix = snapOpts.filenamePrefix ?? "tetherly";
    const peerSlug = snapOpts.peerId || "remote";
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    const canvasFirst = snapOpts.canvasFirst ?? "webcodecs";

    const exportCanvasPng = async (): Promise<boolean> => {
      if (!snapOpts.canvas || frameWidth <= 0) return false;
      const filename = `${prefix}-${peerSlug}-${stamp}.png`;
      const dataUrl = snapOpts.canvas.toDataURL("image/png");
      if (isTauri()) {
        const b64 = dataUrl.replace(/^data:image\/png;base64,/, "");
        const savedPath = await saveSnapshotPng(filename, b64);
        if (savedPath) {
          pushToast(`已保存截图至 ${savedPath}`, "success");
          return true;
        }
      }
      triggerDownloadUrl(dataUrl, filename);
      pushToast(snapOpts.canvasToast ?? "已保存画布截图 (PNG)", "success");
      return true;
    };

    if (canvasFirst === "webcodecs" && decoderMode === "HW/WebCodecs" && snapOpts.canvas && frameWidth > 0) {
      try {
        return await exportCanvasPng();
      } catch (e) {
        pushToast(
          isTauri() ? `保存截图失败：${e instanceof Error ? e.message : String(e)}` : "当前画布暂不支持导出截图",
          "warning",
        );
        return false;
      }
    }

    if (canvasFirst === "always" && snapOpts.canvas && frameWidth > 0) {
      try {
        return await exportCanvasPng();
      } catch {
        // fallback to server snapshot below
      }
    }

    try {
      const snap = await opts.getApi().screenSnapshot("png");
      if (snap?.data_base64) {
        const isBmp = snap.format?.toLowerCase().includes("bmp");
        const ext = isBmp ? "bmp" : "png";
        const mime = isBmp ? "image/bmp" : "image/png";
        const filename = `${prefix}-${peerSlug}-${stamp}.${ext}`;
        if (isTauri() && !isBmp) {
          const savedPath = await saveSnapshotPng(filename, snap.data_base64);
          if (savedPath) {
            pushToast(`已保存截图至 ${savedPath}`, "success");
            return true;
          }
        }
        const blob = base64ToBlob(snap.data_base64, mime);
        const url = URL.createObjectURL(blob);
        try {
          triggerDownloadUrl(url, filename);
        } finally {
          setTimeout(() => URL.revokeObjectURL(url), 1000);
        }
        pushToast(snapOpts.serverToast ?? `已保存截图 (${ext.toUpperCase()})`, "success");
        return true;
      }
    } catch {
      // Fall back to direct canvas capture when daemon snapshot fails.
    }

    if (canvasFirst === "webcodecs" && snapOpts.canvas && frameWidth > 0) {
      try {
        return await exportCanvasPng();
      } catch (e) {
        if (isTauri()) {
          pushToast(`保存截图失败：${e instanceof Error ? e.message : String(e)}`, "warning");
          return false;
        }
      }
    }

    pushToast(snapOpts.emptyWarning ?? "当前暂无可导出的画面帧", "warning");
    return false;
  }

  function startPump(pumpOpts: StartVideoPumpOptions): () => void {
    const el = pumpOpts.canvas;
    const api = opts.getApi();
    const ctrl = new AbortController();
    let cancelled = false;
    const myPumpStart = Date.now();
    pumpStartedAtMs = myPumpStart;

    if (pumpOpts.useH264) {
      decoderMode = "HW/WebCodecs";
      let latestSeq = 0;
      let wcCount = 0;
      let wcWindowStart = performance.now();
      let lastKeyframeReqAt = -Infinity;
      let keyframeDebounceTimer: ReturnType<typeof setTimeout> | null = null;

      const clearKeyframeDebounce = () => {
        if (keyframeDebounceTimer !== null) {
          clearTimeout(keyframeDebounceTimer);
          keyframeDebounceTimer = null;
        }
      };

      const fireKeyframeNow = () => {
        clearKeyframeDebounce();
        if (cancelled || !pumpOpts.isActive()) return;
        lastKeyframeReqAt = performance.now();
        void api.screenKeyframe().catch(() => {});
      };

      const triggerDebouncedKeyframe = (kfOpts?: { immediate?: boolean }) => {
        if (cancelled || !pumpOpts.isActive()) return;
        const elapsed = performance.now() - lastKeyframeReqAt;
        if (kfOpts?.immediate || elapsed >= 500) {
          fireKeyframeNow();
          return;
        }
        if (keyframeDebounceTimer === null) {
          const waitMs = Math.max(0, 500 - elapsed);
          keyframeDebounceTimer = setTimeout(() => {
            keyframeDebounceTimer = null;
            fireKeyframeNow();
          }, waitMs);
        }
      };

      const player = new WebCodecsH264Player({
        canvas: el,
        onFrame: (info) => {
          if (cancelled) return;
          frameSeq = Math.max(frameSeq, latestSeq || 1);
          frameWidth = info.width;
          frameHeight = info.height;
          lastFrameAtMs = Date.now();
          if (frameFreezeRecovering || freezeRetryCount > 0 || lastFreezeKeyframeAtMs > 0 || freezeKeyframeInFlight) {
            resetFreezeState();
          }
          decoderMode = "HW/WebCodecs";
          wcCount += 1;
          const t = performance.now();
          if (t - wcWindowStart >= 1000) {
            measuredFps = Math.round((wcCount * 1000) / (t - wcWindowStart));
            wcCount = 0;
            wcWindowStart = t;
          }
          pumpOpts.onFrame?.({ width: info.width, height: info.height });
        },
        onError: () => {
          if (cancelled) return;
          webcodecsFallback = true;
          decoderMode = "RGBA";
        },
        onNeedKeyframe: triggerDebouncedKeyframe,
      });
      activeWcPlayer = player;

      void runH264FramePump({
        initialGen: 0,
        fetchH264Frame: (afterSeq, timeoutMs, signal) => api.fetchScreenH264Frame(afterSeq, timeoutMs, signal),
        player,
        onPacketSubmitted: (pkt) => {
          latestSeq = pkt.seq || pkt.gen;
        },
        onNeedKeyframe: triggerDebouncedKeyframe,
        onFallback: () => {
          if (cancelled) return;
          webcodecsFallback = true;
          decoderMode = "RGBA";
        },
        onError: (err) => {
          if (cancelled) return;
          pumpOpts.onError?.(err);
        },
        onTransportError: (err, streak) => {
          if (cancelled) return;
          pumpOpts.onTransportError?.(err, streak);
        },
        isCancelled: () => cancelled,
        signal: ctrl.signal,
      });

      return () => {
        cancelled = true;
        clearKeyframeDebounce();
        if (pumpStartedAtMs === myPumpStart) pumpStartedAtMs = 0;
        ctrl.abort();
        if (activeWcPlayer === player) activeWcPlayer = null;
        player.dispose();
        imageDataCache = null;
        pumpOpts.onTeardown?.();
      };
    }

    decoderMode = "RGBA";
    void runScreenFramePump({
      initialSeq: 0,
      fetchFrame: (afterSeq, timeoutMs, signal) => api.fetchScreenFrame(afterSeq, timeoutMs, signal),
      parseFrame: parseBinaryFrame,
      paintFrame: (decoded) => paintFrame(el, decoded.width, decoded.height, decoded.rgba),
      onPainted: (decoded, fps) => {
        if (cancelled) return;
        frameSeq = decoded.seq;
        frameWidth = decoded.width;
        frameHeight = decoded.height;
        lastFrameAtMs = Date.now();
        if (frameFreezeRecovering || freezeRetryCount > 0 || lastFreezeKeyframeAtMs > 0 || freezeKeyframeInFlight) {
          resetFreezeState();
        }
        if (fps !== null) {
          measuredFps = fps;
        }
        pumpOpts.onFrame?.({ width: decoded.width, height: decoded.height });
      },
      onError: (err) => {
        if (cancelled) return;
        pumpOpts.onError?.(err);
      },
      onTransportError: (err, streak) => {
        if (cancelled) return;
        pumpOpts.onTransportError?.(err, streak);
      },
      isCancelled: () => cancelled,
      signal: ctrl.signal,
    });

    return () => {
      cancelled = true;
      if (pumpStartedAtMs === myPumpStart) pumpStartedAtMs = 0;
      ctrl.abort();
      imageDataCache = null;
      pumpOpts.onTeardown?.();
    };
  }

  return {
    get frameSeq() {
      return frameSeq;
    },
    get frameWidth() {
      return frameWidth;
    },
    get frameHeight() {
      return frameHeight;
    },
    get measuredFps() {
      return measuredFps;
    },
    get decoderMode() {
      return decoderMode;
    },
    get webcodecsFallback() {
      return webcodecsFallback;
    },
    get frameFreezeRecovering() {
      return frameFreezeRecovering;
    },
    get lastFrameAtMs() {
      return lastFrameAtMs;
    },
    get activeWcPlayer() {
      return activeWcPlayer;
    },
    paintFrame,
    resetMetrics,
    clearFps,
    clearFallback,
    clearFreezeRecovery,
    resetDecoder,
    release,
    requestKeyframe,
    startFreezeWatchdog,
    captureSnapshot,
    startPump,
  };
}
