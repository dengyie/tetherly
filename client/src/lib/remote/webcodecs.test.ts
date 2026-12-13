import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_AVC_CODEC,
  extractAvcCodecFromAnnexB,
  H264_FLAG_DISCONTINUITY,
  H264_FLAG_H264,
  H264_FLAG_IDR,
  H264_HEADER_BYTES,
  parseH264Packet,
  WebCodecsH264Player,
} from "./webcodecs";

function buildH264Packet(opts: {
  gen: number;
  seq: number;
  width: number;
  height: number;
  flags: number;
  tsUs: number;
  payload: Uint8Array;
}): ArrayBuffer {
  const buf = new Uint8Array(H264_HEADER_BYTES + opts.payload.byteLength);
  const view = new DataView(buf.buffer);
  const writeU64 = (offset: number, val: number) => {
    const low = val >>> 0;
    const high = Math.floor(val / 0x1_0000_0000) >>> 0;
    view.setUint32(offset, low, true);
    view.setUint32(offset + 4, high, true);
  };
  writeU64(0, opts.gen);
  writeU64(8, opts.seq);
  view.setUint32(16, opts.width, true);
  view.setUint32(20, opts.height, true);
  view.setUint32(24, opts.flags, true);
  writeU64(28, opts.tsUs);
  buf.set(opts.payload, H264_HEADER_BYTES);
  return buf.buffer;
}

describe("WebCodecs H.264 parser and player", () => {
  const origVideoDecoder = globalThis.VideoDecoder;
  const origEncodedVideoChunk = globalThis.EncodedVideoChunk;

  afterEach(() => {
    globalThis.VideoDecoder = origVideoDecoder;
    globalThis.EncodedVideoChunk = origEncodedVideoChunk;
    vi.restoreAllMocks();
  });

  it("parses exact 36-byte LE header and rejects malformed packets", () => {
    const payload = new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f]);
    const buf = buildH264Packet({
      gen: 0x1_0000_0005,
      seq: 42,
      width: 1920,
      height: 1080,
      flags: H264_FLAG_IDR | H264_FLAG_H264,
      tsUs: 123_456_789,
      payload,
    });

    const parsed = parseH264Packet(buf);
    expect(parsed).not.toBeNull();
    expect(parsed?.gen).toBe(0x1_0000_0005);
    expect(parsed?.seq).toBe(42);
    expect(parsed?.width).toBe(1920);
    expect(parsed?.height).toBe(1080);
    expect(parsed?.isIdr).toBe(true);
    expect(parsed?.isH264).toBe(true);
    expect(parsed?.discontinuity).toBe(false);
    expect(parsed?.tsUs).toBe(123_456_789);
    expect(Array.from(parsed?.data ?? [])).toEqual(Array.from(payload));

    const discont = parseH264Packet(
      buildH264Packet({
        gen: 2,
        seq: 2,
        width: 1920,
        height: 1080,
        flags: H264_FLAG_H264 | H264_FLAG_DISCONTINUITY,
        tsUs: 456,
        payload,
      }),
    );
    expect(H264_FLAG_DISCONTINUITY).toBe(4);
    expect(discont?.discontinuity).toBe(true);
    expect(discont?.isIdr).toBe(false);

    // Too short / empty payload / zero dimensions
    expect(parseH264Packet(new Uint8Array(20))).toBeNull();
    expect(parseH264Packet(new Uint8Array(36))).toBeNull();
    expect(
      parseH264Packet(
        buildH264Packet({ gen: 1, seq: 1, width: 0, height: 1080, flags: 3, tsUs: 1, payload }),
      ),
    ).toBeNull();
  });

  it("extracts avc1.PPCCLL codec string from 3-byte and 4-byte Annex-B SPS", () => {
    // 4-byte start code SPS (High profile 0x64, constraints 0x00, level 0x28 = 4.0)
    const sps4 = new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28, 0xac]);
    expect(extractAvcCodecFromAnnexB(sps4)).toBe("avc1.640028");

    // Preceded by AUD (nalType 9) then 3-byte start code SPS (Baseline 0x42 0xE0 0x1F)
    const sps3 = new Uint8Array([
      0x00, 0x00, 0x01, 0x09, 0xf0,
      0x00, 0x00, 0x01, 0x27, 0x42, 0xe0, 0x1f, 0x8c,
    ]);
    expect(extractAvcCodecFromAnnexB(sps3)).toBe("avc1.42E01F");

    // Non-SPS IDR slice only
    expect(extractAvcCodecFromAnnexB(new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x65, 0x88]))).toBeNull();
  });

  it("gates on first keyframe, configures VideoDecoder, draws and closes VideoFrames, and disposes cleanly", () => {
    const configs: Array<{ codec: string; hardwareAcceleration?: string; optimizeForLatency?: boolean }> = [];
    const decodedChunks: Array<{ type: string; timestamp: number; byteLength: number }> = [];
    let outputCb: ((frame: VideoFrame) => void) | null = null;
    let errorCb: ((err: DOMException) => void) | null = null;
    let decoderState: "unconfigured" | "configured" | "closed" = "unconfigured";
    const closeDecoderSpy = vi.fn(() => {
      decoderState = "closed";
    });
    const resetDecoderSpy = vi.fn(() => {
      decoderState = "unconfigured";
    });

    class FakeVideoDecoder {
      get state() {
        return decoderState;
      }
      constructor(init: { output: (f: VideoFrame) => void; error: (e: DOMException) => void }) {
        outputCb = init.output;
        errorCb = init.error;
      }
      configure(cfg: { codec: string; hardwareAcceleration?: string; optimizeForLatency?: boolean }) {
        configs.push(cfg);
        decoderState = "configured";
      }
      decode(chunk: { type: string; timestamp: number; byteLength: number }) {
        decodedChunks.push({ type: chunk.type, timestamp: chunk.timestamp, byteLength: chunk.byteLength });
      }
      reset() {
        resetDecoderSpy();
      }
      close() {
        closeDecoderSpy();
      }
    }

    class FakeEncodedVideoChunk {
      readonly type: string;
      readonly timestamp: number;
      readonly byteLength: number;
      constructor(init: { type: string; timestamp: number; data: Uint8Array }) {
        this.type = init.type;
        this.timestamp = init.timestamp;
        this.byteLength = init.data.byteLength;
      }
    }

    globalThis.VideoDecoder = FakeVideoDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeEncodedVideoChunk as unknown as typeof EncodedVideoChunk;

    expect(WebCodecsH264Player.isSupported()).toBe(true);

    const drawImage = vi.fn();
    const canvas = document.createElement("canvas");
    vi.spyOn(canvas, "getContext").mockReturnValue({ drawImage } as unknown as CanvasRenderingContext2D);

    const onFrame = vi.fn();
    const onError = vi.fn();
    const player = new WebCodecsH264Player({ canvas, onFrame, onError });

    // Delta frame before first keyframe must be dropped.
    const deltaPkt = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 1280,
        height: 720,
        flags: H264_FLAG_H264,
        tsUs: 1000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]),
      }),
    )!;
    expect(player.submitPacket(deltaPkt)).toBe(false);
    expect(decodedChunks).toHaveLength(0);
    expect(player.isWaitingForKeyframe).toBe(true);

    // IDR frame with SPS configures decoder and submits key chunk.
    const idrPkt = parseH264Packet(
      buildH264Packet({
        gen: 2,
        seq: 2,
        width: 1280,
        height: 720,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 2000,
        payload: new Uint8Array([
          0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1f, 0xac,
          0x00, 0x00, 0x00, 0x01, 0x65, 0x88,
        ]),
      }),
    )!;
    expect(player.submitPacket(idrPkt)).toBe(true);
    expect(configs).toEqual([
      {
        codec: "avc1.64001F",
        codedWidth: 1280,
        codedHeight: 720,
        hardwareAcceleration: "prefer-hardware",
        optimizeForLatency: true,
      },
    ]);
    expect(decodedChunks).toEqual([{ type: "key", timestamp: 2000, byteLength: idrPkt.data.byteLength }]);
    expect(player.isWaitingForKeyframe).toBe(false);

    // Following delta frame is now accepted.
    expect(player.submitPacket(deltaPkt)).toBe(true);
    expect(decodedChunks).toHaveLength(2);

    // Emit decoded VideoFrame and verify resize + draw + frame.close()
    const frameClose1 = vi.fn();
    outputCb!({
      codedWidth: 1280,
      codedHeight: 720,
      displayWidth: 1280,
      displayHeight: 720,
      timestamp: 2000,
      close: frameClose1,
    } as unknown as VideoFrame);

    expect(canvas.width).toBe(1280);
    expect(canvas.height).toBe(720);
    expect(drawImage).toHaveBeenCalledTimes(1);
    expect(frameClose1).toHaveBeenCalledTimes(1);
    expect(onFrame).toHaveBeenCalledWith({ width: 1280, height: 720, timestampUs: 2000 });

    // Even if drawImage throws, VideoFrame.close() MUST run in finally!
    drawImage.mockImplementationOnce(() => {
      throw new Error("draw failed");
    });
    const frameClose2 = vi.fn();
    expect(() =>
      outputCb!({
        codedWidth: 1280,
        codedHeight: 720,
        displayWidth: 1280,
        displayHeight: 720,
        timestamp: 3000,
        close: frameClose2,
      } as unknown as VideoFrame),
    ).toThrow("draw failed");
    expect(frameClose2).toHaveBeenCalledTimes(1);

    // Reset re-arms keyframe gate
    player.reset();
    expect(player.isWaitingForKeyframe).toBe(true);
    expect(resetDecoderSpy).toHaveBeenCalledTimes(1);

    // Dispose closes decoder idempotently
    player.dispose();
    player.dispose();
    expect(closeDecoderSpy).toHaveBeenCalledTimes(1);
    expect(errorCb).not.toBeNull();
  });

  it("triggers onError fallback when decoder reports an error or decode throws", () => {
    let errorCb: ((err: DOMException) => void) | null = null;
    const closeSpy = vi.fn();
    class FailingDecoder {
      state = "configured";
      constructor(init: { error: (e: DOMException) => void }) {
        errorCb = init.error;
      }
      configure() {}
      decode() {}
      close() {
        closeSpy();
        this.state = "closed";
      }
    }
    class FakeChunk {
      constructor(_init: unknown) {}
    }

    globalThis.VideoDecoder = FailingDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const canvas = document.createElement("canvas");
    const onError = vi.fn();
    const player = new WebCodecsH264Player({ canvas, codec: DEFAULT_AVC_CODEC, onError });
    const idr = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 640,
        height: 480,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 100,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;
    expect(player.submitPacket(idr)).toBe(true);
    expect(player.currentCodec).toBe(DEFAULT_AVC_CODEC);

    errorCb!(new DOMException("hw decoder lost", "EncodingError"));
    expect(onError).toHaveBeenCalledTimes(1);
    expect(onError.mock.calls[0]?.[0]?.message).toContain("hw decoder lost");
    expect(closeSpy).toHaveBeenCalledTimes(1);
    // Subsequent submits are ignored after failure
    expect(player.submitPacket(idr)).toBe(false);
  });

  it("resets decoder and triggers onNeedKeyframe when decodeQueueSize >= 4 on non-IDR packet", () => {
    let queueSize = 0;
    let state: "unconfigured" | "configured" | "closed" = "unconfigured";
    const resetSpy = vi.fn(() => {
      state = "unconfigured";
    });
    const decoded: string[] = [];

    class QueuedDecoder {
      get state() {
        return state;
      }
      get decodeQueueSize() {
        return queueSize;
      }
      configure() {
        state = "configured";
      }
      decode(chunk: { type: string }) {
        decoded.push(chunk.type);
      }
      reset() {
        resetSpy();
      }
      close() {
        state = "closed";
      }
    }
    class FakeChunk {
      readonly type: string;
      constructor(init: { type: string }) {
        this.type = init.type;
      }
    }

    globalThis.VideoDecoder = QueuedDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const canvas = document.createElement("canvas");
    const onNeedKeyframe = vi.fn();
    const player = new WebCodecsH264Player({ canvas, onNeedKeyframe });

    const idr = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 1280,
        height: 720,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 1000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;
    const delta = parseH264Packet(
      buildH264Packet({
        gen: 2,
        seq: 2,
        width: 1280,
        height: 720,
        flags: H264_FLAG_H264,
        tsUs: 2000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]),
      }),
    )!;

    expect(player.submitPacket(idr)).toBe(true);
    expect(player.isWaitingForKeyframe).toBe(false);

    // Backpressure >= 4 on non-IDR triggers reset + onNeedKeyframe and drops delta
    queueSize = 4;
    expect(player.submitPacket(delta)).toBe(false);
    expect(resetSpy).toHaveBeenCalledTimes(1);
    expect(onNeedKeyframe).toHaveBeenCalledTimes(1);
    expect(player.isWaitingForKeyframe).toBe(true);
    expect(decoded).toEqual(["key"]);

    // Subsequent IDR passes even if queueSize was >= 4 and clears waitingForKeyframe
    expect(player.submitPacket(idr)).toBe(true);
    expect(player.isWaitingForKeyframe).toBe(false);
    expect(decoded).toEqual(["key", "key"]);
  });

  it("falls back to prefer-software via isConfigSupported before failing and caches getContext(2d)", async () => {
    const configs: Array<{ hardwareAcceleration?: string }> = [];
    const outputCallbacks: Array<(f: VideoFrame) => void> = [];
    let errorCallback: ((err: Error) => void) | null = null;
    const isConfigSupported = vi.fn(async () => ({ supported: true }));

    class FallbackDecoder {
      state: CodecState = "unconfigured";
      decodeQueueSize = 0;
      static isConfigSupported = isConfigSupported;
      constructor(init: { output: (f: VideoFrame) => void; error: (err: Error) => void }) {
        outputCallbacks.push(init.output);
        errorCallback = init.error;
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

    globalThis.VideoDecoder = FallbackDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const canvas = document.createElement("canvas");
    const drawImage = vi.fn();
    const getContextSpy = vi.fn(() => ({ drawImage } as unknown as CanvasRenderingContext2D));
    canvas.getContext = getContextSpy as unknown as typeof canvas.getContext;

    const onNeedKeyframe = vi.fn();
    const onError = vi.fn();
    const player = new WebCodecsH264Player({ canvas, onNeedKeyframe, onError });

    const idr = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 640,
        height: 360,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 1000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1e, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;

    expect(player.submitPacket(idr)).toBe(true);
    expect(configs[0]?.hardwareAcceleration).toBe("prefer-hardware");

    // Simulate hardware decoder error -> probes prefer-software, requests keyframe, does NOT emit fatal onError
    errorCallback!(new Error("hw unsupported"));
    await vi.waitFor(() => expect(isConfigSupported).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(onNeedKeyframe).toHaveBeenCalledTimes(1));
    expect(onError).not.toHaveBeenCalled();

    // Next IDR reconfigures with prefer-software
    expect(player.submitPacket(idr)).toBe(true);
    expect(configs[1]?.hardwareAcceleration).toBe("prefer-software");

    // Outputting multiple frames calls getContext("2d", { alpha: false }) only once (cached)
    const emit = outputCallbacks[outputCallbacks.length - 1]!;
    emit({ codedWidth: 640, codedHeight: 360, displayWidth: 640, displayHeight: 360, timestamp: 1, close: vi.fn() } as unknown as VideoFrame);
    emit({ codedWidth: 640, codedHeight: 360, displayWidth: 640, displayHeight: 360, timestamp: 2, close: vi.fn() } as unknown as VideoFrame);
    expect(getContextSpy).toHaveBeenCalledTimes(1);
    expect(getContextSpy).toHaveBeenCalledWith("2d", { alpha: false });
    expect(drawImage).toHaveBeenCalledTimes(2);
  });

  it("resets decoder on orientation dimension change and drops stale generation frames", () => {
    const configs: Array<{ codec: string; codedWidth?: number; codedHeight?: number }> = [];
    const outputCbs: Array<(f: VideoFrame) => void> = [];
    let state: CodecState = "unconfigured";

    class RotatingDecoder {
      decodeQueueSize = 0;
      get state() {
        return state;
      }
      constructor(init: { output: (f: VideoFrame) => void; error: (err: Error) => void }) {
        outputCbs.push(init.output);
        void init.error;
      }
      configure(cfg: { codec: string; codedWidth?: number; codedHeight?: number }) {
        configs.push(cfg);
        state = "configured";
      }
      decode() {}
      reset() {
        state = "unconfigured";
      }
      close() {
        state = "closed";
      }
    }
    class FakeChunk {
      constructor(_init: unknown) {}
    }

    globalThis.VideoDecoder = RotatingDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const canvas = document.createElement("canvas");
    vi.spyOn(canvas, "getContext").mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);
    const onFrame = vi.fn();
    const onNeedKeyframe = vi.fn();
    const player = new WebCodecsH264Player({ canvas, onFrame, onNeedKeyframe });

    const portraitIdr = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 864,
        height: 1920,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 1000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;
    const landscapeDelta = parseH264Packet(
      buildH264Packet({
        gen: 2,
        seq: 2,
        width: 1920,
        height: 864,
        flags: H264_FLAG_H264,
        tsUs: 2000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]),
      }),
    )!;
    const landscapeIdr = parseH264Packet(
      buildH264Packet({
        gen: 3,
        seq: 3,
        width: 1920,
        height: 864,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 3000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;

    expect(player.submitPacket(portraitIdr)).toBe(true);
    const staleOutput = outputCbs[outputCbs.length - 1]!;

    // Non-IDR of new dimensions must reset decoder, request keyframe, and drop delta.
    expect(player.submitPacket(landscapeDelta)).toBe(false);
    expect(onNeedKeyframe).toHaveBeenCalledTimes(1);

    // New landscape IDR reconfigures with 1920x864.
    expect(player.submitPacket(landscapeIdr)).toBe(true);
    expect(configs).toHaveLength(2);
    expect(configs[1]).toMatchObject({ codedWidth: 1920, codedHeight: 864 });

    // Late frame from the old portrait generation must be closed and ignored!
    const staleClose = vi.fn();
    staleOutput({
      codedWidth: 864,
      codedHeight: 1920,
      displayWidth: 864,
      displayHeight: 1920,
      timestamp: 1000,
      close: staleClose,
    } as unknown as VideoFrame);
    expect(staleClose).toHaveBeenCalledTimes(1);
    expect(onFrame).not.toHaveBeenCalled();

    // Current landscape generation draws normally.
    const freshOutput = outputCbs[outputCbs.length - 1]!;
    const freshClose = vi.fn();
    freshOutput({
      codedWidth: 1920,
      codedHeight: 864,
      displayWidth: 1920,
      displayHeight: 864,
      timestamp: 3000,
      close: freshClose,
    } as unknown as VideoFrame);
    expect(freshClose).toHaveBeenCalledTimes(1);
    expect(onFrame).toHaveBeenCalledWith({ width: 1920, height: 864, timestampUs: 3000 });
  });

  it("ignores stale errors from replaced decoders, handles synchronous dispose in onFrame, and passes codedWidth/codedHeight to isConfigSupported", async () => {
    const errorCbs: Array<(err: Error) => void> = [];
    const outputCbs: Array<(f: VideoFrame) => void> = [];
    const isConfigSupported = vi.fn(async () => ({ supported: false }));

    class FencedDecoder {
      state: CodecState = "unconfigured";
      decodeQueueSize = 0;
      static isConfigSupported = isConfigSupported;
      constructor(init: { output: (f: VideoFrame) => void; error: (err: Error) => void }) {
        outputCbs.push(init.output);
        errorCbs.push(init.error);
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
    class FakeChunk {
      constructor(_init: unknown) {}
    }

    globalThis.VideoDecoder = FencedDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const canvas = document.createElement("canvas");
    vi.spyOn(canvas, "getContext").mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);

    const onError = vi.fn();
    const onFrame = vi.fn();
    const player = new WebCodecsH264Player({ canvas, onError, onFrame });

    const pkt1 = parseH264Packet(
      buildH264Packet({
        gen: 1,
        seq: 1,
        width: 800,
        height: 600,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 1000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1e, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;
    const pkt2 = parseH264Packet(
      buildH264Packet({
        gen: 2,
        seq: 2,
        width: 1280,
        height: 720,
        flags: H264_FLAG_IDR | H264_FLAG_H264,
        tsUs: 2000,
        payload: new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88]),
      }),
    )!;

    expect(player.submitPacket(pkt1)).toBe(true);
    expect(player.submitPacket(pkt2)).toBe(true);
    expect(errorCbs).toHaveLength(2);

    // Late error from replaced decoder #1 MUST NOT affect active decoder #2 or trigger isConfigSupported!
    errorCbs[0]!(new Error("stale decoder #1 failure"));
    expect(isConfigSupported).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();

    // If onFrame synchronously disposes the player and closes active frames, double-close in finally is caught cleanly.
    let closedOnce = false;
    onFrame.mockImplementationOnce(() => {
      player.dispose();
    });
    const doubleCloseThrows = vi.fn(() => {
      if (closedOnce) throw new Error("already closed");
      closedOnce = true;
    });
    expect(() =>
      outputCbs[1]!({
        codedWidth: 1280,
        codedHeight: 720,
        displayWidth: 1280,
        displayHeight: 720,
        timestamp: 2000,
        close: doubleCloseThrows,
      } as unknown as VideoFrame),
    ).not.toThrow();
    expect(doubleCloseThrows).toHaveBeenCalledTimes(2);

    // Second player verifies codedWidth/codedHeight are passed into VideoDecoder.isConfigSupported
    const onError2 = vi.fn();
    const player2 = new WebCodecsH264Player({ canvas, onError: onError2 });
    expect(player2.submitPacket(pkt2)).toBe(true);
    errorCbs[errorCbs.length - 1]!(new Error("hw decode fatal"));
    await vi.waitFor(() => expect(onError2).toHaveBeenCalledTimes(1));
    expect(isConfigSupported).toHaveBeenCalledWith({
      codec: "avc1.42E01F",
      codedWidth: 1280,
      codedHeight: 720,
      hardwareAcceleration: "prefer-software",
      optimizeForLatency: true,
    });
  });
});
