import { afterEach, describe, expect, it, vi } from "vitest";
import { createPeerFileDrop } from "./fileDrop.svelte";
import { createRemoteVideoStream } from "./videoStream.svelte";
import { H264_FLAG_H264, H264_FLAG_IDR, H264_HEADER_BYTES } from "./webcodecs";
import type { TauriBridge } from "../transport/tauri";
import { clearToasts } from "../ui/toast";

function makeRgbaPacket(seq: number, width = 4, height = 2): Uint8Array {
  const pkt = new Uint8Array(16 + width * height * 4);
  const view = new DataView(pkt.buffer);
  view.setUint32(0, seq, true);
  view.setUint32(8, width, true);
  view.setUint32(12, height, true);
  return pkt;
}

function makeH264Packet(gen: number, seq: number): ArrayBuffer {
  const payload = new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]);
  const buf = new Uint8Array(H264_HEADER_BYTES + payload.byteLength);
  const view = new DataView(buf.buffer);
  view.setUint32(0, gen, true);
  view.setUint32(8, seq, true);
  view.setUint32(16, 1280, true);
  view.setUint32(20, 720, true);
  view.setUint32(24, H264_FLAG_IDR | H264_FLAG_H264, true);
  view.setUint32(28, gen * 16_666, true);
  buf.set(payload, H264_HEADER_BYTES);
  return buf.buffer;
}

describe("remote shared controllers (fileDrop & videoStream)", () => {
  const origVideoDecoder = globalThis.VideoDecoder;
  const origEncodedVideoChunk = globalThis.EncodedVideoChunk;

  afterEach(() => {
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
    globalThis.VideoDecoder = origVideoDecoder;
    globalThis.EncodedVideoChunk = origEncodedVideoChunk;
    clearToasts();
    vi.restoreAllMocks();
  });

  it("createPeerFileDrop tracks drag depth, enforces oversized limit, and handles Tauri stage_send_files", async () => {
    const sendClientFile = vi.fn(async () => ({ ok: true }) as never);
    const sendFile = vi.fn(async () => ({ ok: true }) as never);
    const onSent = vi.fn();
    let enabled = true;

    const dropCtrl = createPeerFileDrop({
      getApi: () => ({ sendClientFile, sendFile }),
      getPeerId: () => "peer-1",
      isEnabled: () => enabled,
      onSent,
    });

    const preventDefault = vi.fn();
    dropCtrl.onDragEnter({ preventDefault } as unknown as DragEvent);
    dropCtrl.onDragEnter({ preventDefault } as unknown as DragEvent);
    expect(dropCtrl.dragOver).toBe(true);
    expect(dropCtrl.htmlDragDepth).toBe(2);

    dropCtrl.onDragLeave();
    expect(dropCtrl.dragOver).toBe(true);
    dropCtrl.onDragLeave();
    expect(dropCtrl.dragOver).toBe(false);

    // HTML5 drop uploads small files and skips > 16 MiB before reading arrayBuffer
    const smallFile = new File(["ok"], "demo.apk", { type: "application/vnd.android.package-archive" });
    Object.defineProperty(smallFile, "arrayBuffer", {
      value: async () => new TextEncoder().encode("ok").buffer,
    });
    const bigSpy = vi.fn();
    const bigFile = { name: "big.bin", size: 17 * 1024 * 1024, arrayBuffer: bigSpy } as unknown as File;
    await dropCtrl.onDrop({
      preventDefault,
      dataTransfer: { files: [bigFile, smallFile] },
    } as unknown as DragEvent);
    expect(bigSpy).not.toHaveBeenCalled();
    expect(sendClientFile).toHaveBeenCalledWith({
      peer: "peer-1",
      name: "demo.apk",
      data_base64: btoa("ok"),
    });
    expect(onSent).toHaveBeenCalledWith(["demo.apk"]);

    // Disabled state clears hover and ignores drops
    dropCtrl.onDragEnter({ preventDefault } as unknown as DragEvent);
    enabled = false;
    const unlisten = dropCtrl.bindTauriDrops();
    expect(dropCtrl.dragOver).toBe(false);
    unlisten();

    // Tauri native drop invokes stage_send_files and sendClientFile
    enabled = true;
    let dragHandler: ((e: { payload: { type: string; paths?: string[] } }) => void) | null = null;
    const invokeSpy = vi.fn(async (cmd: string) => {
      if (cmd === "stage_send_files") return [{ name: "a.txt", staged_rel: "staged/a.txt", size: 2 }];
      return {};
    });
    (globalThis as { __TAURI__?: TauriBridge & { webview?: unknown } }).__TAURI__ = {
      core: { invoke: invokeSpy as never },
      event: { listen: async () => () => {} },
      webview: {
        getCurrentWebview: () => ({
          onDragDropEvent: async (cb: (e: { payload: { type: string; paths?: string[] } }) => void) => {
            dragHandler = cb;
            return () => {};
          },
        }),
      },
    };

    const stopNative = dropCtrl.bindTauriDrops();
    await vi.waitFor(() => expect(dragHandler).not.toBeNull());
    dragHandler!({ payload: { type: "drop", paths: ["C:\\temp\\a.txt"] } });
    await vi.waitFor(() =>
      expect(sendClientFile).toHaveBeenCalledWith({
        peer: "peer-1",
        name: "a.txt",
        staged_rel: "staged/a.txt",
      }),
    );
    expect(invokeSpy).toHaveBeenCalledWith("stage_send_files", { paths: ["C:\\temp\\a.txt"] });
    stopNative();
  });

  it("createRemoteVideoStream paints RGBA frames, manages WebCodecs fallback, and exports snapshots", async () => {
    const createImageData = vi.fn((w: number, h: number) => ({
      width: w,
      height: h,
      data: new Uint8ClampedArray(w * h * 4),
    }));
    const putImageData = vi.fn();
    const drawImage = vi.fn();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
      () =>
        ({
          createImageData,
          putImageData,
          drawImage,
          clearRect: vi.fn(),
        }) as unknown as CanvasRenderingContext2D,
    );
    const toDataUrlSpy = vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AA==");

    let outputCb: ((f: VideoFrame) => void) | null = null;
    let errorCb: ((e: Error) => void) | null = null;
    class MockDecoder {
      state: CodecState = "unconfigured";
      constructor(init: { output: (f: VideoFrame) => void; error: (e: Error) => void }) {
        outputCb = init.output;
        errorCb = init.error;
      }
      configure() {
        this.state = "configured";
      }
      decode() {}
      reset() {
        this.state = "unconfigured";
      }
      close() {
        this.state = "closed";
      }
    }
    class MockChunk {
      constructor(_init: unknown) {}
    }
    globalThis.VideoDecoder = MockDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = MockChunk as unknown as typeof EncodedVideoChunk;

    const screenKeyframe = vi.fn(async () => ({ ok: true }) as never);
    const screenSnapshot = vi.fn(async () => ({ data_base64: btoa("png"), format: "png" }) as never);
    let sentRgba = false;
    let sentH264 = false;

    const stream = createRemoteVideoStream({
      getApi: () => ({
        fetchScreenFrame: async (_seq, _timeout, signal) => {
          if (!sentRgba) {
            sentRgba = true;
            return makeRgbaPacket(7, 10, 6);
          }
          return new Promise((resolve) => {
            signal?.addEventListener("abort", () => resolve(null), { once: true });
          });
        },
        fetchScreenH264Frame: async (_seq, _timeout, signal) => {
          if (!sentH264) {
            sentH264 = true;
            return makeH264Packet(3, 9);
          }
          return new Promise((resolve) => {
            signal?.addEventListener("abort", () => resolve(null), { once: true });
          });
        },
        screenKeyframe,
        screenSnapshot,
      }),
    });

    const canvas = document.createElement("canvas");
    // Direct paintFrame caches ImageData across matching sizes and reallocates on resize
    expect(stream.paintFrame(canvas, 4, 2, new Uint8ClampedArray(4 * 2 * 4))).toBe(true);
    expect(stream.paintFrame(canvas, 4, 2, new Uint8ClampedArray(4 * 2 * 4))).toBe(true);
    expect(createImageData).toHaveBeenCalledTimes(1);
    expect(stream.paintFrame(canvas, 6, 3, new Uint8ClampedArray(6 * 3 * 4))).toBe(true);
    expect(createImageData).toHaveBeenCalledTimes(2);

    // WebCodecs pump path
    const onTeardown = vi.fn();
    const stopH264 = stream.startPump({
      canvas,
      peerId: "peer-1",
      useH264: true,
      isActive: () => true,
      onTeardown,
    });
    await vi.waitFor(() => expect(outputCb).not.toBeNull());
    outputCb!({
      codedWidth: 1280,
      codedHeight: 720,
      displayWidth: 1280,
      displayHeight: 720,
      timestamp: 1000,
      close: vi.fn(),
    } as unknown as VideoFrame);
    expect(stream.decoderMode).toBe("HW/WebCodecs");
    expect(stream.frameSeq).toBe(9);
    expect(stream.frameWidth).toBe(1280);
    expect(stream.frameHeight).toBe(720);
    expect(stream.lastFrameAtMs).toBeGreaterThan(0);

    await stream.requestKeyframe();
    expect(screenKeyframe).toHaveBeenCalledTimes(1);

    expect(
      await stream.captureSnapshot({
        canvas,
        peerId: "peer-1",
        active: true,
        canvasFirst: "webcodecs",
      }),
    ).toBe(true);
    expect(toDataUrlSpy).toHaveBeenCalledTimes(1);
    expect(screenSnapshot).not.toHaveBeenCalled();

    errorCb!(new Error("decoder failed"));
    expect(stream.webcodecsFallback).toBe(true);
    expect(stream.decoderMode).toBe("RGBA");

    stopH264();
    expect(onTeardown).toHaveBeenCalledTimes(1);
    expect(stream.activeWcPlayer).toBeNull();

    // RGBA pump path
    const stopRgba = stream.startPump({
      canvas,
      peerId: "peer-1",
      useH264: false,
      isActive: () => true,
    });
    await vi.waitFor(() => expect(stream.frameSeq).toBe(7));
    expect(stream.frameWidth).toBe(10);
    expect(stream.frameHeight).toBe(6);
    stopRgba();

    stream.resetMetrics({ resetWebcodecsFallback: true });
    expect(stream.frameSeq).toBe(0);
    expect(stream.webcodecsFallback).toBe(false);
    expect(stream.frameFreezeRecovering).toBe(false);
  });

  it("createRemoteVideoStream startFreezeWatchdog detects >4s freeze, zeroes FPS, requests 1 keyframe, and clears on frame", async () => {
    vi.useFakeTimers();
    try {
      let frameResolvers: Array<(pkt: Uint8Array) => void> = [];
      const screenKeyframe = vi.fn().mockResolvedValue({ ok: true });
      const stream = createRemoteVideoStream({
        getApi: () =>
          ({
            fetchScreenFrame: () =>
              new Promise<Uint8Array>((resolve) => {
                frameResolvers.push(resolve);
              }),
            screenKeyframe,
          }) as never,
      });

      const canvas = document.createElement("canvas");
      vi.spyOn(canvas, "getContext").mockReturnValue({
        createImageData: (w: number, h: number) => ({ width: w, height: h, data: new Uint8ClampedArray(w * h * 4) }),
        putImageData: vi.fn(),
        clearRect: vi.fn(),
      } as unknown as CanvasRenderingContext2D);

      const stopWatchdog = stream.startFreezeWatchdog();
      const stopPump = stream.startPump({
        canvas,
        peerId: "peer-freeze",
        useH264: false,
        isActive: () => true,
      });

      await vi.advanceTimersByTimeAsync(10);
      frameResolvers.shift()!(makeRgbaPacket(1));
      await vi.advanceTimersByTimeAsync(10);
      expect(stream.frameSeq).toBe(1);
      expect(stream.frameFreezeRecovering).toBe(false);

      // Advance past 4000ms freeze threshold without new frames
      await vi.advanceTimersByTimeAsync(5000);
      expect(stream.frameFreezeRecovering).toBe(true);
      expect(stream.measuredFps).toBe(0);
      expect(screenKeyframe).toHaveBeenCalledTimes(1);

      // Additional seconds while stalled do not spam keyframe requests
      await vi.advanceTimersByTimeAsync(2000);
      expect(screenKeyframe).toHaveBeenCalledTimes(1);

      // Next delivered frame clears freeze recovery state
      frameResolvers.shift()!(makeRgbaPacket(2));
      await vi.advanceTimersByTimeAsync(10);
      expect(stream.frameSeq).toBe(2);
      expect(stream.frameFreezeRecovering).toBe(false);

      stopPump();
      stopWatchdog();
    } finally {
      vi.useRealTimers();
    }
  });

  it("createPeerFileDrop queues concurrent drops, isolates per-file errors, and supports cancelTransfer", async () => {
    const sent: string[] = [];
    const cancelled: string[] = [];
    let resolveFirstStage!: (v: Array<{ name: string; staged_rel: string; size: number }>) => void;
    let resolveSecondSend!: (v: unknown) => void;
    let stageCall = 0;

    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: vi.fn((cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "stage_send_files") {
            stageCall += 1;
            const paths = (args?.paths as string[]) ?? [];
            if (stageCall === 1) {
              return new Promise((res) => {
                resolveFirstStage = res;
              });
            }
            return Promise.resolve(paths.map((p, idx) => ({ name: p, staged_rel: `rel_${idx}`, size: 500 })));
          }
          return Promise.resolve({});
        }) as never,
      },
      event: { listen: async () => () => {} },
    };

    const onSent = vi.fn();
    const dropCtrl = createPeerFileDrop({
      getApi: () => ({
        sendClientFile: vi.fn(async (req) => {
          if (req.name === "bad.bin") throw new Error("disk full");
          if (req.name === "long.bin") {
            return await new Promise<never>((res) => {
              resolveSecondSend = res as (v: unknown) => void;
            });
          }
          sent.push(req.name ?? "");
          return { transfer_id: "tx-1", name: req.name ?? "", size: 500, peer: "peer-1" } as never;
        }),
        sendFile: vi.fn(async () => ({ ok: true }) as never),
        cancelTransfer: vi.fn(async (id: string) => {
          cancelled.push(id);
          return {} as never;
        }),
        transfers: vi.fn(
          async () =>
            ({
              active_count: 0,
              terminal_count: 0,
              transfers: [],
              stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
            }) as never,
        ),
      }),
      getPeerId: () => "peer-1",
      isEnabled: () => true,
      onSent,
    });

    const p1 = dropCtrl.sendDroppedPaths(["a.txt", "bad.bin"]);
    const p2 = dropCtrl.sendDroppedPaths(["b.txt"]);
    await vi.waitFor(() => expect(stageCall).toBe(1));
    expect(dropCtrl.queuedCount).toBe(1);

    resolveFirstStage([
      { name: "a.txt", staged_rel: "rel_a", size: 500 },
      { name: "bad.bin", staged_rel: "rel_bad", size: 500 },
    ]);
    await Promise.all([p1, p2]);
    expect(sent).toEqual(["a.txt", "b.txt"]);
    expect(onSent).toHaveBeenCalledWith(["a.txt"]);
    expect(onSent).toHaveBeenCalledWith(["b.txt"]);

    // Live transfer cancel test
    const p3 = dropCtrl.sendDroppedPaths(["ok1.txt", "long.bin"]);
    await vi.waitFor(() => expect(sent).toContain("ok1.txt"));
    await dropCtrl.cancelActiveTransfers();
    expect(cancelled).toContain("tx-1");
    resolveSecondSend?.({ transfer_id: "tx-2", name: "long.bin", size: 500, peer: "peer-1" });
    await p3;
  });

  it("createPeerFileDrop starts at 0%, waits through pending outbox grace, and reports rejected/failed transfers as error", async () => {
    const onSent = vi.fn();
    let poll = 0;
    const observedPercents: number[] = [];

    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: vi.fn(async (cmd: string) => {
          if (cmd === "stage_send_files") {
            return [{ name: "rejected.zip", staged_rel: "rel_rej", size: 4096 }];
          }
          return {};
        }) as never,
      },
      event: { listen: async () => () => {} },
    };

    const dropCtrl = createPeerFileDrop({
      getApi: () => ({
        sendClientFile: vi.fn(async () => ({ transfer_id: "tx-rej", name: "rejected.zip", size: 4096, peer: "peer-1" }) as never),
        sendFile: vi.fn(async () => ({ ok: true }) as never),
        outbox: vi.fn(async () => {
          return {
            total: 1,
            returned: 1,
            entries: [
              {
                id: "ob-1",
                transfer_id: "tx-rej",
                peer: "peer-1",
                filename: "rejected.zip",
                size: 4096,
                sha256: "x",
                status: poll < 2 ? "pending" : "failed",
                error: poll < 2 ? undefined : "对端拒绝接收",
                started_ms: 1,
                speed_bps: 0,
              },
            ],
          } as never;
        }),
        transfers: vi.fn(async () => {
          poll += 1;
          observedPercents.push(dropCtrl.percent);
          if (poll === 1) {
            return {
              active_count: 0,
              terminal_count: 0,
              transfers: [],
              stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
            } as never;
          }
          return {
            active_count: 0,
            terminal_count: 1,
            transfers: [
              {
                transfer_id: "tx-rej",
                peer: "peer-1",
                direction: "outbound",
                filename: "rejected.zip",
                total: 4096,
                transferred: 0,
                speed_bps: 0,
                phase: "failed",
                error: "对端拒绝接收",
                started_ms: 1,
                updated_ms: 2,
              },
            ],
            stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 1 },
          } as never;
        }),
      }),
      getPeerId: () => "peer-1",
      isEnabled: () => true,
      pollIntervalMs: 10,
      onSent,
    });

    await dropCtrl.sendDroppedPaths(["C:\\temp\\rejected.zip"]);
    expect(observedPercents[0]).toBe(0);
    expect(onSent).not.toHaveBeenCalled();
  });

  it("createRemoteVideoStream retries keyframe on interval while frozen, clears error cooldown, caps retries, and ignores explicit requestKeyframe", async () => {
    vi.useFakeTimers();
    try {
      const frameResolvers: Array<(pkt: Uint8Array) => void> = [];
      const screenKeyframe = vi.fn().mockResolvedValue({ ok: true });
      const stream = createRemoteVideoStream({
        getApi: () =>
          ({
            fetchScreenFrame: () =>
              new Promise<Uint8Array>((resolve) => {
                frameResolvers.push(resolve);
              }),
            screenKeyframe,
          }) as never,
      });

      const canvas = document.createElement("canvas");
      vi.spyOn(canvas, "getContext").mockReturnValue({
        createImageData: (w: number, h: number) => ({ width: w, height: h, data: new Uint8ClampedArray(w * h * 4) }),
        putImageData: vi.fn(),
        clearRect: vi.fn(),
      } as unknown as CanvasRenderingContext2D);

      // Explicit requestKeyframe before freeze must NOT block watchdog recovery
      await stream.requestKeyframe();
      expect(screenKeyframe).toHaveBeenCalledTimes(1);

      const stopWatchdog = stream.startFreezeWatchdog({
        thresholdMs: 4000,
        intervalMs: 1000,
        retryIntervalMs: 4500,
        maxRetries: 4,
      });
      const stopPump = stream.startPump({
        canvas,
        peerId: "peer-retry",
        useH264: false,
        isActive: () => true,
      });

      await vi.advanceTimersByTimeAsync(10);
      frameResolvers.shift()!(makeRgbaPacket(1));
      await vi.advanceTimersByTimeAsync(10);
      expect(stream.frameSeq).toBe(1);

      // Advance past freeze threshold -> retry #1 fires
      await vi.advanceTimersByTimeAsync(5000);
      expect(stream.frameFreezeRecovering).toBe(true);
      expect(screenKeyframe).toHaveBeenCalledTimes(2);

      // +2000ms -> within 4500ms cooldown, does NOT retry yet
      await vi.advanceTimersByTimeAsync(2000);
      expect(screenKeyframe).toHaveBeenCalledTimes(2);

      // +3000ms (total 5000ms >= 4500ms) -> retry #2 fires (with failure so cooldown clears)
      screenKeyframe.mockRejectedValueOnce(new Error("transient"));
      await vi.advanceTimersByTimeAsync(3000);
      expect(screenKeyframe).toHaveBeenCalledTimes(3);

      // Next 1000ms tick immediately triggers retry #3 because failed attempt cleared cooldown
      await vi.advanceTimersByTimeAsync(1000);
      expect(screenKeyframe).toHaveBeenCalledTimes(4);

      // Wait another 5000ms -> retry #4 fires (hits maxRetries=4 cap)
      await vi.advanceTimersByTimeAsync(5000);
      expect(screenKeyframe).toHaveBeenCalledTimes(5);

      // Even after 10000ms more, bounded cap stops further retries while still frozen
      await vi.advanceTimersByTimeAsync(10000);
      expect(screenKeyframe).toHaveBeenCalledTimes(5);

      // Frame arrival clears freeze state and resets retry counter
      frameResolvers.shift()!(makeRgbaPacket(2));
      await vi.advanceTimersByTimeAsync(10);
      expect(stream.frameFreezeRecovering).toBe(false);

      // Freezing again later recovers cleanly up to cap again
      await vi.advanceTimersByTimeAsync(5000);
      expect(stream.frameFreezeRecovering).toBe(true);
      expect(screenKeyframe).toHaveBeenCalledTimes(6);

      stopPump();
      stopWatchdog();
    } finally {
      vi.useRealTimers();
    }
  });

  it("createRemoteVideoStream triggers pre-first-frame freeze watchdog and delivers SW-fallback immediate + trailing debounced keyframes", async () => {
    vi.useFakeTimers();
    try {
      const h264Resolvers: Array<(pkt: ArrayBuffer | null) => void> = [];
      const screenKeyframe = vi.fn().mockResolvedValue({ ok: true });
      const configs: Array<{ hardwareAcceleration?: string }> = [];
      let lastErrorCb: ((err: DOMException) => void) | null = null;

      class SwFallbackDecoder {
        state: CodecState = "unconfigured";
        decodeQueueSize = 0;
        static isConfigSupported = vi.fn(async () => ({ supported: true }));
        constructor(init: { output: (f: VideoFrame) => void; error: (err: DOMException) => void }) {
          void init.output;
          lastErrorCb = init.error;
        }
        configure(cfg: { hardwareAcceleration?: string }) {
          configs.push(cfg);
          this.state = "configured";
        }
        decode() {}
        reset() {
          this.state = "unconfigured";
        }
        close() {
          this.state = "closed";
        }
      }
      class FakeChunk {
        constructor(_init: unknown) {}
      }
      globalThis.VideoDecoder = SwFallbackDecoder as unknown as typeof VideoDecoder;
      globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

      const makeDeltaPacket = (gen: number, seq: number, width = 1280, height = 720): ArrayBuffer => {
        const payload = new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]);
        const buf = new Uint8Array(H264_HEADER_BYTES + payload.byteLength);
        const view = new DataView(buf.buffer);
        view.setUint32(0, gen, true);
        view.setUint32(8, seq, true);
        view.setUint32(16, width, true);
        view.setUint32(20, height, true);
        view.setUint32(24, H264_FLAG_H264, true);
        view.setUint32(28, gen * 16_666, true);
        buf.set(payload, H264_HEADER_BYTES);
        return buf.buffer;
      };

      const stream = createRemoteVideoStream({
        getApi: () =>
          ({
            fetchScreenH264Frame: (_afterSeq: number, _timeoutMs?: number, signal?: AbortSignal) =>
              new Promise<ArrayBuffer | null>((resolve) => {
                if (signal?.aborted) {
                  resolve(null);
                  return;
                }
                const onAbort = () => resolve(null);
                signal?.addEventListener("abort", onAbort, { once: true });
                h264Resolvers.push((pkt) => {
                  signal?.removeEventListener("abort", onAbort);
                  resolve(pkt);
                });
              }),
            screenKeyframe,
          }) as never,
      });

      const canvas = document.createElement("canvas");
      vi.spyOn(canvas, "getContext").mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);

      const stopWatchdog = stream.startFreezeWatchdog({ thresholdMs: 4000, intervalMs: 1000 });
      const stopPump = stream.startPump({
        canvas,
        peerId: "peer-h264-init",
        useH264: true,
        isActive: () => true,
      });

      // 1) Two initial non-IDR deltas before any IDR trigger pump keyframe request #1.
      await vi.advanceTimersByTimeAsync(10);
      h264Resolvers.shift()!(makeDeltaPacket(1, 1));
      await vi.advanceTimersByTimeAsync(10);
      h264Resolvers.shift()!(makeDeltaPacket(2, 2));
      await vi.advanceTimersByTimeAsync(10);
      expect(screenKeyframe).toHaveBeenCalledTimes(1);

      // 2) IDR arrives 50ms later, configures HW decoder, and fails -> SW fallback completes within 500ms!
      await vi.advanceTimersByTimeAsync(50);
      h264Resolvers.shift()!(makeH264Packet(3, 3));
      await vi.advanceTimersByTimeAsync(10);
      expect(configs[0]?.hardwareAcceleration).toBe("prefer-hardware");
      lastErrorCb!(new DOMException("hw decode failed", "EncodingError"));
      await vi.advanceTimersByTimeAsync(10);
      // Immediate SW fallback keyframe must NOT be swallowed by the 500ms debounce window.
      expect(screenKeyframe).toHaveBeenCalledTimes(2);

      // 3) SW decoder receives an IDR (1280x720) then a rotated delta (720x1280) 100ms later (inside 500ms debounce)
      //    -> non-immediate onNeedKeyframe schedules a trailing timer that fires after the remaining window.
      await vi.advanceTimersByTimeAsync(50);
      h264Resolvers.shift()!(makeH264Packet(4, 4));
      await vi.advanceTimersByTimeAsync(50);
      expect(configs[1]?.hardwareAcceleration).toBe("prefer-software");
      h264Resolvers.shift()!(makeDeltaPacket(5, 5, 720, 1280));
      await vi.advanceTimersByTimeAsync(10);
      expect(screenKeyframe).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(500);
      expect(screenKeyframe).toHaveBeenCalledTimes(3);

      // 4) Zero decoded frames ever arrived (lastFrameAtMs === 0), yet pre-first-frame watchdog triggers recovery >4s after pump start!
      expect(stream.lastFrameAtMs).toBe(0);
      await vi.advanceTimersByTimeAsync(4500);
      expect(stream.frameFreezeRecovering).toBe(true);
      expect(screenKeyframe.mock.calls.length).toBeGreaterThanOrEqual(4);

      stopPump();
      stopWatchdog();
    } finally {
      vi.useRealTimers();
    }
  });

  it("createPeerFileDrop unstages remaining files when cancelled after stage_send_files and aborts watchTrackedTransfers on unmount", async () => {
    let resolveStage!: (v: Array<{ name: string; staged_rel: string; size: number }>) => void;
    const unstagedBatches: string[][] = [];
    const sendClientFile = vi.fn(async () => ({ transfer_id: "tx-watch", name: "live.bin", size: 2048, peer: "peer-1" }));
    const transfersPoll = vi.fn(async () => ({
      active_count: 1,
      terminal_count: 0,
      transfers: [
        {
          transfer_id: "tx-watch",
          peer: "peer-1",
          direction: "outbound" as const,
          filename: "live.bin",
          total: 2048,
          transferred: 512,
          speed_bps: 100,
          phase: "transferring" as const,
          started_ms: 1,
          updated_ms: 2,
        },
      ],
      stats: { bytes_sent: 0, bytes_received: 0, completed_count: 0, failed_count: 0 },
    }));

    let stageCall = 0;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: vi.fn((cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "stage_send_files") {
            stageCall += 1;
            if (stageCall === 1) {
              return new Promise((res) => {
                resolveStage = res;
              });
            }
            return Promise.resolve([{ name: "live.bin", staged_rel: "rel_live", size: 2048 }]);
          }
          if (cmd === "unstage_send_files") {
            unstagedBatches.push((args?.stagedRels as string[]) ?? []);
            return Promise.resolve(unstagedBatches[unstagedBatches.length - 1].length);
          }
          return Promise.resolve({});
        }) as never,
      },
      event: { listen: async () => () => {} },
    };

    const dropCtrl = createPeerFileDrop({
      getApi: () => ({
        sendClientFile: sendClientFile as never,
        sendFile: vi.fn(async () => ({ ok: true }) as never),
        transfers: transfersPoll as never,
      }),
      getPeerId: () => "peer-1",
      isEnabled: () => true,
      pollIntervalMs: 30_000,
    });

    // Cancel while stage_send_files is in-flight -> resolves and immediately calls unstage_send_files!
    const pCancel = dropCtrl.sendDroppedPaths(["a.bin", "b.bin"]);
    await vi.waitFor(() => expect(stageCall).toBe(1));
    await dropCtrl.cancelActiveTransfers();
    resolveStage([
      { name: "a.bin", staged_rel: "rel_a", size: 100 },
      { name: "b.bin", staged_rel: "rel_b", size: 200 },
    ]);
    await pCancel;
    expect(unstagedBatches).toEqual([["rel_a", "rel_b"]]);
    expect(sendClientFile).not.toHaveBeenCalled();

    // Unmount/cleanup via bindTauriDrops disposer aborts watchTrackedTransfers immediately (without waiting 30s).
    const unbind = dropCtrl.bindTauriDrops();
    const startedAt = Date.now();
    const pWatch = dropCtrl.sendDroppedPaths(["live.bin"]);
    await vi.waitFor(() => expect(transfersPoll).toHaveBeenCalledTimes(1));
    unbind();
    await pWatch;
    expect(Date.now() - startedAt).toBeLessThan(2000);
    expect(transfersPoll).toHaveBeenCalledTimes(1);

    // Calling dispose() prevents future drops and tears down cleanly.
    dropCtrl.dispose();
    await dropCtrl.sendDroppedPaths(["after-dispose.bin"]);
    expect(stageCall).toBe(2);
  });
});
