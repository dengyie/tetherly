import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import RemoteDesktop, { runH264FramePump } from "./RemoteDesktop.svelte";
import { Api } from "../lib/api/client";
import type { Device, RemoteSessionStatus, ScreenDisplays, ScreenStatus } from "../lib/api/gen/api";
import { H264_FLAG_H264, H264_FLAG_IDR, H264_HEADER_BYTES, WebCodecsH264Player } from "../lib/remote/webcodecs";
import { MockTransport } from "../lib/transport/mock";
import type { TauriBridge } from "../lib/transport/tauri";
import { ApiError, type Transport } from "../lib/transport/transport";

const peerDevice: Device = {
  id: "peer-1",
  name: "WIN-HOST",
  alias: "主力台式机",
  platform: "windows",
  device_type: "desktop",
  online: true,
  trusted: true,
  blocked: false,
  path: "lan",
  addr: null,
  rtt_ms: 4,
  last_seen_ms: null,
  caps: [],
  features: [],
  tags: [],
  group: null,
};

function makeH264Packet(gen: number, seq: number, isIdr: boolean, isH264 = true): ArrayBuffer {
  const payload = isIdr
    ? new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88])
    : new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]);
  const buf = new Uint8Array(H264_HEADER_BYTES + payload.byteLength);
  const view = new DataView(buf.buffer);
  view.setUint32(0, gen, true);
  view.setUint32(8, seq, true);
  view.setUint32(16, 1920, true);
  view.setUint32(20, 1080, true);
  view.setUint32(24, (isIdr ? H264_FLAG_IDR : 0) | (isH264 ? H264_FLAG_H264 : 0), true);
  view.setUint32(28, gen * 16_666, true);
  buf.set(payload, H264_HEADER_BYTES);
  return buf.buffer;
}

function makeRgbaPacket(seq: number, width = 4, height = 2): Uint8Array {
  const pkt = new Uint8Array(16 + width * height * 4);
  const view = new DataView(pkt.buffer);
  view.setUint32(0, seq, true);
  view.setUint32(8, width, true);
  view.setUint32(12, height, true);
  return pkt;
}

function makeSession(over: Partial<RemoteSessionStatus> = {}): RemoteSessionStatus {
  return {
    ok: true,
    active: true,
    phase: "streaming",
    session_id: "sess-1",
    peer_id: "peer-1",
    screen_width: 2560,
    screen_height: 1440,
    preset: "smooth",
    codec: "h264",
    keymap: "auto",
    rtt_ms: 5,
    rx_frames: 10,
    rx_bytes: 1024,
    message: "streaming",
    timestamp_ms: 1000,
    ...over,
  };
}

function makeScreenStatus(): ScreenStatus {
  return {
    network_health: "excellent",
    is_congested: false,
    rtt_latest_us: 4200,
    rtt_p95_us: 7800,
    latency_total_e2e_us: 14500,
    latency_p95_e2e_us: 21300,
    latency_bottleneck: "encode",
    dropped: 1,
    gaps: 0,
    bitrate_bps: 2_400_000,
    fps_target: 60,
    scale_pct: 100,
    profile: "text",
  } as unknown as ScreenStatus;
}

function stubCanvas2D() {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
    () =>
      ({
        createImageData: (w: number, h: number) => ({
          width: w,
          height: h,
          data: new Uint8ClampedArray(w * h * 4),
        }),
        putImageData: vi.fn(),
        drawImage: vi.fn(),
      }) as unknown as CanvasRenderingContext2D,
  );
}

describe("RemoteDesktop comprehensive controls & engine", () => {
  const origVideoDecoder = globalThis.VideoDecoder;
  const origEncodedVideoChunk = globalThis.EncodedVideoChunk;

  afterEach(() => {
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
    globalThis.VideoDecoder = origVideoDecoder;
    globalThis.EncodedVideoChunk = origEncodedVideoChunk;
    vi.restoreAllMocks();
  });

  it("uses WebCodecs H.264 path when supported and falls back seamlessly to RGBA on decoder error", async () => {
    stubCanvas2D();
    let outputCb: ((f: VideoFrame) => void) | null = null;
    let errorCb: ((e: DOMException) => void) | null = null;

    class FakeVideoDecoder {
      state = "unconfigured";
      constructor(init: { output: (f: VideoFrame) => void; error: (e: DOMException) => void }) {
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
    class FakeChunk {
      constructor(_i: unknown) {}
    }
    globalThis.VideoDecoder = FakeVideoDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      return { ok: true, sent: 1 };
    });

    let h264Polls = 0;
    let rgbaPolls = 0;
    const t: Transport = transport;
    t.fetchH264Frame = (_afterSeq: number, _t?: number, signal?: AbortSignal) => {
      h264Polls += 1;
      if (h264Polls === 1) return Promise.resolve(makeH264Packet(1, 1, true, true));
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };
    transport.fetchFrame = (_afterSeq, _t, signal) => {
      rgbaPolls += 1;
      if (rgbaPolls === 1) return Promise.resolve(makeRgbaPacket(10, 800, 600));
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };

    const { unmount } = render(RemoteDesktop, { props: { devices: [peerDevice], api: new Api(transport) } });
    await waitFor(() => expect(h264Polls).toBeGreaterThanOrEqual(1));
    await waitFor(() => expect(screen.getByTestId("decoder-badge").textContent).toBe("HW/WebCodecs"));

    // Emit decoded frame from WebCodecs
    const closeSpy = vi.fn();
    outputCb!({
      codedWidth: 1920,
      codedHeight: 1080,
      displayWidth: 1920,
      displayHeight: 1080,
      timestamp: 1000,
      close: closeSpy,
    } as unknown as VideoFrame);
    expect(closeSpy).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(screen.getByText("传输 1920×1080")).toBeTruthy());

    // Simulate WebCodecs runtime failure -> automatic fallback to RGBA polling!
    errorCb!(new DOMException("decoder crash", "EncodingError"));
    await waitFor(() => expect(rgbaPolls).toBeGreaterThanOrEqual(1));
    await waitFor(() => expect(screen.getByTestId("decoder-badge").textContent).toBe("RGBA"));
    unmount();
  });

  it("runH264FramePump invokes onFallback on non-H264 packet or fast unavailable stream", async () => {
    const ctrl = new AbortController();
    const reasons: string[] = [];
    const canvas = document.createElement("canvas");
    const player = new WebCodecsH264Player({ canvas });

    await runH264FramePump({
      initialGen: 0,
      fetchH264Frame: async () => null,
      player,
      onFallback: (r) => reasons.push(r),
      isCancelled: () => ctrl.signal.aborted,
      signal: ctrl.signal,
      now: () => 0,
      sleep: async () => {},
      maxFastNullStreak: 2,
    });
    expect(reasons).toEqual(["h264_unavailable"]);

    reasons.length = 0;
    await runH264FramePump({
      initialGen: 0,
      fetchH264Frame: async () => makeH264Packet(1, 1, true, false),
      player,
      onFallback: (r) => reasons.push(r),
      isCancelled: () => ctrl.signal.aborted,
      signal: ctrl.signal,
      now: () => 0,
      sleep: async () => {},
    });
    expect(reasons).toEqual(["non_h264_packet"]);
    player.dispose();
  });

  it("supports auto preset, quality tuning popover, multi-monitor switching, and keymap selection", async () => {
    stubCanvas2D();
    let session = makeSession();
    let displaysState: ScreenDisplays = {
      active_display_id: 0,
      switches_count: 0,
      last_switch_us: 0,
      displays: [
        { display_id: 0, title: "Primary", width: 1920, height: 1080, scale_factor_pct: 100, is_primary: true, is_virtual: false },
        { display_id: 1, title: "Secondary", width: 2560, height: 1440, scale_factor_pct: 100, is_primary: false, is_virtual: false },
      ],
    };

    const transport = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return displaysState;
      if (method === "GET" && path === "/api/v1/screen") return makeScreenStatus();
      if (method === "POST" && path === "/api/v1/screen/switch") {
        const req = body as { display_id: number };
        displaysState = { ...displaysState, active_display_id: req.display_id };
        return displaysState;
      }
      if (method === "PATCH" && path === "/api/v1/remote/session/preset") {
        const req = body as { preset?: string; keymap?: string };
        session = { ...session, preset: req.preset ?? session.preset, keymap: req.keymap ?? session.keymap };
        return session;
      }
      return { ok: true, sent: 1 };
    });

    const { unmount } = render(RemoteDesktop, { props: { devices: [peerDevice], api: new Api(transport) } });
    await waitFor(() => expect(screen.getByTestId("display-switcher")).toBeTruthy());

    // Multi-monitor switch
    await fireEvent.click(screen.getByRole("button", { name: /显示器 2 · 2560×1440/ }));
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/screen/switch",
        body: { display_id: 1 },
      }),
    );

    // Preset "auto" (自适应 60fps)
    await fireEvent.click(screen.getByRole("radio", { name: "自适应 60fps" }));
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/remote/session/preset",
        body: { preset: "auto" },
      }),
    );

    // Quality tuning popover
    await fireEvent.click(screen.getByRole("button", { name: "画质微调" }));
    await waitFor(() => expect(screen.getByTestId("quality-tune-popover")).toBeTruthy());
    await fireEvent.click(screen.getByRole("button", { name: "应用微调" }));
    await waitFor(() =>
      expect(
        transport.calls.some(
          (c) =>
            c.method === "PATCH" &&
            c.path === "/api/v1/remote/session/preset" &&
            typeof (c.body as { fps?: number })?.fps === "number" &&
            typeof (c.body as { bitrate_kbps?: number })?.bitrate_kbps === "number",
        ),
      ).toBe(true),
    );

    // Keymap selection (uses "identity" option and emits release_all before patching preset)
    const kmSelect = screen.getByLabelText("键位映射") as HTMLSelectElement;
    expect(Array.from(kmSelect.options).map((o) => o.value)).toEqual([
      "auto",
      "identity",
      "mac_to_windows",
      "windows_to_mac",
    ]);
    await fireEvent.change(kmSelect, { target: { value: "mac_to_windows" } });
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "PATCH",
        path: "/api/v1/remote/session/preset",
        body: { keymap: "mac_to_windows" },
      }),
    );
    const releaseIdx = transport.calls.findIndex(
      (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes("release_all"),
    );
    const patchKmIdx = transport.calls.findIndex(
      (c) => c.path === "/api/v1/remote/session/preset" && (c.body as { keymap?: string })?.keymap === "mac_to_windows",
    );
    expect(releaseIdx).toBeGreaterThanOrEqual(0);
    expect(releaseIdx).toBeLessThan(patchKmIdx);
    unmount();
  });

  it("handles fullscreen shell, Escape pass-through, Shift+Esc exit, shortcuts, CJK IME & text popover", async () => {
    stubCanvas2D();
    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      return { ok: true, sent: 1 };
    });
    const setFullscreenSpy = vi.fn().mockResolvedValue(undefined);
    (transport as Transport).setFullscreen = setFullscreenSpy;

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), transport },
    });
    await waitFor(() => expect(container.querySelector('[data-remote-canvas="1"]')).toBeTruthy());

    const shell = container.querySelector('[data-remote-shell="1"]') as HTMLElement;
    const reqFsSpy = vi.fn().mockResolvedValue(undefined);
    shell.requestFullscreen = reqFsSpy;

    // Enter fullscreen using native transport WITHOUT double-entering DOM shell.requestFullscreen()
    await fireEvent.click(screen.getByRole("button", { name: "全屏" }));
    await waitFor(() => expect(setFullscreenSpy).toHaveBeenCalledWith(true));
    expect(reqFsSpy).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByTestId("fullscreen-hud")).toBeTruthy());

    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
    // Escape passes through to remote OS when controlling in fullscreen!
    await fireEvent.keyDown(canvas, { code: "Escape", key: "Escape" });
    await waitFor(() =>
      expect(
        transport.calls.some(
          (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes('"code":27'),
        ),
      ).toBe(true),
    );
    expect(screen.getByTestId("fullscreen-hud")).toBeTruthy();

    // Shift+Escape exits fullscreen via window capture phase, suppresses Escape keyup,
    // does NOT forward Escape to remote, and emits release_all so Shift never sticks!
    const beforeCalls = transport.calls.length;
    await fireEvent.keyDown(canvas, { code: "Escape", key: "Escape", shiftKey: true });
    await waitFor(() => expect(setFullscreenSpy).toHaveBeenCalledWith(false));
    expect(screen.queryByTestId("fullscreen-hud")).toBeNull();
    await fireEvent.keyUp(canvas, { code: "Escape", key: "Escape" });
    const postFsInputCalls = transport.calls.slice(beforeCalls).filter((c) => c.path === "/api/v1/remote/session/input");
    expect(postFsInputCalls.some((c) => JSON.stringify(c.body).includes('"code":27'))).toBe(false);
    expect(postFsInputCalls.some((c) => JSON.stringify(c.body).includes("release_all"))).toBe(true);

    // Modifier key repeat flood is suppressed
    const preRepeat = transport.calls.length;
    await fireEvent.keyDown(canvas, { code: "ShiftLeft", key: "Shift", repeat: true, shiftKey: true });
    expect(transport.calls.slice(preRepeat)).toHaveLength(0);

    // Shortcuts dropdown -> Ctrl+Alt+Del (and Escape closes popover)
    await fireEvent.click(screen.getByRole("button", { name: /组合键/ }));
    expect(screen.getByTestId("remote-shortcuts-menu")).toBeTruthy();
    await fireEvent.keyDown(document, { key: "Escape", code: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("remote-shortcuts-menu")).toBeNull());
    await fireEvent.click(screen.getByRole("button", { name: /组合键/ }));
    await fireEvent.click(screen.getByRole("menuitem", { name: /Ctrl\+Alt\+Del/ }));
    await waitFor(() =>
      expect(
        transport.calls.some(
          (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes('"code":46'),
        ),
      ).toBe(true),
    );

    // Text input popover sends RemoteInputItem::Text (and splits > 128 chars)
    await fireEvent.click(screen.getByRole("button", { name: "键入文本" }));
    const textarea = screen.getByPlaceholderText(/输入中文/);
    await fireEvent.input(textarea, { target: { value: "你好世界" } });
    await fireEvent.click(screen.getByRole("button", { name: "发送文本" }));
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/input",
        body: { events: [{ kind: "text", text: "你好世界" }] },
      }),
    );

    // Hidden IME bridge compositionend sends RemoteInputItem::Text and suppresses immediate Enter/Space leak
    const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
    await fireEvent(ime, new CompositionEvent("compositionend", { data: "中文输入" }));
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/input",
        body: { events: [{ kind: "text", text: "中文输入" }] },
      }),
    );
    const afterCompositionCalls = transport.calls.length;
    await fireEvent.keyDown(ime, { code: "Enter", key: "Enter" });
    await fireEvent.keyUp(ime, { code: "Enter", key: "Enter" });
    expect(transport.calls.slice(afterCompositionCalls)).toHaveLength(0);
    unmount();
  });

  it("handles view-only lock, X1/X2 buttons, letterbox null guard, logical 100% zoom, clip/snapshot/keyframe, drag-drop, and telemetry HUD", async () => {
    stubCanvas2D();
    const session = makeSession({ screen_width: 2560, screen_height: 1440 });
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      if (method === "GET" && path === "/api/v1/screen") return makeScreenStatus();
      if (method === "GET" && path.startsWith("/api/v1/screen/snapshot")) {
        return {
          source: "remote",
          frame_seq: 10,
          pts_us: 1000,
          width: 4,
          height: 2,
          format: "png",
          bytes_len: 8,
          privacy_blanked: false,
          watermarked: false,
          data_base64: btoa("fake-png"),
        };
      }
      return { ok: true, sent: 1 };
    });
    transport.fetchFrame = (() => {
      let sent = false;
      return (_a: number, _t: number, signal?: AbortSignal) => {
        if (!sent) {
          sent = true;
          return Promise.resolve(makeRgbaPacket(1, 1280, 720));
        }
        return new Promise((resolve) => {
          signal?.addEventListener("abort", () => resolve(null), { once: true });
        });
      };
    })();

    const origCreateObjectUrl = URL.createObjectURL;
    const origRevokeObjectUrl = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => "blob:mock-snap");
    URL.revokeObjectURL = vi.fn();

    try {
      const { container, unmount } = render(RemoteDesktop, { props: { devices: [peerDevice], api: new Api(transport) } });
      await waitFor(() => expect(screen.getByText("传输 1280×720")).toBeTruthy());

      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(canvas.className).toContain("cursor-default");
      expect(canvas.className).not.toContain("cursor-crosshair");

      // Switching away from Fit scales 100% against logical host desktop (2560x1440), not frameWidth (1280x720)
      await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
      await waitFor(() => expect(canvas.getAttribute("style")).toContain("width: 3200px; height: 1800px;"));

      // Reset back to Fit
      await fireEvent.click(screen.getByRole("button", { name: "自适应画布" }));
      expect(screen.getByRole("button", { name: "自适应画布" }).getAttribute("aria-pressed")).toBe("true");

      // Mock canvas rect for pointer tests (with letterbox bars: 1000x1000 container for 16:9 frame -> top=218.75, h=562.5)
      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 1000,
        height: 1000,
        right: 1000,
        bottom: 1000,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);

      // Click in top letterbox bar (y=10) -> ignored!
      const preLetterbox = transport.calls.length;
      await fireEvent.pointerDown(canvas, { pointerId: 1, clientX: 500, clientY: 10, button: 0 });
      expect(transport.calls.slice(preLetterbox)).toHaveLength(0);

      // Mouse X1 (button 3 -> mask 8) inside content rect
      await fireEvent.pointerDown(canvas, { pointerId: 1, clientX: 500, clientY: 500, button: 3 });
      await waitFor(() =>
        expect(
          transport.calls.some(
            (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes('"mask":8'),
          ),
        ).toBe(true),
      );

      // Clipboard sync, snapshot, keyframe
      await fireEvent.click(screen.getByRole("button", { name: "同步剪贴板" }));
      await fireEvent.click(screen.getByRole("button", { name: "截图 (PNG)" }));
      await fireEvent.click(screen.getByRole("button", { name: "刷新画面" }));
      await waitFor(() =>
        expect(transport.calls).toContainEqual({ method: "POST", path: "/api/v1/clip/sync", body: { peer: "peer-1" } }),
      );
      expect(transport.calls.some((c) => c.path === "/api/v1/screen/snapshot?format=png")).toBe(true);
      expect(transport.calls).toContainEqual({ method: "POST", path: "/api/v1/screen/keyframe", body: {} });

      // Telemetry HUD popover
      await fireEvent.click(screen.getByRole("button", { name: "遥测详情" }));
      await waitFor(() => expect(screen.getByTestId("telemetry-hud-popover")).toBeTruthy());
      expect(screen.getByText("excellent")).toBeTruthy();
      expect(screen.getByText("encode")).toBeTruthy();

      // View-Only blocks mouse/keyboard and releases keys
      await fireEvent.click(screen.getByRole("switch", { name: "仅观看" }));
      const postViewOnly = transport.calls.length;
      await fireEvent.pointerDown(canvas, { pointerId: 2, clientX: 500, clientY: 500, button: 0 });
      await fireEvent.keyDown(canvas, { code: "KeyA", key: "a" });
      expect(transport.calls.slice(postViewOnly).filter((c) => c.path === "/api/v1/remote/session/input")).toHaveLength(0);

      // HTML5 multi-file drop enforces 16 MiB limit before reading arrayBuffer() and isolates partial errors
      const stage = container.querySelector('[data-remote-stage="1"]') as HTMLElement;
      const fakeFile = new File(["hello"], "note.txt", { type: "text/plain" });
      Object.defineProperty(fakeFile, "arrayBuffer", {
        value: async () => new TextEncoder().encode("hello").buffer,
      });
      const hugeArrayBufSpy = vi.fn();
      const hugeFile = {
        name: "huge.iso",
        size: 17 * 1024 * 1024,
        arrayBuffer: hugeArrayBufSpy,
      } as unknown as File;
      await fireEvent.drop(stage, { dataTransfer: { files: [hugeFile, fakeFile] } });
      expect(hugeArrayBufSpy).not.toHaveBeenCalled();
      await waitFor(() =>
        expect(transport.calls).toContainEqual({
          method: "POST",
          path: "/api/v1/transfers/client",
          body: { peer: "peer-1", name: "note.txt", data_base64: btoa("hello") },
        }),
      );
      unmount();
    } finally {
      URL.createObjectURL = origCreateObjectUrl;
      URL.revokeObjectURL = origRevokeObjectUrl;
    }
  });

  it("resets RGBA poll cursor to initialSeq=0 on H.264 -> Lossless switch, exports WebCodecs canvas PNG directly, and notifies onActiveChange", async () => {
    stubCanvas2D();
    let outputCb: ((f: VideoFrame) => void) | null = null;

    class FakeVideoDecoder {
      state = "unconfigured";
      constructor(init: { output: (f: VideoFrame) => void }) {
        outputCb = init.output;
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
      constructor(_i: unknown) {}
    }
    globalThis.VideoDecoder = FakeVideoDecoder as unknown as typeof VideoDecoder;
    globalThis.EncodedVideoChunk = FakeChunk as unknown as typeof EncodedVideoChunk;

    let session = makeSession();
    const rgbaAfterSeqs: number[] = [];
    const transport = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      if (method === "PATCH" && path === "/api/v1/remote/session/preset") {
        const req = body as { preset?: string };
        session = { ...session, preset: req.preset ?? session.preset };
        return session;
      }
      return { ok: true, sent: 1 };
    });

    let h264Sent = false;
    (transport as Transport).fetchH264Frame = (_afterSeq, _t, signal) => {
      if (!h264Sent) {
        h264Sent = true;
        // High H.264 seq = 36000!
        return Promise.resolve(makeH264Packet(36000, 36000, true, true));
      }
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };
    transport.fetchFrame = (afterSeq, _t, signal) => {
      rgbaAfterSeqs.push(afterSeq);
      if (rgbaAfterSeqs.length === 1) {
        return Promise.resolve(makeRgbaPacket(1, 1280, 720));
      }
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };

    const activeStates: boolean[] = [];
    const toDataUrlSpy = vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AAAA");
    const { unmount } = render(RemoteDesktop, {
      props: {
        devices: [peerDevice],
        api: new Api(transport),
        onActiveChange: (a: boolean) => activeStates.push(a),
      },
    });

    await waitFor(() => expect(screen.getByTestId("decoder-badge").textContent).toBe("HW/WebCodecs"));
    expect(activeStates).toContain(true);

    outputCb!({
      codedWidth: 1920,
      codedHeight: 1080,
      displayWidth: 1920,
      displayHeight: 1080,
      timestamp: 1000,
      close: vi.fn(),
    } as unknown as VideoFrame);
    await waitFor(() => expect(screen.getByText("传输 1920×1080")).toBeTruthy());

    // In HW/WebCodecs mode, captureSnapshot exports canvas PNG directly without calling /api/v1/screen/snapshot
    await fireEvent.click(screen.getByRole("button", { name: "截图 (PNG)" }));
    expect(toDataUrlSpy).toHaveBeenCalledWith("image/png");
    expect(transport.calls.some((c) => c.path.startsWith("/api/v1/screen/snapshot"))).toBe(false);

    // Switch to Lossless (RGBA): MUST poll with initialSeq=0, NOT H.264's 36000!
    await fireEvent.click(screen.getByRole("radio", { name: "无损" }));
    await waitFor(() => expect(rgbaAfterSeqs.length).toBeGreaterThanOrEqual(1));
    expect(rgbaAfterSeqs[0]).toBe(0);
    await waitFor(() => expect(screen.getByTestId("decoder-badge").textContent).toBe("RGBA"));
    unmount();
  });

  it("handles IME space above zoom pan, text draft splitting/failure preservation, scroll rect invalidation, and unmount fullscreen cleanup", async () => {
    stubCanvas2D();
    let rejectText = true;
    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      if (method === "POST" && path === "/api/v1/remote/session/input" && rejectText) {
        throw new ApiError(502, "peer_rejected", "peer rejected text");
      }
      return { ok: true, sent: 1 };
    });
    const setFullscreenSpy = vi.fn().mockResolvedValue(undefined);
    (transport as Transport).setFullscreen = setFullscreenSpy;

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), transport },
    });
    await waitFor(() => expect(container.querySelector('[data-remote-canvas="1"]')).toBeTruthy());

    // 1) Text draft preserves content & popover on failure, and splits > 128 chars on success
    await fireEvent.click(screen.getByRole("button", { name: "键入文本" }));
    const textarea = screen.getByPlaceholderText(/输入中文/) as HTMLTextAreaElement;
    const longText = "a".repeat(130);
    await fireEvent.input(textarea, { target: { value: longText } });
    await fireEvent.click(screen.getByRole("button", { name: "发送文本" }));
    await waitFor(() => expect(screen.getByTestId("remote-text-popover")).toBeTruthy());
    expect(textarea.value).toBe(longText);

    rejectText = false;
    await fireEvent.click(screen.getByRole("button", { name: "发送文本" }));
    await waitFor(() => expect(screen.queryByTestId("remote-text-popover")).toBeNull());
    expect(transport.calls).toContainEqual({
      method: "POST",
      path: "/api/v1/remote/session/input",
      body: {
        events: [
          { kind: "text", text: "a".repeat(128) },
          { kind: "text", text: "aa" },
        ],
      },
    });

    // 2) Zoom > 100% + IME composing Space does NOT activate Space-pan
    await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
    await fireEvent.keyDown(canvas, { code: "Space", key: " ", isComposing: true });
    expect(canvas.className).not.toContain("cursor-grab");

    // 3) Scroll invalidates cachedCanvasBox
    const rectSpy = vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
      left: 0,
      top: 0,
      width: 1000,
      height: 1000,
      right: 1000,
      bottom: 1000,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect);
    const countBeforeScroll = rectSpy.mock.calls.length;
    await fireEvent(document, new Event("scroll", { bubbles: false }));
    await fireEvent.pointerMove(canvas, { clientX: 500, clientY: 500 });
    expect(rectSpy.mock.calls.length).toBeGreaterThan(countBeforeScroll);

    // 4) Unmounting while in fullscreen cleanly exits fullscreen
    await fireEvent.click(screen.getByRole("button", { name: "全屏" }));
    await waitFor(() => expect(setFullscreenSpy).toHaveBeenCalledWith(true));
    unmount();
    await waitFor(() => expect(setFullscreenSpy).toHaveBeenCalledWith(false));
  });

  it("F1: skips frame pump polling when linkState is not live or canvas is unmounted", async () => {
    stubCanvas2D();
    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      return { ok: true };
    });
    let rgbaPolls = 0;
    let h264Polls = 0;
    transport.fetchFrame = (_a, _t, signal) => {
      rgbaPolls += 1;
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };
    (transport as Transport).fetchH264Frame = (_a, _t, signal) => {
      h264Polls += 1;
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };

    const view = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), linkState: "offline" },
    });
    await new Promise((r) => setTimeout(r, 40));
    expect(rgbaPolls).toBe(0);
    expect(h264Polls).toBe(0);

    await view.rerender({ devices: [peerDevice], api: new Api(transport), linkState: "live" });
    await waitFor(() => expect(rgbaPolls).toBeGreaterThanOrEqual(1));
    view.unmount();
  });

  it("F5: reconciles isFullscreen with native tetherly://fullscreen and get_fullscreen on visibility restore", async () => {
    stubCanvas2D();
    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    let nativeFs = false;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          if (cmd === "get_fullscreen") return nativeFs as T;
          if (cmd === "set_fullscreen") {
            nativeFs = Boolean(args?.fullscreen);
            return undefined as T;
          }
          return {} as T;
        },
      },
      event: {
        listen(event, handler) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => set!.delete(handler));
        },
      },
    };

    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      return { ok: true, sent: 1 };
    });

    const { unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), transport },
    });
    await waitFor(() => expect(listeners.has("tetherly://fullscreen")).toBe(true));
    await waitFor(() => expect(listeners.has("tetherly://window-visibility")).toBe(true));

    nativeFs = true;
    for (const h of listeners.get("tetherly://fullscreen") ?? []) h({ payload: true });
    await waitFor(() => expect(screen.getByTestId("fullscreen-hud")).toBeTruthy());

    // Browser DOM fullscreenchange is ignored when native fullscreen is active
    document.dispatchEvent(new Event("fullscreenchange"));
    await Promise.resolve();
    expect(screen.getByTestId("fullscreen-hud")).toBeTruthy();

    // Native fullscreen exited while hidden -> window-visibility(true) queries get_fullscreen and reconciles
    nativeFs = false;
    for (const h of listeners.get("tetherly://window-visibility") ?? []) h({ payload: { visible: true } });
    await waitFor(() => expect(screen.queryByTestId("fullscreen-hud")).toBeNull());
    unmount();
  });

  it("F6: handles Space keyup with modifiers held, ignores keyup when spaceHeld is false, and clears spaceHeld on blur", async () => {
    stubCanvas2D();
    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      return { ok: true, sent: 1 };
    });

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport) },
    });
    await waitFor(() => expect(container.querySelector('[data-remote-canvas="1"]')).toBeTruthy());

    await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;

    await fireEvent.keyDown(canvas, { code: "Space", key: " " });
    expect(canvas.className).toContain("cursor-grab");

    // Holding Ctrl before releasing Space MUST still exit spaceHeld and synthesize Space tap cleanly
    const beforeModRelease = transport.calls.length;
    await fireEvent.keyUp(canvas, { code: "Space", key: " ", ctrlKey: true });
    expect(canvas.className).not.toContain("cursor-grab");
    await waitFor(() =>
      expect(
        transport.calls.slice(beforeModRelease).some(
          (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes('"code":32'),
        ),
      ).toBe(true),
    );

    // Blur resets spaceHeld so subsequent Space keyup does NOT synthesize a spurious Space tap
    await fireEvent.keyDown(canvas, { code: "Space", key: " " });
    expect(canvas.className).toContain("cursor-grab");
    await fireEvent(window, new Event("blur"));
    expect(canvas.className).not.toContain("cursor-grab");

    const beforeSpuriousKeyup = transport.calls.length;
    await fireEvent.keyUp(canvas, { code: "Space", key: " " });
    await Promise.resolve();
    const spuriousSpaceInputs = transport.calls
      .slice(beforeSpuriousKeyup)
      .filter((c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes('"code":32'));
    expect(spuriousSpaceInputs).toHaveLength(0);
    unmount();
  });

  it("F7: fences stale preset/keymap polls via mutationSeq, locks busy before reconnectDaemon, and aborts start after unmount", async () => {
    vi.useFakeTimers();
    try {
      stubCanvas2D();
      let pollCount = 0;
      let resolveStalePoll!: (s: RemoteSessionStatus) => void;
      let session = makeSession({ preset: "smooth", keymap: "auto" });

      const transport = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          pollCount += 1;
          if (pollCount === 1) return session;
          return new Promise((res) => {
            resolveStalePoll = res;
          });
        }
        if (method === "GET" && path === "/api/v1/screen/displays") {
          return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
        }
        if (method === "PATCH" && path === "/api/v1/remote/session/preset") {
          const req = body as { preset?: string; keymap?: string };
          session = { ...session, preset: req.preset ?? session.preset, keymap: req.keymap ?? session.keymap };
          return session;
        }
        return { ok: true, sent: 1 };
      });

      const view = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(transport) },
      });
      await vi.advanceTimersByTimeAsync(10);
      expect(pollCount).toBe(1);

      // Advance 1500ms to put poll #2 in-flight
      await vi.advanceTimersByTimeAsync(1500);
      expect(pollCount).toBe(2);

      // Edit preset and keymap while poll #2 is in-flight
      await fireEvent.click(screen.getByRole("radio", { name: "无损" }));
      const kmSelect = screen.getByLabelText("键位映射") as HTMLSelectElement;
      await fireEvent.change(kmSelect, { target: { value: "mac_to_windows" } });
      await vi.advanceTimersByTimeAsync(0);
      expect(kmSelect.value).toBe("mac_to_windows");

      // Stale poll #2 resolves with old preset/keymap -> MUST NOT revert UI
      resolveStalePoll(makeSession({ preset: "smooth", keymap: "auto" }));
      await vi.advanceTimersByTimeAsync(0);
      expect(kmSelect.value).toBe("mac_to_windows");
      expect(screen.getByRole("radio", { name: "无损" }).getAttribute("aria-checked")).toBe("true");
      view.unmount();

      // Part 2: reconnectSession sets busy before reconnectDaemon() and drops post-unmount startRemoteSession
      let reconnectCalls = 0;
      let resolveReconnect!: () => void;
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
        core: {
          invoke: async <T,>(cmd: string) => {
            if (cmd === "reconnect_daemon") {
              reconnectCalls += 1;
              return new Promise<T>((res) => {
                resolveReconnect = () => res(null as T);
              });
            }
            return {} as T;
          },
        },
        event: { listen: async () => () => {} },
      };

      const t2 = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          return { ok: true, active: false, phase: "idle", rx_frames: 0, rx_bytes: 0, message: "", timestamp_ms: 0 };
        }
        return { ok: true };
      });
      const view2 = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(t2), linkState: "offline" },
      });
      await vi.advanceTimersByTimeAsync(10);

      const retryBtn = screen.getByRole("button", { name: "重新连接" });
      await fireEvent.click(retryBtn);
      await fireEvent.click(retryBtn);
      expect(reconnectCalls).toBe(1);

      view2.unmount();
      resolveReconnect();
      await vi.advanceTimersByTimeAsync(0);
      expect(t2.calls.some((c) => c.path === "/api/v1/remote/session/start")).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("defers IME bridge focus during mouse press, recovers lost pointerup, ignores letterbox capture, and releases before mobile actions", async () => {
    localStorage.removeItem("tetherly-rd-prefs");
    try {
      stubCanvas2D();
    const mobileSession = makeSession({
      peer_id: "android-1",
      peer_platform: "android",
      direction: "push_mirror",
      screen_width: 1080,
      screen_height: 1920,
    });
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return mobileSession;
      if (method === "GET" && path === "/api/v1/screen/displays") {
        return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      }
      return { ok: true, sent: 1 };
    });
    transport.fetchFrame = (() => {
      let sentFirst = false;
      return (_a: number, _t: number, signal?: AbortSignal) => {
        if (!sentFirst) {
          sentFirst = true;
          return Promise.resolve(makeRgbaPacket(1, 1280, 720));
        }
        return new Promise((resolve) => {
          signal?.addEventListener("abort", () => resolve(null), { once: true });
        });
      };
    })();

    type Ev = { kind: string; mask?: number; down?: boolean; action?: number; x?: number; y?: number };
    const sent = (): Ev[] =>
      transport.calls
        .filter((c) => c.path === "/api/v1/remote/session/input")
        .flatMap((c) => (c.body as { events?: Ev[] })?.events ?? []);
    const buttonsSent = () => sent().filter((e) => e.kind === "button");

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [{ ...peerDevice, id: "android-1", platform: "android", device_type: "phone" }], api: new Api(transport) },
    });
    await waitFor(() => expect(screen.getByText("传输 1280×720")).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId("mobile-quick-actions")).toBeTruthy());

    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
    const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
    vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
      left: 0,
      top: 0,
      width: 1000,
      height: 1000,
      right: 1000,
      bottom: 1000,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect);
    const capturedIds = new Set<number>();
    const setCaptureSpy = vi.fn((id: number) => {
      capturedIds.add(id);
    });
    canvas.setPointerCapture = setCaptureSpy;
    canvas.hasPointerCapture = (id: number) => capturedIds.has(id);
    canvas.releasePointerCapture = vi.fn((id: number) => {
      capturedIds.delete(id);
    });

    // 1) Letterbox click does not leak pointer capture or start a button press.
    await fireEvent.pointerDown(canvas, { pointerId: 10, pointerType: "mouse", clientX: 500, clientY: 10, button: 0, buttons: 1 });
    expect(setCaptureSpy).not.toHaveBeenCalled();
    expect(capturedIds.size).toBe(0);
    expect(buttonsSent()).toHaveLength(0);

    // 2) Normal press focuses canvas (not editable IME textarea) and pointerUp hands focus back to IME bridge.
    await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
    await waitFor(() => expect(buttonsSent()).toEqual([{ kind: "button", mask: 1, down: true }]));
    expect(document.activeElement).toBe(canvas);
    await fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 0 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(2));
    expect(document.activeElement).toBe(ime);

    // 3) Lost pointerup recovered on next hover move (buttons=0).
    await fireEvent.pointerDown(canvas, { pointerId: 2, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(3));
    await fireEvent.pointerMove(canvas, { pointerId: 2, pointerType: "mouse", clientX: 550, clientY: 550, buttons: 0 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(4));
    expect(buttonsSent()[3]).toEqual({ kind: "button", mask: 1, down: false });

    // 4) Lost pointerup recovered on lostpointercapture.
    await fireEvent.pointerDown(canvas, { pointerId: 3, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(5));
    fireEvent(canvas, new PointerEvent("lostpointercapture", { pointerId: 3, bubbles: true }));
    await waitFor(() => expect(buttonsSent()).toHaveLength(6));
    expect(buttonsSent()[5]).toEqual({ kind: "button", mask: 1, down: false });

    // 5) Lost pointerup recovered on window mouseup.
    await fireEvent.pointerDown(canvas, { pointerId: 4, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(7));
    await fireEvent.mouseUp(window, { button: 0, buttons: 0 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(8));
    expect(buttonsSent()[7]).toEqual({ kind: "button", mask: 1, down: false });

    // 6) Mobile quick-action buttons release a held mouse press BEFORE sending device_action.
    await fireEvent.pointerDown(canvas, { pointerId: 5, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
    await waitFor(() => expect(buttonsSent()).toHaveLength(9));
    const beforeQuick = sent().length;
    await fireEvent.click(screen.getByRole("button", { name: "返回" }));
    await waitFor(() => expect(sent().filter((e) => e.kind === "device_action")).toEqual([{ kind: "device_action", action: 1 }]));
    const afterQuick = sent().slice(beforeQuick);
    const releaseIdx = afterQuick.findIndex((e) => e.kind === "button" && e.down === false);
    const actionIdx = afterQuick.findIndex((e) => e.kind === "device_action" && e.action === 1);
    expect(releaseIdx).toBeGreaterThanOrEqual(0);
    expect(actionIdx).toBeGreaterThan(releaseIdx);

    await fireEvent.click(screen.getByRole("button", { name: "主页" }));
      await waitFor(() =>
        expect(sent().filter((e) => e.kind === "device_action")).toEqual([
          { kind: "device_action", action: 1 },
          { kind: "device_action", action: 2 },
        ]),
      );
      unmount();
    } finally {
      localStorage.removeItem("tetherly-rd-prefs");
    }
  });

  it("handles chorded/non-left mouse recovery, Space+Drag pan capture/focus lifecycle, and IME composition focus guard", async () => {
    localStorage.removeItem("tetherly-rd-prefs");
    try {
      stubCanvas2D();
      const session = makeSession();
      const transport = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") return session;
        if (method === "GET" && path === "/api/v1/screen/displays") {
          return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
        }
        return { ok: true, sent: 1 };
      });
      transport.fetchFrame = (() => {
        let sentFirst = false;
        return (_a: number, _t: number, signal?: AbortSignal) => {
          if (!sentFirst) {
            sentFirst = true;
            return Promise.resolve(makeRgbaPacket(1, 1280, 720));
          }
          return new Promise((resolve) => {
            signal?.addEventListener("abort", () => resolve(null), { once: true });
          });
        };
      })();

      type Ev = { kind: string; mask?: number; down?: boolean; text?: string; code?: number };
      const sent = (): Ev[] =>
        transport.calls
          .filter((c) => c.path === "/api/v1/remote/session/input")
          .flatMap((c) => (c.body as { events?: Ev[] })?.events ?? []);
      const buttonsSent = () => sent().filter((e) => e.kind === "button");

      const { container, unmount } = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(transport) },
      });
      await waitFor(() => expect(screen.getByText("传输 1280×720")).toBeTruthy());

      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
        left: 0,
        top: 0,
        width: 1000,
        height: 1000,
        right: 1000,
        bottom: 1000,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);
      const capturedIds = new Set<number>();
      canvas.setPointerCapture = vi.fn((id: number) => {
        capturedIds.add(id);
      });
      canvas.hasPointerCapture = (id: number) => capturedIds.has(id);
      canvas.releasePointerCapture = vi.fn((id: number) => {
        capturedIds.delete(id);
      });

      // 1) Non-left button (right button mask=2) lost pointerup recovers on hover pointerMove
      await fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", clientX: 500, clientY: 500, button: 2, buttons: 2 });
      await waitFor(() => expect(buttonsSent()).toEqual([{ kind: "button", mask: 2, down: true }]));
      await fireEvent.pointerMove(canvas, { pointerId: 1, pointerType: "mouse", clientX: 520, clientY: 520, buttons: 0 });
      await waitFor(() =>
        expect(buttonsSent()).toEqual([
          { kind: "button", mask: 2, down: true },
          { kind: "button", mask: 2, down: false },
        ]),
      );

      // 2) Chorded left + right press: releasing right on window mouseup (buttons=1) preserves left hold & canvas focus
      await fireEvent.pointerDown(canvas, { pointerId: 2, pointerType: "mouse", clientX: 500, clientY: 500, button: 0, buttons: 1 });
      await fireEvent.pointerDown(canvas, { pointerId: 2, pointerType: "mouse", clientX: 500, clientY: 500, button: 2, buttons: 3 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(4));
      expect(document.activeElement).toBe(canvas);

      // P1-6: compositionend during held press sends text without stealing focus from canvas
      await fireEvent(ime, new CompositionEvent("compositionend", { data: "保留焦点" }));
      await waitFor(() => expect(sent().some((e) => e.kind === "text" && e.text === "保留焦点")).toBe(true));
      expect(document.activeElement).toBe(canvas);

      // Unrelated touch pointerup on window is ignored
      await fireEvent(
        window,
        new PointerEvent("pointerup", { pointerId: 88, pointerType: "touch", button: 0, buttons: 0 }),
      );
      expect(buttonsSent()).toHaveLength(4);

      await fireEvent.mouseUp(window, { button: 2, buttons: 1 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(5));
      expect(buttonsSent()[4]).toEqual({ kind: "button", mask: 2, down: false });
      expect(capturedIds.has(2)).toBe(true);
      expect(document.activeElement).toBe(canvas);

      await fireEvent.pointerUp(canvas, { pointerId: 2, pointerType: "mouse", clientX: 510, clientY: 510, button: 0, buttons: 0 });
      await waitFor(() => expect(buttonsSent()).toHaveLength(6));
      expect(buttonsSent()[5]).toEqual({ kind: "button", mask: 1, down: false });
      expect(capturedIds.size).toBe(0);
      expect(document.activeElement).toBe(ime);

      // 3) Zoomed Space+Drag pan: focuses canvas during pan, ignores secondary window mouseup, ends on lost buttons or Space keyup
      await new Promise((r) => setTimeout(r, 90));
      await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
      await fireEvent.keyDown(canvas, { code: "Space", key: " " });
      await fireEvent.pointerDown(canvas, { pointerId: 3, pointerType: "mouse", clientX: 400, clientY: 400, button: 0, buttons: 1 });
      expect(canvas.className).toContain("cursor-grabbing");
      expect(document.activeElement).toBe(canvas);
      expect(capturedIds.has(3)).toBe(true);

      // P1-6: compositionend during active pan must not steal focus back to IME bridge
      await fireEvent(ime, new CompositionEvent("compositionend", { data: "平移中" }));
      await waitFor(() => expect(sent().some((e) => e.kind === "text" && e.text === "平移中")).toBe(true));
      expect(document.activeElement).toBe(canvas);
      await new Promise((r) => setTimeout(r, 90));

      // Secondary mouseup (buttons=1) must NOT end left pan
      await fireEvent.mouseUp(window, { button: 2, buttons: 1 });
      expect(canvas.className).toContain("cursor-grabbing");

      // pointerMove with buttons=0 ends lost pan cleanly and restores IME focus without panning
      await fireEvent.pointerMove(canvas, { pointerId: 3, pointerType: "mouse", clientX: 460, clientY: 460, buttons: 0 });
      expect(canvas.className).not.toContain("cursor-grabbing");
      expect(capturedIds.size).toBe(0);
      expect(document.activeElement).toBe(ime);

      // Re-enter pan and release Space keyup -> ends panState cleanly, drops capture, restores IME focus
      await fireEvent.pointerDown(canvas, { pointerId: 4, pointerType: "mouse", clientX: 400, clientY: 400, button: 0, buttons: 1 });
      expect(canvas.className).toContain("cursor-grabbing");
      expect(document.activeElement).toBe(canvas);
      await fireEvent.keyUp(canvas, { code: "Space", key: " " });
      expect(canvas.className).not.toContain("cursor-grabbing");
      expect(capturedIds.size).toBe(0);
      expect(document.activeElement).toBe(ime);

      // Re-enter pan and fire lostpointercapture -> ends panState cleanly
      await fireEvent.keyDown(canvas, { code: "Space", key: " " });
      await fireEvent.pointerDown(canvas, { pointerId: 5, pointerType: "mouse", clientX: 400, clientY: 400, button: 0, buttons: 1 });
      expect(canvas.className).toContain("cursor-grabbing");
      fireEvent(canvas, new PointerEvent("lostpointercapture", { pointerId: 5, bubbles: true }));
      expect(canvas.className).not.toContain("cursor-grabbing");
      expect(document.activeElement).toBe(ime);

      unmount();
    } finally {
      localStorage.removeItem("tetherly-rd-prefs");
    }
  });

  it("re-fetches displays on screen_state_changed(displays_updated), guards concurrent switchDisplay + keyframe, and uses Ctrl+Alt+1..9 only when unconflicted", async () => {
    stubCanvas2D();
    let displaysState: ScreenDisplays = {
      active_display_id: 0,
      switches_count: 0,
      last_switch_us: 0,
      displays: [
        { display_id: 0, title: "Primary", width: 1920, height: 1080, scale_factor_pct: 100, is_primary: true, is_virtual: false },
        { display_id: 1, title: "Secondary", width: 2560, height: 1440, scale_factor_pct: 125, is_primary: false, is_virtual: false },
      ],
    };
    let resolveSwitch!: (d: ScreenDisplays) => void;
    let switchCount = 0;

    const transport = new MockTransport((method, path, body) => {
      if (method === "GET" && path === "/api/v1/remote/session") return makeSession();
      if (method === "GET" && path === "/api/v1/screen/displays") return displaysState;
      if (method === "GET" && path === "/api/v1/input/hotkeys") {
        return { toggle_lock: "ctrl+alt+9", emergency_reclaim: "ctrl+alt+escape", peer_jumps: [] };
      }
      if (method === "POST" && path === "/api/v1/screen/switch") {
        switchCount += 1;
        const req = body as { display_id: number };
        displaysState = { ...displaysState, active_display_id: req.display_id };
        if (switchCount === 1) {
          return new Promise<ScreenDisplays>((res) => {
            resolveSwitch = res;
          });
        }
        return displaysState;
      }
      return { ok: true, sent: 1 };
    });

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), transport },
    });
    await waitFor(() => expect(screen.getByTestId("display-switcher")).toBeTruthy());
    const initialDisplaysCalls = transport.calls.filter((c) => c.path === "/api/v1/screen/displays").length;

    // 1) Diagnostic SSE displays_updated re-fetches /api/v1/screen/displays
    displaysState = {
      ...displaysState,
      displays: [
        ...displaysState.displays,
        { display_id: 2, title: "Side", width: 1280, height: 1024, scale_factor_pct: 100, is_primary: false, is_virtual: true },
      ],
    };
    transport.emit({
      id: 1,
      type: "diagnostic",
      data: { kind: "screen_state_changed", payload: { state: "displays_updated" } },
    });
    await waitFor(() =>
      expect(transport.calls.filter((c) => c.path === "/api/v1/screen/displays").length).toBeGreaterThan(
        initialDisplaysCalls,
      ),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: /显示器 3 · 1280×1024/ })).toBeTruthy());

    // 2) displaySwitchBusy in-flight guard blocks duplicate Ctrl+Alt+2 while first switch is pending, and requests keyframe on resolve
    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
    const keyframesBefore = transport.calls.filter((c) => c.path === "/api/v1/screen/keyframe").length;
    await fireEvent.keyDown(canvas, { code: "Digit2", key: "2", ctrlKey: true, altKey: true });
    await fireEvent.keyDown(canvas, { code: "Digit3", key: "3", ctrlKey: true, altKey: true });
    expect(switchCount).toBe(1);
    expect(
      transport.calls.some(
        (c) => c.path === "/api/v1/remote/session/input" && JSON.stringify(c.body).includes("Digit2"),
      ),
    ).toBe(false);

    resolveSwitch({ ...displaysState, active_display_id: 1 });
    await waitFor(() =>
      expect(transport.calls.filter((c) => c.path === "/api/v1/screen/keyframe").length).toBeGreaterThan(
        keyframesBefore,
      ),
    );

    // 3) Ctrl+Alt+9 when displays.length < 9 or hotkey conflict forwards or skips switch cleanly;
    //    conflicted / popover-open cases never trigger monitor switch.
    await fireEvent.click(screen.getByRole("button", { name: "键入文本" }));
    expect(screen.getByTestId("remote-text-popover")).toBeTruthy();
    await fireEvent.keyDown(canvas, { code: "Digit1", key: "1", ctrlKey: true, altKey: true });
    expect(switchCount).toBe(1);

    unmount();
  });

  it("keeps fullscreen HUD open past 3s when text popover is active, compacts fullscreen switcher for >2 displays, consolidates audio, and shows drop progress", async () => {
    vi.useFakeTimers();
    const prevTauri = (globalThis as { __TAURI__?: TauriBridge }).__TAURI__;
    let resolveStage!: (files: unknown[]) => void;
    let listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    let dragHandler: ((e: { payload: { type: string; paths?: string[] } }) => void) | null = null;
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "stage_send_files") {
            return await new Promise<T>((res) => {
              resolveStage = res as (files: unknown[]) => void;
            });
          }
          if (cmd === "get_fullscreen") return true as T;
          return {} as T;
        },
      },
      event: {
        listen(event: string, handler: (e: { payload: unknown }) => void) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => set!.delete(handler));
        },
      },
      webview: {
        getCurrentWebview: () => ({
          onDragDropEvent(handler: (e: { payload: { type: string; paths?: string[] } }) => void) {
            dragHandler = handler;
            return Promise.resolve(() => {
              dragHandler = null;
            });
          },
        }),
      },
    };
    try {
      stubCanvas2D();
      const displays3: ScreenDisplays = {
        active_display_id: 0,
        switches_count: 0,
        last_switch_us: 0,
        displays: [
          { display_id: 0, title: "Primary", width: 1920, height: 1080, scale_factor_pct: 100, is_primary: true, is_virtual: false },
          { display_id: 1, title: "Side", width: 2560, height: 1440, scale_factor_pct: 100, is_primary: false, is_virtual: false },
          { display_id: 2, title: "Port", width: 1200, height: 1920, scale_factor_pct: 100, is_primary: false, is_virtual: false },
        ],
      };
      const transport = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") return makeSession();
        if (method === "GET" && path === "/api/v1/screen/displays") return displays3;
        if (method === "GET" && path === "/api/v1/remote/session/audio") {
          return { enabled: true, muted: false, available: true, backend: "wasapi", frames_tx: 0, frames_rx: 42 };
        }
        return { ok: true, sent: 1 };
      });
      (transport as Transport).setFullscreen = vi.fn().mockResolvedValue(undefined);

      const { unmount } = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(transport), transport },
      });
      await vi.advanceTimersByTimeAsync(30);

      // Consolidated audio control matches toolbar -> popover exposes independent audio attach toggle
      expect(screen.getByTestId("remote-audio-control")).toBeTruthy();
      expect(screen.getByTestId("remote-session-audio-mute")).toBeTruthy();
      expect(screen.queryByTestId("remote-audio-toggle")).toBeNull();
      await fireEvent.click(screen.getByRole("button", { name: "音频通道设置" }));
      expect(screen.getByTestId("remote-audio-popover")).toBeTruthy();
      await fireEvent.click(screen.getByTestId("remote-audio-toggle"));
      await vi.advanceTimersByTimeAsync(10);
      expect(transport.calls.some((c) => c.path === "/api/v1/audio/attach")).toBe(true);
      await fireEvent.keyDown(document, { key: "Escape" });

      // Enter fullscreen -> 3 displays render compact dropdown in HUD
      await fireEvent.click(screen.getByRole("button", { name: "全屏" }));
      await vi.advanceTimersByTimeAsync(20);
      const hud = screen.getByTestId("fullscreen-hud");
      expect(hud).toBeTruthy();
      expect(screen.getByTestId("display-switcher-select")).toBeTruthy();

      // Open text popover inside fullscreen HUD & simulate mouseleave -> stays visible past 3000ms!
      const textBtn = hud.querySelector('[aria-expanded]') ? screen.getAllByRole("button", { name: "键入文本" }).at(-1)! : screen.getByRole("button", { name: "键入文本" });
      await fireEvent.click(textBtn);
      await fireEvent.mouseLeave(hud);
      await vi.advanceTimersByTimeAsync(3500);
      expect(screen.getByTestId("fullscreen-hud")).toBeTruthy();
      expect(screen.getByTestId("remote-text-popover")).toBeTruthy();

      // Closing text popover reschedules HUD hide after 3000ms
      await fireEvent.click(screen.getByRole("button", { name: "关闭" }));
      await vi.advanceTimersByTimeAsync(3100);
      expect(screen.queryByTestId("fullscreen-hud")).toBeNull();

      // Trigger Tauri file drop -> inline staging/upload progress indicator shows until completion
      expect(dragHandler).not.toBeNull();
      dragHandler!({ payload: { type: "drop", paths: ["C:\\temp\\report.pdf"] } });
      await vi.advanceTimersByTimeAsync(10);
      expect(screen.getByTestId("remote-drop-progress")).toBeTruthy();
      resolveStage([{ name: "report.pdf", staged_rel: "1_report.pdf", size: 128 }]);
      await vi.advanceTimersByTimeAsync(20);
      expect(screen.queryByTestId("remote-drop-progress")).toBeNull();

      unmount();
    } finally {
      (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = prevTauri;
      vi.useRealTimers();
    }
  });

  it("checks peer_jumps hotkeys, updates switchDisplay dims + DPR zoom, keeps canvas mounted on transient errors, pauses/resyncs poll on visibility, toggles Privacy Mode, and emits non-composition oninput", async () => {
    vi.useFakeTimers();
    const prevDpr = window.devicePixelRatio;
    Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true });
    try {
      stubCanvas2D();
      let sessionPollCalls = 0;
      let switchCount = 0;
      let privacyEnabled = false;
      const transport = new MockTransport((method, path, body) => {
        if (method === "GET" && path === "/api/v1/remote/session") {
          sessionPollCalls += 1;
          return makeSession({ screen_width: 2560, screen_height: 1440 });
        }
        if (method === "GET" && path === "/api/v1/screen/displays") {
          return {
            active_display_id: 0,
            switches_count: 0,
            last_switch_us: 0,
            displays: [
              { display_id: 0, title: "Main", width: 2560, height: 1440, scale_factor_pct: 200, is_primary: true, is_virtual: false },
              { display_id: 1, title: "Port", width: 1200, height: 1920, scale_factor_pct: 100, is_primary: false, is_virtual: false },
            ],
          };
        }
        if (method === "POST" && path === "/api/v1/screen/switch") {
          switchCount += 1;
          return {
            active_display_id: 1,
            switches_count: 1,
            last_switch_us: 10,
            displays: [
              { display_id: 0, title: "Main", width: 2560, height: 1440, scale_factor_pct: 200, is_primary: true, is_virtual: false },
              { display_id: 1, title: "Port", width: 1200, height: 1920, scale_factor_pct: 100, is_primary: false, is_virtual: false },
            ],
          };
        }
        if (method === "GET" && path === "/api/v1/input/hotkeys") {
          return {
            toggle_lock: "ctrl+alt+l",
            emergency_reclaim: "ctrl+alt+escape",
            peer_jumps: [{ peer_id: "peer-1", chord: "ctrl+alt+1" }],
          };
        }
        if (method === "GET" && path === "/api/v1/screen/privacy") {
          return { enabled: privacyEnabled, lock_input: false, blanking_method: "blackout", last_change_us: 0 };
        }
        if (method === "PATCH" && path === "/api/v1/screen/privacy") {
          privacyEnabled = Boolean((body as { enabled?: boolean })?.enabled);
          return { enabled: privacyEnabled, lock_input: false, blanking_method: "blackout", last_change_us: 1 };
        }
        return { ok: true, sent: 1 };
      });

      let frameCalls = 0;
      transport.fetchFrame = () => {
        frameCalls += 1;
        if (frameCalls === 1) return Promise.resolve(makeRgbaPacket(1, 2560, 1440));
        return Promise.reject(new Error("transient frame error"));
      };

      const { container, unmount } = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(transport), transport },
      });
      await vi.advanceTimersByTimeAsync(600);

      // 1) Keep canvas mounted and show inline transient recovery overlay (NOT fatal recovery) on transient frame-fetch failures
      expect(screen.getByTestId("remote-transient-recovery")).toBeTruthy();
      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(canvas).toBeTruthy();

      // 2) DPR-normalized 100% zoom (2560x1440 @ dpr 2 -> 1280x720 CSS px)
      await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
      // First click increments from 100->125%, set down to 100%
      await fireEvent.click(screen.getByRole("button", { name: "缩小画布" }));
      expect(canvas.getAttribute("style")).toContain("width: 1280px; height: 720px;");

      // 3) hk.peer_jumps conflict prevents Ctrl+Alt+1 display switch
      await fireEvent.keyDown(canvas, { code: "Digit1", key: "1", ctrlKey: true, altKey: true });
      expect(switchCount).toBe(0);

      // 4) switchDisplay via button immediately updates dims from res.displays (1200x1920 @ dpr 2 -> 600x960)
      await fireEvent.click(screen.getByRole("button", { name: /显示器 2 · 1200×1920/ }));
      await vi.advanceTimersByTimeAsync(10);
      expect(canvas.getAttribute("style")).toContain("width: 600px; height: 960px;");

      // 5) Privacy mode toggle calls PATCH /api/v1/screen/privacy
      await fireEvent.click(screen.getByTestId("remote-privacy-toggle"));
      await vi.advanceTimersByTimeAsync(10);
      expect(transport.calls).toContainEqual({ method: "PATCH", path: "/api/v1/screen/privacy", body: { enabled: true } });

      // 6) Non-composition oninput emits text cleanly
      const ime = container.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement;
      ime.value = "é";
      await fireEvent.input(ime, { inputType: "insertText" });
      await vi.advanceTimersByTimeAsync(10);
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/input",
        body: { events: [{ kind: "text", text: "é" }] },
      });

      // 7) Pause 1500ms remoteSession() poll when hidden and immediately resync when visible
      const pollsBeforeHide = sessionPollCalls;
      Object.defineProperty(document, "hidden", { value: true, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(4500);
      expect(sessionPollCalls).toBe(pollsBeforeHide);

      Object.defineProperty(document, "hidden", { value: false, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(10);
      expect(sessionPollCalls).toBeGreaterThan(pollsBeforeHide);

      unmount();
    } finally {
      Object.defineProperty(document, "hidden", { value: false, configurable: true });
      Object.defineProperty(window, "devicePixelRatio", { value: prevDpr, configurable: true });
      vi.useRealTimers();
    }
  });

  it("routes non-composing CJK punctuation keys to text events and suppresses release_all blur when clicking toolbar", async () => {
    stubCanvas2D();
    const session = makeSession();
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") return session;
      if (method === "GET" && path === "/api/v1/screen/displays") return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
      if (method === "GET" && path === "/api/v1/screen") return makeScreenStatus();
      return { ok: true, sent: 1 };
    });
    let sentFrame = false;
    transport.fetchFrame = (_a, _t, signal) => {
      if (!sentFrame) {
        sentFrame = true;
        return Promise.resolve(makeRgbaPacket(1, 1280, 720));
      }
      return new Promise((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });
    };
    transport.setLinkState("live");

    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(transport), transport },
    });
    let canvas!: HTMLCanvasElement;
    await waitFor(() => {
      canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(canvas).toBeTruthy();
    });

    await fireEvent.keyDown(canvas, { key: "，", code: "Comma" });
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/input",
        body: { events: [{ kind: "text", text: "，" }] },
      }),
    );

    const callsBeforeBlur = transport.calls.length;
    const fullscreenBtn = screen.getByRole("button", { name: "全屏" });
    await fireEvent.pointerDown(fullscreenBtn);
    await fireEvent.focusOut(canvas, { relatedTarget: null });
    expect(transport.calls.slice(callsBeforeBlur).some((c) => JSON.stringify(c.body).includes("release_all"))).toBe(false);
    unmount();
  });

  it("treats reversed-modifier peer_jumps (Alt+Ctrl+1) as conflictedHotkey and clears suppressDisplayDigitKeyup on blur", async () => {
    vi.useFakeTimers();
    try {
      stubCanvas2D();
      const displays3: ScreenDisplays = {
        active_display_id: 0,
        switches_count: 0,
        last_switch_us: 0,
        displays: [
          { display_id: 0, title: "Primary", width: 1920, height: 1080, scale_factor_pct: 100, is_primary: true, is_virtual: false },
          { display_id: 1, title: "Side", width: 2560, height: 1440, scale_factor_pct: 100, is_primary: false, is_virtual: false },
          { display_id: 2, title: "Port", width: 1200, height: 1920, scale_factor_pct: 100, is_primary: false, is_virtual: false },
        ],
      };
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") return makeSession();
        if (method === "GET" && path === "/api/v1/screen/displays") return displays3;
        if (method === "GET" && path === "/api/v1/input/hotkeys") {
          return {
            toggle_lock: "Ctrl+Shift+L",
            emergency_reclaim: "Ctrl+Shift+E",
            switch_next_peer: "Ctrl+Alt+N",
            sync_clipboard: "Ctrl+Shift+C",
            peer_jumps: [{ chord: "Alt+Ctrl+1", peer_id: "peer-1" }],
          };
        }
        return { ok: true, sent: 1 };
      });

      const { container, unmount } = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(t), transport: t },
      });
      await vi.advanceTimersByTimeAsync(30);

      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(canvas).toBeTruthy();

      // Ctrl+Alt+1 conflicts with normalized Alt+Ctrl+1 peer_jump -> does NOT switch display!
      await fireEvent.keyDown(canvas, { key: "1", code: "Digit1", ctrlKey: true, altKey: true });
      await vi.advanceTimersByTimeAsync(20);
      expect(t.calls.filter((c) => c.path === "/api/v1/screen/switch")).toHaveLength(0);

      // Ctrl+Alt+2 has no conflict -> switches display and arms suppressDisplayDigitKeyup = "Digit2"
      await fireEvent.keyDown(canvas, { key: "2", code: "Digit2", ctrlKey: true, altKey: true });
      await vi.advanceTimersByTimeAsync(20);
      expect(t.calls.filter((c) => c.path === "/api/v1/screen/switch")).toHaveLength(1);

      // Blur before keyup clears suppressDisplayDigitKeyup so subsequent Digit2 keyup is forwarded normally
      await fireEvent.blur(window);
      await vi.advanceTimersByTimeAsync(20);
      const callsBefore = t.calls.filter((c) => c.path === "/api/v1/remote/session/input").length;
      await fireEvent.keyUp(canvas, { key: "2", code: "Digit2" });
      await vi.advanceTimersByTimeAsync(20);
      const inputCallsAfter = t.calls
        .slice(callsBefore)
        .filter((c) => c.path === "/api/v1/remote/session/input");
      expect(
        inputCallsAfter.some((c) =>
          ((c.body as { events?: Array<{ kind?: string; down?: boolean }> })?.events ?? []).some(
            (ev) => ev.kind === "key" && ev.down === false,
          ),
        ),
      ).toBe(true);

      unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it("gates release_all on canControl in viewOnly, releases keys on keyboardEnabled toggle off, and releases modifiers after 120ms toolbar focus drift", async () => {
    vi.useFakeTimers();
    try {
      stubCanvas2D();
      const t = new MockTransport((method, path) => {
        if (method === "GET" && path === "/api/v1/remote/session") return makeSession();
        if (method === "GET" && path === "/api/v1/screen/displays") {
          return { active_display_id: 0, displays: [], switches_count: 0, last_switch_us: 0 };
        }
        return { ok: true, sent: 1 };
      });
      t.setLinkState("live");

      const releaseAllCount = (fromIdx: number) =>
        t.calls
          .slice(fromIdx)
          .filter(
            (c) =>
              c.path === "/api/v1/remote/session/input" &&
              JSON.stringify(c.body).includes("release_all"),
          ).length;

      const { container, unmount } = render(RemoteDesktop, {
        props: { devices: [peerDevice], api: new Api(t), transport: t },
      });
      await vi.advanceTimersByTimeAsync(30);
      const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLCanvasElement;
      expect(canvas).toBeTruthy();

      // 1) Toggling keyboardEnabled true -> false emits release_all while controllable.
      const beforeKbOff = t.calls.length;
      await fireEvent.click(screen.getByRole("switch", { name: "转发键盘输入" }));
      await vi.advanceTimersByTimeAsync(10);
      expect(releaseAllCount(beforeKbOff)).toBe(1);
      // Toggling false -> true does NOT emit release_all.
      const beforeKbOn = t.calls.length;
      await fireEvent.click(screen.getByRole("switch", { name: "转发键盘输入" }));
      await vi.advanceTimersByTimeAsync(10);
      expect(releaseAllCount(beforeKbOn)).toBe(0);

      // 2) Clicking toolbar button moves focus away from canvas/imeInput -> suppressed immediately, released at 120ms.
      canvas.focus();
      const tuneBtn = screen.getByRole("button", { name: "画质微调" });
      const beforeToolbar = t.calls.length;
      await fireEvent.pointerDown(tuneBtn);
      tuneBtn.focus();
      await fireEvent.focusOut(canvas, { relatedTarget: null });
      expect(releaseAllCount(beforeToolbar)).toBe(0);
      await vi.advanceTimersByTimeAsync(130);
      expect(releaseAllCount(beforeToolbar)).toBe(1);

      // 3) Entering viewOnly emits one-time release_all; subsequent blur, hidden, and teardown send ZERO release_all.
      const beforeViewOnly = t.calls.length;
      await fireEvent.click(screen.getByRole("switch", { name: "仅观看" }));
      await vi.advanceTimersByTimeAsync(10);
      expect(releaseAllCount(beforeViewOnly)).toBe(1);

      const afterViewOnly = t.calls.length;
      await fireEvent.blur(window);
      Object.defineProperty(document, "hidden", { value: true, configurable: true });
      await fireEvent(document, new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(150);
      unmount();
      await vi.advanceTimersByTimeAsync(20);
      expect(releaseAllCount(afterViewOnly)).toBe(0);
    } finally {
      Object.defineProperty(document, "hidden", { value: false, configurable: true });
      vi.useRealTimers();
    }
  });
});
