<!-- 已查 awesome-ui v3.19.0 registry 无对应领域专属实时视频投屏小窗组件，周边控件全部复用 client/src/lib/ui 对应组件 -->
<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type { Device, RemoteInputItem, RemoteSessionAudioStatus, RemoteSessionStatus } from "../lib/api/gen/api";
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
    WheelAccumulator,
  } from "../lib/remote/keymap";
  import { createPeerFileDrop } from "../lib/remote/fileDrop.svelte";
  import { createRemoteVideoStream } from "../lib/remote/videoStream.svelte";
  import {
    computeAspectLockedWindowSize,
    computePhoneMirrorMaxBounds,
    computePhoneMirrorResize,
    createPinchCoalescer,
    DEVICE_ACTION,
    loadPhoneMirrorSensitivity,
    matchPhoneMirrorSensitivityPreset,
    parsePhoneMirrorHash,
    PHONE_DRAG_SENSITIVITY_MAX,
    PHONE_DRAG_SENSITIVITY_MIN,
    PHONE_MIRROR_SENSITIVITY_PRESETS,
    PHONE_WHEEL_SENSITIVITY_MAX,
    PHONE_WHEEL_SENSITIVITY_MIN,
    PHONE_WHEEL_STEP_PX,
    savePhoneMirrorSensitivity,
    scalePhoneDragPoint,
    scalePhoneWheelDeltas,
    TOUCH_ACTION,
  } from "../lib/remote/phoneMirror";
  import { WebCodecsH264Player } from "../lib/remote/webcodecs";
  import {
    closePhoneMirrorWindow,
    getLinkState,
    listenMirrorPeer,
    resizePhoneMirrorWindow,
    setPhoneMirrorAlwaysOnTop,
  } from "../lib/shell/bridge";
  import { takePendingMirrorPeer } from "../lib/transport/tauri";
  import type { LinkState, Transport } from "../lib/transport/transport";
  import Icon from "../lib/ui/Icon.svelte";
  import SegmentedControl from "../lib/ui/SegmentedControl.svelte";
  import { pushToast } from "../lib/ui/toast";

  let { api, transport }: { api: Api; transport: Transport } = $props();

  const initialHash = parsePhoneMirrorHash(typeof location !== "undefined" ? location.hash : "");

  let targetPeerId = $state(initialHash.peerId);
  let targetPeerName = $state(initialHash.peerName);
  let targetAutoAttach = $state(initialHash.autoAttach);
  let peerSwitchSeq = $state(0);

  let devicesById = $state.raw<Map<string, Device>>(new Map());
  let linkState = $state<LinkState>("live");
  let status = $state<RemoteSessionStatus | null>(null);
  let busy = $state(false);
  let sessionGen = $state(0);
  let streamError = $state<string | null>(null);
  let airplayStopped = $state(false);
  let airplayStopNote = $state<string | null>(null);
  let pageHidden = $state(typeof document !== "undefined" ? document.hidden : false);

  let alwaysOnTop = $state(true);
  let scrcpyShortcuts = $state(true);
  let touchMode = $state(false);
  const initialSens = loadPhoneMirrorSensitivity();
  let wheelSensitivity = $state(initialSens.wheel);
  let dragSensitivity = $state(initialSens.drag);
  let sensitivityOpen = $state(false);
  let audioMuted = $state(false);
  let audioAvailable = $state(true);
  let audioBackend = $state("");
  let audioFramesRx = $state(0);
  let audioBusy = $state(false);
  let preset = $state("smooth");
  let presetBusy = $state(false);
  let measuredKbps = $state(0);
  let canvasFocused = $state(false);
  let textOpen = $state(false);
  let textDraft = $state("");
  let sendingTextDraft = $state(false);
  let moreOpen = $state(false);
  let compactHeader = $state(
    typeof window !== "undefined" && window.innerWidth > 0 ? window.innerWidth < 520 : false,
  );
  let imeAnchorLeft = $state(8);
  let imeAnchorTop = $state(8);

  const MIRROR_PRESETS = [
    { value: "auto", label: "自适应" },
    { value: "smooth", label: "流畅" },
    { value: "balanced", label: "均衡" },
    { value: "sharp", label: "清晰" },
  ] as const;

  let topBarEl = $state<HTMLElement | null>(null);
  let stageWrapEl = $state<HTMLDivElement | null>(null);
  let bottomBarEl = $state<HTMLElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let imeInputEl = $state<HTMLTextAreaElement | null>(null);

  const MOUSE_BUTTON_MASKS = [1, 2, 4, 8, 16] as const;
  let sessionEpoch = 0;
  let autoClosing = false;
  let prevLinkState: LinkState = "live";
  let cachedCanvasBox: { left: number; top: number; width: number; height: number } | null = null;
  let activeTouchPointerId: number | null = null;
  // Bitmask of held mouse buttons (`1 | 2 | 4 | 8 | 16`) whose matching
  // `button up` is still in flight on `heldMousePointerId`.
  let heldMouseButtons = 0;
  let heldMousePointerId: number | null = null;
  let releasingCaptureOnUp = false;
  let dragAnchor: { x: number; y: number } | null = null;
  let dragLastMapped: { x: number; y: number } | null = null;
  let isImeComposing = false;
  let imeCommitSuppressUntil = 0;
  let lastCompositionCommittedText = "";
  let lastCompositionCommitAt = 0;
  const IME_COMMIT_SUPPRESS_CODES = new Set<string>(["Space", "Enter", "NumpadEnter"]);
  const wheelAcc = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);
  const pinchCoalescer = createPinchCoalescer((events) => sendImmediate(events));

  let lastVideoW = 0;
  let lastVideoH = 0;
  let prevTelemetryRxBytes = 0;
  let prevTelemetryAtMs = 0;
  let expectedSelfResize: { w: number; h: number; expiresAt: number } | null = null;
  let toolbarPointerDown = false;
  let toolbarPointerTimer: ReturnType<typeof setTimeout> | null = null;
  let airplayMissingBinary = $state(false);
  let lastKnownWinW = typeof window !== "undefined" ? window.innerWidth : 360;
  let lastKnownWinH = typeof window !== "undefined" ? window.innerHeight : 824;
  let resizeTimer: ReturnType<typeof setTimeout> | null = null;

  function markToolbarPointerDown(e: Event) {
    const t = e.target;
    if (!(t instanceof Element) || !t.closest("button, select")) return;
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
        releaseInputOnFocusLoss();
      }
    }, 120);
  }

  const active = $derived(Boolean(status?.active));
  const activePeerId = $derived((status?.active && status.peer_id) || targetPeerId);
  const isAirPlay = $derived(activePeerId === "airplay");
  const readOnly = $derived(isAirPlay || status?.allow_control === false);
  const canControl = $derived(active && !readOnly);
  const audioReceiving = $derived(active && audioAvailable && !audioMuted && audioFramesRx > 0);
  const activeSensitivityPreset = $derived(
    matchPhoneMirrorSensitivityPreset({ wheel: wheelSensitivity, drag: dragSensitivity }),
  );
  const sensitivityPresetOptions = $derived(
    activeSensitivityPreset === "custom"
      ? [
          { value: "low", label: "低敏" },
          { value: "normal", label: "标准" },
          { value: "fast", label: "灵敏" },
          { value: "custom", label: "自定义" },
        ]
      : [
          { value: "low", label: "低敏" },
          { value: "normal", label: "标准" },
          { value: "fast", label: "灵敏" },
        ],
  );
  const displayPeerName = $derived.by(() => {
    const dev = activePeerId ? devicesById.get(activePeerId) : undefined;
    if (dev) return deviceDisplayName(dev);
    return targetPeerName || (isAirPlay ? "AirPlay 2" : activePeerId) || "手机投屏";
  });
  const stream = createRemoteVideoStream({
    getApi: () => api,
  });

  const fileDrop = createPeerFileDrop({
    getApi: () => api,
    getPeerId: () => activePeerId,
    isEnabled: () => Boolean(activePeerId) && !isAirPlay,
    onSent: notifySentToPhone,
  });

  const preferH264 = $derived(
    WebCodecsH264Player.isSupported() && !stream.webcodecsFallback && status?.codec !== "zstd",
  );
  const statusDotState = $derived.by(() => {
    if (linkState === "offline" || streamError) return "error";
    if (active && stream.frameSeq > 0) return "online";
    if (airplayStopped) return "offline";
    return "connecting";
  });

  let lastInputErrorAt = 0;
  const inputQueue = new RemoteInputQueue({
    send: (events) => api.sendRemoteInput({ events }),
    isActive: () => canControl,
    canSendMove: () => canControl && !touchMode,
    onError: () => {
      const now = performance.now();
      if (now - lastInputErrorAt >= 5000) {
        lastInputErrorAt = now;
        pushToast("控制指令发送失败，请检查投屏连接与手机无障碍权限", "warning", 3500);
      }
    },
  });

  function currentChromeHeight(): number {
    const topH = topBarEl?.offsetHeight ?? 36;
    const botH = bottomBarEl?.offsetHeight ?? 44;
    const sum = topH + botH;
    return sum > 0 ? sum : 80;
  }

  function clearInputQueueState() {
    inputQueue.clear();
    wheelAcc.reset();
    pinchCoalescer.reset();
    activeTouchPointerId = null;
    heldMouseButtons = 0;
    heldMousePointerId = null;
    dragAnchor = null;
    dragLastMapped = null;
  }

  function updateImeAnchor(clientX: number, clientY: number) {
    if (!stageWrapEl) return;
    const rect = stageWrapEl.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const maxL = Math.max(8, Math.round(rect.width - 24));
    const maxT = Math.max(8, Math.round(rect.height - 24));
    imeAnchorLeft = Math.max(8, Math.min(maxL, Math.round(clientX - rect.left)));
    imeAnchorTop = Math.max(8, Math.min(maxT, Math.round(clientY - rect.top)));
  }

  async function submitTextDraft() {
    const text = textDraft;
    if (!text || !canControl || sendingTextDraft) return;
    sendingTextDraft = true;
    try {
      await api.sendRemoteInput({ events: [{ kind: "text", text }] });
      textDraft = "";
      textOpen = false;
      pushToast("已发送文本到手机", "success");
      focusStageInput();
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    } finally {
      sendingTextDraft = false;
    }
  }

  function applySensitivity(nextWheel: number, nextDrag: number) {
    const saved = savePhoneMirrorSensitivity({ wheel: nextWheel, drag: nextDrag });
    wheelSensitivity = saved.wheel;
    dragSensitivity = saved.drag;
    wheelAcc.reset();
  }

  function selectSensitivityPreset(preset: string) {
    if (preset === "low" || preset === "normal" || preset === "fast") {
      const target = PHONE_MIRROR_SENSITIVITY_PRESETS[preset];
      applySensitivity(target.wheel, target.drag);
    }
  }

  function sendImmediate(events: RemoteInputItem[]) {
    if (!canControl) return;
    inputQueue.enqueue(events);
  }

  function focusStageInput() {
    if (!canControl) return;
    const target = imeInputEl ?? canvasEl;
    if (!target) return;
    try {
      target.focus({ preventScroll: true });
    } catch {
      target.focus();
    }
  }

  function focusCanvasForPress() {
    if (!canControl || !canvasEl) return;
    try {
      canvasEl.focus({ preventScroll: true });
    } catch {
      canvasEl.focus();
    }
  }

  function isPressHeld(pointerId?: number): boolean {
    if (pointerId === undefined) return heldMouseButtons !== 0 || activeTouchPointerId !== null;
    return (heldMouseButtons !== 0 && heldMousePointerId === pointerId) || activeTouchPointerId === pointerId;
  }

  function releaseMouseButtons(
    dropMask: number,
    pt: { x: number; y: number } | null,
    allowRefocus = true,
  ) {
    const toRelease = heldMouseButtons & dropMask;
    if (toRelease === 0) return;
    heldMouseButtons &= ~toRelease;

    const batch: RemoteInputItem[] = [];
    if ((toRelease & 1) !== 0 && dragAnchor !== null) {
      const finalPt = pt ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity) : dragLastMapped;
      dragAnchor = null;
      dragLastMapped = null;
      if (finalPt) batch.push({ kind: "move", x: finalPt.x, y: finalPt.y });
    } else if (pt) {
      const movePt = dragAnchor !== null ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity) : pt;
      if (dragAnchor !== null) dragLastMapped = movePt;
      batch.push({ kind: "move", x: movePt.x, y: movePt.y });
    }

    for (const mask of MOUSE_BUTTON_MASKS) {
      if ((toRelease & mask) !== 0) {
        batch.push({ kind: "button", mask, down: false });
      }
    }
    sendImmediate(batch);

    if (heldMouseButtons === 0) {
      const ptrId = heldMousePointerId;
      heldMousePointerId = null;
      if (ptrId !== null && activeTouchPointerId === null) {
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
      if (
        allowRefocus &&
        activeTouchPointerId === null &&
        typeof document !== "undefined" &&
        document.activeElement === canvasEl
      ) {
        focusStageInput();
      }
    }
  }

  /**
   * Close a press whose `pointerup` the WebView never delivered (observed as
   * WKWebView on macOS): send matching `button up` / touch `UP` at the last
   * mapped point so the phone never keeps a finger/button held down, and
   * drop pointer capture so later clicks hit-test normally again.
   */
  function releaseStalePress(allowRefocus = true) {
    if (heldMouseButtons === 0 && activeTouchPointerId === null) return;
    inputQueue.cancelPendingMove();

    if (heldMouseButtons !== 0) {
      releaseMouseButtons(heldMouseButtons, null, false);
    }

    if (activeTouchPointerId !== null) {
      const touchId = activeTouchPointerId;
      const lastPt = dragLastMapped;
      activeTouchPointerId = null;
      dragAnchor = null;
      dragLastMapped = null;
      try {
        if (canvasEl?.hasPointerCapture(touchId)) {
          releasingCaptureOnUp = true;
          canvasEl.releasePointerCapture(touchId);
        }
      } catch {
        // ignore
      } finally {
        releasingCaptureOnUp = false;
      }
      sendImmediate([
        { kind: "touch", pointer_id: 0, action: TOUCH_ACTION.UP, x: lastPt?.x ?? 5000, y: lastPt?.y ?? 5000, pressure: 0 },
      ]);
    }

    if (allowRefocus && typeof document !== "undefined" && document.activeElement === canvasEl) {
      focusStageInput();
    }
  }

  function sendDeviceAction(action: number, refocusStage = true) {
    if (!canControl) return;
    releaseStalePress(false);
    sendImmediate([{ kind: "device_action", action }]);
    if (refocusStage) focusStageInput();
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
    if (stream.frameWidth > 0 && stream.frameHeight > 0) {
      return computeContainRect(cachedCanvasBox, stream.frameWidth, stream.frameHeight);
    }
    return cachedCanvasBox;
  }

  function applyVideoAspectResize(videoW: number, videoH: number) {
    if (typeof window === "undefined" || videoW <= 0 || videoH <= 0) return;
    if (videoW === lastVideoW && videoH === lastVideoH) return;
    const prevW = lastVideoW;
    const prevH = lastVideoH;
    lastVideoW = videoW;
    lastVideoH = videoH;

    if (resizeTimer !== null) {
      clearTimeout(resizeTimer);
      resizeTimer = null;
    }

    const curW = window.innerWidth || 360;
    const curH = window.innerHeight || 824;
    const next = computePhoneMirrorResize({
      videoW,
      videoH,
      prevVideoW: prevW,
      prevVideoH: prevH,
      curWinW: curW,
      curWinH: curH,
      chromeH: currentChromeHeight(),
    });

    if (Math.abs(next.width - curW) > 6 || Math.abs(next.height - curH) > 6) {
      expectedSelfResize = {
        w: Math.round(next.width),
        h: Math.round(next.height),
        expiresAt: Date.now() + 1500,
      };
      lastKnownWinW = next.width;
      lastKnownWinH = next.height;
      void resizePhoneMirrorWindow(next.width, next.height);
    }
  }

  function handleAirPlayStopped(note?: string | null) {
    sessionEpoch += 1;
    clearInputQueueState();
    status = null;
    streamError = null;
    stream.resetMetrics({ resetWebcodecsFallback: true });
    lastVideoW = 0;
    lastVideoH = 0;
    stream.release(canvasEl, "clear");
    airplayStopped = true;
    airplayStopNote = note?.trim() || null;
  }

  async function verifyAirPlayTeardown() {
    if (!isAirPlay) return;
    const [airplaySt, rs] = await Promise.all([
      api.airplayStatus().catch(() => null),
      api.remoteSession().catch(() => null),
    ]);
    if (!isAirPlay) return;
    if (airplaySt && !airplaySt.running) {
      handleAirPlayStopped(airplaySt.last_error);
      return;
    }
    if (rs && (!rs.active || rs.phase === "idle" || rs.peer_id !== "airplay")) {
      handleAirPlayStopped(airplaySt?.last_error);
    }
  }

  function releaseCanvasAndDecoder() {
    if (resizeTimer !== null) {
      clearTimeout(resizeTimer);
      resizeTimer = null;
    }
    stream.release(canvasEl, "zero");
    cachedCanvasBox = null;
    clearInputQueueState();
  }

  async function handleRemoteMirrorEnded() {
    if (autoClosing || isAirPlay) return;
    autoClosing = true;
    sessionEpoch += 1;
    releaseCanvasAndDecoder();
    status = null;
    stream.resetMetrics();
    lastVideoW = 0;
    lastVideoH = 0;
    streamError = null;
    sensitivityOpen = false;
    await closePhoneMirrorWindow();
  }

  function applyRemoteAudioStatus(st: Partial<RemoteSessionAudioStatus> | null | undefined) {
    if (!st || typeof st !== "object") return;
    if (typeof st.muted === "boolean") audioMuted = st.muted;
    if (typeof st.available === "boolean") audioAvailable = st.available;
    if (typeof st.backend === "string") audioBackend = st.backend;
    if (typeof st.frames_rx === "number" && Number.isFinite(st.frames_rx)) {
      audioFramesRx = st.frames_rx;
    }
  }

  function updateLiveTelemetry(rs: RemoteSessionStatus) {
    status = rs;
    if (typeof rs.preset === "string" && rs.preset) {
      preset = rs.preset;
    }
    const now = Date.now();
    const curBytes = typeof rs.rx_bytes === "number" ? rs.rx_bytes : 0;
    if (prevTelemetryAtMs > 0 && now > prevTelemetryAtMs && curBytes >= prevTelemetryRxBytes) {
      const dtSec = (now - prevTelemetryAtMs) / 1000;
      measuredKbps = Math.round((curBytes - prevTelemetryRxBytes) / 1024 / dtSec);
    }
    prevTelemetryRxBytes = curBytes;
    prevTelemetryAtMs = now;
  }

  async function verifyRemoteMirrorEnded(expectedPeerId: string) {
    if (autoClosing || isAirPlay || busy || !active) return;
    const rs = await api.remoteSession().catch(() => null);
    if (autoClosing || isAirPlay || busy || !active || !rs) return;
    if (
      !rs.active ||
      rs.phase === "idle" ||
      (expectedPeerId && rs.peer_id && rs.peer_id !== expectedPeerId) ||
      rs.direction === "standard"
    ) {
      await handleRemoteMirrorEnded();
      return;
    }
    updateLiveTelemetry(rs);
    void api.getRemoteSessionAudio().then(applyRemoteAudioStatus).catch(() => {});
  }

  function attachSession(nextStatus: RemoteSessionStatus) {
    status = nextStatus;
    if (typeof nextStatus.preset === "string" && nextStatus.preset) {
      preset = nextStatus.preset;
    }
    prevTelemetryRxBytes = typeof nextStatus.rx_bytes === "number" ? nextStatus.rx_bytes : 0;
    prevTelemetryAtMs = Date.now();
    measuredKbps = 0;
    if (nextStatus.allow_control === false || nextStatus.peer_id === "airplay") {
      clearInputQueueState();
    }
    if (nextStatus.active) {
      airplayStopped = false;
      airplayStopNote = null;
      streamError = nextStatus.stream_error?.trim() || null;
      sessionGen += 1;
      void api.screenKeyframe().catch(() => {});
      void api
        .getRemoteSessionAudio()
        .then(applyRemoteAudioStatus)
        .catch(() => {});
      if (nextStatus.allow_control !== false && nextStatus.peer_id !== "airplay") {
        queueMicrotask(() => focusStageInput());
      }
    } else if (nextStatus.stream_error?.trim()) {
      streamError = nextStatus.stream_error.trim();
    }
  }

  async function connectToTarget(peerId: string, autoAttach: boolean) {
    if (!peerId) {
      streamError = "未指定投屏设备";
      return;
    }
    const epoch = ++sessionEpoch;
    autoClosing = false;
    busy = true;
    clearInputQueueState();
    stream.resetMetrics({ resetWebcodecsFallback: true });
    lastVideoW = 0;
    lastVideoH = 0;
    streamError = null;
    airplayStopped = false;
    airplayStopNote = null;

    try {
      if (autoAttach) {
        const existing = await api.remoteSession().catch(() => null);
        if (epoch !== sessionEpoch) return;
        if (existing?.active && existing.peer_id === peerId) {
          attachSession(existing);
          return;
        }
        await new Promise((r) => setTimeout(r, 250));
        if (epoch !== sessionEpoch) return;
        const retried = await api.remoteSession().catch(() => null);
        if (epoch !== sessionEpoch) return;
        if (retried?.active && retried.peer_id === peerId) {
          attachSession(retried);
          return;
        }
      }

      if (peerId === "airplay") {
        let airplaySt = await api.airplayStatus();
        if (epoch !== sessionEpoch) return;
        airplayMissingBinary = !airplaySt.available;
        if (!airplaySt.available) {
          status = null;
          streamError =
            airplaySt.last_error?.trim() ||
            "未检测到 uxplay 接收器：请先安装 uxplay 并将其加入系统 PATH，或在「设备 → AirPlay 2 接收器」中指定可执行文件路径。";
          return;
        }
        if (!airplaySt.running) {
          airplaySt = await api.startAirplay();
          if (epoch !== sessionEpoch) return;
          airplayMissingBinary = !airplaySt.available;
        }
        if (!airplaySt.running) {
          status = null;
          streamError = airplaySt.last_error?.trim() || "AirPlay 2 接收器未运行";
          return;
        }
        const currentSession = await api.remoteSession().catch(() => null);
        if (epoch !== sessionEpoch) return;
        if (currentSession?.active && currentSession.peer_id === "airplay") {
          attachSession(currentSession);
          return;
        }
        status = null;
        streamError = null;
        return;
      }

      const started = await api.startRemoteSession({
        peer: peerId,
        preset: "smooth",
        embedded_viewer: true,
      });
      if (epoch !== sessionEpoch) return;
      attachSession(started);
    } catch (err) {
      if (epoch !== sessionEpoch) return;
      const msg = err instanceof Error ? err.message : String(err);
      if (/already active/i.test(msg)) {
        const existing = await api.remoteSession().catch(() => null);
        if (epoch !== sessionEpoch) return;
        if (existing?.active && existing.peer_id === peerId) {
          attachSession(existing);
          return;
        }
      }
      status = null;
      streamError = msg;
    } finally {
      if (epoch === sessionEpoch) {
        busy = false;
      }
    }
  }

  function pressChordedMouseButtons(
    addMask: number,
    pt: { x: number; y: number } | null,
  ) {
    if (!canControl || touchMode || heldMouseButtons === 0) return;
    const allowedMask = scrcpyShortcuts ? (1 | 8 | 16) : (1 | 2 | 4 | 8 | 16);
    const toPress = addMask & ~heldMouseButtons & allowedMask;
    if (toPress === 0) return;
    const batch: RemoteInputItem[] = [];
    if (pt) {
      const movePt = dragAnchor !== null ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity) : pt;
      if ((toPress & 1) !== 0 && dragAnchor === null) {
        dragAnchor = { x: pt.x, y: pt.y };
        dragLastMapped = { x: pt.x, y: pt.y };
      } else if (dragAnchor !== null) {
        dragLastMapped = movePt;
      }
      batch.push({ kind: "move", x: movePt.x, y: movePt.y });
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
    if (!canControl || !canvasEl || touchMode || heldMouseButtons === 0) return;
    const mask = buttonMaskOf(e.button);
    if (mask === null || (e.buttons & mask) === 0 || (heldMouseButtons & mask) !== 0) return;
    e.preventDefault();
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    pressChordedMouseButtons(mask, pt);
  }

  function onPointerMove(e: PointerEvent) {
    if (!canControl || !canvasEl) return;
    // A move reporting a held button no longer pressed means its release was
    // lost; close only the dropped button(s) before treating the move as hover.
    if (heldMouseButtons !== 0 && (e.pointerType !== "touch" || heldMousePointerId === e.pointerId)) {
      const dropped = heldMouseButtons & ~e.buttons;
      if (dropped !== 0) {
        releaseMouseButtons(dropped, null, true);
      }
    }
    if (activeTouchPointerId === e.pointerId && e.buttons === 0) {
      releaseStalePress(true);
    }
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (!touchMode && heldMouseButtons !== 0 && (e.pointerType !== "touch" || heldMousePointerId === e.pointerId)) {
      const added = e.buttons & ~heldMouseButtons;
      if (added !== 0) {
        pressChordedMouseButtons(added, pt);
      }
    }
    if (!pt) return;
    if (touchMode) {
      if (activeTouchPointerId === e.pointerId) {
        const mapped = dragAnchor ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity) : pt;
        dragLastMapped = mapped;
        sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.MOVE, x: mapped.x, y: mapped.y, pressure: 1 }]);
      }
      return;
    }
    if (dragAnchor !== null) {
      const mapped = scalePhoneDragPoint(dragAnchor, pt, dragSensitivity);
      dragLastMapped = mapped;
      inputQueue.scheduleMove(mapped.x, mapped.y);
    } else {
      inputQueue.scheduleMove(pt.x, pt.y);
    }
  }

  function onPointerDown(e: PointerEvent) {
    if (!canControl || !canvasEl) return;
    if (scrcpyShortcuts && e.button === 2) {
      e.preventDefault();
      sendDeviceAction(DEVICE_ACTION.BACK, true);
      return;
    }
    if (scrcpyShortcuts && e.button === 1) {
      e.preventDefault();
      sendDeviceAction(DEVICE_ACTION.HOME, true);
      return;
    }

    const rect = canvasContentRect(true);
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (!pt) return;
    updateImeAnchor(e.clientX, e.clientY);

    const mask = buttonMaskOf(e.button);
    // Never stack a second press on top of one whose release was lost, while
    // allowing chorded multi-button mouse presses on the same pointerId.
    if (touchMode) {
      if (isPressHeld()) {
        releaseStalePress(false);
      }
    } else {
      if (activeTouchPointerId !== null || (heldMousePointerId !== null && heldMousePointerId !== e.pointerId)) {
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
    }

    // Keep the editable IME bridge unfocused while the press is in flight:
    // macOS WKWebView routes mouse events through the active input method
    // while an editable element has focus, which can swallow the mouseup.
    // The IME bridge is re-focused once the press completes.
    focusCanvasForPress();
    inputQueue.cancelPendingMove();
    try {
      canvasEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore synthetic events
    }

    if (touchMode) {
      e.preventDefault();
      activeTouchPointerId = e.pointerId;
      dragAnchor = { x: pt.x, y: pt.y };
      dragLastMapped = { x: pt.x, y: pt.y };
      sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.DOWN, x: pt.x, y: pt.y, pressure: 1 }]);
      return;
    }

    const batch: RemoteInputItem[] = [{ kind: "move", x: pt.x, y: pt.y }];
    if (mask !== null) {
      e.preventDefault();
      heldMousePointerId = e.pointerId;
      heldMouseButtons |= mask;
      if (mask === 1) {
        dragAnchor = { x: pt.x, y: pt.y };
        dragLastMapped = { x: pt.x, y: pt.y };
      }
      batch.push({ kind: "button", mask, down: true });
    }
    sendImmediate(batch);
  }

  function onPointerUp(e: PointerEvent) {
    if (!canControl || !canvasEl) return;
    const mask = buttonMaskOf(e.button);
    if (scrcpyShortcuts && (e.button === 2 || e.button === 1) && (mask === null || (heldMouseButtons & mask) === 0)) {
      e.preventDefault();
      if (!isPressHeld()) {
        focusStageInput();
      }
      return;
    }
    inputQueue.cancelPendingMove();
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;

    if (touchMode) {
      if (activeTouchPointerId === e.pointerId) {
        const finalPt = pt
          ? (dragAnchor ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity) : pt)
          : dragLastMapped;
        activeTouchPointerId = null;
        dragAnchor = null;
        dragLastMapped = null;
        e.preventDefault();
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
        }
        const tx = finalPt?.x ?? 5000;
        const ty = finalPt?.y ?? 5000;
        sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.UP, x: tx, y: ty, pressure: 0 }]);
        if (heldMouseButtons === 0) {
          focusStageInput();
        }
      } else if (heldMouseButtons === 0 && activeTouchPointerId === null) {
        focusStageInput();
      }
      return;
    }

    if (mask !== null && (heldMouseButtons & mask) !== 0) {
      e.preventDefault();
      releaseMouseButtons(mask, pt, true);
      return;
    }

    if (heldMouseButtons === 0 && activeTouchPointerId === null) {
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
      focusStageInput();
    }
  }

  function onLostPointerCapture(e: PointerEvent) {
    // A capture loss while the press is still held (outside our own release
    // in onPointerUp) means the WebView dropped the release.
    if (releasingCaptureOnUp || !canControl || !isPressHeld(e.pointerId)) return;
    releaseStalePress(true);
  }

  function onPointerCancel(e: PointerEvent) {
    if (!canvasEl) return;
    inputQueue.cancelPendingMove();
    heldMouseButtons = 0;
    heldMousePointerId = null;
    dragAnchor = null;
    dragLastMapped = null;
    const wasTouchCancel = touchMode && activeTouchPointerId === e.pointerId;
    if (wasTouchCancel) {
      activeTouchPointerId = null;
    }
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
    if (!canControl) return;
    if (wasTouchCancel) {
      sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.CANCEL, x: 5000, y: 5000, pressure: 0 }]);
      return;
    }
    sendImmediate([{ kind: "release_all" }]);
  }

  function onWheel(e: WheelEvent) {
    if (!canControl) return;
    e.preventDefault();
    if (e.ctrlKey || e.metaKey) {
      const rect = canvasContentRect();
      const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
      const cx = pt?.x ?? 5000;
      const cy = pt?.y ?? 5000;
      pinchCoalescer.push(cx, cy, e.deltaY);
      return;
    }
    const scaled = scalePhoneWheelDeltas(e.deltaX, e.deltaY, e.deltaMode, wheelSensitivity);
    const delta = wheelAcc.push(scaled.dx, scaled.dy, 0);
    if (delta) {
      sendImmediate([{ kind: "wheel", dx: delta.dx, dy: delta.dy }]);
    }
  }

  function onKeyEvent(e: KeyboardEvent, down: boolean) {
    if (!canControl) return;
    if (imeCommitSuppressUntil > 0) {
      if (performance.now() <= imeCommitSuppressUntil && IME_COMMIT_SUPPRESS_CODES.has(e.code)) {
        if (!down) imeCommitSuppressUntil = 0;
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      imeCommitSuppressUntil = 0;
    }

    if (e.isComposing || isImeComposing || e.keyCode === 229 || e.key === "Process") {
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
    if (text && canControl) {
      sendImmediate([{ kind: "text", text }]);
    }
    if (
      !isPressHeld() &&
      (typeof document === "undefined" || document.activeElement === imeInputEl || document.activeElement === canvasEl)
    ) {
      focusStageInput();
    }
  }

  function releaseInputOnFocusLoss() {
    wheelAcc.reset();
    heldMouseButtons = 0;
    heldMousePointerId = null;
    dragAnchor = null;
    dragLastMapped = null;
    const hadTouch = activeTouchPointerId !== null;
    activeTouchPointerId = null;
    if (!canControl) return;
    const batch: RemoteInputItem[] = [];
    if (touchMode && hadTouch) {
      batch.push({ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.CANCEL, x: 5000, y: 5000, pressure: 0 });
    }
    batch.push({ kind: "release_all" });
    sendImmediate(batch);
  }

  function onCanvasFocusOut(e: FocusEvent) {
    const next = e.relatedTarget as Node | null;
    if (
      toolbarPointerDown ||
      (next &&
        (next === canvasEl ||
          next === imeInputEl ||
          (next instanceof HTMLButtonElement && (bottomBarEl?.contains(next) || topBarEl?.contains(next)))))
    ) {
      return;
    }
    isImeComposing = false;
    canvasFocused = false;
    releaseInputOnFocusLoss();
  }

  async function toggleAlwaysOnTop() {
    const next = !alwaysOnTop;
    alwaysOnTop = next;
    await setPhoneMirrorAlwaysOnTop(next);
  }

  async function toggleAudioMute() {
    if (audioBusy || !audioAvailable) return;
    audioBusy = true;
    const nextMuted = !audioMuted;
    try {
      const res = await api.patchRemoteSessionAudio({ muted: nextMuted });
      applyRemoteAudioStatus({ ...res, muted: typeof res?.muted === "boolean" ? res.muted : nextMuted });
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    } finally {
      audioBusy = false;
    }
  }

  async function requestKeyframe() {
    if (!active) return;
    try {
      await stream.requestKeyframe();
      pushToast("已请求刷新画面", "info");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    }
  }

  async function syncClipboard() {
    if (!active) return;
    try {
      await api.syncClip(activePeerId ? { peer: activePeerId } : {});
      pushToast("已发送剪贴板同步请求", "success");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    }
  }

  async function onPresetChange(nextPreset: string) {
    if (!active || presetBusy) return;
    const prevPreset = preset;
    preset = nextPreset;
    presetBusy = true;
    try {
      const nextStatus = await api.patchRemotePreset({ preset: nextPreset });
      status = nextStatus;
      if (nextStatus?.preset) preset = nextStatus.preset;
      if (nextPreset !== "lossless" && stream.webcodecsFallback) {
        stream.clearFallback();
        sessionGen += 1;
      }
      pushToast("画质预设已切换", "success");
    } catch (err) {
      preset = prevPreset;
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    } finally {
      presetBusy = false;
    }
  }

  async function captureSnapshot() {
    await stream.captureSnapshot({
      canvas: canvasEl,
      peerId: activePeerId,
      active,
      filenamePrefix: "tetherly-phone",
      canvasFirst: "always",
      canvasToast: "已保存手机截屏 (PNG)",
      serverToast: "已保存手机截屏 (PNG)",
      emptyWarning: "当前暂无可保存的画面帧",
    });
  }

  function notifySentToPhone(names: string[]) {
    if (names.length === 0) return;
    const hasApk = names.some((n) => n.toLowerCase().endsWith(".apk"));
    if (hasApk) {
      pushToast(`已发送到手机（${names.length} 个文件，含 APK 安装包，可在手机端点击安装）`, "success", 5000);
    } else {
      pushToast(`已发送到手机：${names.length === 1 ? names[0] : `${names.length} 个文件`}`, "success");
    }
  }

  function toggleTouchMode() {
    if (readOnly) return;
    releaseStalePress(false);
    touchMode = !touchMode;
  }

  async function closeMirror() {
    sessionEpoch += 1;
    autoClosing = true;
    const curStatus = status;
    const curTargetPeerId = targetPeerId.trim();
    const isAirPlayPeer = isAirPlay || curTargetPeerId === "airplay" || curStatus?.peer_id === "airplay";
    const shouldStop =
      !isAirPlayPeer &&
      Boolean(curStatus?.active) &&
      (!curTargetPeerId || curStatus?.peer_id === curTargetPeerId);
    releaseCanvasAndDecoder();
    if (shouldStop) {
      try {
        await api.stopRemoteSession({ reason: "user closed mirror" });
      } catch {
        // ignore if session already closed
      }
    }
    await closePhoneMirrorWindow();
  }

  // Trigger session connect/attach whenever target peer switches.
  $effect(() => {
    const peerId = targetPeerId;
    const autoAttach = targetAutoAttach;
    void peerSwitchSeq;
    untrack(() => {
      void connectToTarget(peerId, autoAttach);
    });
  });

  // Sync screen audio mute & availability state when session becomes active.
  $effect(() => {
    const isActive = active;
    if (!isActive) {
      audioAvailable = true;
      audioBackend = "";
      audioFramesRx = 0;
      measuredKbps = 0;
      return;
    }
    let alive = true;
    void api
      .getRemoteSessionAudio()
      .then((st) => {
        if (alive) applyRemoteAudioStatus(st);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // Shared 1s frame freeze watchdog (>4s stall -> decay FPS & request keyframe).
  $effect(() => {
    if (!active || pageHidden) {
      stream.clearFreezeRecovery();
      return;
    }
    return stream.startFreezeWatchdog();
  });

  // Dual-path frame pump: WebCodecs H.264 with automatic RGBA fallback.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = status?.session_id ?? "";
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
      onFrame: (info) => {
        streamError = null;
        applyVideoAspectResize(info.width, info.height);
      },
      onError: (err) => {
        streamError = err instanceof Error ? err.message : String(err);
      },
      onTeardown: () => {
        clearInputQueueState();
        if (canControl) {
          void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
        }
      },
    });
  });

  // Track canvas bounding box for crisp pointer coordinate projection.
  $effect(() => {
    const el = canvasEl;
    void stream.frameWidth;
    void stream.frameHeight;
    cachedCanvasBox = null;
    if (!el) return;
    const refreshBox = () => {
      const r = el.getBoundingClientRect();
      cachedCanvasBox = r.width > 0 && r.height > 0 ? { left: r.left, top: r.top, width: r.width, height: r.height } : null;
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

  // Tauri native drag-and-drop directly onto the mirrored phone (disabled for AirPlay).
  $effect(() => fileDrop.bindTauriDrops());

  // Watch AirPlay receiver & synthetic session lifecycle for clean attach and teardown.
  $effect(() => {
    if (!isAirPlay || airplayStopped || streamError || busy) return;
    let disposed = false;
    let inFlight = false;
    const poll = async () => {
      if (disposed || inFlight) return;
      inFlight = true;
      try {
        const [airplaySt, rs] = await Promise.all([
          api.airplayStatus().catch(() => null),
          api.remoteSession().catch(() => null),
        ]);
        if (disposed || !isAirPlay) return;
        if (airplaySt && !airplaySt.running) {
          handleAirPlayStopped(airplaySt.last_error);
          return;
        }
        if (active) {
          if (rs && (!rs.active || rs.phase === "idle" || rs.peer_id !== "airplay")) {
            handleAirPlayStopped(airplaySt?.last_error);
          } else if (rs) {
            updateLiveTelemetry(rs);
            void api.getRemoteSessionAudio().then(applyRemoteAudioStatus).catch(() => {});
          }
        } else if (rs?.active && rs.peer_id === "airplay") {
          attachSession(rs);
        }
      } finally {
        inFlight = false;
      }
    };
    const timer = setInterval(() => {
      void poll();
    }, 2000);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  });

  // Watch non-AirPlay mobile mirror session and auto-close desktop window once phone stops mirroring.
  $effect(() => {
    if (isAirPlay || !active || busy || autoClosing) return;
    const peerId = activePeerId;
    let disposed = false;
    let inFlight = false;
    const timer = setInterval(() => {
      if (disposed || inFlight || autoClosing) return;
      inFlight = true;
      void verifyRemoteMirrorEnded(peerId).finally(() => {
        inFlight = false;
      });
    }, 2500);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  });

  function applyMirrorPeerPayload(payload: {
    peer_id: string;
    peer_name?: string | null;
    auto_attach: boolean;
  }) {
    targetPeerId = payload.peer_id;
    if (payload.peer_name) targetPeerName = payload.peer_name;
    targetAutoAttach = payload.auto_attach;
    peerSwitchSeq += 1;
  }

  onMount(() => {
    let unlistenMirrorPeer: (() => void) | null = null;
    let disposed = false;
    let sawLinkPush = false;

    const applyLinkState = (st: LinkState) => {
      const wasOffline = prevLinkState === "offline";
      prevLinkState = st;
      linkState = st;
      if (wasOffline && st === "live" && targetPeerId && !autoClosing && !busy && (!active || streamError !== null)) {
        streamError = null;
        void connectToTarget(targetPeerId, targetAutoAttach);
      }
    };

    void getLinkState()
      .then((st) => {
        if (disposed || sawLinkPush || !st) return;
        applyLinkState(st);
      })
      .catch(() => {});

    void listenMirrorPeer((payload) => {
      if (disposed) return;
      applyMirrorPeerPayload(payload);
    })
      .then((fn) => {
        if (disposed) {
          fn();
          return null;
        }
        unlistenMirrorPeer = fn;
        return takePendingMirrorPeer();
      })
      .then((pending) => {
        if (disposed || !pending) return;
        applyMirrorPeerPayload(pending);
      })
      .catch(() => {});

    const unsubTransport = transport.subscribe(
      null,
      (ev) => {
        if (ev.type === "snapshot" && ev.data && typeof ev.data === "object") {
          const snap = ev.data as { devices?: Device[] };
          if (Array.isArray(snap.devices)) {
            const next = new Map<string, Device>();
            for (const d of snap.devices) next.set(d.id, d);
            devicesById = next;
          }
        } else if (ev.type === "device.updated" && ev.data && typeof ev.data === "object") {
          const raw = ev.data as Record<string, unknown>;
          const dev = ((raw.device as Device | undefined) ?? raw) as Device;
          if (dev?.id) {
            const next = new Map(devicesById);
            next.set(dev.id, dev);
            devicesById = next;
          }
        } else if (ev.type === "input.changed" && !isAirPlay && active && !busy) {
          void verifyRemoteMirrorEnded(activePeerId);
        } else if (ev.type === "diagnostic" && ev.data && typeof ev.data === "object") {
          const diag = ev.data as { kind?: unknown; payload?: unknown };
          const payload =
            diag.payload && typeof diag.payload === "object"
              ? (diag.payload as Record<string, unknown>)
              : null;
          if (isAirPlay) {
            if (diag.kind === "remote_mirror_requested" && payload?.peer_id === "airplay" && !active) {
              void api
                .remoteSession()
                .then((rs) => {
                  if (rs?.active && rs.peer_id === "airplay" && !active) {
                    attachSession(rs);
                  }
                })
                .catch(() => {});
            } else if (
              (diag.kind === "remote_session" &&
                (payload?.active === false || payload?.phase === "idle" || payload?.state === "idle")) ||
              (diag.kind === "airplay_status" && payload?.running === false)
            ) {
              const note = typeof payload?.last_error === "string" ? payload.last_error : null;
              handleAirPlayStopped(note);
            } else if (diag.kind === "screen_state_changed" && payload?.state === "idle" && active) {
              void verifyAirPlayTeardown();
            }
          } else if (active && !busy) {
            if (
              (diag.kind === "screen_state_changed" && payload?.state === "idle") ||
              (diag.kind === "remote_session" &&
                (payload?.active === false || payload?.phase === "idle" || payload?.state === "idle"))
            ) {
              void verifyRemoteMirrorEnded(activePeerId);
            }
          }
        } else if (
          (ev.type === "remote_session" || ev.type === "remote_session.changed") &&
          ev.data &&
          typeof ev.data === "object"
        ) {
          const rs = ev.data as Record<string, unknown>;
          if (rs.active === false || rs.phase === "idle" || rs.state === "idle") {
            if (isAirPlay) {
              handleAirPlayStopped();
            } else if (active && !busy) {
              void verifyRemoteMirrorEnded(activePeerId);
            }
          }
        }
      },
      (st) => {
        sawLinkPush = true;
        applyLinkState(st);
      },
    );

    const syncCompactHeader = () => {
      const barW = topBarEl?.getBoundingClientRect?.().width ?? 0;
      const winW = typeof window !== "undefined" ? window.innerWidth : 0;
      const effectiveW = barW > 0 ? barW : winW;
      if (effectiveW > 0) {
        compactHeader = effectiveW < 520;
      }
    };
    syncCompactHeader();
    const headerRo =
      typeof ResizeObserver !== "undefined" && topBarEl
        ? new ResizeObserver((entries) => {
            const w = entries[0]?.contentRect?.width ?? 0;
            if (w > 0) compactHeader = w < 520;
          })
        : null;
    if (topBarEl) headerRo?.observe(topBarEl);

    const onHashChange = () => {
      const parsed = parsePhoneMirrorHash(location.hash);
      if (parsed.isMirror && parsed.peerId) {
        const peerChanged =
          parsed.peerId !== targetPeerId || parsed.autoAttach !== targetAutoAttach;
        targetPeerId = parsed.peerId;
        if (parsed.peerName) targetPeerName = parsed.peerName;
        targetAutoAttach = parsed.autoAttach;
        if (peerChanged) {
          peerSwitchSeq += 1;
        }
      }
    };

    const onWinResize = () => {
      syncCompactHeader();
      if (stream.frameWidth <= 0 || stream.frameHeight <= 0) return;
      if (expectedSelfResize && Date.now() < expectedSelfResize.expiresAt) {
        const curW = window.innerWidth;
        const curH = window.innerHeight;
        if (Math.abs(curW - expectedSelfResize.w) <= 8 && Math.abs(curH - expectedSelfResize.h) <= 8) {
          expectedSelfResize = null;
          lastKnownWinW = curW;
          lastKnownWinH = curH;
          return;
        }
      } else {
        expectedSelfResize = null;
      }
      if (resizeTimer !== null) clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        resizeTimer = null;
        if (stream.frameWidth <= 0 || stream.frameHeight <= 0) return;
        const curW = window.innerWidth;
        const curH = window.innerHeight;
        if (expectedSelfResize && Date.now() < expectedSelfResize.expiresAt) {
          if (Math.abs(curW - expectedSelfResize.w) <= 8 && Math.abs(curH - expectedSelfResize.h) <= 8) {
            expectedSelfResize = null;
            lastKnownWinW = curW;
            lastKnownWinH = curH;
            return;
          }
        }
        const dw = Math.abs(curW - lastKnownWinW);
        const dh = Math.abs(curH - lastKnownWinH);
        if (dw <= 12 && dh <= 12) return;
        const basis: "width" | "height" = dw >= dh ? "width" : "height";
        const chromeH = currentChromeHeight();
        const next = computeAspectLockedWindowSize(
          stream.frameWidth,
          stream.frameHeight,
          curW,
          curH,
          chromeH,
          basis,
          computePhoneMirrorMaxBounds(chromeH),
        );
        if (Math.abs(next.width - curW) > 12 || Math.abs(next.height - curH) > 12) {
          expectedSelfResize = {
            w: Math.round(next.width),
            h: Math.round(next.height),
            expiresAt: Date.now() + 1500,
          };
          lastKnownWinW = next.width;
          lastKnownWinH = next.height;
          void resizePhoneMirrorWindow(next.width, next.height);
        } else {
          lastKnownWinW = curW;
          lastKnownWinH = curH;
        }
      }, 220);
    };

    const onVis = () => {
      pageHidden = document.hidden;
      if (document.hidden) {
        isImeComposing = false;
        releaseInputOnFocusLoss();
      }
    };

    const onBlur = () => {
      isImeComposing = false;
      canvasFocused = false;
      releaseInputOnFocusLoss();
    };

    const onWinRelease = (e: Event) => {
      if (!canControl) return;
      const isPtr = typeof PointerEvent !== "undefined" && e instanceof PointerEvent;
      if (activeTouchPointerId !== null && isPtr && e.pointerId === activeTouchPointerId) {
        releaseStalePress(false);
        const target = e.target;
        if (
          heldMouseButtons === 0 &&
          activeTouchPointerId === null &&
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
        activeTouchPointerId === null &&
        !(target instanceof Element && target.closest("button, input, textarea, select, a, [role='button']"))
      ) {
        focusStageInput();
      }
    };

    const onDocPointerDown = (e: PointerEvent) => {
      if (!(e.target instanceof Element)) return;
      if (sensitivityOpen && !e.target.closest('[data-mirror-sensitivity-root="1"]')) {
        sensitivityOpen = false;
      }
      if (textOpen && !e.target.closest('[data-mirror-text-root="1"]')) {
        textOpen = false;
      }
      if (moreOpen && !e.target.closest('[data-mirror-more-root="1"]')) {
        moreOpen = false;
      }
    };

    const onDocKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && (sensitivityOpen || textOpen || moreOpen)) {
        sensitivityOpen = false;
        textOpen = false;
        moreOpen = false;
        focusStageInput();
      }
    };

    window.addEventListener("hashchange", onHashChange);
    window.addEventListener("resize", onWinResize);
    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", releaseCanvasAndDecoder);
    window.addEventListener("pointerup", onWinRelease);
    window.addEventListener("mouseup", onWinRelease);
    document.addEventListener("visibilitychange", onVis);
    document.addEventListener("pointerdown", onDocPointerDown);
    document.addEventListener("keydown", onDocKeyDown);

    return () => {
      disposed = true;
      if (resizeTimer !== null) clearTimeout(resizeTimer);
      if (toolbarPointerTimer !== null) clearTimeout(toolbarPointerTimer);
      fileDrop.dispose();
      pinchCoalescer.dispose();
      headerRo?.disconnect();
      unlistenMirrorPeer?.();
      unsubTransport();
      window.removeEventListener("hashchange", onHashChange);
      window.removeEventListener("resize", onWinResize);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("pagehide", releaseCanvasAndDecoder);
      window.removeEventListener("pointerup", onWinRelease);
      window.removeEventListener("mouseup", onWinRelease);
      document.removeEventListener("visibilitychange", onVis);
      document.removeEventListener("pointerdown", onDocPointerDown);
      document.removeEventListener("keydown", onDocKeyDown);
    };
  });
</script>

<div
  class="flex h-screen w-screen flex-col overflow-hidden bg-[var(--bg)] text-[var(--fg)] select-none"
  role="region"
  aria-label="手机投屏小窗"
  ondragenter={(e) => fileDrop.onDragEnter(e)}
  ondragover={(e) => fileDrop.onDragOver(e)}
  ondragleave={() => fileDrop.onDragLeave()}
  ondrop={(e) => void fileDrop.onDrop(e)}
>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <header
    bind:this={topBarEl}
    data-tauri-drag-region
    class="flex h-9 shrink-0 items-center justify-between gap-1.5 border-b border-[var(--line)] bg-[var(--card-2)] px-2"
    onpointerdown={markToolbarPointerDown}
  >
    <div class="flex min-w-[64px] flex-1 items-center gap-1.5 overflow-hidden" data-tauri-drag-region>
      <span class="dot shrink-0" data-state={statusDotState}></span>
      <span class="truncate min-w-0 text-[12px] font-semibold" data-tauri-drag-region>{displayPeerName}</span>
      {#if !compactHeader}
        {#if stream.frameWidth > 0 && stream.frameHeight > 0}
          <span class="mono shrink-0 rounded bg-[var(--card)] px-1.5 py-0.5 text-[10px] text-[var(--muted)] border border-[var(--line-2)]">
            {stream.frameWidth}×{stream.frameHeight}
          </span>
        {/if}
        {#if active}
          <span
            class="mono shrink-0 rounded bg-[var(--card)] px-1.5 py-0.5 text-[10px] text-[var(--fg-2)] border border-[var(--line-2)]"
            data-testid="mirror-telemetry-badge"
          >
            {stream.measuredFps} FPS · {stream.decoderMode === "HW/WebCodecs" ? "H264" : "RGBA"}{#if measuredKbps > 0} · {measuredKbps} KB/s{/if}{#if status?.rtt_ms !== undefined && status?.rtt_ms !== null} · {status.rtt_ms}ms{/if}
          </span>
        {/if}
        {#if readOnly}
          <span class="badge badge-warn shrink-0" data-testid="mirror-readonly-badge">
            <Icon name="eye" size={11} />仅观看（无反控）
          </span>
        {/if}
      {:else if readOnly}
        <span class="badge badge-warn shrink-0" data-testid="mirror-readonly-badge">仅看</span>
      {/if}
    </div>

    <div class="flex shrink-0 items-center gap-0.5">
      {#if !compactHeader}
        <select
          class="h-6 rounded border border-[var(--line)] bg-[var(--card)] px-1 text-[10.5px] text-[var(--fg)] outline-none"
          aria-label="画质预设"
          title="调整手机投屏画质与流畅度预设"
          data-testid="mirror-preset-select"
          value={preset}
          disabled={!active || presetBusy}
          onchange={(e) => void onPresetChange((e.currentTarget as HTMLSelectElement).value)}
        >
          {#each MIRROR_PRESETS as p (p.value)}
            <option value={p.value}>{p.label}</option>
          {/each}
        </select>

        <button
          type="button"
          class="icon"
          data-testid="mirror-refresh-btn"
          title="手动刷新关键帧画面"
          aria-label="刷新画面"
          disabled={!active}
          onclick={() => void requestKeyframe()}
        >
          <Icon name="refresh" size={14} />
        </button>

        <button
          type="button"
          class="icon"
          data-testid="mirror-clip-sync"
          title="同步本机剪贴板到手机"
          aria-label="同步剪贴板"
          disabled={!active}
          onclick={() => void syncClipboard()}
        >
          <Icon name="clipboard" size={14} />
        </button>

        <div class="relative" data-mirror-text-root="1">
          <button
            type="button"
            class="icon {textOpen && canControl ? 'text-[var(--accent)]' : ''}"
            data-testid="mirror-text-btn"
            title={readOnly ? "仅观看模式：已禁用文本输入" : "发送 Unicode / 中文文本到手机"}
            aria-label="键入文本"
            aria-expanded={textOpen && canControl}
            disabled={!canControl}
            onclick={() => (textOpen = !textOpen)}
          >
            <Icon name="edit" size={14} />
          </button>

          {#if textOpen && canControl}
            <div
              class="menu absolute right-0 top-full z-40 mt-1 w-64 max-w-[calc(100vw-16px)] p-2.5"
              role="dialog"
              tabindex="-1"
              aria-label="发送文本到手机"
              data-testid="mirror-text-popover"
              onmousedown={(e) => e.stopPropagation()}
              onpointerdown={(e) => e.stopPropagation()}
            >
              <div class="flex flex-col gap-2">
                <textarea
                  rows="2"
                  class="input h-auto w-full resize-none py-1.5 text-xs"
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
                  <button type="button" class="btn btn-sm btn-ghost" onclick={() => { textOpen = false; focusStageInput(); }}>
                    关闭
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-primary"
                    disabled={sendingTextDraft || !textDraft}
                    onclick={() => void submitTextDraft()}
                  >
                    发送
                  </button>
                </div>
              </div>
            </div>
          {/if}
        </div>
      {/if}

      <button
        type="button"
        class="icon {alwaysOnTop ? 'text-[var(--accent)]' : ''}"
        title={alwaysOnTop ? "取消窗口置顶" : "窗口置顶"}
        aria-label={alwaysOnTop ? "取消窗口置顶" : "窗口置顶"}
        aria-pressed={alwaysOnTop}
        onclick={() => void toggleAlwaysOnTop()}
      >
        <Icon name={alwaysOnTop ? "pin" : "pin-off"} size={14} />
      </button>

      {#if !compactHeader}
        <button
          type="button"
          class="icon {scrcpyShortcuts && !readOnly ? 'text-[var(--accent)]' : ''}"
          title={readOnly ? "仅观看模式：已禁用快捷键反控" : scrcpyShortcuts ? "scrcpy 快捷键开启（右键返回 / 中键主页）" : "scrcpy 快捷键关闭"}
          aria-label="切换 scrcpy 快捷键模式"
          aria-pressed={scrcpyShortcuts && !readOnly}
          disabled={readOnly}
          onclick={() => (scrcpyShortcuts = !scrcpyShortcuts)}
        >
          <Icon name="zap" size={14} />
        </button>

        <button
          type="button"
          class="icon {touchMode && !readOnly ? 'text-[var(--accent)]' : ''}"
          title={readOnly ? "仅观看模式：已禁用触控与鼠标输入" : touchMode ? "当前：直触模式（点击切换为鼠标模式）" : "当前：鼠标模式（点击切换为直触模式）"}
          aria-label="切换触控/鼠标模式"
          aria-pressed={touchMode && !readOnly}
          disabled={readOnly}
          onclick={toggleTouchMode}
        >
          <Icon name={touchMode ? "smartphone" : "mouse"} size={14} />
        </button>

        <div class="relative" data-mirror-sensitivity-root="1">
          <button
            type="button"
            class="icon {(sensitivityOpen || activeSensitivityPreset !== 'low') && !readOnly ? 'text-[var(--accent)]' : ''}"
            data-testid="mirror-sensitivity-btn"
            title={readOnly
              ? "仅观看模式：已禁用滑动反控"
              : `滑动灵敏度（滚轮 ${wheelSensitivity.toFixed(1)}x / 拖拽 ${dragSensitivity.toFixed(2)}x）`}
            aria-label="调节滑动灵敏度"
            aria-expanded={sensitivityOpen && !readOnly}
            disabled={readOnly}
            onclick={() => (sensitivityOpen = !sensitivityOpen)}
          >
            <Icon name="sliders" size={14} />
          </button>

          {#if sensitivityOpen && !readOnly}
            <div
              class="menu absolute right-0 top-full z-40 mt-1 w-64 max-w-[calc(100vw-16px)] p-3"
              role="dialog"
              tabindex="-1"
              aria-label="滑动灵敏度设置"
              data-testid="mirror-sensitivity-popover"
              onmousedown={(e) => e.stopPropagation()}
              onpointerdown={(e) => e.stopPropagation()}
            >
              <div class="flex flex-col gap-2.5 text-xs">
                <div class="flex items-center justify-between gap-2">
                  <span class="font-medium text-[var(--fg)]">滑动灵敏度</span>
                  <span class="rounded bg-[var(--card-2)] px-1.5 py-0.5 text-[10px] text-[var(--muted)]">
                    {activeSensitivityPreset === "low"
                      ? "低敏 (默认)"
                      : activeSensitivityPreset === "normal"
                        ? "标准"
                        : activeSensitivityPreset === "fast"
                          ? "灵敏"
                          : "自定义"}
                  </span>
                </div>

                <SegmentedControl
                  size="sm"
                  fullWidth={true}
                  value={activeSensitivityPreset}
                  ariaLabel="滑动灵敏度档位"
                  options={sensitivityPresetOptions}
                  onchange={(v) => selectSensitivityPreset(v)}
                />

                <div class="flex items-center justify-between gap-2">
                  <span class="text-[var(--fg-2)]">滚轮灵敏度</span>
                  <span class="mono font-medium">{wheelSensitivity.toFixed(1)}x</span>
                </div>
                <input
                  type="range"
                  min={PHONE_WHEEL_SENSITIVITY_MIN}
                  max={PHONE_WHEEL_SENSITIVITY_MAX}
                  step="0.1"
                  value={wheelSensitivity}
                  oninput={(e) =>
                    applySensitivity(
                      Number((e.currentTarget as HTMLInputElement).value),
                      dragSensitivity,
                    )}
                  aria-label="滚轮滑动灵敏度"
                />

                <div class="flex items-center justify-between gap-2">
                  <span class="text-[var(--fg-2)]">拖拽灵敏度</span>
                  <span class="mono font-medium">{dragSensitivity.toFixed(2)}x</span>
                </div>
                <input
                  type="range"
                  min={PHONE_DRAG_SENSITIVITY_MIN}
                  max={PHONE_DRAG_SENSITIVITY_MAX}
                  step="0.05"
                  value={dragSensitivity}
                  oninput={(e) =>
                    applySensitivity(
                      wheelSensitivity,
                      Number((e.currentTarget as HTMLInputElement).value),
                    )}
                  aria-label="鼠标拖拽滑动灵敏度"
                />

                <div class="text-[11px] leading-snug text-[var(--muted)]">
                  默认低敏更稳；拖拽设为 1.00x 可恢复 1:1 跟手
                </div>

                <div class="flex justify-end gap-1.5 border-t border-[var(--line-2)] pt-2">
                  <button
                    type="button"
                    class="btn btn-sm btn-ghost"
                    onclick={() => selectSensitivityPreset("low")}
                  >
                    恢复默认
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-primary"
                    onclick={() => {
                      sensitivityOpen = false;
                      focusStageInput();
                    }}
                  >
                    完成
                  </button>
                </div>
              </div>
            </div>
          {/if}
        </div>

        <button
          type="button"
          class="icon relative {audioMuted ? 'text-[var(--warn)]' : ''} {!audioAvailable ? 'opacity-45 cursor-not-allowed' : ''}"
          data-testid="mirror-audio-mute"
          title={!audioAvailable
            ? `手机音频不可用（${audioBackend || "当前后端不支持"}）`
            : audioMuted
              ? "电脑音频已静音（点击取消静音）"
              : audioFramesRx > 0
                ? `正在播放手机音频（已接收 ${audioFramesRx} 帧，点击静音）`
                : "电脑播放手机音频中（点击静音）"}
          aria-label={!audioAvailable ? "音频不可用" : audioMuted ? "取消静音" : "静音"}
          aria-pressed={audioMuted}
          disabled={!active || audioBusy || !audioAvailable}
          onclick={() => void toggleAudioMute()}
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            {#if audioMuted || !audioAvailable}
              <path d="M11 5 6 9H2v6h4l5 4V5Z" />
              <path d="m22 9-6 6" />
              <path d="m16 9 6 6" />
            {:else}
              <path d="M11 5 6 9H2v6h4l5 4V5Z" />
              <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
              <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
            {/if}
          </svg>
          {#if audioReceiving}
            <span
              data-testid="mirror-audio-active-dot"
              class="absolute right-1 top-1 h-1.5 w-1.5 rounded-full bg-emerald-400"
            ></span>
          {/if}
        </button>

        <button
          type="button"
          class="icon"
          title="手机截屏 (PNG)"
          aria-label="手机截屏"
          disabled={!active}
          onclick={() => void captureSnapshot()}
        >
          <Icon name="camera" size={14} />
        </button>
      {:else}
        <div class="relative" data-mirror-more-root="1">
          <button
            type="button"
            class="icon {moreOpen ? 'text-[var(--accent)]' : ''}"
            data-testid="mirror-more-btn"
            title="更多投屏设置与工具"
            aria-label="更多"
            aria-expanded={moreOpen}
            onclick={() => (moreOpen = !moreOpen)}
          >
            <Icon name="sliders" size={14} />
          </button>

          {#if moreOpen}
            <div
              class="menu absolute right-0 top-full z-40 mt-1 w-64 max-w-[calc(100vw-16px)] p-2.5 text-xs"
              role="dialog"
              tabindex="-1"
              aria-label="更多投屏控制"
              data-testid="mirror-more-popover"
              onmousedown={(e) => e.stopPropagation()}
              onpointerdown={(e) => e.stopPropagation()}
            >
              <div class="flex flex-col gap-2">
                {#if active}
                  <div class="flex items-center justify-between gap-2 text-[10.5px] text-[var(--muted)]">
                    {#if stream.frameWidth > 0 && stream.frameHeight > 0}
                      <span class="mono">{stream.frameWidth}×{stream.frameHeight}</span>
                    {/if}
                    <span class="mono" data-testid="mirror-telemetry-badge">
                      {stream.measuredFps} FPS · {stream.decoderMode === "HW/WebCodecs" ? "H264" : "RGBA"}{#if measuredKbps > 0} · {measuredKbps} KB/s{/if}{#if status?.rtt_ms !== undefined && status?.rtt_ms !== null} · {status.rtt_ms}ms{/if}
                    </span>
                  </div>
                {/if}

                <div class="flex items-center justify-between gap-2">
                  <span class="text-[var(--fg-2)]">画质预设</span>
                  <select
                    class="h-7 rounded border border-[var(--line)] bg-[var(--card)] px-1.5 text-[11px] text-[var(--fg)] outline-none"
                    aria-label="画质预设"
                    data-testid="mirror-preset-select"
                    value={preset}
                    disabled={!active || presetBusy}
                    onchange={(e) => void onPresetChange((e.currentTarget as HTMLSelectElement).value)}
                  >
                    {#each MIRROR_PRESETS as p (p.value)}
                      <option value={p.value}>{p.label}</option>
                    {/each}
                  </select>
                </div>

                <div class="grid grid-cols-2 gap-1.5">
                  <button type="button" class="btn btn-sm" data-testid="mirror-refresh-btn" disabled={!active} onclick={() => { void requestKeyframe(); moreOpen = false; }}>
                    <Icon name="refresh" size={12} />刷新画面
                  </button>
                  <button type="button" class="btn btn-sm" data-testid="mirror-clip-sync" disabled={!active} onclick={() => { void syncClipboard(); moreOpen = false; }}>
                    <Icon name="clipboard" size={12} />同步剪贴板
                  </button>
                  <button type="button" class="btn btn-sm" disabled={!active} onclick={() => { void captureSnapshot(); moreOpen = false; }}>
                    <Icon name="camera" size={12} />手机截屏
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm relative {audioMuted ? 'text-[var(--warn)]' : ''}"
                    data-testid="mirror-audio-mute"
                    disabled={!active || audioBusy || !audioAvailable}
                    onclick={() => void toggleAudioMute()}
                  >
                    <Icon name={audioMuted || !audioAvailable ? "ban" : "volume-up"} size={12} />
                    {!audioAvailable ? "音频不可用" : audioMuted ? "取消静音" : "静音"}
                    {#if audioReceiving}
                      <span data-testid="mirror-audio-active-dot" class="ml-1 inline-block h-1.5 w-1.5 rounded-full bg-emerald-400"></span>
                    {/if}
                  </button>
                </div>

                <div class="flex flex-wrap gap-1.5 border-t border-[var(--line-2)] pt-2">
                  <button
                    type="button"
                    class="btn btn-sm flex-1 {scrcpyShortcuts && !readOnly ? 'btn-primary' : ''}"
                    aria-label="切换 scrcpy 快捷键模式"
                    disabled={readOnly}
                    onclick={() => (scrcpyShortcuts = !scrcpyShortcuts)}
                  >
                    <Icon name="zap" size={12} />右键返回
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm flex-1 {touchMode && !readOnly ? 'btn-primary' : ''}"
                    aria-label="切换触控/鼠标模式"
                    disabled={readOnly}
                    onclick={toggleTouchMode}
                  >
                    <Icon name={touchMode ? "smartphone" : "mouse"} size={12} />{touchMode ? "直触" : "鼠标"}
                  </button>
                </div>

                {#if canControl}
                  <div class="flex flex-col gap-1.5 border-t border-[var(--line-2)] pt-2">
                    <div class="text-[11px] font-medium text-[var(--fg-2)]">发送文本到手机</div>
                    <div class="flex gap-1.5">
                      <input
                        type="text"
                        class="input h-7 flex-1 min-w-0 text-xs"
                        placeholder="输入中文或 Emoji…"
                        bind:value={textDraft}
                        onkeydown={(e) => {
                          if (e.key === "Enter" && !e.isComposing) {
                            e.preventDefault();
                            void submitTextDraft().then(() => {
                              moreOpen = false;
                            });
                          }
                        }}
                      />
                      <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled={sendingTextDraft || !textDraft}
                        onclick={() => void submitTextDraft().then(() => { moreOpen = false; })}
                      >
                        发送
                      </button>
                    </div>
                  </div>
                {/if}

                <div class="flex flex-col gap-1.5 border-t border-[var(--line-2)] pt-2">
                  <div class="flex items-center justify-between gap-2">
                    <span class="text-[11px] font-medium text-[var(--fg-2)]">滑动灵敏度</span>
                    <span class="mono text-[10px] text-[var(--muted)]">
                      {wheelSensitivity.toFixed(1)}x / {dragSensitivity.toFixed(2)}x
                    </span>
                  </div>
                  <SegmentedControl
                    size="sm"
                    fullWidth={true}
                    value={activeSensitivityPreset}
                    ariaLabel="滑动灵敏度档位"
                    options={sensitivityPresetOptions}
                    onchange={(v) => selectSensitivityPreset(v)}
                  />
                  {#if !readOnly}
                    <div class="mt-0.5 flex items-center justify-between gap-2 text-[11px]">
                      <span class="text-[var(--fg-2)]">滚轮灵敏度</span>
                      <span class="mono font-medium">{wheelSensitivity.toFixed(1)}x</span>
                    </div>
                    <input
                      type="range"
                      min={PHONE_WHEEL_SENSITIVITY_MIN}
                      max={PHONE_WHEEL_SENSITIVITY_MAX}
                      step="0.1"
                      value={wheelSensitivity}
                      oninput={(e) =>
                        applySensitivity(
                          Number((e.currentTarget as HTMLInputElement).value),
                          dragSensitivity,
                        )}
                      aria-label="滚轮滑动灵敏度"
                    />
                    <div class="flex items-center justify-between gap-2 text-[11px]">
                      <span class="text-[var(--fg-2)]">拖拽灵敏度</span>
                      <span class="mono font-medium">{dragSensitivity.toFixed(2)}x</span>
                    </div>
                    <input
                      type="range"
                      min={PHONE_DRAG_SENSITIVITY_MIN}
                      max={PHONE_DRAG_SENSITIVITY_MAX}
                      step="0.05"
                      value={dragSensitivity}
                      oninput={(e) =>
                        applySensitivity(
                          wheelSensitivity,
                          Number((e.currentTarget as HTMLInputElement).value),
                        )}
                      aria-label="鼠标拖拽滑动灵敏度"
                    />
                  {/if}
                </div>
              </div>
            </div>
          {/if}
        </div>
      {/if}

      <button
        type="button"
        class="icon hover:text-[var(--err)]"
        data-testid="mirror-close-btn"
        title="停止投屏并关闭小窗"
        aria-label="停止投屏并关闭小窗"
        onclick={() => void closeMirror()}
      >
        <Icon name="x" size={14} />
      </button>
    </div>
  </header>

  <div bind:this={stageWrapEl} class="relative flex flex-1 min-h-0 items-center justify-center bg-black touch-none">
    <canvas
      bind:this={canvasEl}
      tabindex={readOnly ? -1 : 0}
      data-remote-canvas="1"
      aria-label="{displayPeerName} 手机投屏画面"
      class="block max-h-full max-w-full object-contain outline-none {readOnly ? 'cursor-default' : ''} {canvasFocused && !readOnly ? 'ring-1 ring-[var(--accent)]' : ''}"
      style="width: 100%; height: 100%; object-fit: contain;"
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

    <!-- Hidden IME bridge textarea for WebView CJK/Unicode text input -->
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
        if (canControl) {
          sendImmediate([{ kind: "text", text: val }]);
        }
      }}
      oncompositionstart={() => (isImeComposing = true)}
      oncompositionend={onImeCompositionEnd}
      onfocus={() => (canvasFocused = true)}
      onblur={onCanvasFocusOut}
    ></textarea>

    {#if readOnly && active}
      <div
        data-testid="mirror-readonly-banner"
        class="pointer-events-none absolute left-1/2 top-2 z-10 -translate-x-1/2 flex items-center gap-1.5 whitespace-nowrap rounded-full border border-[var(--line)] bg-black/75 px-3 py-1 text-[11px] text-white backdrop-blur-xs"
      >
        <Icon name="eye" size={12} />
        <span>
          {isAirPlay ? "AirPlay 2 镜像模式：仅观看（无反控）" : "iOS 镜像模式：仅观看（无反控）"}
        </span>
      </div>
    {/if}

    {#if fileDrop.dragOver && !isAirPlay}
      <div
        data-testid="mirror-drop-overlay"
        class="pointer-events-none absolute inset-2 z-30 flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed border-[var(--accent)] bg-black/75 px-4 text-center text-xs font-medium text-white backdrop-blur-xs"
      >
        <Icon name="upload" size={22} />
        <span>松开以发送到手机（支持文件与 APK）</span>
      </div>
    {/if}

    {#if fileDrop.sendingDropFiles}
      <div
        data-testid="mirror-drop-progress"
        role="status"
        aria-live="polite"
        class="pointer-events-auto absolute bottom-3 left-1/2 z-30 -translate-x-1/2 flex max-w-[calc(100%-16px)] items-center gap-2 rounded-lg border border-white/15 bg-black/85 px-3 py-1.5 text-[11px] font-medium text-white shadow-lg backdrop-blur-xs"
      >
        <Icon name="upload" size={12} class="shrink-0" />
        <span class="truncate">
          {#if fileDrop.activeTransfer}
            {fileDrop.activeTransfer.filename} · {bytes(fileDrop.activeTransfer.transferred)} / {bytes(fileDrop.activeTransfer.total)} ({fileDrop.percent}%)
          {:else if fileDrop.totalBytes > 0}
            发送中：{bytes(fileDrop.sentBytes)} / {bytes(fileDrop.totalBytes)} ({fileDrop.percent}%)
          {:else}
            正在准备并发送文件到 {displayPeerName}…
          {/if}
          {#if fileDrop.queuedCount > 0}（队列 +{fileDrop.queuedCount}）{/if}
        </span>
        {#if fileDrop.canCancel}
          <button
            type="button"
            class="btn btn-sm btn-text shrink-0 text-red-300 hover:text-red-200"
            data-testid="mirror-drop-cancel"
            onclick={() => void fileDrop.cancelActiveTransfers()}
          >
            取消
          </button>
        {/if}
      </div>
    {/if}

    {#if stream.frameFreezeRecovering && !streamError && !airplayStopped}
      <div
        data-testid="mirror-freeze-indicator"
        class="pointer-events-none absolute left-1/2 top-2 z-20 -translate-x-1/2 inline-flex items-center gap-1.5 whitespace-nowrap rounded-full border border-amber-400/40 bg-black/80 px-3 py-1 text-[11px] text-amber-200 backdrop-blur-xs"
      >
        <Icon name="refresh" size={11} />
        <span>画面暂停 — 正在尝试恢复关键帧</span>
      </div>
    {/if}

    {#if streamError}
      <div class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-2.5 bg-black/80 px-5 text-center text-white">
        <Icon name="alert-triangle" size={22} class="text-[var(--warn)]" />
        <div class="text-xs font-medium">{airplayMissingBinary ? "未检测到 AirPlay 接收器 (uxplay)" : "手机投屏连接中断"}</div>
        <div class="max-w-[280px] text-[11px] text-white/75">{streamError}</div>
        {#if airplayMissingBinary || /uxplay|not found|找不到/i.test(streamError)}
          <div class="max-w-[280px] rounded-lg bg-white/10 px-2.5 py-1.5 text-left text-[10.5px] leading-relaxed text-white/80" data-testid="airplay-uxplay-guide">
            macOS: <code class="mono">brew install uxplay</code> · Linux: 安装 <code class="mono">uxplay</code> 包，或在主窗口「设备 → AirPlay 2 接收器」填入完整路径后重试。
          </div>
        {/if}
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={busy}
          onclick={() => void connectToTarget(targetPeerId, false)}
        >
          <Icon name="refresh" size={12} />重新连接
        </button>
      </div>
    {:else if airplayStopped}
      <div
        data-testid="airplay-stopped-overlay"
        class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-2.5 bg-black/80 px-5 text-center text-white"
      >
        <Icon name="smartphone" size={22} class="text-[var(--muted)]" />
        <div class="text-xs font-medium">AirPlay 2 投屏已结束</div>
        <div class="max-w-[280px] text-[11px] text-white/75">
          {airplayStopNote ?? "iPhone/iPad 已断开镜像连接，或接收器已停止运行"}
        </div>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={busy}
          onclick={() => void connectToTarget(targetPeerId, false)}
        >
          <Icon name="refresh" size={12} />重新连接
        </button>
      </div>
    {:else if stream.frameSeq === 0}
      <div class="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 bg-black/60 text-xs text-white/80">
        <Icon name="smartphone" size={20} />
        <span>{isAirPlay ? `正在等待 ${displayPeerName} 屏幕镜像连接…` : `正在连接 ${displayPeerName} 画面…`}</span>
      </div>
    {/if}
  </div>

  <!-- svelte-ignore a11y_interactive_supports_focus -->
  <div
    bind:this={bottomBarEl}
    class="flex h-10 shrink-0 items-center justify-around gap-0.5 border-t border-[var(--line)] bg-[var(--card-2)] px-1.5 {readOnly ? 'opacity-50' : ''}"
    role="toolbar"
    aria-label="手机硬件与导航按键"
    aria-disabled={readOnly}
    onpointerdown={markToolbarPointerDown}
  >
    <button type="button" class="icon" title="返回" aria-label="返回" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.BACK)}>
      <Icon name="chevron-left" size={15} />
    </button>
    <button type="button" class="icon" title="主页" aria-label="主页" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.HOME)}>
      <Icon name="home" size={14} />
    </button>
    <button type="button" class="icon" title="多任务 / 最近应用" aria-label="最近应用" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.RECENTS)}>
      <Icon name="layers" size={14} />
    </button>
    <button type="button" class="icon" title="切回上一应用" aria-label="切换上一应用" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.APP_SWITCH)}>
      <Icon name="arrows-sort" size={14} />
    </button>
    <button type="button" class="icon" title="旋转屏幕" aria-label="旋转屏幕" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.ROTATE)}>
      <Icon name="rotate-cw" size={14} />
    </button>
    <button type="button" class="icon" title="音量减" aria-label="音量减" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.VOLUME_DOWN)}>
      <Icon name="volume-down" size={14} />
    </button>
    <button type="button" class="icon" title="音量加" aria-label="音量加" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.VOLUME_UP)}>
      <Icon name="volume-up" size={14} />
    </button>
    <button type="button" class="icon" title="展开通知栏" aria-label="展开通知栏" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.NOTIFICATIONS)}>
      <Icon name="bell" size={14} />
    </button>
    <button type="button" class="icon" title="快捷设置面板" aria-label="快捷设置" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.QUICK_SETTINGS)}>
      <Icon name="sliders" size={14} />
    </button>
    <button type="button" class="icon" title="电源 / 息屏" aria-label="电源 / 息屏" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.POWER)}>
      <Icon name="power" size={14} />
    </button>
    <button type="button" class="icon" title="锁屏" aria-label="锁屏" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.LOCK_SCREEN)}>
      <Icon name="lock" size={14} />
    </button>
  </div>
</div>
