<script module lang="ts">
  import type { RemoteInputItem } from "../lib/api/gen/api";
  import type { DecodedBinaryFrame } from "../lib/remote/keymap";
  import { parseH264Packet, type ParsedH264Packet, WebCodecsH264Player } from "../lib/remote/webcodecs";
  import { ApiError } from "../lib/transport/transport";

  export const STREAM_STALL_MS = 6000;
  const IDLE_BACKOFF_MS = [50, 150, 500];
  const H264_PROBE_BACKOFF_MS = [10, 25];
  const ERROR_BACKOFF_MS = [150, 300, 600, 1500];

  /**
   * Append remote input events to the outbound queue. On `release_all`, strip
   * any pending `move` or down events first so stuck keys/buttons cannot trail
   * behind the reset. On queue overflow (> maxQueue), evict oldest `move`
   * events only and never drop `key`, `button`, `text`, or `release_all`.
   */
  export function enqueueRemoteInput(
    queue: RemoteInputItem[],
    incoming: RemoteInputItem[],
    maxQueue = 64,
  ): void {
    if (incoming.some((e) => e.kind === "release_all")) {
      for (let i = queue.length - 1; i >= 0; i -= 1) {
        const ev = queue[i];
        if (ev.kind === "move" || ((ev.kind === "key" || ev.kind === "button") && ev.down)) {
          queue.splice(i, 1);
        }
      }
    }
    queue.push(...incoming);
    if (queue.length > maxQueue) {
      let excess = queue.length - maxQueue;
      for (let i = 0; i < queue.length && excess > 0; ) {
        if (queue[i].kind === "move") {
          queue.splice(i, 1);
          excess -= 1;
        } else {
          i += 1;
        }
      }
    }
  }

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
        await sleep(delay);
      }
    }
  }

  /**
   * Drive the H.264 Annex-B WebCodecs pass-through pump loop. Falls back cleanly
   * to RGBA polling if the transport has no H.264 endpoint, delivers non-H.264
   * frames, or the WebCodecs decoder reports an error.
   */
  export async function runH264FramePump(opts: {
    initialGen: number;
    fetchH264Frame: (afterSeq: number, timeoutMs: number, signal?: AbortSignal) => Promise<ArrayBuffer | null>;
    player: WebCodecsH264Player;
    onPacketSubmitted?: (pkt: ParsedH264Packet) => void;
    onFallback?: (reason: string) => void;
    onError?: (err: unknown) => void;
    isCancelled: () => boolean;
    signal: AbortSignal;
    now?: () => number;
    sleep?: (ms: number) => Promise<void>;
    maxFastNullStreak?: number;
  }): Promise<void> {
    const now = opts.now ?? (() => performance.now());
    const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
    const maxFastNullStreak = opts.maxFastNullStreak ?? 3;
    let cursorGen = opts.initialGen;
    let spinStreak = 0;
    let fastNullStreak = 0;
    let errStreak = 0;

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
        cursorGen = pkt.gen;
        opts.player.submitPacket(pkt);
        opts.onPacketSubmitted?.(pkt);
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
        await sleep(delay);
      }
    }
  }
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import type {
    Device,
    RemoteSessionStatus,
    ScreenDisplayInfoDto,
    ScreenStatus,
  } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import {
    computeContainRect,
    domCodeToWinVk,
    domEventMods,
    isModifierDomCode,
    mapClientPointToRemote,
    parseBinaryFrame,
    REMOTE_SHORTCUTS,
    type RemoteShortcut,
    WheelAccumulator,
  } from "../lib/remote/keymap";
  import { listenFileDrops } from "../lib/shelf";
  import { isTauri, type TauriBridge } from "../lib/transport/tauri";
  import type { Transport } from "../lib/transport/transport";
  import AlertBanner from "../lib/ui/AlertBanner.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import SegmentedControl, { type SegmentedOption } from "../lib/ui/SegmentedControl.svelte";
  import StatusIndicator, { type Status } from "../lib/ui/StatusIndicator.svelte";
  import Switch from "../lib/ui/Switch.svelte";
  import ZoomControlBar from "../lib/ui/ZoomControlBar.svelte";
  import { pushToast, withToast } from "../lib/ui/toast";

  let {
    devices,
    api,
    transport = undefined,
    initialPeer = null,
    onPeerConsumed,
  }: {
    devices: Device[];
    api: Api;
    transport?: Transport;
    initialPeer?: string | null;
    onPeerConsumed?: () => void;
  } = $props();

  const PRESETS: SegmentedOption[] = [
    { value: "auto", label: "自适应 60fps" },
    { value: "ultra_smooth", label: "极速流畅" },
    { value: "smooth", label: "流畅" },
    { value: "balanced", label: "均衡" },
    { value: "sharp", label: "清晰" },
    { value: "lossless", label: "无损" },
  ];

  const KEYMAP_OPTIONS = [
    { value: "auto", label: "自动" },
    { value: "none", label: "原样" },
    { value: "mac_to_windows", label: "Mac→Win" },
    { value: "windows_to_mac", label: "Win→Mac" },
  ];

  const PROFILE_OPTIONS: SegmentedOption[] = [
    { value: "motion", label: "动态流畅" },
    { value: "text", label: "文字清晰" },
  ];

  const onlineTrusted = $derived(devices.filter((d) => d.trusted && !d.blocked && d.online));

  let selectedPeer = $state("");
  let preset = $state("smooth");
  let keymap = $state("auto");
  let keyboardEnabled = $state(true);
  let viewOnly = $state(false);
  let hideLocalCursor = $state(false);
  let autoReconnect = $state(false);
  let zoomPct = $state(100);
  let fitToContainer = $state(true);

  let status = $state<RemoteSessionStatus | null>(null);
  let screenStats = $state<ScreenStatus | null>(null);
  let displays = $state<ScreenDisplayInfoDto[]>([]);
  let activeDisplayId = $state(0);

  let busy = $state(false);
  let canvasFocused = $state(false);
  let isFullscreen = $state(false);
  let fsHudVisible = $state(true);
  let fsHudHover = $state(false);
  let pageHidden = $state(typeof document !== "undefined" ? document.hidden : false);
  let sessionEpoch = 0;
  let sessionGen = $state(0);
  let userStopped = false;
  let autoReconnectAttempts = 0;
  let autoReconnectTimer: ReturnType<typeof setTimeout> | null = null;

  let frameSeq = $state(0);
  let frameWidth = $state(0);
  let frameHeight = $state(0);
  let measuredFps = $state(0);
  let measuredKbps = $state(0);
  let decoderMode = $state<"HW/WebCodecs" | "RGBA">("RGBA");
  let webcodecsFallback = $state(false);
  let streamStalled = $state(false);
  let unexpectedDisconnect = $state(false);
  let lastStreamError = $state<string | null>(null);
  let lastErrorPeer = $state("");

  // Popover / UI state
  let tuneOpen = $state(false);
  let tuneFps = $state(24);
  let tuneScale = $state(75);
  let tuneBitrateKbps = $state(1500);
  let tuneProfile = $state("motion");
  let shortcutsOpen = $state(false);
  let textInputOpen = $state(false);
  let textDraft = $state("");
  let telemetryOpen = $state(false);
  let dragOver = $state(false);
  let htmlDragDepth = 0;
  let sendingDropFiles = $state(false);

  let shellEl = $state<HTMLDivElement | null>(null);
  let stageEl = $state<HTMLDivElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let imeInputEl = $state<HTMLTextAreaElement | null>(null);
  let imageDataCache: { w: number; h: number; img: ImageData } | null = null;
  let activeWcPlayer: WebCodecsH264Player | null = null;
  let cachedCanvasBox: { left: number; top: number; width: number; height: number } | null = null;
  let fsHudHideTimer: ReturnType<typeof setTimeout> | null = null;

  // Space+Drag pan when zoomed > 100%
  let spaceHeld = $state(false);
  let panDidDrag = false;
  let panState = $state<{
    pointerId: number;
    startX: number;
    startY: number;
    scrollLeft: number;
    scrollTop: number;
  } | null>(null);

  const wheelAcc = new WheelAccumulator(40, 10);

  // Pointer coalescing (~60Hz max) so mouse tracking never floods loopback POSTs.
  const INPUT_RETRY_DELAYS_MS = [50, 100, 200];
  let pendingMove: { x: number; y: number } | null = null;
  let moveRafId: number | null = null;
  let inputInFlight = false;
  let inputRetryTimer: ReturnType<typeof setTimeout> | null = null;
  let inputRetryCount = 0;
  let queuedEvents: RemoteInputItem[] = [];

  const active = $derived(Boolean(status?.active));
  const activePeerId = $derived(status?.active ? status.peer_id || selectedPeer : "");
  const activeSessionId = $derived(status?.active ? status.session_id ?? "" : "");
  const hasFirstFrame = $derived(frameSeq > 0);
  const zoomBaseWidth = $derived(
    status?.screen_width && status.screen_width > 0 ? status.screen_width : frameWidth,
  );
  const zoomBaseHeight = $derived(
    status?.screen_height && status.screen_height > 0 ? status.screen_height : frameHeight,
  );
  const canPanZoomed = $derived(!fitToContainer && zoomPct > 100);
  const preferH264 = $derived(
    WebCodecsH264Player.isSupported() &&
      !webcodecsFallback &&
      preset !== "lossless" &&
      status?.codec !== "zstd",
  );

  const errorBanner = $derived(
    deriveRemoteErrorBanner({
      active,
      busy,
      streamError: status?.stream_error ?? lastStreamError,
      stalled: streamStalled,
      unexpectedDisconnect,
      peerId: activePeerId || lastErrorPeer || selectedPeer,
    }),
  );

  const sessionIndicator = $derived.by((): { tone: Status; label: string } => {
    if (busy) return { tone: "connecting", label: "连接中…" };
    if (active) {
      if (status?.stream_error?.trim() || lastStreamError?.trim()) return { tone: "error", label: "画面流异常" };
      if (streamStalled && !hasFirstFrame) return { tone: "error", label: "画面响应超时" };
      if (viewOnly && frameWidth > 0) return { tone: "online", label: "仅观看模式" };
      return frameWidth > 0 ? { tone: "online", label: "实时控制中" } : { tone: "connecting", label: "等待首帧…" };
    }
    if (errorBanner) return { tone: "error", label: "连接异常" };
    return { tone: "offline", label: "未连接" };
  });

  const activeDeviceName = $derived.by(() => {
    const pid = status?.peer_id || lastErrorPeer || selectedPeer;
    const match = devices.find((d) => d.id === pid);
    return match ? match.alias || match.name : pid || "远端主机";
  });

  // Auto-select initialPeer passed from Devices page, or fall back to first online trusted peer.
  $effect(() => {
    if (initialPeer) {
      selectedPeer = initialPeer;
      onPeerConsumed?.();
      if (!untrack(() => active) && !untrack(() => busy)) {
        void startSession(initialPeer);
      }
      return;
    }
    if (!selectedPeer && onlineTrusted.length > 0) {
      selectedPeer = onlineTrusted[0].id;
    }
  });

  // Sync existing active session on page mount.
  $effect(() => {
    if (untrack(() => initialPeer) || untrack(() => busy)) return;
    let alive = true;
    const epoch = sessionEpoch;
    void api
      .remoteSession()
      .then((s) => {
        if (!alive || epoch !== sessionEpoch) return;
        status = s;
        if (s.active && s.peer_id) {
          selectedPeer = s.peer_id;
        }
        if (s.preset) preset = s.preset;
        if (s.keymap) keymap = s.keymap;
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // Fetch displays list whenever an active session is established or switches.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = activeSessionId;
    void sid;
    if (!isActive || !peerId) {
      displays = [];
      activeDisplayId = 0;
      return;
    }
    let alive = true;
    void refreshDisplays(() => !alive);
    return () => {
      alive = false;
    };
  });

  // Poll session status every 1500ms while active for RTT / throughput / disconnect detection.
  // Keyed strictly on connection identity (`active`, `activePeerId`, `activeSessionId`), never `status`.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = activeSessionId;
    void sid;
    if (!isActive || !peerId) {
      measuredFps = 0;
      measuredKbps = 0;
      return;
    }
    let stopped = false;
    let prevBytes = untrack(() => status?.rx_bytes ?? 0);
    let prevTime = performance.now();

    const id = setInterval(() => {
      if (stopped) return;
      const epoch = sessionEpoch;
      void api
        .remoteSession()
        .then((next) => {
          if (stopped || epoch !== sessionEpoch) return;
          const now = performance.now();
          const dt = (now - prevTime) / 1000;
          if (dt > 0.2 && next.rx_bytes >= prevBytes) {
            measuredKbps = Math.round((next.rx_bytes - prevBytes) / dt / 1024);
          }
          prevBytes = next.rx_bytes;
          prevTime = now;
          status = next;
          if (next.preset) preset = next.preset;
          if (next.keymap) keymap = next.keymap;
          if (!next.active) {
            frameSeq = 0;
            frameWidth = 0;
            frameHeight = 0;
            streamStalled = false;
            unexpectedDisconnect = true;
            lastErrorPeer = peerId;
            lastStreamError = next.stream_error?.trim() || lastStreamError;
            pushToast("远端桌面会话已断开", "warning");
          }
        })
        .catch(() => {});
    }, 1500);

    return () => {
      stopped = true;
      clearInterval(id);
    };
  });

  // Poll detailed telemetry while telemetry HUD popover is open.
  $effect(() => {
    if (!active || !telemetryOpen) return;
    let alive = true;
    const loadStats = () => {
      void api
        .screenStatus()
        .then((s) => {
          if (alive) screenStats = s;
        })
        .catch(() => {});
    };
    loadStats();
    const id = setInterval(loadStats, 1500);
    return () => {
      alive = false;
      clearInterval(id);
    };
  });

  // Optional Auto-Reconnect on unexpected disconnect.
  $effect(() => {
    if (!autoReconnect || active || busy || userStopped || !unexpectedDisconnect) return;
    if (autoReconnectAttempts >= 3) return;
    const peer = errorBanner?.peerId || lastErrorPeer || selectedPeer;
    if (!peer) return;
    autoReconnectTimer = setTimeout(() => {
      autoReconnectTimer = null;
      autoReconnectAttempts += 1;
      void reconnectSession();
    }, 1500);
    return () => {
      if (autoReconnectTimer !== null) {
        clearTimeout(autoReconnectTimer);
        autoReconnectTimer = null;
      }
    };
  });

  // Detect stalled startup (active session with zero frames for > STREAM_STALL_MS).
  $effect(() => {
    if (!active || pageHidden || hasFirstFrame) {
      streamStalled = false;
      return;
    }
    const timer = setTimeout(() => {
      streamStalled = true;
    }, STREAM_STALL_MS);
    return () => clearTimeout(timer);
  });

  // Dual-path frame pump: WebCodecs H.264 pass-through with transparent RGBA fallback.
  // Keyed strictly on connection identity + decoder path, never on `frameSeq`.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = activeSessionId;
    const gen = sessionGen;
    const hidden = pageHidden;
    const useH264 = preferH264;
    if (!isActive || !peerId || hidden) return;
    void sid;
    void gen;

    const ctrl = new AbortController();
    let cancelled = false;
    const initialSeq = untrack(() => frameSeq);

    if (useH264 && canvasEl) {
      decoderMode = "HW/WebCodecs";
      let latestSeq = 0;
      let wcCount = 0;
      let wcWindowStart = performance.now();

      const player = new WebCodecsH264Player({
        canvas: canvasEl,
        onFrame: (info) => {
          if (cancelled) return;
          frameSeq = Math.max(frameSeq, latestSeq || 1);
          frameWidth = info.width;
          frameHeight = info.height;
          streamStalled = false;
          decoderMode = "HW/WebCodecs";
          wcCount += 1;
          const t = performance.now();
          if (t - wcWindowStart >= 1000) {
            measuredFps = Math.round((wcCount * 1000) / (t - wcWindowStart));
            wcCount = 0;
            wcWindowStart = t;
          }
        },
        onError: () => {
          if (cancelled) return;
          webcodecsFallback = true;
          decoderMode = "RGBA";
        },
      });
      activeWcPlayer = player;

      void runH264FramePump({
        initialGen: 0,
        fetchH264Frame: (afterSeq, timeoutMs, signal) => api.fetchScreenH264Frame(afterSeq, timeoutMs, signal),
        player,
        onPacketSubmitted: (pkt) => {
          latestSeq = pkt.seq || pkt.gen;
        },
        onFallback: () => {
          if (cancelled) return;
          webcodecsFallback = true;
          decoderMode = "RGBA";
        },
        onError: (err) => {
          if (cancelled) return;
          lastErrorPeer = peerId;
          lastStreamError = err instanceof Error ? err.message : String(err);
        },
        isCancelled: () => cancelled,
        signal: ctrl.signal,
      });

      return () => {
        cancelled = true;
        ctrl.abort();
        if (activeWcPlayer === player) activeWcPlayer = null;
        player.dispose();
        clearInputQueueState();
        imageDataCache = null;
        void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
      };
    }

    decoderMode = "RGBA";
    void runScreenFramePump({
      initialSeq,
      fetchFrame: (afterSeq, timeoutMs, signal) => api.fetchScreenFrame(afterSeq, timeoutMs, signal),
      parseFrame: parseBinaryFrame,
      paintFrame: (decoded) => paintFrame(decoded.width, decoded.height, decoded.rgba),
      onPainted: (decoded, fps) => {
        frameSeq = decoded.seq;
        frameWidth = decoded.width;
        frameHeight = decoded.height;
        streamStalled = false;
        if (fps !== null) {
          measuredFps = fps;
        }
      },
      onError: (err) => {
        if (cancelled) return;
        lastErrorPeer = peerId;
        lastStreamError = err instanceof Error ? err.message : String(err);
      },
      isCancelled: () => cancelled,
      signal: ctrl.signal,
    });

    return () => {
      cancelled = true;
      ctrl.abort();
      clearInputQueueState();
      imageDataCache = null;
      void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
    };
  });

  // Cache canvas bounding rect with ResizeObserver to avoid pointermove layout reflows.
  $effect(() => {
    const el = canvasEl;
    void fitToContainer;
    void frameWidth;
    void frameHeight;
    void zoomPct;
    void isFullscreen;
    cachedCanvasBox = null;
    if (!el) return;
    const refreshBox = () => {
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        cachedCanvasBox = { left: r.left, top: r.top, width: r.width, height: r.height };
      } else {
        cachedCanvasBox = null;
      }
    };
    refreshBox();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(refreshBox) : null;
    ro?.observe(el);
    window.addEventListener("resize", refreshBox);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", refreshBox);
      cachedCanvasBox = null;
    };
  });

  // Tauri native file drag-and-drop onto remote desktop while session is active.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    if (!isActive || !peerId) {
      dragOver = false;
      return;
    }
    return listenFileDrops(
      (paths) => void sendDroppedPaths(paths, peerId),
      (over) => (dragOver = over),
    );
  });

  // Fullscreen auto-hiding HUD timer.
  $effect(() => {
    if (!isFullscreen) {
      clearFsHudTimer();
      fsHudVisible = true;
      return;
    }
    scheduleFsHudHide();
    return () => clearFsHudTimer();
  });

  // Track browser / Tauri fullscreen changes cleanly + release stuck keys on hide/blur.
  $effect(() => {
    if (typeof document === "undefined") return;
    const onFs = () => {
      isFullscreen = Boolean(document.fullscreenElement);
    };
    const onVis = () => {
      pageHidden = document.hidden;
      if (document.hidden && active) {
        sendImmediate([{ kind: "release_all" }]);
      }
    };
    const onWindowBlur = () => {
      spaceHeld = false;
      panState = null;
      wheelAcc.reset();
      if (active) {
        sendImmediate([{ kind: "release_all" }]);
      }
    };
    document.addEventListener("fullscreenchange", onFs);
    document.addEventListener("visibilitychange", onVis);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      document.removeEventListener("fullscreenchange", onFs);
      document.removeEventListener("visibilitychange", onVis);
      window.removeEventListener("blur", onWindowBlur);
    };
  });

  async function refreshDisplays(isStale?: () => boolean) {
    try {
      const res = await api.screenDisplays();
      if (isStale?.()) return;
      displays = Array.isArray(res.displays) ? res.displays : [];
      activeDisplayId = res.active_display_id ?? 0;
    } catch {
      if (!isStale?.()) {
        displays = [];
      }
    }
  }

  function paintFrame(width: number, height: number, rgba: Uint8ClampedArray<ArrayBuffer>): boolean {
    const el = canvasEl;
    if (!el) return false;
    if (el.width !== width || el.height !== height) {
      el.width = width;
      el.height = height;
      imageDataCache = null;
    }
    const ctx = el.getContext("2d", { alpha: false });
    if (!ctx) return false;
    if (!imageDataCache || imageDataCache.w !== width || imageDataCache.h !== height) {
      imageDataCache = { w: width, h: height, img: ctx.createImageData(width, height) };
    }
    imageDataCache.img.data.set(rgba);
    ctx.putImageData(imageDataCache.img, 0, 0);
    return true;
  }

  function cancelPendingMove() {
    if (moveRafId !== null) {
      cancelAnimationFrame(moveRafId);
      moveRafId = null;
    }
    pendingMove = null;
  }

  function clearInputQueueState() {
    cancelPendingMove();
    wheelAcc.reset();
    if (inputRetryTimer !== null) {
      clearTimeout(inputRetryTimer);
      inputRetryTimer = null;
    }
    inputRetryCount = 0;
    queuedEvents = [];
  }

  async function flushInputQueue() {
    if (inputInFlight || queuedEvents.length === 0) return;
    if (inputRetryTimer !== null) {
      clearTimeout(inputRetryTimer);
      inputRetryTimer = null;
    }
    inputInFlight = true;
    let batch: RemoteInputItem[] = [];
    try {
      while (queuedEvents.length > 0 && active) {
        batch = queuedEvents.splice(0, 32);
        await api.sendRemoteInput({ events: batch });
        batch = [];
        inputRetryCount = 0;
      }
    } catch {
      const keep = batch.filter((e) => e.kind !== "move");
      if (keep.length > 0) {
        queuedEvents.unshift(...keep);
      }
      if (
        active &&
        queuedEvents.some((e) => e.kind !== "move") &&
        inputRetryCount < INPUT_RETRY_DELAYS_MS.length
      ) {
        const delay = INPUT_RETRY_DELAYS_MS[inputRetryCount];
        inputRetryCount += 1;
        inputRetryTimer = setTimeout(() => {
          inputRetryTimer = null;
          void flushInputQueue();
        }, delay);
      } else {
        inputRetryCount = 0;
      }
    } finally {
      inputInFlight = false;
    }
  }

  function sendImmediate(events: RemoteInputItem[]) {
    if (!active || events.length === 0) return;
    if (events.some((e) => e.kind === "release_all")) {
      cancelPendingMove();
      if (inputRetryTimer !== null) {
        clearTimeout(inputRetryTimer);
        inputRetryTimer = null;
      }
      inputRetryCount = 0;
    }
    enqueueRemoteInput(queuedEvents, events);
    void flushInputQueue();
  }

  function scheduleMove(x: number, y: number) {
    pendingMove = { x, y };
    if (moveRafId !== null) return;
    moveRafId = requestAnimationFrame(() => {
      moveRafId = null;
      if (!pendingMove || !active || viewOnly) return;
      const pt = pendingMove;
      pendingMove = null;
      sendImmediate([{ kind: "move", x: pt.x, y: pt.y }]);
    });
  }

  function buttonMaskOf(btn: number): number | null {
    if (btn === 0) return 1;
    if (btn === 2) return 2;
    if (btn === 1) return 4;
    if (btn === 3) return 8;
    if (btn === 4) return 16;
    return null;
  }

  function canvasContentRect(forceRefresh = false) {
    if (!canvasEl) return null;
    if (forceRefresh || !cachedCanvasBox || cachedCanvasBox.width <= 0 || cachedCanvasBox.height <= 0) {
      const r = canvasEl.getBoundingClientRect();
      cachedCanvasBox = r.width > 0 && r.height > 0 ? { left: r.left, top: r.top, width: r.width, height: r.height } : r;
    }
    if (fitToContainer && frameWidth > 0 && frameHeight > 0) {
      return computeContainRect(cachedCanvasBox, frameWidth, frameHeight);
    }
    return cachedCanvasBox;
  }

  function onPointerMove(e: PointerEvent) {
    if (isFullscreen) {
      if (e.clientY <= 72) showFsHud();
    }
    if (panState && panState.pointerId === e.pointerId && stageEl) {
      panDidDrag = true;
      stageEl.scrollLeft = panState.scrollLeft - (e.clientX - panState.startX);
      stageEl.scrollTop = panState.scrollTop - (e.clientY - panState.startY);
      return;
    }
    if (!active || viewOnly || !canvasEl) return;
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (pt) scheduleMove(pt.x, pt.y);
  }

  function onPointerDown(e: PointerEvent) {
    if (!active || !canvasEl) return;
    canvasEl.focus();
    if (spaceHeld && canPanZoomed && e.button === 0 && stageEl) {
      e.preventDefault();
      panDidDrag = false;
      panState = {
        pointerId: e.pointerId,
        startX: e.clientX,
        startY: e.clientY,
        scrollLeft: stageEl.scrollLeft,
        scrollTop: stageEl.scrollTop,
      };
      try {
        canvasEl.setPointerCapture(e.pointerId);
      } catch {
        // ignore
      }
      return;
    }
    if (viewOnly) return;
    cancelPendingMove();
    try {
      canvasEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore synthetic events without active pointer capture
    }
    const rect = canvasContentRect(true);
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (!pt) return;
    const mask = buttonMaskOf(e.button);
    const batch: RemoteInputItem[] = [{ kind: "move", x: pt.x, y: pt.y }];
    if (mask !== null) {
      e.preventDefault();
      batch.push({ kind: "button", mask, down: true });
    }
    sendImmediate(batch);
  }

  function onPointerUp(e: PointerEvent) {
    if (panState && panState.pointerId === e.pointerId) {
      panState = null;
      try {
        if (canvasEl?.hasPointerCapture(e.pointerId)) {
          canvasEl.releasePointerCapture(e.pointerId);
        }
      } catch {
        // ignore
      }
      return;
    }
    if (!active || viewOnly || !canvasEl) return;
    cancelPendingMove();
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }
    const mask = buttonMaskOf(e.button);
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    const batch: RemoteInputItem[] = [];
    if (pt) batch.push({ kind: "move", x: pt.x, y: pt.y });
    if (mask !== null) {
      e.preventDefault();
      batch.push({ kind: "button", mask, down: false });
    }
    sendImmediate(batch);
  }

  function onPointerCancel(e: PointerEvent) {
    if (panState && panState.pointerId === e.pointerId) {
      panState = null;
    }
    if (!canvasEl) return;
    cancelPendingMove();
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }
    if (active && !viewOnly) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function onWheel(e: WheelEvent) {
    if (!active || viewOnly) return;
    e.preventDefault();
    const delta = wheelAcc.push(e.deltaX, e.deltaY, e.deltaMode);
    if (delta) {
      sendImmediate([{ kind: "wheel", dx: delta.dx, dy: delta.dy }]);
    }
  }

  function onKeyEvent(e: KeyboardEvent, down: boolean) {
    if (isFullscreen && down && e.shiftKey && e.code === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      void exitFullscreen();
      return;
    }
    if (!active || viewOnly || !keyboardEnabled) return;

    if (canPanZoomed && e.code === "Space" && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      e.stopPropagation();
      if (down) {
        if (!e.repeat) {
          spaceHeld = true;
          panDidDrag = false;
        }
      } else {
        spaceHeld = false;
        if (!panDidDrag) {
          const mods = domEventMods(e);
          sendImmediate([
            { kind: "key", code: 0x20, down: true, mods },
            { kind: "key", code: 0x20, down: false, mods },
          ]);
        }
      }
      return;
    }

    if (e.isComposing || e.keyCode === 229 || e.key === "Process") {
      if (down && imeInputEl && document.activeElement !== imeInputEl) {
        imeInputEl.focus();
      }
      return;
    }

    if (down && e.repeat && isModifierDomCode(e.code)) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }

    const vk = domCodeToWinVk(e.code);
    if (vk === null) return;
    e.preventDefault();
    e.stopPropagation();
    sendImmediate([{ kind: "key", code: vk, down, mods: domEventMods(e) }]);
  }

  function onImeCompositionEnd(e: CompositionEvent) {
    const text = e.data || imeInputEl?.value || "";
    if (imeInputEl) imeInputEl.value = "";
    if (text && active && keyboardEnabled && !viewOnly) {
      sendImmediate([{ kind: "text", text }]);
    }
    canvasEl?.focus();
  }

  function onCanvasFocusOut(e: FocusEvent) {
    const next = e.relatedTarget as Node | null;
    if (next && (next === canvasEl || next === imeInputEl)) return;
    canvasFocused = false;
    spaceHeld = false;
    panState = null;
    wheelAcc.reset();
    if (active && !viewOnly) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function toggleViewOnly(next: boolean) {
    viewOnly = next;
    if (next && active) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function sendShortcut(sc: RemoteShortcut) {
    shortcutsOpen = false;
    if (!active || viewOnly) return;
    sendImmediate(sc.events());
    canvasEl?.focus();
  }

  function submitTextDraft() {
    const text = textDraft;
    if (!text || !active || viewOnly) return;
    sendImmediate([{ kind: "text", text }]);
    textDraft = "";
    textInputOpen = false;
    pushToast("已发送文本到远端", "success");
    canvasEl?.focus();
  }

  async function syncClipboard() {
    if (!active || !activePeerId) return;
    await withToast(() => api.syncClip({ peer: activePeerId }), "剪贴板同步请求已发送");
  }

  async function requestKeyframe() {
    if (!active) return;
    const ok = await withToast(async () => {
      await api.screenKeyframe();
      activeWcPlayer?.reset();
    }, "已请求刷新关键帧");
    if (ok) canvasEl?.focus();
  }

  function triggerDownloadUrl(url: string, filename: string) {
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

  async function takeSnapshot() {
    if (!active) return;
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    try {
      const snap = await api.screenSnapshot("png");
      if (snap?.data_base64) {
        const isBmp = snap.format?.toLowerCase().includes("bmp");
        const ext = isBmp ? "bmp" : "png";
        const mime = isBmp ? "image/bmp" : "image/png";
        const blob = base64ToBlob(snap.data_base64, mime);
        const url = URL.createObjectURL(blob);
        try {
          triggerDownloadUrl(url, `tetherly-${activePeerId || "remote"}-${stamp}.${ext}`);
        } finally {
          setTimeout(() => URL.revokeObjectURL(url), 1000);
        }
        pushToast(`已保存截图 (${ext.toUpperCase()})`, "success");
        return;
      }
    } catch {
      // Fall back to direct canvas capture when daemon snapshot fails.
    }
    if (canvasEl && frameWidth > 0) {
      try {
        const dataUrl = canvasEl.toDataURL("image/png");
        triggerDownloadUrl(dataUrl, `tetherly-${activePeerId || "remote"}-${stamp}.png`);
        pushToast("已保存画布截图 (PNG)", "success");
        return;
      } catch {
        // ignore canvas export error
      }
    }
    pushToast("当前暂无可导出的画面帧", "warning");
  }

  async function switchDisplay(displayId: number) {
    if (!active || displayId === activeDisplayId) return;
    await withToast(async () => {
      const res = await api.screenSwitchDisplay(displayId);
      displays = Array.isArray(res.displays) ? res.displays : displays;
      activeDisplayId = res.active_display_id ?? displayId;
      activeWcPlayer?.reset();
    }, "已切换远端显示器");
  }

  async function openQualityTune() {
    tuneOpen = !tuneOpen;
    if (!tuneOpen || !active) return;
    try {
      const s = await api.screenStatus();
      screenStats = s;
      if (s.fps_target > 0) tuneFps = s.fps_target;
      if (s.scale_pct > 0) tuneScale = s.scale_pct;
      if (s.bitrate_bps > 0) tuneBitrateKbps = Math.max(200, Math.round(s.bitrate_bps / 1000));
      if (s.profile === "text" || s.profile === "motion") tuneProfile = s.profile;
    } catch {
      // keep existing sliders
    }
  }

  async function applyQualityTune() {
    if (!active) {
      tuneOpen = false;
      return;
    }
    await withToast(async () => {
      status = await api.patchRemotePreset({
        preset,
        fps: tuneFps,
        scale_pct: tuneScale,
        bitrate_kbps: tuneBitrateKbps,
        profile: tuneProfile,
      });
      tuneOpen = false;
    }, "已应用画质微调");
  }

  async function onKeymapChange(nextKeymap: string) {
    keymap = nextKeymap;
    if (!active) return;
    await withToast(async () => {
      status = await api.patchRemotePreset({ keymap: nextKeymap });
      if (status?.keymap) keymap = status.keymap;
    }, "键位映射已更新");
  }

  function encodeBase64(buf: ArrayBuffer): string {
    const arr = new Uint8Array(buf);
    let bin = "";
    for (let i = 0; i < arr.length; i += 8192) {
      bin += String.fromCharCode(...arr.subarray(i, i + 8192));
    }
    return btoa(bin);
  }

  async function sendDroppedPaths(paths: string[], peerId: string) {
    if (paths.length === 0 || sendingDropFiles) return;
    sendingDropFiles = true;
    try {
      const tauriBridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
      if (tauriBridge?.core?.invoke) {
        const staged = await tauriBridge.core.invoke<Array<{ name: string; staged_rel: string; size: number }>>(
          "stage_send_files",
          { paths },
        );
        for (const item of staged) {
          await api.sendClientFile({
            peer: peerId,
            name: item.name,
            staged_rel: item.staged_rel,
          });
        }
        pushToast(`已向 ${activeDeviceName} 发送 ${staged.length} 个文件`, "success");
        return;
      }
      for (const path of paths) {
        await api.sendFile({ peer: peerId, path });
      }
      pushToast(`已向 ${activeDeviceName} 发送 ${paths.length} 个文件`, "success");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      sendingDropFiles = false;
    }
  }

  async function onStageDrop(e: DragEvent) {
    e.preventDefault();
    htmlDragDepth = 0;
    dragOver = false;
    if (!active || !activePeerId || sendingDropFiles) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    sendingDropFiles = true;
    try {
      for (const file of files) {
        const buf = await file.arrayBuffer();
        await api.sendClientFile({
          peer: activePeerId,
          name: file.name,
          data_base64: encodeBase64(buf),
        });
      }
      pushToast(`已向 ${activeDeviceName} 发送 ${files.length} 个文件`, "success");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      sendingDropFiles = false;
    }
  }

  function clearFsHudTimer() {
    if (fsHudHideTimer !== null) {
      clearTimeout(fsHudHideTimer);
      fsHudHideTimer = null;
    }
  }

  function scheduleFsHudHide() {
    clearFsHudTimer();
    if (!isFullscreen) return;
    fsHudHideTimer = setTimeout(() => {
      fsHudHideTimer = null;
      if (!fsHudHover && !shortcutsOpen) {
        fsHudVisible = false;
      }
    }, 3000);
  }

  function showFsHud() {
    fsHudVisible = true;
    scheduleFsHudHide();
  }

  async function setNativeFullscreen(next: boolean) {
    const apiTransport = transport ?? (api as unknown as { t?: Transport }).t;
    if (apiTransport?.setFullscreen) {
      await apiTransport.setFullscreen(next);
      return;
    }
    const bridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
    if (bridge?.core?.invoke) {
      await bridge.core.invoke<void>("set_fullscreen", { fullscreen: next });
    }
  }

  async function enterFullscreen() {
    let entered = false;
    try {
      await setNativeFullscreen(true);
      entered = true;
    } catch {
      // ignore native fullscreen failure
    }
    if (shellEl && typeof document !== "undefined" && !document.fullscreenElement) {
      try {
        await shellEl.requestFullscreen?.();
        entered = true;
      } catch {
        // ignore fullscreen rejection in headless WebViews
      }
    }
    if (entered) {
      isFullscreen = true;
      showFsHud();
    }
  }

  async function exitFullscreen() {
    try {
      await setNativeFullscreen(false);
    } catch {
      // ignore
    }
    if (typeof document !== "undefined" && document.fullscreenElement) {
      try {
        await document.exitFullscreen?.();
      } catch {
        // ignore
      }
    }
    isFullscreen = false;
    clearFsHudTimer();
  }

  async function toggleFullscreen() {
    if (isFullscreen || (typeof document !== "undefined" && Boolean(document.fullscreenElement))) {
      await exitFullscreen();
    } else {
      await enterFullscreen();
    }
  }

  async function doStartSession(peer: string) {
    busy = true;
    userStopped = false;
    sessionEpoch += 1;
    clearInputQueueState();
    webcodecsFallback = false;
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    streamStalled = false;
    unexpectedDisconnect = false;
    lastStreamError = null;
    try {
      const next = await api.startRemoteSession({ peer, preset, embedded_viewer: true });
      sessionEpoch += 1;
      status = next;
      if (next.preset) preset = next.preset;
      if (next.keymap) keymap = next.keymap;
      if (next.active) {
        autoReconnectAttempts = 0;
        sessionGen += 1;
        pushToast(`已连接到 ${activeDeviceName}`, "success");
        queueMicrotask(() => canvasEl?.focus());
      } else if (next.stream_error?.trim()) {
        lastErrorPeer = peer;
        lastStreamError = next.stream_error.trim();
      }
    } catch (err) {
      status = null;
      lastErrorPeer = peer;
      lastStreamError = err instanceof Error ? err.message : String(err);
      pushToast(lastStreamError, "error", 6000);
    } finally {
      busy = false;
    }
  }

  async function startSession(peerOverride?: string) {
    const peer = peerOverride || selectedPeer;
    if (!peer || busy) return;
    await doStartSession(peer);
  }

  async function reconnectSession() {
    const peer = errorBanner?.peerId || status?.peer_id || lastErrorPeer || selectedPeer;
    if (!peer || busy) return;
    busy = true;
    sessionEpoch += 1;
    if (active) {
      try {
        await api.stopRemoteSession({ reason: "user reconnect" });
      } catch {
        // best-effort teardown before re-establishing the stream
      }
    }
    status = null;
    await doStartSession(peer);
  }

  async function stopSession() {
    if (busy) return;
    busy = true;
    userStopped = true;
    autoReconnectAttempts = 0;
    if (autoReconnectTimer !== null) {
      clearTimeout(autoReconnectTimer);
      autoReconnectTimer = null;
    }
    sessionEpoch += 1;
    sessionGen += 1;
    clearInputQueueState();
    unexpectedDisconnect = false;
    streamStalled = false;
    lastStreamError = null;
    try {
      const next = await api.stopRemoteSession({ reason: "user disconnected" });
      sessionEpoch += 1;
      status = next;
      frameSeq = 0;
      frameWidth = 0;
      frameHeight = 0;
      displays = [];
      pushToast("已断开远程桌面", "info");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      busy = false;
    }
  }

  async function onPresetChange(nextPreset: string) {
    preset = nextPreset;
    if (nextPreset !== "lossless") {
      webcodecsFallback = false;
    }
    if (!active) return;
    await withToast(async () => {
      status = await api.patchRemotePreset({ preset: nextPreset });
    }, "画质预设已切换");
  }

  function formatMs(us?: number | null): string {
    if (us === undefined || us === null) return "—";
    return `${(us / 1000).toFixed(1)} ms`;
  }
</script>

{#snippet displaySwitcher(compact = false)}
  {#if active && displays.length > 0}
    <div class="inline-flex flex-wrap items-center gap-1" data-testid="display-switcher">
      {#each displays as d, idx (d.display_id)}
        {@const selected = d.display_id === activeDisplayId}
        <button
          type="button"
          class="btn btn-sm {selected
            ? 'btn-primary'
            : compact
              ? 'bg-white/10 text-white hover:bg-white/20'
              : ''}"
          aria-pressed={selected}
          title={d.title || `显示器 ${idx + 1}`}
          onclick={() => void switchDisplay(d.display_id)}
        >
          <Icon name="monitor" size={11} />
          <span>显示器 {idx + 1} · {d.width}×{d.height}</span>
        </button>
      {/each}
    </div>
  {/if}
{/snippet}

{#snippet shortcutsDropdown(direction: "up" | "down" = "down", dark = false)}
  <div class="relative">
    <button
      type="button"
      class="btn btn-sm {dark ? 'bg-white/10 text-white hover:bg-white/20' : ''}"
      aria-expanded={shortcutsOpen}
      onclick={() => {
        shortcutsOpen = !shortcutsOpen;
        tuneOpen = false;
        textInputOpen = false;
        telemetryOpen = false;
      }}
    >
      <Icon name="keyboard" size={12} />
      <span>组合键</span>
      <Icon name="chevron-down" size={11} />
    </button>
    {#if shortcutsOpen}
      <div
        class="menu absolute right-0 z-40 w-52 {direction === 'down' ? 'top-full mt-1' : 'bottom-full mb-1'}"
        role="menu"
        data-testid="remote-shortcuts-menu"
      >
        {#each REMOTE_SHORTCUTS as sc (sc.id)}
          <button
            type="button"
            role="menuitem"
            class="menu-item justify-between"
            title={sc.hint}
            onclick={() => sendShortcut(sc)}
          >
            <span class="font-medium">{sc.label}</span>
            <span class="text-[10.5px] text-[var(--muted)]">{sc.hint}</span>
          </button>
        {/each}
      </div>
    {/if}
  </div>
{/snippet}

<PageHeader subtitle="在主窗口内实时观看远端桌面并直接进行鼠标、滚轮与键盘控制；不会锁死本机指针。">
  {#if active}
    <button type="button" class="btn btn-sm btn-danger" disabled={busy} onclick={() => void stopSession()}>
      <Icon name="square" size={12} />断开控制
    </button>
  {:else}
    <button
      type="button"
      class="btn btn-sm btn-primary"
      disabled={busy || !selectedPeer}
      onclick={() => void startSession()}
    >
      <Icon name="play" size={12} />开始远程桌面
    </button>
  {/if}
</PageHeader>

<div
  bind:this={shellEl}
  data-remote-shell="1"
  class={isFullscreen
    ? "fixed inset-0 z-50 flex h-screen w-screen flex-col bg-[#0b0e14]"
    : "flex min-h-0 flex-1 flex-col gap-2.5"}
>
  {#if !isFullscreen}
    <section class="panel flex flex-col gap-2.5">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <select
            class="input min-w-[180px]"
            aria-label="选择远端主机"
            disabled={active || busy || onlineTrusted.length === 0}
            bind:value={selectedPeer}
          >
            {#if onlineTrusted.length === 0}
              <option value="">暂无在线可信设备</option>
            {:else}
              {#each onlineTrusted as d (d.id)}
                <option value={d.id}>{d.alias || d.name} ({d.platform ?? "?"})</option>
              {/each}
            {/if}
          </select>

          <SegmentedControl
            size="sm"
            value={preset}
            ariaLabel="流畅度与画质预设"
            options={PRESETS}
            disabled={busy}
            onchange={(v) => void onPresetChange(v)}
          />

          <div class="relative">
            <button
              type="button"
              class="btn btn-sm"
              aria-expanded={tuneOpen}
              onclick={() => void openQualityTune()}
            >
              <Icon name="sliders" size={12} />画质微调
            </button>
            {#if tuneOpen}
              <div
                class="menu absolute left-0 top-full z-40 mt-1 w-72 p-3"
                role="dialog"
                aria-label="画质微调"
                data-testid="quality-tune-popover"
              >
                <div class="flex flex-col gap-2.5 text-xs">
                  <div class="flex items-center justify-between gap-2">
                    <span class="text-[var(--fg-2)]">帧率上限 (FPS)</span>
                    <span class="mono font-medium">{tuneFps} fps</span>
                  </div>
                  <input type="range" min="5" max="60" step="1" bind:value={tuneFps} aria-label="帧率上限" />

                  <div class="flex items-center justify-between gap-2">
                    <span class="text-[var(--fg-2)]">传输缩放</span>
                    <span class="mono font-medium">{tuneScale}%</span>
                  </div>
                  <input type="range" min="25" max="100" step="5" bind:value={tuneScale} aria-label="传输缩放" />

                  <div class="flex items-center justify-between gap-2">
                    <span class="text-[var(--fg-2)]">目标码率</span>
                    <span class="mono font-medium">{tuneBitrateKbps} kbps</span>
                  </div>
                  <input
                    type="range"
                    min="200"
                    max="20000"
                    step="100"
                    bind:value={tuneBitrateKbps}
                    aria-label="目标码率"
                  />

                  <div class="flex items-center justify-between gap-2">
                    <span class="text-[var(--fg-2)]">编码偏好</span>
                    <SegmentedControl
                      size="sm"
                      value={tuneProfile}
                      ariaLabel="编码偏好"
                      options={PROFILE_OPTIONS}
                      onchange={(v) => (tuneProfile = v)}
                    />
                  </div>

                  <div class="flex justify-end gap-1.5 border-t border-[var(--line-2)] pt-2">
                    <button type="button" class="btn btn-sm btn-ghost" onclick={() => (tuneOpen = false)}>取消</button>
                    <button
                      type="button"
                      class="btn btn-sm btn-primary"
                      disabled={!active}
                      onclick={() => void applyQualityTune()}
                    >
                      应用微调
                    </button>
                  </div>
                </div>
              </div>
            {/if}
          </div>

          {@render displaySwitcher(false)}
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <label class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--fg-2)]">
            <Switch checked={keyboardEnabled} label="转发键盘输入" onchange={(v) => (keyboardEnabled = v)} />
            <span>键盘转发</span>
          </label>

          <label class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--fg-2)]">
            <Switch checked={viewOnly} label="仅观看" onchange={toggleViewOnly} />
            <span>仅观看</span>
          </label>

          <label class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--fg-2)]">
            <Switch checked={hideLocalCursor} label="隐藏本机光标" onchange={(v) => (hideLocalCursor = v)} />
            <span>隐藏光标</span>
          </label>

          <label class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--fg-2)]">
            <Switch checked={autoReconnect} label="自动重连" onchange={(v) => (autoReconnect = v)} />
            <span>自动重连</span>
          </label>

          <select
            class="input"
            aria-label="键位映射"
            value={keymap}
            onchange={(e) => void onKeymapChange((e.currentTarget as HTMLSelectElement).value)}
          >
            {#each KEYMAP_OPTIONS as opt (opt.value)}
              <option value={opt.value}>{opt.label}</option>
            {/each}
          </select>

          <ZoomControlBar
            bind:value={zoomPct}
            min={50}
            max={200}
            step={25}
            presets={[50, 75, 100, 125, 150, 200]}
            fitActive={fitToContainer}
            menuDirection="down"
            onchange={() => (fitToContainer = false)}
            onfit={() => {
              fitToContainer = true;
              zoomPct = 100;
            }}
          />

          {#if active}
            {@render shortcutsDropdown("down", false)}

            <div class="relative">
              <button
                type="button"
                class="btn btn-sm"
                aria-expanded={textInputOpen}
                onclick={() => {
                  textInputOpen = !textInputOpen;
                  shortcutsOpen = false;
                  tuneOpen = false;
                }}
              >
                <Icon name="edit" size={12} />键入文本
              </button>
              {#if textInputOpen}
                <div
                  class="menu absolute right-0 top-full z-40 mt-1 w-72 p-2.5"
                  role="dialog"
                  aria-label="发送文本到远端"
                  data-testid="remote-text-popover"
                >
                  <div class="flex flex-col gap-2">
                    <textarea
                      rows="2"
                      class="input h-auto w-full resize-none py-1.5"
                      placeholder="输入中文、Emoji 或任意 Unicode 文本…"
                      bind:value={textDraft}
                      onkeydown={(e) => {
                        if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
                          e.preventDefault();
                          submitTextDraft();
                        }
                      }}
                    ></textarea>
                    <div class="flex justify-end gap-1.5">
                      <button type="button" class="btn btn-sm btn-ghost" onclick={() => (textInputOpen = false)}>
                        关闭
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled={!textDraft || viewOnly}
                        onclick={submitTextDraft}
                      >
                        发送文本
                      </button>
                    </div>
                  </div>
                </div>
              {/if}
            </div>

            <button type="button" class="btn btn-sm" onclick={() => void syncClipboard()}>
              <Icon name="clipboard" size={12} />同步剪贴板
            </button>

            <button type="button" class="btn btn-sm" onclick={() => void takeSnapshot()}>
              <Icon name="image" size={12} />截图 (PNG)
            </button>

            <button type="button" class="btn btn-sm" onclick={() => void requestKeyframe()}>
              <Icon name="refresh" size={12} />刷新画面
            </button>

            <button
              type="button"
              class="btn btn-sm"
              title="向远端发送全键抬起事件，防止组合键粘滞"
              onclick={() => sendImmediate([{ kind: "release_all" }])}
            >
              <Icon name="keyboard" size={12} />释放全部按键
            </button>
          {/if}

          <button type="button" class="btn btn-sm" onclick={() => void toggleFullscreen()}>
            <Icon name="maximize" size={12} />{isFullscreen ? "退出全屏" : "全屏"}
          </button>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-3 border-t border-[var(--line-2)] pt-2 text-[11.5px] text-[var(--muted)]">
        <StatusIndicator status={sessionIndicator.tone} label={sessionIndicator.label} pingMs={status?.rtt_ms ?? null} />
        {#if active}
          <span class="badge badge-accent" data-testid="decoder-badge">{decoderMode}</span>
        {/if}
        {#if status?.codec}
          <span class="badge uppercase">{status.codec}</span>
        {/if}
        {#if frameWidth > 0 && frameHeight > 0}
          <span class="mono">传输 {frameWidth}×{frameHeight}</span>
        {/if}
        {#if status?.screen_width && status?.screen_height}
          <span class="mono">桌面 {status.screen_width}×{status.screen_height}</span>
        {/if}
        {#if active}
          <span class="mono">{measuredFps} FPS</span>
          <span class="mono">{measuredKbps} KB/s</span>

          <div class="relative">
            <button
              type="button"
              class="btn btn-sm btn-ghost h-5 px-1.5 text-[11px]"
              aria-expanded={telemetryOpen}
              onclick={() => {
                telemetryOpen = !telemetryOpen;
                tuneOpen = false;
                shortcutsOpen = false;
                textInputOpen = false;
              }}
            >
              <Icon name="activity" size={11} />遥测详情
            </button>
            {#if telemetryOpen}
              <div
                class="menu absolute left-0 top-full z-40 mt-1 w-80 p-3 text-[11.5px]"
                role="dialog"
                aria-label="画面传输遥测详情"
                data-testid="telemetry-hud-popover"
              >
                <div class="grid grid-cols-2 gap-x-3 gap-y-1.5">
                  <span class="text-[var(--muted)]">解码通路</span>
                  <span class="mono text-right font-medium text-[var(--fg)]">{decoderMode}</span>

                  <span class="text-[var(--muted)]">网络健康度</span>
                  <span class="text-right font-medium text-[var(--fg)]">
                    {screenStats?.network_health ?? "—"}
                    {screenStats?.is_congested ? " (拥塞)" : ""}
                  </span>

                  <span class="text-[var(--muted)]">RTT (最新 / P95)</span>
                  <span class="mono text-right text-[var(--fg)]">
                    {formatMs(screenStats?.rtt_latest_us)} / {formatMs(screenStats?.rtt_p95_us)}
                  </span>

                  <span class="text-[var(--muted)]">端到端延迟 / P95</span>
                  <span class="mono text-right text-[var(--fg)]">
                    {formatMs(screenStats?.latency_total_e2e_us)} / {formatMs(screenStats?.latency_p95_e2e_us)}
                  </span>

                  <span class="text-[var(--muted)]">延迟瓶颈</span>
                  <span class="mono text-right text-[var(--fg)]">{screenStats?.latency_bottleneck ?? "—"}</span>

                  <span class="text-[var(--muted)]">丢帧 / 序列缺口</span>
                  <span class="mono text-right text-[var(--fg)]">
                    {screenStats?.dropped ?? 0} / {screenStats?.gaps ?? 0}
                  </span>

                  <span class="text-[var(--muted)]">目标码率 / 帧率</span>
                  <span class="mono text-right text-[var(--fg)]">
                    {screenStats ? `${Math.round(screenStats.bitrate_bps / 1000)} kbps · ${screenStats.fps_target}fps` : "—"}
                  </span>

                  <span class="text-[var(--muted)]">缩放 / 偏好</span>
                  <span class="mono text-right text-[var(--fg)]">
                    {screenStats ? `${screenStats.scale_pct}% · ${screenStats.profile}` : "—"}
                  </span>
                </div>
              </div>
            {/if}
          </div>

          <span class="ml-auto flex items-center gap-1 text-[11px]">
            <Icon name="cursor" size={12} />
            {#if viewOnly}
              仅观看模式（输入已锁定）
            {:else if canPanZoomed}
              按住空格拖拽可平移画布 · {canvasFocused ? "画布已聚焦" : "点击画面发送输入"}
            {:else}
              {canvasFocused ? "画布已聚焦（按键直通远端）" : "点击画面即可发送键盘输入"}
            {/if}
          </span>
        {/if}
      </div>
    </section>
  {:else}
    <!-- Fullscreen auto-hiding Top Floating Control Pill -->
    <div
      class="fixed inset-x-0 top-0 z-50 flex justify-center pt-2 pointer-events-none"
      data-testid="fullscreen-hud-wrapper"
    >
      {#if fsHudVisible}
        <div
          role="toolbar"
          aria-label="全屏控制栏"
          tabindex="-1"
          data-testid="fullscreen-hud"
          class="pointer-events-auto flex flex-wrap items-center gap-2 rounded-full border border-white/15 bg-[#151821]/90 px-3.5 py-1.5 text-xs text-white shadow-2xl backdrop-blur-md"
          onmouseenter={() => {
            fsHudHover = true;
            clearFsHudTimer();
          }}
          onmouseleave={() => {
            fsHudHover = false;
            scheduleFsHudHide();
          }}
        >
          <span class="font-semibold">{activeDeviceName}</span>
          <span class="mono text-[11px] text-white/75">{measuredFps} FPS</span>
          {#if status?.rtt_ms !== undefined && status?.rtt_ms !== null}
            <span class="mono text-[11px] text-white/75">{status.rtt_ms}ms</span>
          {/if}
          <span class="rounded-full bg-white/10 px-2 py-0.5 text-[10.5px] font-medium">{decoderMode}</span>

          {@render displaySwitcher(true)}
          {@render shortcutsDropdown("down", true)}

          <label class="inline-flex items-center gap-1 text-[11px] text-white/85">
            <Switch checked={viewOnly} label="仅观看" onchange={toggleViewOnly} />
            <span>仅观看</span>
          </label>

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            onclick={() => void syncClipboard()}
          >
            <Icon name="clipboard" size={11} />同步剪贴板
          </button>

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            onclick={() => sendImmediate([{ kind: "release_all" }])}
          >
            <Icon name="keyboard" size={11} />释放全部按键
          </button>

          <button
            type="button"
            class="btn btn-sm bg-rose-500/85 text-white hover:bg-rose-500"
            onclick={() => void exitFullscreen()}
          >
            <Icon name="x" size={11} />退出全屏 (Shift+Esc)
          </button>
        </div>
      {:else}
        <button
          type="button"
          class="pointer-events-auto h-1.5 w-20 rounded-full bg-white/30 transition-all hover:h-2.5 hover:bg-white/60 border-0 cursor-pointer"
          aria-label="显示全屏控制栏"
          onmouseenter={showFsHud}
          onclick={showFsHud}
        ></button>
      {/if}
    </div>
  {/if}

  <div
    bind:this={stageEl}
    data-remote-stage="1"
    role="region"
    aria-label="远程桌面画面区域"
    class="panel relative flex w-full flex-1 flex-col overflow-auto bg-[#0b0e14] p-2 {isFullscreen
      ? 'h-full min-h-full rounded-none border-0'
      : 'min-h-[440px] h-[clamp(440px,calc(100vh-220px),100vh)]'}"
    ondragenter={(e) => {
      if (!active) return;
      e.preventDefault();
      htmlDragDepth += 1;
      dragOver = true;
    }}
    ondragover={(e) => {
      if (!active) return;
      e.preventDefault();
      dragOver = true;
    }}
    ondragleave={() => {
      if (!active) return;
      htmlDragDepth = Math.max(0, htmlDragDepth - 1);
      if (htmlDragDepth === 0) dragOver = false;
    }}
    ondrop={(e) => void onStageDrop(e)}
  >
    {#if errorBanner}
      <div
        data-testid="remote-error-banner"
        class="{active ? 'absolute inset-x-3 top-3 z-20' : 'mx-auto mb-3 w-full max-w-[680px] z-20'} shadow-lg"
      >
        <AlertBanner
          tone="danger"
          title={errorBanner.title}
          description={errorBanner.detail}
          actionText={errorBanner.peerId ? "重新连接" : ""}
          onaction={() => void reconnectSession()}
        />
      </div>
    {/if}

    {#if !active}
      <div class="m-auto flex w-full flex-col items-center">
        <EmptyState
          icon="desktop"
          title={onlineTrusted.length > 0 ? "准备就绪，选择设备即可开启远程桌面" : "暂无在线的可信设备"}
          description={onlineTrusted.length > 0
            ? "支持 WebCodecs H.264 硬件直通与无损模式，可随时无感切换清晰度或缩放比例。"
            : "请先在「设备」页面连接一台已配对的 Windows 或 macOS 主机。"}
        >
        </EmptyState>
        {#if onlineTrusted.length > 0}
          <div class="mt-3 flex flex-wrap justify-center gap-2">
            {#each onlineTrusted as d (d.id)}
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={busy}
                onclick={() => {
                  selectedPeer = d.id;
                  void startSession(d.id);
                }}
              >
                <Icon name="desktop" size={12} />连接 {d.alias || d.name}
              </button>
            {/each}
          </div>
        {/if}
      </div>
    {:else}
      <canvas
        bind:this={canvasEl}
        tabindex="0"
        data-remote-canvas="1"
        aria-label="{activeDeviceName} 远程桌面画布"
        class="m-auto block rounded border border-white/10 outline-none focus:ring-2 focus:ring-[var(--accent)] {panState
          ? 'cursor-grabbing'
          : spaceHeld
            ? 'cursor-grab'
            : hideLocalCursor && !viewOnly
              ? 'cursor-none'
              : 'cursor-default'} {fitToContainer ? 'max-h-full max-w-full object-contain' : ''}"
        style={fitToContainer
          ? "width: 100%; height: 100%; object-fit: contain;"
          : zoomBaseWidth > 0 && zoomBaseHeight > 0
            ? `width: ${Math.round((zoomBaseWidth * zoomPct) / 100)}px; height: ${Math.round((zoomBaseHeight * zoomPct) / 100)}px;`
            : undefined}
        onpointermove={onPointerMove}
        onpointerdown={onPointerDown}
        onpointerup={onPointerUp}
        onpointercancel={onPointerCancel}
        onwheel={onWheel}
        oncontextmenu={(e) => e.preventDefault()}
        onkeydown={(e) => onKeyEvent(e, true)}
        onkeyup={(e) => onKeyEvent(e, false)}
        onfocus={() => (canvasFocused = true)}
        onblur={onCanvasFocusOut}
      ></canvas>

      <!-- Hidden IME bridge textarea for WebView CJK/Unicode composition -->
      <textarea
        bind:this={imeInputEl}
        data-ime-bridge="1"
        aria-hidden="true"
        tabindex="-1"
        class="pointer-events-none fixed left-0 top-0 h-0 w-0 opacity-0"
        onkeydown={(e) => onKeyEvent(e, true)}
        onkeyup={(e) => onKeyEvent(e, false)}
        oncompositionend={onImeCompositionEnd}
        onblur={onCanvasFocusOut}
      ></textarea>

      {#if dragOver}
        <div
          data-testid="remote-drop-overlay"
          class="pointer-events-none absolute inset-3 z-30 flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed border-[var(--accent)] bg-black/70 text-sm font-medium text-white backdrop-blur-xs"
        >
          <Icon name="upload" size={24} />
          <span>松开以发送文件到 {activeDeviceName}</span>
        </div>
      {/if}

      {#if frameSeq === 0 && !errorBanner}
        <div class="pointer-events-none absolute inset-0 flex items-center justify-center bg-black/55 text-xs text-white/80">
          正在请求 {activeDeviceName} 的画面流…
        </div>
      {/if}
    {/if}
  </div>
</div>
