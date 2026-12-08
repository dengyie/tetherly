import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import RemoteDesktop, {
  deriveRemoteErrorBanner,
  enqueueRemoteInput,
  runH264FramePump,
  runScreenFramePump,
} from "../../routes/RemoteDesktop.svelte";
import { Api } from "../api/client";
import type { Device, RemoteInputItem, RemoteSessionStatus } from "../api/gen/api";
import { MockTransport } from "../transport/mock";
import { ApiError } from "../transport/transport";
import { RemoteInputQueue } from "./inputQueue";
import { parseBinaryFrame } from "./keymap";
import { H264_FLAG_DISCONTINUITY, H264_FLAG_H264, H264_FLAG_IDR, H264_HEADER_BYTES } from "./webcodecs";

function makeH264Buf(gen: number, seq: number, flags: number): ArrayBuffer {
  const isIdr = (flags & H264_FLAG_IDR) !== 0;
  const payload = isIdr
    ? new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88])
    : new Uint8Array([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a]);
  const buf = new Uint8Array(H264_HEADER_BYTES + payload.byteLength);
  const view = new DataView(buf.buffer);
  view.setUint32(0, gen, true);
  view.setUint32(8, seq, true);
  view.setUint32(16, 1280, true);
  view.setUint32(20, 720, true);
  view.setUint32(24, flags, true);
  view.setUint32(28, gen * 16_666, true);
  buf.set(payload, H264_HEADER_BYTES);
  return buf.buffer;
}

function makePacket(seq: number, width = 2, height = 1): Uint8Array {
  const pkt = new Uint8Array(16 + width * height * 4);
  const view = new DataView(pkt.buffer);
  view.setUint32(0, seq, true);
  view.setUint32(4, 0, true);
  view.setUint32(8, width, true);
  view.setUint32(12, height, true);
  for (let i = 16; i < pkt.length; i += 4) {
    pkt[i] = seq & 0xff;
    pkt[i + 1] = 20;
    pkt[i + 2] = 30;
    pkt[i + 3] = 255;
  }
  return pkt;
}

const peerDevice: Device = {
  id: "peer-1",
  name: "WIN-HOST",
  alias: null,
  platform: "windows",
  device_type: "other",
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

describe("remote desktop frame pump & error UX", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("runScreenFramePump paints before advancing cursorSeq / seq / FPS counters", async () => {
    const ctrl = new AbortController();
    const events: string[] = [];
    const seenAfterSeq: number[] = [];
    let nowMs = 0;

    let step = 0;
    await runScreenFramePump({
      initialSeq: 0,
      fetchFrame: async (afterSeq) => {
        seenAfterSeq.push(afterSeq);
        step += 1;
        if (step === 1) return makePacket(1);
        if (step === 2) {
          // Simulate paintFrame returning false once: seq must NOT advance.
          return makePacket(2);
        }
        if (step === 3) {
          nowMs = 1000;
          return makePacket(2);
        }
        ctrl.abort();
        return null;
      },
      parseFrame: parseBinaryFrame,
      paintFrame: (decoded) => {
        events.push(`paint:${decoded.seq}`);
        // Reject step 2 paint to verify cursorSeq & onPainted do not advance.
        if (step === 2) return false;
        return true;
      },
      onPainted: (decoded, fps) => {
        events.push(`painted:${decoded.seq}:fps=${fps ?? "null"}`);
      },
      isCancelled: () => ctrl.signal.aborted,
      signal: ctrl.signal,
      now: () => nowMs,
      sleep: async () => {},
    });

    expect(seenAfterSeq).toEqual([0, 1, 1, 2]);
    expect(events).toEqual([
      "paint:1",
      "painted:1:fps=null",
      "paint:2",
      "paint:2",
      "painted:2:fps=2",
    ]);
  });

  it("deriveRemoteErrorBanner surfaces stream_error, stalled, and unexpected disconnect", () => {
    expect(
      deriveRemoteErrorBanner({
        active: true,
        busy: false,
        streamError: "  H.264 decoder failed: missing SPS  ",
        stalled: false,
        unexpectedDisconnect: false,
        peerId: "peer-1",
      }),
    ).toEqual({
      title: "远程画面流异常",
      detail: "H.264 decoder failed: missing SPS",
      peerId: "peer-1",
    });

    expect(
      deriveRemoteErrorBanner({
        active: true,
        busy: false,
        streamError: "",
        stalled: true,
        unexpectedDisconnect: false,
        peerId: "peer-1",
      }),
    ).toEqual({
      title: "暂未收到远端画面",
      detail: "已连接会话但长时间未收到视频帧，可尝试重新连接。",
      peerId: "peer-1",
    });

    expect(
      deriveRemoteErrorBanner({
        active: false,
        busy: false,
        streamError: null,
        stalled: false,
        unexpectedDisconnect: true,
        peerId: "peer-1",
      }),
    ).toEqual({
      title: "远程桌面连接意外断开",
      detail: "与远端主机的画面会话已结束，可点击重新连接恢复。",
      peerId: "peer-1",
    });

    expect(
      deriveRemoteErrorBanner({
        active: true,
        busy: true,
        streamError: "ignored while busy",
        stalled: true,
        unexpectedDisconnect: true,
        peerId: "peer-1",
      }),
    ).toBeNull();
  });

  it("streams multiple frames without $effect teardown, release_all spam, or collapsed stage height", async () => {
    const putImageDataCalls: number[] = [];
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
      () =>
        ({
          createImageData: (w: number, h: number) => ({
            width: w,
            height: h,
            data: new Uint8ClampedArray(w * h * 4),
          }),
          putImageData: () => {
            putImageDataCalls.push(1);
          },
        }) as unknown as CanvasRenderingContext2D,
    );

    const sessionStatus: RemoteSessionStatus = {
      ok: true,
      active: true,
      phase: "streaming",
      session_id: "sess-1",
      peer_id: "peer-1",
      preset: "smooth",
      rx_frames: 0,
      rx_bytes: 0,
      message: "streaming",
      timestamp_ms: 1000,
    };

    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return sessionStatus;
      }
      return { ok: true, sent: 1 };
    });

    const fetchedAfterSeqs: number[] = [];
    let frameIndex = 0;
    let releaseResolvers: Array<() => void> = [];
    transport.fetchFrame = (afterSeq, _timeoutMs, signal) => {
      fetchedAfterSeqs.push(afterSeq);
      frameIndex += 1;
      if (frameIndex <= 3) {
        return Promise.resolve(makePacket(frameIndex, 4, 2));
      }
      return new Promise<Uint8Array | null>((resolve) => {
        if (signal?.aborted) {
          resolve(null);
          return;
        }
        const onAbort = () => resolve(null);
        signal?.addEventListener("abort", onAbort, { once: true });
        releaseResolvers.push(() => resolve(null));
      });
    };

    const api = new Api(transport);
    const { container, unmount } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api },
    });

    await waitFor(() => expect(putImageDataCalls.length).toBeGreaterThanOrEqual(3));
    expect(fetchedAfterSeqs.slice(0, 4)).toEqual([0, 1, 2, 3]);

    // Critical Bug 1 regression check: no release_all input POSTs fired between frames!
    const releaseAllBetweenFrames = transport.calls.filter(
      (c) =>
        c.path === "/api/v1/remote/session/input" &&
        JSON.stringify(c.body).includes("release_all"),
    );
    expect(releaseAllBetweenFrames).toHaveLength(0);

    // Stage has explicit non-collapsing height styling for WKWebView and uses m-auto on canvas.
    const stage = container.querySelector('[data-remote-stage="1"]') as HTMLElement | null;
    expect(stage).not.toBeNull();
    expect(stage?.className).toContain("min-h-[440px]");
    expect(stage?.className).toContain("h-[clamp(");
    expect(stage?.className).not.toContain("items-center");
    expect(stage?.className).not.toContain("justify-center");
    const canvas = container.querySelector('[data-remote-canvas="1"]') as HTMLElement | null;
    expect(canvas?.className).toContain("m-auto");

    unmount();
    for (const r of releaseResolvers) r();
  });

  it("runScreenFramePump backs off on fast null / bad frames and transient errors, and stops on 401/403", async () => {
    const ctrl = new AbortController();
    const sleeps: number[] = [];
    let step = 0;
    let nowMs = 0;
    const errors: unknown[] = [];

    await runScreenFramePump({
      initialSeq: 0,
      fetchFrame: async () => {
        step += 1;
        if (step <= 2) return null; // fast <10ms null -> 50, 150
        if (step <= 4) return new Uint8Array([1, 2, 3]); // unparseable -> 500, 500
        if (step <= 8) throw new Error("network blip"); // 150, 300, 600, 1500
        throw new ApiError(401, "unauthorized", "bad token");
      },
      parseFrame: parseBinaryFrame,
      paintFrame: () => true,
      onPainted: () => {},
      onError: (err) => errors.push(err),
      isCancelled: () => ctrl.signal.aborted,
      signal: ctrl.signal,
      now: () => nowMs,
      sleep: async (ms) => {
        sleeps.push(ms);
        nowMs += ms;
      },
    });

    expect(sleeps).toEqual([50, 150, 500, 500, 150, 300, 600, 1500]);
    expect(errors).toHaveLength(1);
    expect((errors[0] as ApiError).status).toBe(401);
  });

  it("enqueueRemoteInput evicts only move events on overflow and release_all strips pending move/down events", () => {
    const queue: RemoteInputItem[] = [];
    for (let i = 0; i < 60; i += 1) {
      enqueueRemoteInput(queue, [{ kind: "move", x: i, y: i }]);
    }
    enqueueRemoteInput(queue, [
      { kind: "key", code: 0x41, down: true },
      { kind: "button", mask: 1, down: true },
    ]);
    for (let i = 60; i < 70; i += 1) {
      enqueueRemoteInput(queue, [{ kind: "move", x: i, y: i }]);
    }
    expect(queue).toHaveLength(64);
    expect(queue.some((e) => e.kind === "key" && e.code === 0x41 && e.down)).toBe(true);
    expect(queue.some((e) => e.kind === "button" && e.mask === 1 && e.down)).toBe(true);

    enqueueRemoteInput(queue, [
      { kind: "key", code: 0x41, down: false },
      { kind: "release_all" },
    ]);
    expect(queue).toEqual([
      { kind: "key", code: 0x41, down: false },
      { kind: "release_all" },
    ]);
  });

  it("queries remoteSession when initialPeer is set, attaches if already active, and surfaces start failure otherwise", async () => {
    // 1) Inactive session -> queries remoteSession once, then calls startRemoteSession and surfaces error
    const transport = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/remote/session/start") {
        throw new ApiError(500, "internal", "encoder init failed");
      }
      return { ok: true, active: false, phase: "idle", rx_frames: 0, rx_bytes: 0, message: "", timestamp_ms: 0 };
    });

    const api = new Api(transport);
    const { unmount } = render(RemoteDesktop, { props: { devices: [peerDevice], api, initialPeer: "peer-1" } });

    await waitFor(() => expect(screen.getByTestId("remote-error-banner")).toBeTruthy());
    expect(screen.getByText("encoder init failed")).toBeTruthy();
    expect(transport.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/remote/session")).toHaveLength(1);
    unmount();

    // 2) Active session for same initialPeer -> attaches directly without calling startRemoteSession
    const activeTransport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return {
          ok: true,
          active: true,
          phase: "streaming",
          session_id: "sess-existing",
          peer_id: "peer-1",
          preset: "smooth",
          rx_frames: 10,
          rx_bytes: 2048,
          message: "streaming",
          timestamp_ms: 1000,
        };
      }
      return { ok: true };
    });
    const { unmount: unmount2 } = render(RemoteDesktop, {
      props: { devices: [peerDevice], api: new Api(activeTransport), initialPeer: "peer-1" },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "断开控制" })).toBeTruthy());
    expect(activeTransport.calls.filter((c) => c.method === "POST" && c.path === "/api/v1/remote/session/start")).toHaveLength(0);
    unmount2();
  });

  it("retries failed non-move input events with bounded backoff instead of stranding them", async () => {
    let sessionState: RemoteSessionStatus = {
      ok: true,
      active: true,
      phase: "streaming",
      session_id: "sess-retry",
      peer_id: "peer-1",
      preset: "smooth",
      rx_frames: 0,
      rx_bytes: 0,
      message: "streaming",
      timestamp_ms: 1000,
    };
    let inputAttempts = 0;
    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return sessionState;
      }
      if (method === "POST" && path === "/api/v1/remote/session/input") {
        inputAttempts += 1;
        if (inputAttempts <= 2) {
          throw new Error("transient failure");
        }
        return { ok: true, sent: 1 };
      }
      return { ok: true };
    });
    transport.fetchFrame = (_a, _t, signal) =>
      new Promise<Uint8Array | null>((resolve) => {
        signal?.addEventListener("abort", () => resolve(null), { once: true });
      });

    const api = new Api(transport);
    render(RemoteDesktop, { props: { devices: [peerDevice], api } });

    await waitFor(() => expect(screen.getByRole("button", { name: "释放全部按键" })).toBeTruthy());
    await fireEvent.click(screen.getByRole("button", { name: "释放全部按键" }));

    await waitFor(() => expect(inputAttempts).toBe(3), { timeout: 2000 });
  });

  it("displays stream_error banner with Reconnect button that restarts the session", async () => {
    let sessionState: RemoteSessionStatus = {
      ok: true,
      active: true,
      phase: "error",
      session_id: "sess-broken",
      peer_id: "peer-1",
      preset: "smooth",
      rx_frames: 0,
      rx_bytes: 0,
      stream_error: "dxgi desktop duplication access denied",
      message: "error",
      timestamp_ms: 1000,
    };

    const transport = new MockTransport((method, path) => {
      if (method === "GET" && path === "/api/v1/remote/session") {
        return sessionState;
      }
      if (method === "POST" && path === "/api/v1/remote/session/stop") {
        sessionState = { ...sessionState, active: false, stream_error: undefined };
        return sessionState;
      }
      if (method === "POST" && path === "/api/v1/remote/session/start") {
        sessionState = {
          ...sessionState,
          active: true,
          session_id: "sess-fresh",
          stream_error: undefined,
          phase: "streaming",
        };
        return sessionState;
      }
      return { ok: true, sent: 0 };
    });

    const api = new Api(transport);
    render(RemoteDesktop, { props: { devices: [peerDevice], api } });

    await waitFor(() => expect(screen.getByTestId("remote-error-banner")).toBeTruthy());
    expect(screen.getByText("dxgi desktop duplication access denied")).toBeTruthy();

    const reconnectBtn = screen.getByRole("button", { name: "重新连接" });
    await fireEvent.click(reconnectBtn);

    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/stop",
        body: { reason: "user reconnect" },
      }),
    );
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        method: "POST",
        path: "/api/v1/remote/session/start",
        body: { peer: "peer-1", preset: "smooth", embedded_viewer: true },
      }),
    );
    await waitFor(() => expect(screen.queryByTestId("remote-error-banner")).toBeNull());
  });

  it("runH264FramePump resets and triggers debounced keyframe on discontinuity, gaps, and non-IDR wait streaks", async () => {
    const ctrl = new AbortController();
    let nowMs = 0;
    let waiting = true;
    const resets: number[] = [];
    const submitted: number[] = [];
    const keyframeReqs: number[] = [];

    const fakePlayer = {
      get isWaitingForKeyframe() {
        return waiting;
      },
      reset() {
        resets.push(nowMs);
        waiting = true;
      },
      submitPacket(pkt: { isIdr: boolean; gen: number }) {
        submitted.push(pkt.gen);
        if (pkt.isIdr) {
          waiting = false;
          return true;
        }
        return !waiting;
      },
    };

    const packets: Array<ArrayBuffer | null> = [
      // Startup IDR overwritten -> two consecutive non-IDR packets trigger debounced keyframe on 2nd
      makeH264Buf(1, 1, H264_FLAG_H264),
      makeH264Buf(2, 2, H264_FLAG_H264),
      // IDR arrives -> unlocks decoder
      makeH264Buf(3, 3, H264_FLAG_H264 | H264_FLAG_IDR),
      // Normal delta gen=4, seq=4
      makeH264Buf(4, 4, H264_FLAG_H264),
      // Seq/gen jump (4 -> 6) within debounce window -> resets decoder, debounces keyframe
      makeH264Buf(6, 6, H264_FLAG_H264),
      // Discontinuity flag after debounce window -> resets decoder and requests keyframe
      makeH264Buf(7, 7, H264_FLAG_H264 | H264_FLAG_DISCONTINUITY),
    ];

    let idx = 0;
    await runH264FramePump({
      initialGen: 0,
      fetchH264Frame: async () => {
        if (idx >= packets.length) {
          ctrl.abort();
          return null;
        }
        if (idx === 5) nowMs = 1000;
        else nowMs += 16;
        return packets[idx++];
      },
      player: fakePlayer,
      onNeedKeyframe: () => keyframeReqs.push(nowMs),
      isCancelled: () => ctrl.signal.aborted,
      signal: ctrl.signal,
      now: () => nowMs,
      sleep: async () => {},
      needKeyframeDebounceMs: 500,
    });

    expect(submitted).toEqual([1, 2, 3, 4, 6, 7]);
    expect(resets).toHaveLength(2);
    expect(keyframeReqs).toEqual([32, 1000]);
  });

  it("RemoteInputQueue fences stale session rejections by epoch, coalesces rAF moves, and clears stranded retries with release_all", async () => {
    // 1) Epoch fencing: stale in-flight rejection after clear() must NOT unshift into new session
    let rejectStale!: (err: Error) => void;
    const sentBatches: RemoteInputItem[][] = [];
    let attempt = 0;
    const rafCallbacks: Array<() => void> = [];

    const q = new RemoteInputQueue({
      send: (events) => {
        attempt += 1;
        if (attempt === 1) {
          return new Promise((_, rej) => {
            rejectStale = rej;
          });
        }
        sentBatches.push(events);
        return Promise.resolve({ ok: true, sent: events.length });
      },
      isActive: () => true,
      requestFrame: (cb) => {
        rafCallbacks.push(cb);
        return rafCallbacks.length;
      },
      cancelFrame: () => {},
    });

    q.enqueue([{ kind: "key", code: 0x41, down: true }]);
    // Switch/close session before old send rejects
    q.clear();
    // New session enqueues key B -> must flush immediately without waiting on stale attempt
    q.enqueue([{ kind: "key", code: 0x42, down: true }]);
    await Promise.resolve();
    expect(sentBatches).toEqual([[{ kind: "key", code: 0x42, down: true }]]);

    // Stale request rejects now -> must NOT re-enqueue key A!
    rejectStale(new Error("old session dead"));
    await Promise.resolve();
    expect(q.pendingLength).toBe(0);
    expect(sentBatches).toHaveLength(1);

    // rAF move coalescing: multiple scheduleMove calls in one frame emit only latest point
    q.scheduleMove(100, 100);
    q.scheduleMove(500, 600);
    expect(rafCallbacks).toHaveLength(1);
    rafCallbacks[0]();
    await Promise.resolve();
    expect(sentBatches).toContainEqual([{ kind: "move", x: 500, y: 600 }]);

    // 2) Retry limit exhaustion clears stranded keydown and emits release_all instead of replaying later
    const retrySends: RemoteInputItem[][] = [];
    const q2 = new RemoteInputQueue({
      send: (events) => {
        retrySends.push(events);
        if (events.some((e) => e.kind === "key")) {
          return Promise.reject(new Error("link down"));
        }
        return Promise.resolve({ ok: true, sent: events.length });
      },
      isActive: () => true,
      retryDelaysMs: [1, 1],
    });

    q2.enqueue([{ kind: "key", code: 0x43, down: true }]);
    await waitFor(() => expect(retrySends.some((b) => b.some((e) => e.kind === "release_all"))).toBe(true), {
      timeout: 1000,
    });
    expect(q2.pendingLength).toBe(0);
    // Initial try + 2 retries = 3 failed key attempts, then clean release_all
    expect(retrySends.filter((b) => b.some((e) => e.kind === "key"))).toHaveLength(3);
  });

  it("runScreenFramePump notifies onTransportError with incrementing streak on non-auth failures", async () => {
    const ac = new AbortController();
    const streaks: number[] = [];
    let attempts = 0;

    await runScreenFramePump({
      initialSeq: 0,
      fetchFrame: async () => {
        attempts += 1;
        if (attempts <= 3) {
          throw new ApiError(502, "bad_gateway", "daemon down");
        }
        ac.abort();
        return null;
      },
      parseFrame: () => null,
      paintFrame: () => false,
      onPainted: () => {},
      onTransportError: (_err, errStreak) => {
        streaks.push(errStreak);
      },
      isCancelled: () => ac.signal.aborted,
      signal: ac.signal,
      sleep: async () => {},
    });

    expect(streaks).toEqual([1, 2, 3]);
  });
});
