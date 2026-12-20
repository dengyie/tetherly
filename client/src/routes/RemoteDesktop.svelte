<script module lang="ts">
  export { enqueueRemoteInput } from "../lib/remote/inputQueue";
  export {
    deriveRemoteErrorBanner,
    runH264FramePump,
    runScreenFramePump,
    STREAM_STALL_MS,
    type RemoteErrorBanner,
  } from "../lib/remote/pump";
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import type {
    Device,
    RemoteInputItem,
    RemoteSessionStatus,
    ScreenDisplayInfoDto,
    ScreenStatus,
  } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { bytes } from "../lib/fmt";
  import { deviceDisplayName } from "../lib/stores/devices";
  import { RemoteInputQueue } from "../lib/remote/inputQueue";
  import {
    computeContainRect,
    domCodeToWinVk,
    domEventMods,
    isModifierDomCode,
    mapClientPointToRemote,
    REMOTE_SHORTCUTS,
    type RemoteShortcut,
    WheelAccumulator,
  } from "../lib/remote/keymap";
  import { deriveRemoteErrorBanner, STREAM_STALL_MS } from "../lib/remote/pump";
  import { createPeerFileDrop } from "../lib/remote/fileDrop.svelte";
  import { createRemoteVideoStream } from "../lib/remote/videoStream.svelte";
  import { DEVICE_ACTION } from "../lib/remote/phoneMirror";
  import { loadRdPrefs, resolveRdPrefs, saveRdPrefs } from "../lib/remote/prefs";
  import { WebCodecsH264Player } from "../lib/remote/webcodecs";
  import { isTauri, listenWindowVisibility, type TauriBridge } from "../lib/transport/tauri";
  import type { LinkState, Transport } from "../lib/transport/transport";
  import {
    getNativeFullscreen,
    listenNativeFullscreen,
    openPhoneMirrorWindow,
    reconnectDaemon,
    restartDaemonService,
    type LinkDetail,
  } from "../lib/shell/bridge";
  import { formatOfflineReason } from "../lib/stores/link";
  import AgentErrorRecovery from "../lib/ui/AgentErrorRecovery.svelte";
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
    linkState = "live" as LinkState,
    linkDetail = null as LinkDetail | null,
    initialPeer = null,
    displaysTick = undefined,
    onPeerConsumed,
    onActiveChange,
  }: {
    devices: Device[];
    api: Api;
    transport?: Transport;
    linkState?: LinkState;
    linkDetail?: LinkDetail | null;
    initialPeer?: string | null;
    displaysTick?: number;
    onPeerConsumed?: () => void;
    onActiveChange?: (active: boolean) => void;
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
    { value: "identity", label: "原样" },
    { value: "mac_to_windows", label: "Mac→Win" },
    { value: "windows_to_mac", label: "Win→Mac" },
  ];

  const PROFILE_OPTIONS: SegmentedOption[] = [
    { value: "motion", label: "动态流畅" },
    { value: "text", label: "文字清晰" },
  ];

  const onlineTrusted = $derived(devices.filter((d) => d.trusted && !d.blocked && d.online));

  const AUTO_RECONNECT_BACKOFF_MS = [1000, 2000, 4000, 8000, 12000];
  const initialPrefs = resolveRdPrefs(loadRdPrefs());

  let selectedPeer = $state("");
  let preset = $state("smooth");
  let keymap = $state(initialPrefs.keymap);
  let keyboardEnabled = $state(true);
  let viewOnly = $state(false);
  let hideLocalCursor = $state(initialPrefs.hideLocalCursor);
  let autoReconnect = $state(initialPrefs.autoReconnect);
  let zoomPct = $state(initialPrefs.zoomPct);
  let fitToContainer = $state(initialPrefs.fitToContainer);

  $effect(() => {
    saveRdPrefs({
      autoReconnect,
      hideLocalCursor,
      fitToContainer,
      zoomPct,
      keymap,
    });
  });

  let status = $state<RemoteSessionStatus | null>(null);
  let screenStats = $state<ScreenStatus | null>(null);
  let displays = $state<ScreenDisplayInfoDto[]>([]);
  let activeDisplayId = $state(0);
  let clipSyncMode = $state<string | null>(null);
  let audioActive = $state(false);
  let audioBusy = $state(false);
  let sessionAudioMuted = $state(false);
  let sessionAudioAvailable = $state(true);
  let sessionAudioBackend = $state("");
  let sessionAudioFramesRx = $state(0);
  let sessionAudioBusy = $state(false);
  let displaySwitchBusy = $state(false);
  let privacyMode = $state(false);
  let privacyBusy = $state(false);
  let restartingDaemon = $state(false);

  let busy = $state(false);
  let canvasFocused = $state(false);
  let isFullscreen = $state(false);
  let fsHudVisible = $state(true);
  let fsHudHover = $state(false);
  let pageHidden = $state(typeof document !== "undefined" ? document.hidden : false);
  let disposed = false;
  let sessionEpoch = 0;
  let mutationSeq = 0;
  let sessionGen = $state(0);
  let userStopped = false;
  let autoReconnectAttempts = $state(0);
  let autoReconnectWaiting = $state(false);
  let autoReconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let consecutiveTransportErrors = $state(0);
  let prevTargetPeerOnline: boolean | null = null;

  let measuredKbps = $state(0);
  let streamStalled = $state(false);
  let unexpectedDisconnect = $state(false);
  let lastStreamError = $state<string | null>(null);
  let lastErrorPeer = $state("");

  // Popover / UI state
  type ActivePopover = "tune" | "shortcuts" | "text" | "telemetry" | "audio" | null;
  let activePopover = $state<ActivePopover>(null);
  let tuneFps = $state(24);
  let tuneScale = $state(75);
  let tuneBitrateKbps = $state(1500);
  let tuneProfile = $state("motion");
  let textDraft = $state("");
  let sendingTextDraft = $state(false);
  let handledInitialPeer = false;
  let displayRefreshInFlight = false;
  let firstFrameDisplaysChecked = false;
  let suppressEscapeKeyup = false;
  let suppressSpaceKeyup = false;
  let suppressDisplayDigitKeyup: string | null = null;
  const HOTKEY_MOD_ORDER: Record<string, number> = { ctrl: 0, alt: 1, shift: 2, super: 3 };

  function normalizeHotkeyChord(raw: string): string {
    const parts = raw
      .split("+")
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean);
    if (parts.length === 0) return "";
    const mods: string[] = [];
    const seen = new Set<string>();
    const keys: string[] = [];
    for (const part of parts) {
      const canonicalMod =
        part === "control"
          ? "ctrl"
          : part === "option"
            ? "alt"
            : part === "meta" || part === "cmd" || part === "win" || part === "os"
              ? "super"
              : part;
      if (canonicalMod in HOTKEY_MOD_ORDER) {
        if (!seen.has(canonicalMod)) {
          seen.add(canonicalMod);
          mods.push(canonicalMod);
        }
      } else {
        keys.push(part);
      }
    }
    mods.sort((a, b) => HOTKEY_MOD_ORDER[a] - HOTKEY_MOD_ORDER[b]);
    return [...mods, ...keys].join("+");
  }

  let conflictedHotkeys = new Set<string>();
  let isImeComposing = false;
  let imeCommitSuppressUntil = 0;
  let lastCompositionCommittedText = "";
  let lastCompositionCommitAt = 0;
  let imeAnchorLeft = $state(8);
  let imeAnchorTop = $state(8);
  let wasHiddenDuringSession = false;
  const IME_COMMIT_SUPPRESS_CODES = new Set<string>(["Space", "Enter", "NumpadEnter"]);

  let shellEl = $state<HTMLDivElement | null>(null);
  let stageEl = $state<HTMLDivElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let imeInputEl = $state<HTMLTextAreaElement | null>(null);
  let cachedCanvasBox: { left: number; top: number; width: number; height: number } | null = null;
  let fsHudHideTimer: ReturnType<typeof setTimeout> | null = null;
  let toolbarPointerDown = false;
  let toolbarPointerTimer: ReturnType<typeof setTimeout> | null = null;

  function markToolbarPointerDown(e: Event) {
    const t = e.target;
    if (!(t instanceof Element) || !t.closest("button, [role='switch']")) return;
    toolbarPointerDown = true;
    if (toolbarPointerTimer !== null) clearTimeout(toolbarPointerTimer);
    toolbarPointerTimer = setTimeout(() => {
      toolbarPointerTimer = null;
      toolbarPointerDown = false;
      if (
        typeof document !== "undefined" &&
        document.activeElement !== canvasEl &&
        document.activeElement !== imeInputEl
      ) {
        isImeComposing = false;
        canvasFocused = false;
        if (canControl) {
          sendImmediate([{ kind: "release_all" }]);
        }
      }
    }, 120);
  }
  const MOUSE_BUTTON_MASKS = [1, 2, 4, 8, 16] as const;
  // Track in-flight mouse buttons (`1 | 2 | 4 | 8 | 16`) so missed pointerup (WKWebView) can be closed safely.
  let heldMouseButtons = 0;
  let heldMousePointerId: number | null = null;
  let lastMappedPt: { x: number; y: number } | null = null;
  let releasingCaptureOnUp = false;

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

  const active = $derived(Boolean(status?.active));
  const canControl = $derived(active && !viewOnly && status?.allow_control !== false);
  const inputQueue = new RemoteInputQueue({
    send: (events) => api.sendRemoteInput({ events }),
    isActive: () => active,
    canSendMove: () => canControl,
  });
  const activePeerId = $derived(status?.active ? status.peer_id || selectedPeer : "");
  const activeSessionId = $derived(status?.active ? status.session_id ?? "" : "");
  const stream = createRemoteVideoStream({
    getApi: () => api,
  });
  const hasFirstFrame = $derived(stream.frameSeq > 0);
  const isMobileMirrorSession = $derived(
    active &&
      (status?.peer_platform === "android" ||
        status?.peer_platform === "ios" ||
        status?.direction === "push_mirror" ||
        status?.direction === "pull_mirror"),
  );
  const zoomBaseWidth = $derived(
    isMobileMirrorSession
      ? (stream.frameWidth > 0 ? stream.frameWidth : (status?.screen_width ?? 0))
      : (status?.screen_width && status.screen_width > 0 ? status.screen_width : stream.frameWidth),
  );
  const zoomBaseHeight = $derived(
    isMobileMirrorSession
      ? (stream.frameHeight > 0 ? stream.frameHeight : (status?.screen_height ?? 0))
      : (status?.screen_height && status.screen_height > 0 ? status.screen_height : stream.frameHeight),
  );
  const canPanZoomed = $derived(!fitToContainer && zoomPct > 100);
  const preferH264 = $derived(
    WebCodecsH264Player.isSupported() &&
      !stream.webcodecsFallback &&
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
      if (viewOnly && stream.frameWidth > 0) return { tone: "online", label: "仅观看模式" };
      return stream.frameWidth > 0 ? { tone: "online", label: "实时控制中" } : { tone: "connecting", label: "等待首帧…" };
    }
    if (errorBanner) return { tone: "error", label: "连接异常" };
    return { tone: "offline", label: "未连接" };
  });

  const activeDeviceName = $derived.by(() => {
    const pid = status?.peer_id || lastErrorPeer || selectedPeer;
    const match = devices.find((d) => d.id === pid);
    return match ? deviceDisplayName(match) : pid || "远端主机";
  });

  const fileDrop = createPeerFileDrop({
    getApi: () => api,
    getPeerId: () => activePeerId,
    isEnabled: () => active,
    formatSent: (names) => `已向 ${activeDeviceName} 发送 ${names.length} 个文件`,
    oversizedHint: "，请在「传输」页使用路径发送或共享架",
  });

  // Notify parent whenever active session state changes.
  $effect(() => {
    onActiveChange?.(active);
    if (
      !active &&
      (activePopover === "shortcuts" ||
        activePopover === "text" ||
        activePopover === "telemetry" ||
        activePopover === "audio")
    ) {
      activePopover = null;
    }
  });

  // Keep fullscreen HUD visible whenever a popover is open; reschedule hide once closed.
  $effect(() => {
    if (!isFullscreen) return;
    if (activePopover !== null) {
      fsHudVisible = true;
      clearFsHudTimer();
    } else if (!fsHudHover) {
      scheduleFsHudHide();
    }
  });

  // Clear Space-pan hold state immediately whenever pan zoom is disabled.
  $effect(() => {
    if (!canPanZoomed) {
      spaceHeld = false;
      panState = null;
      panDidDrag = false;
    }
  });

  // Dismiss any open popover on outside click or Escape key.
  $effect(() => {
    if (typeof document === "undefined" || activePopover === null) return;
    const onDocPointerDown = (e: PointerEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target?.closest?.('[data-popover-root="1"]')) {
        activePopover = null;
      }
    };
    const onDocKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        activePopover = null;
      }
    };
    document.addEventListener("pointerdown", onDocPointerDown, true);
    document.addEventListener("keydown", onDocKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onDocPointerDown, true);
      document.removeEventListener("keydown", onDocKeyDown, true);
    };
  });

  // Auto-select initialPeer passed from Devices page (attaching if already active),
  // or fall back to first online trusted peer.
  $effect(() => {
    if (initialPeer) {
      const peer = initialPeer;
      handledInitialPeer = true;
      selectedPeer = peer;
      onPeerConsumed?.();
      if (!untrack(() => active) && !untrack(() => busy)) {
        void initWithPeer(peer);
      }
      return;
    }
    if (
      !untrack(() => active) &&
      !untrack(() => busy) &&
      !untrack(() => unexpectedDisconnect) &&
      !untrack(() => autoReconnectWaiting) &&
      selectedPeer &&
      !onlineTrusted.some((d) => d.id === selectedPeer)
    ) {
      selectedPeer = onlineTrusted[0]?.id ?? "";
    } else if (!selectedPeer && onlineTrusted.length > 0) {
      selectedPeer = onlineTrusted[0].id;
    }
  });

  // Sync existing active session on page mount.
  $effect(() => {
    if (handledInitialPeer || untrack(() => initialPeer) || untrack(() => busy)) return;
    let alive = true;
    const epoch = sessionEpoch;
    void api
      .remoteSession()
      .then((s) => {
        if (!alive || epoch !== sessionEpoch) return;
        attachToSession(s, false, true);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // Load clipboard sync mode, remote audio state, and daemon hotkeys whenever session activates.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    if (!isActive || !peerId) {
      audioActive = false;
      sessionAudioAvailable = true;
      sessionAudioBackend = "";
      sessionAudioFramesRx = 0;
      privacyMode = false;
      conflictedHotkeys = new Set<string>();
      return;
    }
    let alive = true;
    void api
      .screenPrivacy()
      .then((sp) => {
        if (alive && typeof sp?.enabled === "boolean") privacyMode = sp.enabled;
      })
      .catch(() => {});
    void api
      .clipPolicy()
      .then((cp) => {
        if (alive && cp?.mode) clipSyncMode = cp.mode;
      })
      .catch(() => {});
    void api
      .audioStatus()
      .then((au) => {
        if (alive && typeof au?.active === "boolean") audioActive = au.active;
      })
      .catch(() => {});
    void api
      .getRemoteSessionAudio()
      .then((sa) => {
        if (!alive || !sa) return;
        if (typeof sa.muted === "boolean") sessionAudioMuted = sa.muted;
        if (typeof sa.available === "boolean") sessionAudioAvailable = sa.available;
        if (typeof sa.backend === "string") sessionAudioBackend = sa.backend;
        if (typeof sa.frames_rx === "number") sessionAudioFramesRx = sa.frames_rx;
      })
      .catch(() => {});
    void api
      .hotkeys()
      .then((hk) => {
        if (!alive || !hk || typeof hk !== "object") return;
        const next = new Set<string>();
        for (const field of [
          hk.toggle_lock,
          hk.emergency_reclaim,
          hk.switch_next_peer,
          hk.sync_clipboard,
          ...(hk.peer_jumps ?? []).map((b) => b.chord),
        ]) {
          if (typeof field === "string" && field.trim()) {
            const norm = normalizeHotkeyChord(field);
            if (norm) next.add(norm);
          }
        }
        for (const jump of hk.peer_jumps ?? []) {
          if (typeof jump?.chord === "string" && jump.chord.trim()) {
            next.add(jump.chord.trim().toLowerCase());
          }
        }
        conflictedHotkeys = next;
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // React to parent-forwarded `displays_updated` ticks without overwriting shared transport subscribers.
  let prevDisplaysTick = 0;
  $effect(() => {
    const cur = displaysTick;
    if (cur === undefined || cur === prevDisplaysTick) return;
    prevDisplaysTick = cur;
    if (active) {
      void refreshDisplays();
    }
  });

  // Standalone mode (when parent App does not pass `displaysTick`): subscribe directly to
  // `screen_state_changed` (`displays_updated`) diagnostic SSE events.
  $effect(() => {
    if (displaysTick !== undefined || !transport) return;
    let disposedSub = false;
    const unsub = transport.subscribe(
      null,
      (ev) => {
        if (disposedSub || !active) return;
        if (ev.type === "diagnostic" && ev.data && typeof ev.data === "object") {
          const diag = ev.data as { kind?: unknown; payload?: unknown };
          if (
            diag.kind === "screen_state_changed" &&
            diag.payload &&
            typeof diag.payload === "object" &&
            (diag.payload as { state?: unknown }).state === "displays_updated"
          ) {
            void refreshDisplays();
          }
        }
      },
      () => {},
    );
    return () => {
      disposedSub = true;
      unsub();
    };
  });

  // Fetch displays list whenever an active session is established or switches,
  // with bounded retries while displays remain empty (async TYPE_SCREEN_DISPLAYS arrival).
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = activeSessionId;
    void sid;
    if (!isActive || !peerId) {
      displays = [];
      activeDisplayId = 0;
      firstFrameDisplaysChecked = false;
      return;
    }
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const retryDelays = [600, 1200, 2000, 3000];
    let retryIdx = 0;

    const pollOnce = async () => {
      await refreshDisplays(() => !alive);
      if (!alive) return;
      if (untrack(() => displays.length) === 0 && retryIdx < retryDelays.length) {
        const delay = retryDelays[retryIdx];
        retryIdx += 1;
        timer = setTimeout(() => {
          timer = null;
          if (alive && untrack(() => displays.length) === 0) {
            void pollOnce();
          }
        }, delay);
      }
    };
    void pollOnce();
    return () => {
      alive = false;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };
  });

  // Poll session status every 1500ms while active for RTT / throughput / disconnect detection
  // (paused while hidden, immediately resyncing when becoming visible again).
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = activeSessionId;
    const hidden = pageHidden;
    void sid;
    if (!isActive || !peerId) {
      wasHiddenDuringSession = false;
      stream.clearFps();
      measuredKbps = 0;
      return;
    }
    if (hidden) {
      wasHiddenDuringSession = true;
      return;
    }
    let stopped = false;
    let prevBytes = untrack(() => status?.rx_bytes ?? 0);
    let prevTime = performance.now();

    const pollSession = () => {
      if (stopped || disposed) return;
      const epoch = sessionEpoch;
      const pollMut = mutationSeq;
      void api
        .remoteSession()
        .then((next) => {
          if (stopped || disposed || epoch !== sessionEpoch) return;
          consecutiveTransportErrors = 0;
          const now = performance.now();
          const dt = (now - prevTime) / 1000;
          if (dt > 0.2 && next.rx_bytes >= prevBytes) {
            measuredKbps = Math.round((next.rx_bytes - prevBytes) / dt / 1024);
          }
          prevBytes = next.rx_bytes;
          prevTime = now;
          if (pollMut === mutationSeq || !next.active) {
            status = next;
          }
          if (pollMut === mutationSeq) {
            if (next.preset) preset = next.preset;
            if (next.keymap) keymap = next.keymap;
          }
          if (!next.active) {
            stream.resetMetrics();
            streamStalled = false;
            unexpectedDisconnect = true;
            lastErrorPeer = peerId;
            lastStreamError = next.stream_error?.trim() || lastStreamError;
            pushToast("远端桌面会话已断开", "warning");
          }
        })
        .catch(() => {
          if (stopped || disposed || epoch !== sessionEpoch) return;
          consecutiveTransportErrors += 1;
        });
    };

    if (wasHiddenDuringSession) {
      wasHiddenDuringSession = false;
      pollSession();
    }

    const id = setInterval(pollSession, 1500);

    return () => {
      stopped = true;
      clearInterval(id);
    };
  });

  // Shared 1s frame watchdog: detect frozen frame delivery > 4000ms, decay FPS to 0, and request 1 keyframe.
  $effect(() => {
    if (!active || pageHidden) {
      stream.clearFreezeRecovery();
      return;
    }
    return stream.startFreezeWatchdog();
  });

  // Poll detailed telemetry while telemetry HUD popover is open.
  $effect(() => {
    if (!active || activePopover !== "telemetry") return;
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

  // Optional Auto-Reconnect on unexpected disconnect with exponential backoff.
  $effect(() => {
    if (!autoReconnect || active || busy || userStopped || !unexpectedDisconnect || linkState !== "live") {
      autoReconnectWaiting = false;
      return;
    }
    if (autoReconnectAttempts >= AUTO_RECONNECT_BACKOFF_MS.length) {
      autoReconnectWaiting = false;
      return;
    }
    const peer = errorBanner?.peerId || lastErrorPeer || selectedPeer;
    if (!peer) return;
    const delay = AUTO_RECONNECT_BACKOFF_MS[autoReconnectAttempts];
    autoReconnectWaiting = true;
    autoReconnectTimer = setTimeout(() => {
      autoReconnectTimer = null;
      autoReconnectWaiting = false;
      autoReconnectAttempts += 1;
      void reconnectSession();
    }, delay);
    return () => {
      autoReconnectWaiting = false;
      if (autoReconnectTimer !== null) {
        clearTimeout(autoReconnectTimer);
        autoReconnectTimer = null;
      }
    };
  });

  // Auto-reconnect immediately when target peer transitions from offline back to online.
  $effect(() => {
    const targetId = errorBanner?.peerId || lastErrorPeer || selectedPeer;
    const dev = targetId ? devices.find((d) => d.id === targetId) : undefined;
    const isOnline = Boolean(dev?.online);
    const transitionedOnline = prevTargetPeerOnline === false && isOnline;
    prevTargetPeerOnline = dev ? isOnline : null;
    if (
      transitionedOnline &&
      autoReconnect &&
      !active &&
      !busy &&
      !userStopped &&
      unexpectedDisconnect &&
      linkState === "live" &&
      targetId
    ) {
      if (autoReconnectTimer !== null) {
        clearTimeout(autoReconnectTimer);
        autoReconnectTimer = null;
      }
      autoReconnectWaiting = false;
      void reconnectSession();
    }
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
    const live = linkState === "live";
    const el = canvasEl;
    void sid;
    void gen;
    if (!isActive || !peerId || hidden || !live || !el) return;

    return stream.startPump({
      canvas: el,
      peerId,
      useH264,
      isActive: () => active,
      onFrame: () => {
        consecutiveTransportErrors = 0;
        streamStalled = false;
        handleFirstFrameArrival();
      },
      onError: (err) => {
        lastErrorPeer = peerId;
        lastStreamError = err instanceof Error ? err.message : String(err);
      },
      onTransportError: (err) => {
        consecutiveTransportErrors += 1;
        if (consecutiveTransportErrors >= 3) {
          lastErrorPeer = peerId;
          lastStreamError = err instanceof Error ? err.message : String(err);
        }
      },
      onTeardown: () => {
        clearInputQueueState();
        if (canControl) {
          void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
        }
      },
    });
  });

  // Cache canvas bounding rect with ResizeObserver & scroll invalidation to avoid pointermove layout reflows.
  $effect(() => {
    const el = canvasEl;
    void fitToContainer;
    void stream.frameWidth;
    void stream.frameHeight;
    void zoomPct;
    void isFullscreen;
    void displays.length;
    void errorBanner;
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
    const invalidateBox = () => {
      cachedCanvasBox = null;
    };
    refreshBox();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(refreshBox) : null;
    ro?.observe(el);
    window.addEventListener("resize", refreshBox);
    document.addEventListener("scroll", invalidateBox, { capture: true, passive: true });
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", refreshBox);
      document.removeEventListener("scroll", invalidateBox, { capture: true });
      cachedCanvasBox = null;
    };
  });

  // Tauri native file drag-and-drop onto remote desktop while session is active.
  $effect(() => fileDrop.bindTauriDrops());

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

  // Exit fullscreen cleanly and invalidate in-flight session ops on unmount.
  $effect(() => {
    return () => {
      disposed = true;
      sessionEpoch += 1;
      if (toolbarPointerTimer !== null) {
        clearTimeout(toolbarPointerTimer);
        toolbarPointerTimer = null;
      }
      fileDrop.dispose();
      if (untrack(() => isFullscreen)) {
        void exitFullscreen();
      }
    };
  });

  // Track browser / Tauri fullscreen changes cleanly + capture Shift+Escape + release stuck keys on hide/blur.
  $effect(() => {
    if (typeof document === "undefined") return;
    let alive = true;
    const onFs = () => {
      if (hasNativeFullscreen()) return;
      const fsActive = Boolean(document.fullscreenElement);
      if (!fsActive && isFullscreen) {
        applyFullscreenState(false);
      } else if (fsActive) {
        applyFullscreenState(true);
      }
    };
    const onVis = () => {
      pageHidden = document.hidden;
      if (document.hidden) {
        if (spaceHeld) suppressSpaceKeyup = true;
        suppressDisplayDigitKeyup = null;
        suppressEscapeKeyup = false;
        spaceHeld = false;
        panState = null;
        panDidDrag = false;
        wheelAcc.reset();
        heldMouseButtons = 0;
        heldMousePointerId = null;
        lastMappedPt = null;
        if (canControl) {
          sendImmediate([{ kind: "release_all" }]);
        }
      }
    };
    const onWindowBlur = () => {
      if (spaceHeld) suppressSpaceKeyup = true;
      suppressDisplayDigitKeyup = null;
      suppressEscapeKeyup = false;
      spaceHeld = false;
      panState = null;
      panDidDrag = false;
      wheelAcc.reset();
      heldMouseButtons = 0;
      heldMousePointerId = null;
      lastMappedPt = null;
      if (canControl) {
        sendImmediate([{ kind: "release_all" }]);
      }
    };
    const onWindowRelease = (e: Event) => {
      if (!active || viewOnly) return;
      const isPtr = typeof PointerEvent !== "undefined" && e instanceof PointerEvent;
      if (panState !== null) {
        const isMatchingPointer = isPtr && e.pointerId === panState.pointerId;
        const isMouseRelease = !isPtr && e instanceof MouseEvent && (e.buttons & 1) === 0;
        if (!isMatchingPointer && !isMouseRelease) return;
        endPanState(false);
        const target = e.target;
        if (
          heldMouseButtons === 0 &&
          !(target instanceof Element && target.closest("button, input, textarea, select, a, [role='button']"))
        ) {
          focusStageInput();
        }
        return;
      }
      if (heldMouseButtons === 0) return;
      if (
        isPtr &&
        e.pointerType !== "mouse" &&
        e.pointerType !== "" &&
        heldMousePointerId !== null &&
        e.pointerId !== heldMousePointerId
      ) {
        return;
      }
      if (!(e instanceof MouseEvent)) return;
      const m = buttonMaskOf(e.button);
      let dropped = heldMouseButtons & ~e.buttons;
      if (dropped === 0 && m !== null && (e.buttons & m) === 0 && (heldMouseButtons & m) !== 0) {
        dropped |= m;
      }
      if (dropped === 0) return;
      releaseMouseButtons(dropped, null, false);
      const target = e.target;
      if (
        heldMouseButtons === 0 &&
        !(target instanceof Element && target.closest("button, input, textarea, select, a, [role='button']"))
      ) {
        focusStageInput();
      }
    };
    const onWindowKeyDownCapture = (e: KeyboardEvent) => {
      if (isFullscreen && e.shiftKey && e.code === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        suppressEscapeKeyup = true;
        void exitFullscreen();
      }
    };
    const onWindowKeyUpCapture = (e: KeyboardEvent) => {
      if (suppressEscapeKeyup && e.code === "Escape") {
        suppressEscapeKeyup = false;
        e.preventDefault();
        e.stopPropagation();
      }
    };
    let unsubNativeFs: (() => void) | null = null;
    if (isTauri()) {
      void listenNativeFullscreen((fs) => {
        if (alive) applyFullscreenState(fs);
      }).then((u) => {
        if (!alive) u();
        else unsubNativeFs = u;
      });
    }
    const unsubVis = isTauri()
      ? listenWindowVisibility((visible) => {
          if (!alive || !visible) return;
          void getNativeFullscreen().then((fs) => {
            if (alive) applyFullscreenState(fs);
          });
        })
      : null;
    document.addEventListener("fullscreenchange", onFs);
    document.addEventListener("visibilitychange", onVis);
    window.addEventListener("blur", onWindowBlur);
    window.addEventListener("pointerup", onWindowRelease);
    window.addEventListener("mouseup", onWindowRelease);
    window.addEventListener("keydown", onWindowKeyDownCapture, true);
    window.addEventListener("keyup", onWindowKeyUpCapture, true);
    return () => {
      alive = false;
      unsubNativeFs?.();
      unsubVis?.();
      document.removeEventListener("fullscreenchange", onFs);
      document.removeEventListener("visibilitychange", onVis);
      window.removeEventListener("blur", onWindowBlur);
      window.removeEventListener("pointerup", onWindowRelease);
      window.removeEventListener("mouseup", onWindowRelease);
      window.removeEventListener("keydown", onWindowKeyDownCapture, true);
      window.removeEventListener("keyup", onWindowKeyUpCapture, true);
    };
  });

  async function refreshDisplays(isStale?: () => boolean) {
    if (displayRefreshInFlight) return;
    displayRefreshInFlight = true;
    const epoch = sessionEpoch;
    try {
      const res = await api.screenDisplays();
      if (isStale?.() || epoch !== sessionEpoch) return;
      displays = Array.isArray(res.displays) ? res.displays : [];
      activeDisplayId = res.active_display_id ?? 0;
    } catch {
      if (!isStale?.() && epoch === sessionEpoch && displays.length === 0) {
        displays = [];
      }
    } finally {
      displayRefreshInFlight = false;
    }
  }

  function handleFirstFrameArrival() {
    if (firstFrameDisplaysChecked) return;
    firstFrameDisplaysChecked = true;
    if (displays.length === 0 && active) {
      void refreshDisplays();
    }
  }

  function cancelPendingMove() {
    inputQueue.cancelPendingMove();
  }

  function clearInputQueueState() {
    inputQueue.clear();
    wheelAcc.reset();
    suppressDisplayDigitKeyup = null;
    suppressEscapeKeyup = false;
    heldMouseButtons = 0;
    heldMousePointerId = null;
    lastMappedPt = null;
    panState = null;
    panDidDrag = false;
  }

  function sendImmediate(events: RemoteInputItem[]) {
    inputQueue.enqueue(events);
  }

  function scheduleMove(x: number, y: number) {
    inputQueue.scheduleMove(x, y);
  }

  function focusStageInput() {
    if (!active) return;
    const target = imeInputEl ?? canvasEl;
    if (!target) return;
    try {
      target.focus({ preventScroll: true });
    } catch {
      target.focus();
    }
  }

  function focusCanvasForPress() {
    if (!active || !canvasEl) return;
    try {
      canvasEl.focus({ preventScroll: true });
    } catch {
      canvasEl.focus();
    }
  }

  function isPressHeld(pointerId?: number): boolean {
    if (pointerId === undefined) return heldMouseButtons !== 0;
    return heldMouseButtons !== 0 && heldMousePointerId === pointerId;
  }

  function releaseMouseButtons(
    dropMask: number,
    pt: { x: number; y: number } | null,
    allowRefocus = true,
  ) {
    const toRelease = heldMouseButtons & dropMask;
    if (toRelease === 0) return;
    heldMouseButtons &= ~toRelease;

    const movePt = pt ?? lastMappedPt;
    if ((toRelease & 1) !== 0) {
      lastMappedPt = null;
    } else if (pt && (heldMouseButtons & 1) !== 0) {
      lastMappedPt = pt;
    }

    const batch: RemoteInputItem[] = [];
    if (movePt) batch.push({ kind: "move", x: movePt.x, y: movePt.y });
    for (const mask of MOUSE_BUTTON_MASKS) {
      if ((toRelease & mask) !== 0) {
        batch.push({ kind: "button", mask, down: false });
      }
    }
    sendImmediate(batch);

    if (heldMouseButtons === 0) {
      const ptrId = heldMousePointerId;
      heldMousePointerId = null;
      if (ptrId !== null) {
        try {
          if (canvasEl?.hasPointerCapture(ptrId)) {
            releasingCaptureOnUp = true;
            canvasEl.releasePointerCapture(ptrId);
          }
        } catch {
          // ignore
        } finally {
          releasingCaptureOnUp = false;
        }
      }
      if (allowRefocus && typeof document !== "undefined" && document.activeElement === canvasEl) {
        focusStageInput();
      }
    }
  }

  function releaseStalePress(allowRefocus = true) {
    if (heldMouseButtons === 0) return;
    cancelPendingMove();
    releaseMouseButtons(heldMouseButtons, null, allowRefocus);
  }

  function endPanState(refocus = true) {
    if (!panState) return;
    const ptrId = panState.pointerId;
    panState = null;
    cachedCanvasBox = null;
    try {
      if (canvasEl?.hasPointerCapture(ptrId)) {
        releasingCaptureOnUp = true;
        canvasEl.releasePointerCapture(ptrId);
      }
    } catch {
      // ignore
    } finally {
      releasingCaptureOnUp = false;
    }
    if (refocus && typeof document !== "undefined" && document.activeElement === canvasEl) {
      focusStageInput();
    }
  }

  function sendMobileDeviceAction(action: number) {
    if (!active || viewOnly) return;
    releaseStalePress(false);
    sendImmediate([{ kind: "device_action", action }]);
    focusStageInput();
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
    if (stream.frameWidth > 0 && stream.frameHeight > 0 && cachedCanvasBox.width > 0 && cachedCanvasBox.height > 0) {
      const boxAspect = cachedCanvasBox.width / cachedCanvasBox.height;
      const frameAspect = stream.frameWidth / stream.frameHeight;
      if (fitToContainer || Math.abs(boxAspect - frameAspect) > 0.005) {
        return computeContainRect(cachedCanvasBox, stream.frameWidth, stream.frameHeight);
      }
    }
    return cachedCanvasBox;
  }

  function pressChordedMouseButtons(
    addMask: number,
    pt: { x: number; y: number } | null,
  ) {
    if (!active || viewOnly || panState !== null || heldMouseButtons === 0) return;
    const toPress = addMask & ~heldMouseButtons & (1 | 2 | 4 | 8 | 16);
    if (toPress === 0) return;
    const batch: RemoteInputItem[] = [];
    if (pt) {
      if ((toPress & 1) !== 0 && lastMappedPt === null) {
        lastMappedPt = pt;
      }
      batch.push({ kind: "move", x: pt.x, y: pt.y });
    }
    for (const mask of MOUSE_BUTTON_MASKS) {
      if ((toPress & mask) !== 0) {
        heldMouseButtons |= mask;
        batch.push({ kind: "button", mask, down: true });
      }
    }
    sendImmediate(batch);
  }

  function onMouseDown(e: MouseEvent) {
    if (!active || viewOnly || !canvasEl || panState !== null || heldMouseButtons === 0) return;
    const mask = buttonMaskOf(e.button);
    if (mask === null || (e.buttons & mask) === 0 || (heldMouseButtons & mask) !== 0) return;
    e.preventDefault();
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    pressChordedMouseButtons(mask, pt);
  }

  function onPointerMove(e: PointerEvent) {
    if (isFullscreen) {
      if (e.clientY <= 72) showFsHud();
    }
    if (panState && panState.pointerId === e.pointerId && stageEl) {
      if ((e.buttons & 1) === 0) {
        endPanState(true);
        return;
      }
      panDidDrag = true;
      cachedCanvasBox = null;
      stageEl.scrollLeft = panState.scrollLeft - (e.clientX - panState.startX);
      stageEl.scrollTop = panState.scrollTop - (e.clientY - panState.startY);
      return;
    }
    if (!active || viewOnly || !canvasEl) return;
    if (heldMouseButtons !== 0 && (e.pointerType !== "touch" || heldMousePointerId === e.pointerId)) {
      const dropped = heldMouseButtons & ~e.buttons;
      if (dropped !== 0) {
        releaseMouseButtons(dropped, null, true);
      }
    }
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (heldMouseButtons !== 0 && (e.pointerType !== "touch" || heldMousePointerId === e.pointerId)) {
      const added = e.buttons & ~heldMouseButtons;
      if (added !== 0) {
        pressChordedMouseButtons(added, pt);
      }
    }
    if (pt) {
      if ((heldMouseButtons & 1) !== 0) {
        lastMappedPt = pt;
      }
      scheduleMove(pt.x, pt.y);
    }
  }

  function onPointerDown(e: PointerEvent) {
    if (!active || !canvasEl) return;
    if (spaceHeld && canPanZoomed && e.button === 0 && stageEl) {
      if (heldMouseButtons !== 0) {
        releaseStalePress(false);
      }
      focusCanvasForPress();
      e.preventDefault();
      panDidDrag = false;
      cachedCanvasBox = null;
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
    if (viewOnly) {
      focusStageInput();
      return;
    }
    const rect = canvasContentRect(true);
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (!pt) return;
    if (stageEl) {
      const sr = stageEl.getBoundingClientRect();
      if (sr.width > 0 && sr.height > 0) {
        const maxL = Math.max(8, Math.round(sr.width - 24));
        const maxT = Math.max(8, Math.round(sr.height - 24));
        imeAnchorLeft = Math.max(8, Math.min(maxL, Math.round(e.clientX - sr.left)));
        imeAnchorTop = Math.max(8, Math.min(maxT, Math.round(e.clientY - sr.top)));
      }
    }
    const mask = buttonMaskOf(e.button);
    if (heldMousePointerId !== null && heldMousePointerId !== e.pointerId) {
      releaseStalePress(false);
    } else if (heldMouseButtons !== 0) {
      if (mask !== null && (heldMouseButtons & mask) !== 0) {
        releaseMouseButtons(mask, null, false);
      }
      if (e.buttons !== 0) {
        const dropped = heldMouseButtons & ~e.buttons & ~(mask ?? 0);
        if (dropped !== 0) releaseMouseButtons(dropped, null, false);
      }
    }
    // Keep the editable IME bridge unfocused while the press is in flight so
    // macOS WKWebView does not route mouseup into the input method.
    focusCanvasForPress();
    cancelPendingMove();
    try {
      canvasEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore synthetic events without active pointer capture
    }
    const batch: RemoteInputItem[] = [{ kind: "move", x: pt.x, y: pt.y }];
    if (mask !== null) {
      e.preventDefault();
      heldMousePointerId = e.pointerId;
      heldMouseButtons |= mask;
      if (mask === 1) {
        lastMappedPt = pt;
      }
      batch.push({ kind: "button", mask, down: true });
    }
    sendImmediate(batch);
  }

  function onPointerUp(e: PointerEvent) {
    if (panState && panState.pointerId === e.pointerId) {
      e.preventDefault();
      endPanState(true);
      return;
    }
    if (!active || viewOnly || !canvasEl) return;
    cancelPendingMove();
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    const mask = buttonMaskOf(e.button);
    if (mask !== null && (heldMouseButtons & mask) !== 0) {
      e.preventDefault();
      releaseMouseButtons(mask, pt, true);
      return;
    }
    if (heldMouseButtons === 0) {
      try {
        if (canvasEl.hasPointerCapture(e.pointerId)) {
          releasingCaptureOnUp = true;
          canvasEl.releasePointerCapture(e.pointerId);
        }
      } catch {
        // ignore
      } finally {
        releasingCaptureOnUp = false;
      }
      if (pt) sendImmediate([{ kind: "move", x: pt.x, y: pt.y }]);
      if (typeof document !== "undefined" && document.activeElement === canvasEl) {
        focusStageInput();
      }
    }
  }

  function onLostPointerCapture(e: PointerEvent) {
    if (!releasingCaptureOnUp && panState && panState.pointerId === e.pointerId) {
      endPanState(true);
      return;
    }
    if (releasingCaptureOnUp || !active || viewOnly || !isPressHeld(e.pointerId)) return;
    releaseStalePress(true);
  }

  function onPointerCancel(e: PointerEvent) {
    if (panState && panState.pointerId === e.pointerId) {
      panState = null;
      cachedCanvasBox = null;
    }
    if (!canvasEl) return;
    cancelPendingMove();
    heldMouseButtons = 0;
    heldMousePointerId = null;
    lastMappedPt = null;
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        releasingCaptureOnUp = true;
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    } finally {
      releasingCaptureOnUp = false;
    }
    if (canControl) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function onWheel(e: WheelEvent) {
    if (!canControl) return;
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
      suppressEscapeKeyup = true;
      void exitFullscreen();
      return;
    }
    if (!down && suppressEscapeKeyup && e.code === "Escape") {
      suppressEscapeKeyup = false;
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (!down && suppressDisplayDigitKeyup && e.code === suppressDisplayDigitKeyup) {
      suppressDisplayDigitKeyup = null;
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (e.isComposing || isImeComposing || e.keyCode === 229 || e.key === "Process") {
      if (active && !viewOnly && keyboardEnabled && down && imeInputEl && document.activeElement !== imeInputEl) {
        imeInputEl.focus();
      }
      return;
    }
    const digitMatch = /^Digit([1-9])$/.exec(e.code) ?? (/^[1-9]$/.test(e.key) ? [e.key, e.key] : null);
    const activeEl = typeof document !== "undefined" ? document.activeElement : null;
    const inEditableField =
      activeEl !== null &&
      (activeEl.tagName === "INPUT" ||
        activeEl.tagName === "SELECT" ||
        (activeEl.tagName === "TEXTAREA" && activeEl !== imeInputEl));
    if (
      down &&
      !e.repeat &&
      digitMatch &&
      e.ctrlKey &&
      e.altKey &&
      !e.shiftKey &&
      !e.metaKey &&
      !e.getModifierState?.("AltGraph") &&
      active &&
      displays.length > 1 &&
      activePopover === null &&
      !inEditableField &&
      !spaceHeld &&
      heldMouseButtons === 0 &&
      !conflictedHotkeys.has(`ctrl+alt+${digitMatch[1]}`)
    ) {
      const idx = Number(digitMatch[1]) - 1;
      if (idx >= 0 && idx < displays.length) {
        suppressDisplayDigitKeyup = e.code;
        e.preventDefault();
        e.stopPropagation();
        void switchDisplay(displays[idx].display_id);
        return;
      }
    }
    if (!active || viewOnly || !keyboardEnabled) return;

    if (imeCommitSuppressUntil > 0) {
      if (performance.now() <= imeCommitSuppressUntil && IME_COMMIT_SUPPRESS_CODES.has(e.code)) {
        if (!down) imeCommitSuppressUntil = 0;
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      imeCommitSuppressUntil = 0;
    }

    if (!down && suppressSpaceKeyup && e.code === "Space") {
      e.preventDefault();
      e.stopPropagation();
      suppressSpaceKeyup = false;
      spaceHeld = false;
      panDidDrag = false;
      return;
    }
    if (down && e.code === "Space") {
      suppressSpaceKeyup = false;
    }

    if (!down && spaceHeld && e.code === "Space") {
      e.preventDefault();
      e.stopPropagation();
      spaceHeld = false;
      if (panState) {
        endPanState(true);
      }
      const didDrag = panDidDrag;
      panDidDrag = false;
      if (!didDrag) {
        const mods = domEventMods(e);
        sendImmediate([
          { kind: "key", code: 0x20, down: true, mods },
          { kind: "key", code: 0x20, down: false, mods },
        ]);
      }
      return;
    }

    if (down && canPanZoomed && e.code === "Space" && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) {
        spaceHeld = true;
        panDidDrag = false;
      }
      return;
    }

    if (down && e.repeat && isModifierDomCode(e.code)) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }

    if (!e.ctrlKey && !e.altKey && !e.metaKey && e.key.length === 1 && e.key.charCodeAt(0) > 0x7f) {
      if (down) {
        sendImmediate([{ kind: "text", text: e.key }]);
      }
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
    isImeComposing = false;
    imeCommitSuppressUntil = performance.now() + 80;
    const text = e.data || imeInputEl?.value || "";
    if (imeInputEl) imeInputEl.value = "";
    lastCompositionCommittedText = text;
    lastCompositionCommitAt = performance.now();
    if (text && active && keyboardEnabled && !viewOnly) {
      sendImmediate([{ kind: "text", text }]);
    }
    if (
      !isPressHeld() &&
      panState === null &&
      (typeof document === "undefined" || document.activeElement === imeInputEl || document.activeElement === canvasEl)
    ) {
      focusStageInput();
    }
  }

  function onCanvasFocusOut(e: FocusEvent) {
    const next = e.relatedTarget as Node | null;
    if (toolbarPointerDown || (next && (next === canvasEl || next === imeInputEl))) return;
    isImeComposing = false;
    canvasFocused = false;
    suppressDisplayDigitKeyup = null;
    suppressEscapeKeyup = false;
    spaceHeld = false;
    panState = null;
    panDidDrag = false;
    wheelAcc.reset();
    heldMouseButtons = 0;
    heldMousePointerId = null;
    lastMappedPt = null;
    if (canControl) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function toggleViewOnly(next: boolean) {
    const wasControllable = canControl;
    viewOnly = next;
    if (next) {
      heldMouseButtons = 0;
      heldMousePointerId = null;
      lastMappedPt = null;
      panState = null;
      panDidDrag = false;
      if (wasControllable) {
        sendImmediate([{ kind: "release_all" }]);
      }
    }
  }

  function toggleKeyboardEnabled(next: boolean) {
    const wasEnabled = keyboardEnabled;
    keyboardEnabled = next;
    if (wasEnabled && !next && canControl) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function sendShortcut(sc: RemoteShortcut) {
    activePopover = null;
    if (!active || viewOnly) return;
    sendImmediate(sc.events());
    focusStageInput();
  }

  function splitTextSlices(text: string, maxUnits = 128): string[] {
    const slices: string[] = [];
    let current = "";
    for (const ch of text) {
      if (current.length + ch.length > maxUnits && current.length > 0) {
        slices.push(current);
        current = ch;
      } else {
        current += ch;
      }
    }
    if (current.length > 0) slices.push(current);
    return slices;
  }

  async function submitTextDraft() {
    const text = textDraft;
    if (!text || !active || viewOnly || sendingTextDraft) return;
    const slices = splitTextSlices(text, 128);
    if (slices.length === 0) return;
    sendingTextDraft = true;
    try {
      const events: RemoteInputItem[] = slices.map((slice) => ({ kind: "text", text: slice }));
      for (let i = 0; i < events.length; i += 32) {
        await api.sendRemoteInput({ events: events.slice(i, i + 32) });
      }
      textDraft = "";
      activePopover = null;
      pushToast("已发送文本到远端", "success");
      focusStageInput();
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 6000);
    } finally {
      sendingTextDraft = false;
    }
  }

  async function syncClipboard() {
    if (!active || !activePeerId) return;
    await withToast(() => api.syncClip({ peer: activePeerId }), "剪贴板同步请求已发送");
  }

  async function requestKeyframe() {
    if (!active) return;
    const ok = await withToast(() => stream.requestKeyframe(), "已请求刷新关键帧");
    if (ok) focusStageInput();
  }

  async function captureSnapshot() {
    await stream.captureSnapshot({
      canvas: canvasEl,
      peerId: activePeerId,
      active,
      filenamePrefix: "tetherly",
      canvasFirst: "webcodecs",
      canvasToast: "已保存画布截图 (PNG)",
      emptyWarning: "当前暂无可导出的画面帧",
    });
  }

  async function switchDisplay(displayId: number) {
    if (!active || displaySwitchBusy || displayId === activeDisplayId) return;
    displaySwitchBusy = true;
    try {
      const ok = await withToast(async () => {
        stream.resetDecoder();
        streamStalled = false;
        stream.clearFreezeRecovery();
        const res = await api.screenSwitchDisplay(displayId);
        displays = Array.isArray(res.displays) ? res.displays : displays;
        const nextId = res.active_display_id ?? displayId;
        activeDisplayId = nextId;
        const matched = displays.find((d) => d.display_id === nextId);
        if (matched && status) {
          status = {
            ...status,
            screen_width: matched.width,
            screen_height: matched.height,
          };
        }
        cachedCanvasBox = null;
      }, "已切换远端显示器");
      if (ok && active && !disposed) {
        void stream.requestKeyframe().catch(() => {});
      }
    } finally {
      displaySwitchBusy = false;
    }
  }

  async function openQualityTune() {
    activePopover = activePopover === "tune" ? null : "tune";
    if (activePopover !== "tune" || !active) return;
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
      activePopover = null;
      return;
    }
    const mut = ++mutationSeq;
    await withToast(async () => {
      const nextStatus = await api.patchRemotePreset({
        preset,
        fps: tuneFps,
        scale_pct: tuneScale,
        bitrate_kbps: tuneBitrateKbps,
        profile: tuneProfile,
      });
      if (disposed) return;
      if (mut === mutationSeq) status = nextStatus;
      activePopover = null;
    }, "已应用画质微调");
  }

  async function onKeymapChange(nextKeymap: string) {
    const mut = ++mutationSeq;
    keymap = nextKeymap;
    if (!active) return;
    await withToast(async () => {
      if (canControl) {
        await api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
      }
      if (disposed || mut !== mutationSeq) return;
      const nextStatus = await api.patchRemotePreset({ keymap: nextKeymap });
      if (disposed) return;
      status = nextStatus;
      if (mut === mutationSeq && nextStatus?.keymap) keymap = nextStatus.keymap;
    }, "键位映射已更新");
  }

  function applyFullscreenState(fsActive: boolean) {
    if (fsActive === isFullscreen) return;
    isFullscreen = fsActive;
    if (fsActive) {
      showFsHud();
    } else {
      clearFsHudTimer();
      if (canControl) {
        sendImmediate([{ kind: "release_all" }]);
      }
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
      if (!fsHudHover && activePopover === null) {
        fsHudVisible = false;
      }
    }, 3000);
  }

  function showFsHud() {
    fsHudVisible = true;
    scheduleFsHudHide();
  }

  function hasNativeFullscreen(): boolean {
    if (transport?.setFullscreen) return true;
    const bridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
    return Boolean(bridge?.core?.invoke);
  }

  async function setNativeFullscreen(next: boolean) {
    if (transport?.setFullscreen) {
      await transport.setFullscreen(next);
      return;
    }
    const bridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
    if (bridge?.core?.invoke) {
      await bridge.core.invoke<void>("set_fullscreen", { fullscreen: next });
    }
  }

  async function enterFullscreen() {
    let entered = false;
    if (hasNativeFullscreen()) {
      try {
        await setNativeFullscreen(true);
        entered = true;
      } catch {
        entered = false;
      }
    } else if (shellEl && typeof document !== "undefined" && !document.fullscreenElement) {
      try {
        if (shellEl.requestFullscreen) {
          await shellEl.requestFullscreen();
          entered = true;
        }
      } catch {
        entered = false;
      }
    }
    if (entered) {
      isFullscreen = true;
      showFsHud();
      queueMicrotask(() => focusStageInput());
    }
  }

  async function exitFullscreen() {
    if (hasNativeFullscreen()) {
      try {
        await setNativeFullscreen(false);
      } catch {
        // ignore
      }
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
    if (canControl) {
      sendImmediate([{ kind: "release_all" }]);
    }
    queueMicrotask(() => focusStageInput());
  }

  async function toggleFullscreen() {
    if (isFullscreen || (typeof document !== "undefined" && Boolean(document.fullscreenElement))) {
      await exitFullscreen();
    } else {
      await enterFullscreen();
    }
  }

  function attachToSession(s: RemoteSessionStatus, showToast = false, requestKeyframeOnAttach = false) {
    status = s;
    if (s.peer_id) selectedPeer = s.peer_id;
    if (s.preset) preset = s.preset;
    if (s.keymap) keymap = s.keymap;
    if (s.active) {
      autoReconnectAttempts = 0;
      autoReconnectWaiting = false;
      consecutiveTransportErrors = 0;
      sessionGen += 1;
      unexpectedDisconnect = false;
      lastStreamError = s.stream_error?.trim() || null;
      if (s.stream_error?.trim() && s.peer_id) {
        lastErrorPeer = s.peer_id;
      }
      if (requestKeyframeOnAttach) {
        void api.screenKeyframe().catch(() => {});
      }
      if (showToast) {
        pushToast(`已连接到 ${activeDeviceName}`, "success");
      }
      queueMicrotask(() => focusStageInput());
    } else if (s.stream_error?.trim()) {
      lastErrorPeer = s.peer_id || selectedPeer;
      lastStreamError = s.stream_error.trim();
    }
  }

  async function initWithPeer(peer: string) {
    if (busy || disposed) return;
    const epoch = sessionEpoch;
    try {
      const existing = await api.remoteSession();
      if (disposed || epoch !== sessionEpoch) return;
      if (existing.active && existing.peer_id === peer) {
        attachToSession(existing, false, true);
        return;
      }
    } catch {
      // Fall through to startSession if querying existing session fails.
    }
    if (!disposed && epoch === sessionEpoch && !active && !busy) {
      await doStartSession(peer);
    }
  }

  async function doStartSession(peer: string) {
    if (disposed) return;
    busy = true;
    userStopped = false;
    const epoch = ++sessionEpoch;
    clearInputQueueState();
    stream.resetMetrics({ resetWebcodecsFallback: true });
    consecutiveTransportErrors = 0;
    firstFrameDisplaysChecked = false;
    streamStalled = false;
    unexpectedDisconnect = false;
    lastStreamError = null;
    try {
      const next = await api.startRemoteSession({ peer, preset, embedded_viewer: true });
      if (disposed || epoch !== sessionEpoch) return;
      attachToSession(next, next.active);
    } catch (err) {
      if (disposed || epoch !== sessionEpoch) return;
      const msg = err instanceof Error ? err.message : String(err);
      if (/already active/i.test(msg)) {
        try {
          const existing = await api.remoteSession();
          if (disposed || epoch !== sessionEpoch) return;
          if (existing.active && existing.peer_id === peer) {
            attachToSession(existing, true);
            return;
          }
        } catch {
          // fall through to standard error handling
        }
      }
      if (disposed || epoch !== sessionEpoch) return;
      status = null;
      lastErrorPeer = peer;
      lastStreamError = msg;
      if (!userStopped) {
        unexpectedDisconnect = true;
      }
      pushToast(lastStreamError, "error", 6000);
    } finally {
      if (epoch === sessionEpoch) {
        busy = false;
      }
    }
  }

  async function startSession(peerOverride?: string) {
    const peer = peerOverride || selectedPeer;
    if (!peer || busy || disposed) return;
    await doStartSession(peer);
  }

  async function reconnectSession() {
    if (busy || disposed) return;
    busy = true;
    const epoch = ++sessionEpoch;
    try {
      if (linkState !== "live" && isTauri()) {
        await reconnectDaemon();
        if (disposed || epoch !== sessionEpoch) return;
      }
      const peer = errorBanner?.peerId || status?.peer_id || lastErrorPeer || selectedPeer;
      if (!peer) return;
      if (active) {
        try {
          await api.stopRemoteSession({ reason: "user reconnect" });
        } catch {
          // best-effort teardown before re-establishing the stream
        }
        if (disposed || epoch !== sessionEpoch) return;
      }
      status = null;
      await doStartSession(peer);
    } finally {
      if (epoch === sessionEpoch) {
        busy = false;
      }
    }
  }

  async function handleRestartDaemon() {
    if (restartingDaemon) return;
    restartingDaemon = true;
    try {
      const res = await restartDaemonService();
      pushToast(res.message || (res.ok ? "已重启后台服务" : "重启后台服务失败"), res.ok ? "success" : "error", 5000);
    } finally {
      restartingDaemon = false;
    }
  }

  async function toggleRemoteAudio() {
    if (!active || !activePeerId || audioBusy) return;
    audioBusy = true;
    try {
      if (audioActive) {
        await withToast(() => api.audioDetach({ reason: "remote desktop toggle" }), "已关闭远端音频");
        audioActive = false;
      } else {
        await withToast(() => api.audioAttach({ peer: activePeerId }), "已开启远端音频");
        audioActive = true;
      }
    } finally {
      audioBusy = false;
    }
  }

  async function toggleSessionAudioMute() {
    if (!active || sessionAudioBusy || !sessionAudioAvailable) return;
    sessionAudioBusy = true;
    const nextMuted = !sessionAudioMuted;
    try {
      await withToast(async () => {
        const res = await api.patchRemoteSessionAudio({ muted: nextMuted });
        sessionAudioMuted = typeof res?.muted === "boolean" ? res.muted : nextMuted;
        if (typeof res?.available === "boolean") sessionAudioAvailable = res.available;
        if (typeof res?.backend === "string") sessionAudioBackend = res.backend;
        if (typeof res?.frames_rx === "number") sessionAudioFramesRx = res.frames_rx;
      }, nextMuted ? "已静音投屏音频" : "已取消投屏静音");
    } finally {
      sessionAudioBusy = false;
    }
  }

  async function stopSession() {
    if (busy || disposed) return;
    busy = true;
    userStopped = true;
    autoReconnectAttempts = 0;
    autoReconnectWaiting = false;
    if (autoReconnectTimer !== null) {
      clearTimeout(autoReconnectTimer);
      autoReconnectTimer = null;
    }
    const epoch = ++sessionEpoch;
    sessionGen += 1;
    clearInputQueueState();
    stream.resetMetrics();
    consecutiveTransportErrors = 0;
    unexpectedDisconnect = false;
    streamStalled = false;
    lastStreamError = null;
    try {
      const next = await api.stopRemoteSession({ reason: "user disconnected" });
      if (disposed || epoch !== sessionEpoch) return;
      status = next;
      firstFrameDisplaysChecked = false;
      displays = [];
      pushToast("已断开远程桌面", "info");
    } catch (err) {
      if (disposed || epoch !== sessionEpoch) return;
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      if (epoch === sessionEpoch) {
        busy = false;
      }
    }
  }

  async function onPresetChange(nextPreset: string) {
    const mut = ++mutationSeq;
    preset = nextPreset;
    if (!active) {
      if (nextPreset !== "lossless") stream.clearFallback();
      return;
    }
    const ok = await withToast(async () => {
      const nextStatus = await api.patchRemotePreset({ preset: nextPreset });
      if (disposed) return;
      if (mut === mutationSeq) {
        status = nextStatus;
        if (nextStatus?.preset) preset = nextStatus.preset;
      }
    }, "画质预设已切换");
    if (ok && !disposed && nextPreset !== "lossless") {
      stream.clearFallback();
      sessionGen += 1;
    }
  }

  function formatMs(us?: number | null): string {
    if (us === undefined || us === null) return "—";
    return `${(us / 1000).toFixed(1)} ms`;
  }

  function formatDisplayTooltip(d: ScreenDisplayInfoDto, idx: number): string {
    const parts = [d.title || `显示器 ${idx + 1}`, `${d.width}×${d.height}`];
    if (d.is_primary) parts.push("主屏");
    if (d.is_virtual) parts.push("虚拟屏");
    if (d.scale_factor_pct && d.scale_factor_pct !== 100) parts.push(`${d.scale_factor_pct}%`);
    return `${parts.join(" · ")} (Ctrl+Alt+${idx + 1})`;
  }
</script>

{#snippet displaySwitcher(compact = false)}
  {#if active && displays.length > 0}
    <div class="inline-flex flex-wrap items-center gap-1" data-testid="display-switcher">
      {#if compact && displays.length > 2}
        <select
          class="rounded-md border border-white/15 bg-white/10 px-2 py-1 text-[11px] text-white outline-none"
          aria-label="切换显示器"
          data-testid="display-switcher-select"
          disabled={displaySwitchBusy}
          value={String(activeDisplayId)}
          onchange={(e) => void switchDisplay(Number((e.currentTarget as HTMLSelectElement).value))}
        >
          {#each displays as d, idx (d.display_id)}
            <option value={String(d.display_id)} class="bg-[#151821] text-white">
              显示器 {idx + 1} · {d.width}×{d.height}{d.is_primary ? " (主屏)" : ""}
            </option>
          {/each}
        </select>
      {:else}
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
            aria-label={compact ? `切换到显示器 ${idx + 1} (${d.width}×${d.height})` : undefined}
            disabled={displaySwitchBusy}
            title={formatDisplayTooltip(d, idx)}
            onclick={() => void switchDisplay(d.display_id)}
          >
            <Icon name="monitor" size={11} />
            {#if compact}
              <span>{idx + 1}</span>
            {:else}
              <span>显示器 {idx + 1} · {d.width}×{d.height}</span>
              {#if d.is_primary}
                <span class="rounded bg-black/15 px-1 text-[9.5px]">主屏</span>
              {/if}
              {#if d.is_virtual}
                <span class="rounded bg-black/15 px-1 text-[9.5px]">虚拟屏</span>
              {/if}
              {#if d.scale_factor_pct && d.scale_factor_pct !== 100}
                <span class="rounded bg-black/15 px-1 font-mono text-[9.5px]">{d.scale_factor_pct}%</span>
              {/if}
            {/if}
          </button>
        {/each}
      {/if}
      <button
        type="button"
        class="btn btn-sm {compact ? 'bg-white/10 text-white hover:bg-white/20' : ''}"
        aria-label="刷新显示器列表"
        title="刷新显示器列表"
        disabled={displaySwitchBusy}
        onclick={() => void refreshDisplays()}
      >
        <Icon name="refresh" size={11} />
      </button>
    </div>
  {/if}
{/snippet}

{#snippet audioControl(compact = false)}
  {@const mutedLabel = !sessionAudioAvailable ? "音频不可用" : sessionAudioMuted ? "已静音" : "声音"}
  {@const muteTitle = !sessionAudioAvailable
    ? `当前远端会话不支持内置音频（${sessionAudioBackend || "unavailable"}）`
    : sessionAudioMuted
      ? "取消静音远端会话音频"
      : sessionAudioFramesRx > 0
        ? `点击静音（已接收 ${sessionAudioFramesRx} 帧）`
        : "点击静音远端会话音频"}
  <div class="relative inline-flex items-center" data-popover-root="1" data-testid="remote-audio-control">
    <button
      type="button"
      class="btn btn-sm rounded-r-none {compact
        ? 'bg-white/10 text-white hover:bg-white/20'
        : sessionAudioMuted
          ? 'text-[var(--warn)]'
          : ''} {!sessionAudioAvailable ? 'opacity-55' : ''}"
      aria-pressed={sessionAudioMuted}
      aria-label={!sessionAudioAvailable ? "音频不可用" : sessionAudioMuted ? "取消投屏音频静音" : "静音投屏音频"}
      title={muteTitle}
      disabled={sessionAudioBusy || !sessionAudioAvailable}
      data-testid="remote-session-audio-mute"
      onclick={() => void toggleSessionAudioMute()}
    >
      <svg
        width={compact ? 11 : 12}
        height={compact ? 11 : 12}
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.8"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        {#if sessionAudioMuted || !sessionAudioAvailable}
          <path d="M11 5 6 9H2v6h4l5 4V5Z" />
          <path d="m22 9-6 6" />
          <path d="m16 9 6 6" />
        {:else}
          <path d="M11 5 6 9H2v6h4l5 4V5Z" />
          <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
          <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
        {/if}
      </svg>
      <span>{mutedLabel}</span>
      {#if sessionAudioAvailable && !sessionAudioMuted && sessionAudioFramesRx > 0}
        <span class="h-1.5 w-1.5 rounded-full bg-emerald-400" title={`已接收 ${sessionAudioFramesRx} 音频帧`}></span>
      {/if}
    </button>
    <button
      type="button"
      class="btn btn-sm -ml-px rounded-l-none px-1.5 {compact
        ? 'bg-white/10 text-white hover:bg-white/20'
        : audioActive
          ? 'btn-primary'
          : ''}"
      aria-expanded={activePopover === "audio"}
      aria-label="音频通道设置"
      title="管理会话音频与独立低延迟音频通道"
      onclick={() => {
        activePopover = activePopover === "audio" ? null : "audio";
      }}
    >
      ▾
    </button>
    {#if activePopover === "audio"}
      <div
        class="menu absolute right-0 top-full z-50 mt-1 w-64 p-2.5 text-left text-[var(--fg)]"
        role="dialog"
        aria-label="音频通道设置"
        data-testid="remote-audio-popover"
      >
        <div class="flex flex-col gap-2 text-xs">
          <div class="flex items-center justify-between gap-2">
            <div>
              <div class="font-medium">会话音频流</div>
              <div class="text-[11px] text-[var(--fg-3)]">
                {sessionAudioAvailable
                  ? sessionAudioFramesRx > 0
                    ? `已收包 ${sessionAudioFramesRx} 帧`
                    : "随远程桌面会话同步播放"
                  : `当前后端不可用 (${sessionAudioBackend || "none"})`}
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm {sessionAudioMuted ? '' : 'btn-primary'}"
              disabled={sessionAudioBusy || !sessionAudioAvailable}
              onclick={() => void toggleSessionAudioMute()}
            >
              {sessionAudioMuted ? "取消静音" : "静音"}
            </button>
          </div>
          <div class="flex items-center justify-between gap-2 border-t border-[var(--line-2)] pt-2">
            <div>
              <div class="font-medium">独立音频通道</div>
              <div class="text-[11px] text-[var(--fg-3)]">挂载独立的低延迟 AudioStream</div>
            </div>
            <button
              type="button"
              class="btn btn-sm {audioActive ? 'btn-primary' : ''}"
              aria-pressed={audioActive}
              disabled={audioBusy}
              data-testid="remote-audio-toggle"
              onclick={() => void toggleRemoteAudio()}
            >
              {audioActive ? "已挂载" : "挂载"}
            </button>
          </div>
        </div>
      </div>
    {/if}
  </div>
{/snippet}

{#snippet shortcutsDropdown(direction: "up" | "down" = "down", dark = false)}
  <div class="relative" data-popover-root="1">
    <button
      type="button"
      class="btn btn-sm {dark ? 'bg-white/10 text-white hover:bg-white/20' : ''}"
      aria-expanded={activePopover === "shortcuts"}
      onclick={() => {
        activePopover = activePopover === "shortcuts" ? null : "shortcuts";
      }}
    >
      <Icon name="keyboard" size={12} />
      <span>组合键</span>
      <Icon name="chevron-down" size={11} />
    </button>
    {#if activePopover === "shortcuts"}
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
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <section class="panel flex flex-col gap-2.5" onpointerdown={markToolbarPointerDown}>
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
                <option value={d.id}>{deviceDisplayName(d)} ({d.platform ?? "?"})</option>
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

          <div class="relative" data-popover-root="1">
            <button
              type="button"
              class="btn btn-sm"
              aria-expanded={activePopover === "tune"}
              onclick={() => void openQualityTune()}
            >
              <Icon name="sliders" size={12} />画质微调
            </button>
            {#if activePopover === "tune"}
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
                    <button type="button" class="btn btn-sm btn-ghost" onclick={() => (activePopover = null)}>取消</button>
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
            <Switch checked={keyboardEnabled} label="转发键盘输入" onchange={toggleKeyboardEnabled} />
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

            <div class="relative" data-popover-root="1">
              <button
                type="button"
                class="btn btn-sm"
                aria-expanded={activePopover === "text"}
                onclick={() => {
                  activePopover = activePopover === "text" ? null : "text";
                }}
              >
                <Icon name="edit" size={12} />键入文本
              </button>
              {#if activePopover === "text"}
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
                          void submitTextDraft();
                        }
                      }}
                    ></textarea>
                    <div class="flex justify-end gap-1.5">
                      <button type="button" class="btn btn-sm btn-ghost" onclick={() => (activePopover = null)}>
                        关闭
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled={!textDraft || viewOnly || sendingTextDraft}
                        onclick={() => void submitTextDraft()}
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

            {@render audioControl(false)}

            <button type="button" class="btn btn-sm" onclick={() => void captureSnapshot()}>
              <Icon name="image" size={12} />截图 (PNG)
            </button>

            <button type="button" class="btn btn-sm" onclick={() => void requestKeyframe()}>
              <Icon name="refresh" size={12} />刷新画面
            </button>

            <button
              type="button"
              class="btn btn-sm {privacyMode ? 'btn-primary' : ''}"
              data-testid="remote-privacy-toggle"
              aria-pressed={privacyMode}
              disabled={privacyBusy}
              title="开启或关闭被控端黑屏隐私保护"
              onclick={async () => {
                if (privacyBusy) return;
                privacyBusy = true;
                try {
                  const next = !privacyMode;
                  const rep = await api.patchScreenPrivacy({ enabled: next });
                  privacyMode = rep?.enabled ?? next;
                  pushToast(privacyMode ? "已开启远端隐私屏" : "已关闭远端隐私屏", "info");
                } catch (err) {
                  pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
                } finally {
                  privacyBusy = false;
                }
              }}
            >
              <Icon name={privacyMode ? "eye-off" : "eye"} size={12} />隐私屏
            </button>

            <button
              type="button"
              class="btn btn-sm"
              title="向远端发送全键抬起事件，防止组合键粘滞"
              disabled={!canControl}
              onclick={() => {
                if (canControl) sendImmediate([{ kind: "release_all" }]);
              }}
            >
              <Icon name="keyboard" size={12} />释放全部按键
            </button>
          {/if}

          <button type="button" class="btn btn-sm" onclick={() => void toggleFullscreen()}>
            <Icon name="maximize" size={12} />{isFullscreen ? "退出全屏" : "全屏"}
          </button>
        </div>
      </div>

      {#if isMobileMirrorSession}
        <div
          class="flex flex-wrap items-center gap-1.5 border-t border-[var(--line-2)] pt-2"
          role="toolbar"
          aria-label="移动端快捷操作栏"
          tabindex="-1"
          data-testid="mobile-quick-actions"
          onpointerdown={markToolbarPointerDown}
        >
          <span class="mr-1 inline-flex items-center gap-1 text-[11.5px] text-[var(--muted)]">
            <Icon name="smartphone" size={13} />手机控制
          </span>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.BACK)}
          >
            <Icon name="chevron-left" size={12} />返回
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.HOME)}
          >
            <Icon name="home" size={12} />主页
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.RECENTS)}
          >
            <Icon name="layers" size={12} />最近应用
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.ROTATE)}
          >
            <Icon name="rotate-cw" size={12} />旋转
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.VOLUME_DOWN)}
          >
            <Icon name="volume-down" size={12} />音量-
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={viewOnly}
            onclick={() => sendMobileDeviceAction(DEVICE_ACTION.VOLUME_UP)}
          >
            <Icon name="volume-up" size={12} />音量+
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary ml-auto"
            onclick={() =>
              void openPhoneMirrorWindow({
                peerId: activePeerId,
                peerName: activeDeviceName,
                width: stream.frameWidth || undefined,
                height: stream.frameHeight || undefined,
                autoAttach: true,
              })}
          >
            <Icon name="external-link" size={12} />弹出独立小窗
          </button>
        </div>
      {/if}

      <div class="flex flex-wrap items-center gap-3 border-t border-[var(--line-2)] pt-2 text-[11.5px] text-[var(--muted)]">
        <StatusIndicator status={sessionIndicator.tone} label={sessionIndicator.label} pingMs={status?.rtt_ms ?? null} />
        {#if active}
          <span class="badge badge-accent" data-testid="decoder-badge">{stream.decoderMode}</span>
        {/if}
        {#if status?.codec}
          <span class="badge uppercase">{status.codec}</span>
        {/if}
        {#if clipSyncMode}
          <span class="badge" data-testid="clip-sync-mode-badge">
            剪贴板：{clipSyncMode === "auto" ? "双向自动" : clipSyncMode === "manual" ? "仅手动" : "关闭"}
          </span>
        {/if}
        {#if stream.frameFreezeRecovering}
          <span class="badge badge-warn" data-testid="frame-freeze-indicator">画面流暂停 — 正在尝试恢复关键帧</span>
        {/if}
        {#if stream.frameWidth > 0 && stream.frameHeight > 0}
          <span class="mono">传输 {stream.frameWidth}×{stream.frameHeight}</span>
        {/if}
        {#if status?.screen_width && status?.screen_height}
          <span class="mono">桌面 {status.screen_width}×{status.screen_height}</span>
        {/if}
        {#if active}
          <span class="mono">{stream.measuredFps} FPS</span>
          <span class="mono">{measuredKbps} KB/s</span>

          <div class="relative" data-popover-root="1">
            <button
              type="button"
              class="btn btn-sm btn-ghost h-5 px-1.5 text-[11px]"
              aria-expanded={activePopover === "telemetry"}
              onclick={() => {
                activePopover = activePopover === "telemetry" ? null : "telemetry";
              }}
            >
              <Icon name="activity" size={11} />遥测详情
            </button>
            {#if activePopover === "telemetry"}
              <div
                class="menu absolute left-0 top-full z-40 mt-1 w-80 p-3 text-[11.5px]"
                role="dialog"
                aria-label="画面传输遥测详情"
                data-testid="telemetry-hud-popover"
              >
                <div class="grid grid-cols-2 gap-x-3 gap-y-1.5">
                  <span class="text-[var(--muted)]">解码通路</span>
                  <span class="mono text-right font-medium text-[var(--fg)]">{stream.decoderMode}</span>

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
          onpointerdown={markToolbarPointerDown}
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
          <span class="mono text-[11px] text-white/75">{stream.measuredFps} FPS</span>
          {#if status?.rtt_ms !== undefined && status?.rtt_ms !== null}
            <span class="mono text-[11px] text-white/75">{status.rtt_ms}ms</span>
          {/if}
          <span class="rounded-full bg-white/10 px-2 py-0.5 text-[10.5px] font-medium">{stream.decoderMode}</span>

          {@render displaySwitcher(true)}
          <select
            class="rounded-md border border-white/15 bg-white/10 px-2 py-1 text-[11px] text-white outline-none"
            aria-label="全屏画质预设"
            value={preset}
            disabled={busy}
            onchange={(e) => void onPresetChange((e.currentTarget as HTMLSelectElement).value)}
          >
            {#each PRESETS as p (p.value)}
              <option value={p.value} class="bg-[#151821] text-white">{p.label}</option>
            {/each}
          </select>
          {@render shortcutsDropdown("down", true)}

          <div class="relative" data-popover-root="1">
            <button
              type="button"
              class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
              aria-expanded={activePopover === "text"}
              onclick={() => {
                activePopover = activePopover === "text" ? null : "text";
              }}
            >
              <Icon name="edit" size={11} />键入文本
            </button>
            {#if activePopover === "text"}
              <div
                class="menu absolute right-0 top-full z-50 mt-1 w-72 p-2.5 text-[var(--fg)]"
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
                        void submitTextDraft();
                      }
                    }}
                  ></textarea>
                  <div class="flex justify-end gap-1.5">
                    <button type="button" class="btn btn-sm btn-ghost" onclick={() => (activePopover = null)}>关闭</button>
                    <button
                      type="button"
                      class="btn btn-sm btn-primary"
                      disabled={!textDraft || viewOnly || sendingTextDraft}
                      onclick={() => void submitTextDraft()}
                    >发送文本</button>
                  </div>
                </div>
              </div>
            {/if}
          </div>

          <label class="inline-flex items-center gap-1 text-[11px] text-white/85">
            <Switch checked={viewOnly} label="仅观看" onchange={toggleViewOnly} />
            <span>仅观看</span>
          </label>

          <label class="inline-flex items-center gap-1 text-[11px] text-white/85">
            <Switch checked={hideLocalCursor} label="隐藏光标" onchange={(v) => (hideLocalCursor = v)} />
            <span>隐藏光标</span>
          </label>

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            onclick={() => void requestKeyframe()}
          >
            <Icon name="refresh" size={11} />刷新画面
          </button>

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            onclick={() => void captureSnapshot()}
          >
            <Icon name="image" size={11} />截图
          </button>

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            onclick={() => void syncClipboard()}
          >
            <Icon name="clipboard" size={11} />同步剪贴板
          </button>

          {@render audioControl(true)}

          <button
            type="button"
            class="btn btn-sm bg-white/10 text-white hover:bg-white/20"
            disabled={!canControl}
            onclick={() => {
              if (canControl) sendImmediate([{ kind: "release_all" }]);
            }}
          >
            <Icon name="keyboard" size={11} />释放全部按键
          </button>

          <button
            type="button"
            class="btn btn-sm bg-rose-600/85 text-white hover:bg-rose-600"
            onclick={() => void stopSession()}
          >
            <Icon name="square" size={11} />断开控制
          </button>

          <button
            type="button"
            class="btn btn-sm bg-white/15 text-white hover:bg-white/25"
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
    class="panel relative flex w-full flex-1 flex-col overflow-auto touch-none bg-[#0b0e14] p-2 {isFullscreen
      ? 'h-full min-h-full rounded-none border-0'
      : 'min-h-[440px] h-[clamp(440px,calc(100vh-220px),100vh)]'} {canvasFocused
      ? 'ring-2 ring-[var(--accent)]'
      : ''}"
    ondragenter={(e) => fileDrop.onDragEnter(e)}
    ondragover={(e) => fileDrop.onDragOver(e)}
    ondragleave={() => fileDrop.onDragLeave()}
    ondrop={(e) => void fileDrop.onDrop(e)}
  >
    {#if linkState !== "live" || (!active && consecutiveTransportErrors >= 3)}
      <div data-testid="remote-fatal-recovery" class="mx-auto my-auto w-full max-w-[540px] z-30">
        <AgentErrorRecovery
          title={linkState !== "live" ? "后台 Daemon 连接已断开" : "远程桌面传输连续异常"}
          badge={linkDetail?.reason ?? (consecutiveTransportErrors >= 3 ? `errors:${consecutiveTransportErrors}` : linkState)}
          description={linkState !== "live"
            ? formatOfflineReason(linkDetail, linkState)
            : (lastStreamError || "连续多次状态或画面请求失败，请重新连接或重启后台服务。")}
          retryLabel="重新连接"
          resetLabel="重启后台服务"
          loading={busy || restartingDaemon}
          onretry={() => void reconnectSession()}
          onreset={() => void handleRestartDaemon()}
        />
      </div>
    {:else}
      {#if autoReconnectWaiting}
        <div
          data-testid="auto-reconnect-banner"
          class="mx-auto mb-3 w-full max-w-[680px] z-20"
        >
          <AlertBanner
            tone="warning"
            title="正在自动重连 (第 {autoReconnectAttempts + 1} 次)..."
            description="将按退避策略尝试恢复与 {activeDeviceName} 的远程桌面会话。"
          />
        </div>
      {/if}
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
                  <Icon name="desktop" size={12} />连接 {deviceDisplayName(d)}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {:else}
      {@const zoomDpr = typeof window !== "undefined" && window.devicePixelRatio > 0 ? window.devicePixelRatio : 1}
      <canvas
        bind:this={canvasEl}
        tabindex="0"
        data-remote-canvas="1"
        aria-label="{activeDeviceName} 远程桌面画布"
        class="m-auto block touch-none rounded border border-white/10 outline-none focus:ring-2 focus:ring-[var(--accent)] {panState
          ? 'cursor-grabbing'
          : spaceHeld
            ? 'cursor-grab'
            : hideLocalCursor && !viewOnly
              ? 'cursor-none'
              : 'cursor-default'} {fitToContainer ? 'max-h-full max-w-full object-contain' : ''}"
        style={fitToContainer
          ? "width: 100%; height: 100%; object-fit: contain;"
          : zoomBaseWidth > 0 && zoomBaseHeight > 0
            ? `width: ${Math.max(1, Math.round((zoomBaseWidth / zoomDpr) * (zoomPct / 100)))}px; height: ${Math.max(1, Math.round((zoomBaseHeight / zoomDpr) * (zoomPct / 100)))}px;`
            : undefined}
        onpointermove={onPointerMove}
        onmousedown={onMouseDown}
        onpointerdown={onPointerDown}
        onpointerup={onPointerUp}
        onpointercancel={onPointerCancel}
        onlostpointercapture={onLostPointerCapture}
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
        autocapitalize="off"
        autocomplete="off"
        spellcheck="false"
        class="pointer-events-none absolute h-px w-px opacity-0"
        style="left: {imeAnchorLeft}px; top: {imeAnchorTop}px;"
        onkeydown={(e) => onKeyEvent(e, true)}
        onkeyup={(e) => onKeyEvent(e, false)}
        oninput={(e) => {
          const inputEv = e as unknown as InputEvent;
          if (inputEv.isComposing || isImeComposing || !imeInputEl) return;
          const val = imeInputEl.value;
          imeInputEl.value = "";
          if (!val) return;
          const inputType = typeof inputEv.inputType === "string" ? inputEv.inputType : "";
          if (
            lastCompositionCommittedText &&
            (inputType === "insertCompositionText" || val === lastCompositionCommittedText) &&
            performance.now() - lastCompositionCommitAt < 80
          ) {
            lastCompositionCommittedText = "";
            return;
          }
          lastCompositionCommittedText = "";
          if (active && keyboardEnabled && !viewOnly) {
            sendImmediate([{ kind: "text", text: val }]);
          }
        }}
        oncompositionstart={() => (isImeComposing = true)}
        oncompositionend={onImeCompositionEnd}
        onfocus={() => (canvasFocused = true)}
        onblur={onCanvasFocusOut}
      ></textarea>

      {#if consecutiveTransportErrors >= 3}
        <div
          data-testid="remote-transient-recovery"
          role="status"
          aria-live="polite"
          class="pointer-events-auto absolute inset-x-4 bottom-4 z-25 mx-auto flex max-w-[520px] flex-wrap items-center justify-between gap-2 rounded-xl border border-amber-400/40 bg-[#151821]/92 px-3.5 py-2.5 text-xs text-white shadow-xl backdrop-blur-md"
        >
          <div class="min-w-0 flex-1">
            <div class="font-medium text-amber-200">画面拉取短暂异常（连续 {consecutiveTransportErrors} 次）</div>
            <div class="truncate text-[11px] text-white/75">{lastStreamError || "画布保持挂载，正在等待下一帧或点击恢复"}</div>
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            <button type="button" class="btn btn-sm" onclick={() => void requestKeyframe()}>刷新画面</button>
            <button type="button" class="btn btn-sm btn-primary" disabled={busy} onclick={() => void reconnectSession()}>重新连接</button>
          </div>
        </div>
      {/if}

      {#if fileDrop.dragOver}
        <div
          data-testid="remote-drop-overlay"
          class="pointer-events-none absolute inset-3 z-30 flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed border-[var(--accent)] bg-black/70 text-sm font-medium text-white backdrop-blur-xs"
        >
          <Icon name="upload" size={24} />
          <span>松开以发送文件到 {activeDeviceName}</span>
        </div>
      {/if}

      {#if fileDrop.sendingDropFiles}
        <div
          data-testid="remote-drop-progress"
          role="status"
          aria-live="polite"
          class="pointer-events-auto absolute bottom-4 right-4 z-30 flex max-w-[calc(100%-32px)] items-center gap-2 rounded-lg border border-white/15 bg-[#151821]/90 px-3 py-1.5 text-xs font-medium text-white shadow-lg backdrop-blur-md"
        >
          <Icon name="upload" size={14} class="shrink-0" />
          <span class="truncate">
            {#if fileDrop.activeTransfer}
              {fileDrop.activeTransfer.filename} · {bytes(fileDrop.activeTransfer.transferred)} / {bytes(fileDrop.activeTransfer.total)} ({fileDrop.percent}%)
            {:else if fileDrop.totalBytes > 0}
              发送中：{bytes(fileDrop.sentBytes)} / {bytes(fileDrop.totalBytes)} ({fileDrop.percent}%)
            {:else}
              正在准备并发送文件到 {activeDeviceName}…
            {/if}
            {#if fileDrop.queuedCount > 0}（队列 +{fileDrop.queuedCount}）{/if}
          </span>
          {#if fileDrop.canCancel}
            <button
              type="button"
              class="btn btn-sm btn-text shrink-0 text-red-300 hover:text-red-200"
              data-testid="remote-drop-cancel"
              onclick={() => void fileDrop.cancelActiveTransfers()}
            >
              取消
            </button>
          {/if}
        </div>
      {/if}

      {#if stream.frameSeq === 0 && !errorBanner}
        <div class="pointer-events-none absolute inset-0 flex items-center justify-center bg-black/55 text-xs text-white/80">
          正在请求 {activeDeviceName} 的画面流…
        </div>
      {/if}
    {/if}
    {/if}
  </div>
</div>
