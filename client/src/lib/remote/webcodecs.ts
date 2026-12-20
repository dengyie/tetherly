// WebCodecs H.264 Annex-B binary packet parser and low-latency hardware VideoDecoder player.
// Binary layout (36-byte header, little-endian):
//   [0..8]   gen: u64 LE
//   [8..16]  seq: u64 LE
//   [16..20] w: u32 LE
//   [20..24] h: u32 LE
//   [24..28] flags: u32 LE (bit0 = isIdr, bit1 = isH264, bit2 = discontinuity)
//   [28..36] ts_us: u64 LE
//   [36..]   Annex-B H.264 access unit bytes

export const H264_HEADER_BYTES = 36;
export const H264_FLAG_IDR = 1 << 0;
export const H264_FLAG_H264 = 1 << 1;
export const H264_FLAG_DISCONTINUITY = 1 << 2;
export const DEFAULT_AVC_CODEC = "avc1.42E01F";

export type ParsedH264Packet = {
  gen: number;
  seq: number;
  width: number;
  height: number;
  flags: number;
  isIdr: boolean;
  isH264: boolean;
  discontinuity: boolean;
  tsUs: number;
  data: Uint8Array;
};

function readU64LE(view: DataView, offset: number): number {
  const low = view.getUint32(offset, true);
  const high = view.getUint32(offset + 4, true);
  return low + high * 0x1_0000_0000;
}

function toHex2(byte: number): string {
  return (byte & 0xff).toString(16).toUpperCase().padStart(2, "0");
}

/**
 * Parse a 36-byte H.264 binary frame packet returned by `/api/v1/screen/frame/h264`.
 * Returns `null` for truncated, zero-dimension, or empty-payload packets.
 */
export function parseH264Packet(input: ArrayBuffer | Uint8Array): ParsedH264Packet | null {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (bytes.byteLength <= H264_HEADER_BYTES) return null;

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const gen = readU64LE(view, 0);
  const seq = readU64LE(view, 8);
  const width = view.getUint32(16, true);
  const height = view.getUint32(20, true);
  if (width === 0 || height === 0) return null;

  const flags = view.getUint32(24, true);
  const tsUs = readU64LE(view, 28);
  const data = new Uint8Array(bytes.buffer, bytes.byteOffset + H264_HEADER_BYTES, bytes.byteLength - H264_HEADER_BYTES);

  return {
    gen,
    seq,
    width,
    height,
    flags,
    isIdr: (flags & H264_FLAG_IDR) !== 0,
    isH264: (flags & H264_FLAG_H264) !== 0,
    discontinuity: (flags & H264_FLAG_DISCONTINUITY) !== 0,
    tsUs,
    data,
  };
}

/**
 * Scan Annex-B NAL units (3-byte `00 00 01` and 4-byte `00 00 00 01` start codes)
 * for an SPS (`nal_unit_type === 7`) and return its `avc1.PPCCLL` codec string.
 * Returns `null` if no valid SPS is present.
 */
export function extractAvcCodecFromAnnexB(data: Uint8Array): string | null {
  const len = data.byteLength;
  let i = 0;

  while (i + 3 < len) {
    let scLen = 0;
    if (data[i] === 0 && data[i + 1] === 0) {
      if (data[i + 2] === 1) {
        scLen = 3;
      } else if (i + 4 < len && data[i + 2] === 0 && data[i + 3] === 1) {
        scLen = 4;
      }
    }

    if (scLen === 0) {
      i += 1;
      continue;
    }

    const nalStart = i + scLen;
    if (nalStart >= len) break;

    // Find next start code to bound this NAL unit.
    let nalEnd = len;
    for (let j = nalStart + 1; j + 2 < len; j += 1) {
      if (
        data[j] === 0 &&
        data[j + 1] === 0 &&
        (data[j + 2] === 1 || (j + 3 < len && data[j + 2] === 0 && data[j + 3] === 1))
      ) {
        nalEnd = j;
        break;
      }
    }

    const nalType = data[nalStart] & 0x1f;
    if (nalType === 7 && nalStart + 3 < nalEnd) {
      const profile = toHex2(data[nalStart + 1]);
      const constraints = toHex2(data[nalStart + 2]);
      const level = toHex2(data[nalStart + 3]);
      return `avc1.${profile}${constraints}${level}`;
    }

    i = nalEnd;
  }

  return null;
}

export type WebCodecsFrameInfo = {
  width: number;
  height: number;
  timestampUs: number;
};

export type NeedKeyframeOptions = {
  immediate?: boolean;
};

export type WebCodecsH264PlayerOptions = {
  canvas: HTMLCanvasElement;
  codec?: string;
  onFrame?: (info: WebCodecsFrameInfo) => void;
  onError?: (err: Error) => void;
  onNeedKeyframe?: (opts?: NeedKeyframeOptions) => void;
};

/**
 * Low-latency WebCodecs `VideoDecoder` wrapper for Annex-B H.264 streams.
 * Waits for an IDR keyframe after construction or `reset()`, extracts SPS
 * `avc1.PPCCLL` codec strings dynamically, and paints decoded `VideoFrame`s
 * onto `<canvas>` while guaranteeing `frame.close()`.
 */
export class WebCodecsH264Player {
  private readonly canvas: HTMLCanvasElement;
  private readonly defaultCodec: string;
  private readonly onFrame?: (info: WebCodecsFrameInfo) => void;
  private readonly onError?: (err: Error) => void;
  private readonly onNeedKeyframe?: (opts?: NeedKeyframeOptions) => void;

  private decoder: VideoDecoder | null = null;
  private configuredCodec: string | null = null;
  private configuredW = 0;
  private configuredH = 0;
  private decoderInstanceSeq = 0;
  private hardwareAcceleration: HardwareAcceleration = "prefer-hardware";
  private swFallbackAttempted = false;
  private swProbeInFlight = false;
  private ctx2d: CanvasRenderingContext2D | null = null;
  private waitingForKeyframe = true;
  private disposed = false;
  private failed = false;
  private activeFrames = new Set<VideoFrame>();

  private lastCodedW = 0;
  private lastCodedH = 0;
  private lastDisplayW = 0;
  private lastDisplayH = 0;
  private lastAttemptedCodec: string | null = null;
  private lastAttemptedW = 0;
  private lastAttemptedH = 0;

  static isSupported(): boolean {
    return typeof VideoDecoder !== "undefined" && typeof EncodedVideoChunk !== "undefined";
  }

  constructor(opts: WebCodecsH264PlayerOptions) {
    this.canvas = opts.canvas;
    this.defaultCodec = opts.codec ?? DEFAULT_AVC_CODEC;
    this.onFrame = opts.onFrame;
    this.onError = opts.onError;
    this.onNeedKeyframe = opts.onNeedKeyframe;
  }

  get isWaitingForKeyframe(): boolean {
    return this.waitingForKeyframe;
  }

  get currentCodec(): string | null {
    return this.configuredCodec;
  }

  reset(): void {
    if (this.disposed) return;
    this.waitingForKeyframe = true;
    this.configuredCodec = null;
    if (this.decoder && this.decoder.state === "configured") {
      try {
        this.decoder.reset();
      } catch {
        this.closeDecoder();
      }
    }
  }

  submitPacket(pkt: ParsedH264Packet): boolean {
    if (this.disposed || this.failed || this.swProbeInFlight || !pkt.isH264 || pkt.data.byteLength === 0) {
      return false;
    }

    if (this.configuredW > 0 && (pkt.width !== this.configuredW || pkt.height !== this.configuredH)) {
      this.closeDecoder();
      this.waitingForKeyframe = true;
      if (!pkt.isIdr) {
        this.onNeedKeyframe?.();
        return false;
      }
    }

    if (this.waitingForKeyframe && !pkt.isIdr) {
      return false;
    }

    if (
      this.decoder &&
      this.decoder.state === "configured" &&
      (this.decoder.decodeQueueSize ?? 0) >= 4 &&
      !pkt.isIdr
    ) {
      this.reset();
      this.onNeedKeyframe?.();
      return false;
    }

    try {
      const spsCodec = extractAvcCodecFromAnnexB(pkt.data);
      const targetCodec = spsCodec ?? this.configuredCodec ?? this.defaultCodec;
      this.ensureConfigured(targetCodec, pkt.width, pkt.height);

      if (!this.decoder || this.decoder.state !== "configured") {
        return false;
      }

      const chunk = new EncodedVideoChunk({
        type: pkt.isIdr ? "key" : "delta",
        timestamp: pkt.tsUs,
        data: pkt.data,
      });
      this.decoder.decode(chunk);
      this.waitingForKeyframe = false;
      return true;
    } catch (err) {
      this.handleFailure(err, this.decoderInstanceSeq);
      return false;
    }
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.waitingForKeyframe = true;
    for (const frame of this.activeFrames) {
      try {
        frame.close();
      } catch {
        // ignore close errors during teardown
      }
    }
    this.activeFrames.clear();
    this.ctx2d = null;
    this.closeDecoder();
  }

  private ensureConfigured(codec: string, width: number, height: number): void {
    if (!this.decoder || this.decoder.state === "closed") {
      this.configuredCodec = null;
      this.configuredW = 0;
      this.configuredH = 0;
      const instanceSeq = (this.decoderInstanceSeq += 1);
      this.decoder = new VideoDecoder({
        output: (frame) => this.handleOutput(frame, instanceSeq),
        error: (err) => this.handleFailure(err, instanceSeq),
      });
    }

    const dimsDiffer = width > 0 && height > 0 && (this.configuredW !== width || this.configuredH !== height);
    if (this.configuredCodec !== codec || dimsDiffer || this.decoder.state !== "configured") {
      this.lastAttemptedCodec = codec;
      this.lastAttemptedW = width;
      this.lastAttemptedH = height;
      this.decoder.configure({
        codec,
        ...(width > 0 && height > 0 ? { codedWidth: width, codedHeight: height } : {}),
        hardwareAcceleration: this.hardwareAcceleration,
        optimizeForLatency: true,
      });
      this.configuredCodec = codec;
      this.configuredW = width;
      this.configuredH = height;
    }
  }

  private handleOutput(frame: VideoFrame, instanceSeq: number): void {
    this.activeFrames.add(frame);
    try {
      if (this.disposed || this.failed || instanceSeq !== this.decoderInstanceSeq) return;

      const codedW = frame.codedWidth || 0;
      const codedH = frame.codedHeight || 0;
      const displayW = frame.displayWidth || codedW;
      const displayH = frame.displayHeight || codedH;

      const dimsChanged =
        codedW !== this.lastCodedW ||
        codedH !== this.lastCodedH ||
        displayW !== this.lastDisplayW ||
        displayH !== this.lastDisplayH;

      if (dimsChanged && displayW > 0 && displayH > 0) {
        this.lastCodedW = codedW;
        this.lastCodedH = codedH;
        this.lastDisplayW = displayW;
        this.lastDisplayH = displayH;
        if (this.canvas.width !== displayW || this.canvas.height !== displayH) {
          this.canvas.width = displayW;
          this.canvas.height = displayH;
        }
      }

      if (!this.ctx2d) {
        this.ctx2d = this.canvas.getContext("2d", { alpha: false });
      }
      const ctx = this.ctx2d;
      if (ctx && this.canvas.width > 0 && this.canvas.height > 0) {
        ctx.drawImage(frame, 0, 0, this.canvas.width, this.canvas.height);
      }

      this.onFrame?.({
        width: this.canvas.width || displayW,
        height: this.canvas.height || displayH,
        timestampUs: frame.timestamp ?? 0,
      });
    } finally {
      this.activeFrames.delete(frame);
      try {
        frame.close();
      } catch {
        // ignore close errors if onFrame synchronously disposed the player
      }
    }
  }

  private handleFailure(err: unknown, instanceSeq = this.decoderInstanceSeq): void {
    if (this.disposed || this.failed || instanceSeq !== this.decoderInstanceSeq) return;
    const error = err instanceof Error ? err : new Error(String(err));

    if (
      !this.swFallbackAttempted &&
      this.hardwareAcceleration === "prefer-hardware" &&
      typeof VideoDecoder !== "undefined" &&
      typeof VideoDecoder.isConfigSupported === "function"
    ) {
      this.swFallbackAttempted = true;
      this.swProbeInFlight = true;
      const codec = this.configuredCodec ?? this.lastAttemptedCodec ?? this.defaultCodec;
      const codedW =
        this.configuredW > 0
          ? this.configuredW
          : this.lastAttemptedW > 0
            ? this.lastAttemptedW
            : this.lastCodedW;
      const codedH =
        this.configuredH > 0
          ? this.configuredH
          : this.lastAttemptedH > 0
            ? this.lastAttemptedH
            : this.lastCodedH;
      this.closeDecoder();
      const probeSeq = this.decoderInstanceSeq;
      void VideoDecoder.isConfigSupported({
        codec,
        ...(codedW > 0 && codedH > 0 ? { codedWidth: codedW, codedHeight: codedH } : {}),
        hardwareAcceleration: "prefer-software",
        optimizeForLatency: true,
      })
        .then((res) => {
          this.swProbeInFlight = false;
          if (this.disposed || this.failed || probeSeq !== this.decoderInstanceSeq) return;
          if (res?.supported) {
            this.hardwareAcceleration = "prefer-software";
            this.waitingForKeyframe = true;
            this.onNeedKeyframe?.({ immediate: true });
          } else {
            this.failed = true;
            this.closeDecoder();
            this.onError?.(error);
          }
        })
        .catch(() => {
          this.swProbeInFlight = false;
          if (this.disposed || this.failed || probeSeq !== this.decoderInstanceSeq) return;
          this.failed = true;
          this.closeDecoder();
          this.onError?.(error);
        });
      return;
    }

    this.failed = true;
    this.closeDecoder();
    this.onError?.(error);
  }

  private closeDecoder(): void {
    this.decoderInstanceSeq += 1;
    this.configuredW = 0;
    this.configuredH = 0;
    if (!this.decoder) return;
    try {
      if (this.decoder.state !== "closed") {
        this.decoder.close();
      }
    } catch {
      // ignore close errors
    }
    this.decoder = null;
    this.configuredCodec = null;
  }
}
