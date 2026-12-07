import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import RemoteDesktop, {
  deriveRemoteErrorBanner,
  enqueueRemoteInput,
  runScreenFramePump,
} from "../../routes/RemoteDesktop.svelte";
import { Api } from "../api/client";
import type { Device, RemoteInputItem, RemoteSessionStatus } from "../api/gen/api";
import { MockTransport } from "../transport/mock";
import { ApiError } from "../transport/transport";
import { parseBinaryFrame } from "./keymap";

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

  it("skips initial remoteSession fetch when initialPeer is set and surfaces start failure without leaking active state", async () => {
    const transport = new MockTransport((method, path) => {
      if (method === "POST" && path === "/api/v1/remote/session/start") {
        throw new ApiError(500, "internal", "encoder init failed");
      }
      return { ok: true, active: false, phase: "idle", rx_frames: 0, rx_bytes: 0, message: "", timestamp_ms: 0 };
    });

    const api = new Api(transport);
    render(RemoteDesktop, { props: { devices: [peerDevice], api, initialPeer: "peer-1" } });

    await waitFor(() => expect(screen.getByTestId("remote-error-banner")).toBeTruthy());
    expect(screen.getByText("encoder init failed")).toBeTruthy();
    expect(transport.calls.filter((c) => c.method === "GET" && c.path === "/api/v1/remote/session")).toHaveLength(0);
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
});
