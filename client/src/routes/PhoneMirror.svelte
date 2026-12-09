<!-- 已查 awesome-ui v3.19.0 registry 无对应领域专属实时视频投屏小窗组件，周边控件全部复用 client/src/lib/ui 对应组件 -->
<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type { Device, RemoteInputItem, RemoteSessionStatus } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { deviceDisplayName } from "../lib/stores/devices";
  import { RemoteInputQueue } from "../lib/remote/inputQueue";
  import {
    computeContainRect,
    domCodeToWinVk,
    domEventMods,
    isModifierDomCode,
    mapClientPointToRemote,
    parseBinaryFrame,
    WheelAccumulator,
  } from "../lib/remote/keymap";
  import {
    buildPinchTouchEvents,
    computeAspectLockedWindowSize,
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
  import { runH264FramePump, runScreenFramePump } from "../lib/remote/pump";
  import { WebCodecsH264Player } from "../lib/remote/webcodecs";
  import { listenFileDrops } from "../lib/shelf";
  import {
    closePhoneMirrorWindow,
    listenMirrorPeer,
    resizePhoneMirrorWindow,
    setPhoneMirrorAlwaysOnTop,
  } from "../lib/shell/bridge";
  import { MAX_INLINE_TRANSFER_MB, uploadInlineClientFiles } from "../lib/transfers";
  import { isTauri, type TauriBridge } from "../lib/transport/tauri";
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

  let frameSeq = $state(0);
  let frameWidth = $state(0);
  let frameHeight = $state(0);
  let measuredFps = $state(0);
  let decoderMode = $state<"HW/WebCodecs" | "RGBA">("RGBA");
  let webcodecsFallback = $state(false);

  let alwaysOnTop = $state(true);
  let scrcpyShortcuts = $state(true);
  let touchMode = $state(false);
  const initialSens = loadPhoneMirrorSensitivity();
  let wheelSensitivity = $state(initialSens.wheel);
  let dragSensitivity = $state(initialSens.drag);
  let sensitivityOpen = $state(false);
  let audioMuted = $state(false);
  let audioBusy = $state(false);
  let canvasFocused = $state(false);
  let dragOver = $state(false);
  let sendingDropFiles = $state(false);
  let htmlDragDepth = 0;

  let topBarEl = $state<HTMLElement | null>(null);
  let bottomBarEl = $state<HTMLElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let imeInputEl = $state<HTMLTextAreaElement | null>(null);

  let sessionEpoch = 0;
  let autoClosing = false;
  let activeWcPlayer: WebCodecsH264Player | null = null;
  let imageDataCache: { w: number; h: number; img: ImageData } | null = null;
  let cachedCanvasBox: { left: number; top: number; width: number; height: number } | null = null;
  let activeTouchPointerId: number | null = null;
  let dragAnchor: { x: number; y: number } | null = null;
  let dragLastMapped: { x: number; y: number } | null = null;
  let isImeComposing = false;
  let imeCommitSuppressUntil = 0;
  const IME_COMMIT_SUPPRESS_CODES = new Set<string>(["Space", "Enter", "NumpadEnter"]);
  const wheelAcc = new WheelAccumulator(PHONE_WHEEL_STEP_PX, 10);

  let lastVideoW = 0;
  let lastVideoH = 0;
  let selfResizeUntilMs = 0;
  let lastKnownWinW = typeof window !== "undefined" ? window.innerWidth : 360;
  let lastKnownWinH = typeof window !== "undefined" ? window.innerHeight : 824;
  let resizeTimer: ReturnType<typeof setTimeout> | null = null;

  const active = $derived(Boolean(status?.active));
  const activePeerId = $derived((status?.active && status.peer_id) || targetPeerId);
  const isAirPlay = $derived(activePeerId === "airplay");
  const readOnly = $derived(isAirPlay || status?.allow_control === false);
  const canControl = $derived(active && !readOnly);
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
  const preferH264 = $derived(
    WebCodecsH264Player.isSupported() && !webcodecsFallback && status?.codec !== "zstd",
  );
  const statusDotState = $derived.by(() => {
    if (linkState === "offline" || streamError) return "error";
    if (active && frameSeq > 0) return "online";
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
    activeTouchPointerId = null;
    dragAnchor = null;
    dragLastMapped = null;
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

  function sendDeviceAction(action: number) {
    if (!canControl) return;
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
    if (frameWidth > 0 && frameHeight > 0) {
      return computeContainRect(cachedCanvasBox, frameWidth, frameHeight);
    }
    return cachedCanvasBox;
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

    const chromeH = currentChromeHeight();
    const curW = window.innerWidth || 360;
    const curH = window.innerHeight || 824;
    let next: { width: number; height: number };

    if (prevW === 0 || prevH === 0) {
      const defaultW = videoH >= videoW ? Math.max(curW, 380) : Math.max(curW, 760);
      const defaultH = videoH >= videoW ? Math.max(curH, 760) : Math.max(curH, 460);
      next = computeAspectLockedWindowSize(videoW, videoH, defaultW, defaultH, chromeH, "auto");
    } else if ((prevW > prevH) !== (videoW > videoH)) {
      const targetW = videoH >= videoW ? 380 : 780;
      const targetH = videoH >= videoW ? 800 : 440;
      next = computeAspectLockedWindowSize(videoW, videoH, targetW, targetH, chromeH, "auto");
    } else {
      next = computeAspectLockedWindowSize(videoW, videoH, curW, curH, chromeH, "width");
    }

    if (Math.abs(next.width - curW) > 6 || Math.abs(next.height - curH) > 6) {
      selfResizeUntilMs = Date.now() + 900;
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
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    measuredFps = 0;
    lastVideoW = 0;
    lastVideoH = 0;
    webcodecsFallback = false;
    imageDataCache = null;
    if (canvasEl) {
      const ctx = canvasEl.getContext("2d", { alpha: false });
      ctx?.clearRect(0, 0, canvasEl.width, canvasEl.height);
    }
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
    if (activeWcPlayer) {
      activeWcPlayer.dispose();
      activeWcPlayer = null;
    }
    imageDataCache = null;
    cachedCanvasBox = null;
    clearInputQueueState();
    if (canvasEl) {
      canvasEl.width = 0;
      canvasEl.height = 0;
    }
  }

  async function handleRemoteMirrorEnded() {
    if (autoClosing || isAirPlay) return;
    autoClosing = true;
    sessionEpoch += 1;
    releaseCanvasAndDecoder();
    status = null;
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    measuredFps = 0;
    lastVideoW = 0;
    lastVideoH = 0;
    streamError = null;
    sensitivityOpen = false;
    await closePhoneMirrorWindow();
  }

  async function verifyRemoteMirrorEnded(expectedPeerId: string) {
    if (autoClosing || isAirPlay || busy || !active) return;
    const rs = await api.remoteSession().catch(() => null);
    if (autoClosing || isAirPlay || busy || !active) return;
    if (
      !rs ||
      !rs.active ||
      rs.phase === "idle" ||
      (expectedPeerId && rs.peer_id && rs.peer_id !== expectedPeerId) ||
      rs.direction === "standard"
    ) {
      await handleRemoteMirrorEnded();
    }
  }

  function attachSession(nextStatus: RemoteSessionStatus) {
    status = nextStatus;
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
        .then((st) => {
          if (typeof st?.muted === "boolean") audioMuted = st.muted;
        })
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
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    lastVideoW = 0;
    lastVideoH = 0;
    webcodecsFallback = false;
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
        if (!airplaySt.running) {
          airplaySt = await api.startAirplay();
          if (epoch !== sessionEpoch) return;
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

  function onPointerMove(e: PointerEvent) {
    if (!canControl || !canvasEl) return;
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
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
    focusStageInput();
    if (scrcpyShortcuts && e.button === 2) {
      e.preventDefault();
      sendDeviceAction(DEVICE_ACTION.BACK);
      return;
    }
    if (scrcpyShortcuts && e.button === 1) {
      e.preventDefault();
      sendDeviceAction(DEVICE_ACTION.HOME);
      return;
    }

    inputQueue.cancelPendingMove();
    try {
      canvasEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore synthetic events
    }

    const rect = canvasContentRect(true);
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (!pt) return;

    if (touchMode) {
      e.preventDefault();
      activeTouchPointerId = e.pointerId;
      dragAnchor = { x: pt.x, y: pt.y };
      dragLastMapped = { x: pt.x, y: pt.y };
      sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.DOWN, x: pt.x, y: pt.y, pressure: 1 }]);
      return;
    }

    const mask = buttonMaskOf(e.button);
    const batch: RemoteInputItem[] = [{ kind: "move", x: pt.x, y: pt.y }];
    if (mask !== null) {
      e.preventDefault();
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
    if (scrcpyShortcuts && (e.button === 2 || e.button === 1)) {
      e.preventDefault();
      return;
    }
    inputQueue.cancelPendingMove();
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }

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
        const tx = finalPt?.x ?? 5000;
        const ty = finalPt?.y ?? 5000;
        sendImmediate([{ kind: "touch", pointer_id: 0, action: TOUCH_ACTION.UP, x: tx, y: ty, pressure: 0 }]);
      }
      return;
    }

    const mask = buttonMaskOf(e.button);
    const batch: RemoteInputItem[] = [];
    if (mask === 1 && dragAnchor !== null) {
      const finalPt = pt
        ? scalePhoneDragPoint(dragAnchor, pt, dragSensitivity)
        : dragLastMapped;
      dragAnchor = null;
      dragLastMapped = null;
      if (finalPt) batch.push({ kind: "move", x: finalPt.x, y: finalPt.y });
      e.preventDefault();
      batch.push({ kind: "button", mask, down: false });
    } else {
      if (pt) batch.push({ kind: "move", x: pt.x, y: pt.y });
      if (mask !== null) {
        e.preventDefault();
        batch.push({ kind: "button", mask, down: false });
      }
    }
    if (batch.length > 0) sendImmediate(batch);
  }

  function onPointerCancel(e: PointerEvent) {
    if (!canvasEl) return;
    inputQueue.cancelPendingMove();
    dragAnchor = null;
    dragLastMapped = null;
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }
    if (!canControl) return;
    if (touchMode && activeTouchPointerId === e.pointerId) {
      activeTouchPointerId = null;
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
      sendImmediate(buildPinchTouchEvents(cx, cy, e.deltaY < 0));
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
    isImeComposing = false;
    imeCommitSuppressUntil = performance.now() + 80;
    const text = e.data || imeInputEl?.value || "";
    if (imeInputEl) imeInputEl.value = "";
    if (text && canControl) {
      sendImmediate([{ kind: "text", text }]);
    }
    focusStageInput();
  }

  function onCanvasFocusOut(e: FocusEvent) {
    const next = e.relatedTarget as Node | null;
    if (next && (next === canvasEl || next === imeInputEl)) return;
    isImeComposing = false;
    canvasFocused = false;
    wheelAcc.reset();
    dragAnchor = null;
    dragLastMapped = null;
    if (canControl) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  async function toggleAlwaysOnTop() {
    const next = !alwaysOnTop;
    alwaysOnTop = next;
    await setPhoneMirrorAlwaysOnTop(next);
  }

  async function toggleAudioMute() {
    if (audioBusy) return;
    audioBusy = true;
    const nextMuted = !audioMuted;
    try {
      const res = await api.patchRemoteSessionAudio({ muted: nextMuted });
      audioMuted = typeof res?.muted === "boolean" ? res.muted : nextMuted;
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 4000);
    } finally {
      audioBusy = false;
    }
  }

  async function captureSnapshot() {
    if (!active) return;
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    if (canvasEl && frameWidth > 0) {
      try {
        const dataUrl = canvasEl.toDataURL("image/png");
        const a = document.createElement("a");
        a.href = dataUrl;
        a.download = `tetherly-phone-${activePeerId || "mirror"}-${stamp}.png`;
        document.body.appendChild(a);
        a.click();
        a.remove();
        pushToast("已保存手机截屏 (PNG)", "success");
        return;
      } catch {
        // fallback to server snapshot below
      }
    }
    try {
      const snap = await api.screenSnapshot("png");
      if (snap?.data_base64) {
        const bin = atob(snap.data_base64);
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
        const blob = new Blob([bytes], { type: "image/png" });
        const url = URL.createObjectURL(blob);
        try {
          const a = document.createElement("a");
          a.href = url;
          a.download = `tetherly-phone-${activePeerId || "mirror"}-${stamp}.png`;
          document.body.appendChild(a);
          a.click();
          a.remove();
        } finally {
          setTimeout(() => URL.revokeObjectURL(url), 1000);
        }
        pushToast("已保存手机截屏 (PNG)", "success");
        return;
      }
    } catch {
      // ignore
    }
    pushToast("当前暂无可保存的画面帧", "warning");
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

  async function sendDroppedPaths(paths: string[], peerId: string) {
    if (paths.length === 0 || !peerId || peerId === "airplay" || sendingDropFiles) return;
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
        notifySentToPhone(staged.map((s) => s.name));
        return;
      }
      for (const p of paths) {
        await api.sendFile({ peer: peerId, path: p });
      }
      notifySentToPhone(paths);
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      sendingDropFiles = false;
    }
  }

  async function onShellDrop(e: DragEvent) {
    e.preventDefault();
    htmlDragDepth = 0;
    dragOver = false;
    const peerId = activePeerId;
    if (!peerId || isAirPlay || sendingDropFiles) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    sendingDropFiles = true;
    try {
      const res = await uploadInlineClientFiles(api, files, peerId);
      for (const file of res.oversized) {
        pushToast(`${file.name} 超过 ${MAX_INLINE_TRANSFER_MB} MiB 浏览器直传限制`, "warning", 5000);
      }
      if (res.sent.length > 0) {
        notifySentToPhone(res.sent);
      }
      for (const item of res.failed.slice(0, 3)) {
        pushToast(`${item.file.name} 发送失败：${item.error}`, "error", 6000);
      }
    } finally {
      sendingDropFiles = false;
    }
  }

  async function closeMirror() {
    sessionEpoch += 1;
    autoClosing = true;
    releaseCanvasAndDecoder();
    try {
      await api.stopRemoteSession({ reason: "user closed mirror" });
    } catch {
      // ignore if session already closed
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

  // Sync screen audio mute state when session becomes active.
  $effect(() => {
    const isActive = active;
    if (!isActive) return;
    let alive = true;
    void api
      .getRemoteSessionAudio()
      .then((st) => {
        if (alive && typeof st?.muted === "boolean") {
          audioMuted = st.muted;
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // Dual-path frame pump: WebCodecs H.264 with automatic RGBA fallback.
  $effect(() => {
    const isActive = active;
    const peerId = activePeerId;
    const sid = status?.session_id ?? "";
    const gen = sessionGen;
    const hidden = pageHidden;
    const useH264 = preferH264;
    if (!isActive || !peerId || hidden) return;
    void sid;
    void gen;

    const ctrl = new AbortController();
    let cancelled = false;

    if (useH264 && canvasEl) {
      decoderMode = "HW/WebCodecs";
      let latestSeq = 0;
      let wcCount = 0;
      let wcWindowStart = performance.now();
      let lastKeyframeReqAt = -Infinity;

      const triggerDebouncedKeyframe = () => {
        if (cancelled || !active) return;
        const t = performance.now();
        if (t - lastKeyframeReqAt < 500) return;
        lastKeyframeReqAt = t;
        void api.screenKeyframe().catch(() => {});
      };

      const player = new WebCodecsH264Player({
        canvas: canvasEl,
        onFrame: (info) => {
          if (cancelled) return;
          frameSeq = Math.max(frameSeq, latestSeq || 1);
          frameWidth = info.width;
          frameHeight = info.height;
          streamError = null;
          decoderMode = "HW/WebCodecs";
          applyVideoAspectResize(info.width, info.height);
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
          streamError = err instanceof Error ? err.message : String(err);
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
        if (status?.allow_control !== false) {
          void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
        }
      };
    }

    decoderMode = "RGBA";
    void runScreenFramePump({
      initialSeq: 0,
      fetchFrame: (afterSeq, timeoutMs, signal) => api.fetchScreenFrame(afterSeq, timeoutMs, signal),
      parseFrame: parseBinaryFrame,
      paintFrame: (decoded) => paintFrame(decoded.width, decoded.height, decoded.rgba),
      onPainted: (decoded, fps) => {
        frameSeq = decoded.seq;
        frameWidth = decoded.width;
        frameHeight = decoded.height;
        streamError = null;
        applyVideoAspectResize(decoded.width, decoded.height);
        if (fps !== null) measuredFps = fps;
      },
      onError: (err) => {
        if (cancelled) return;
        streamError = err instanceof Error ? err.message : String(err);
      },
      isCancelled: () => cancelled,
      signal: ctrl.signal,
    });

    return () => {
      cancelled = true;
      ctrl.abort();
      clearInputQueueState();
      imageDataCache = null;
      if (status?.allow_control !== false) {
        void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
      }
    };
  });

  // Track canvas bounding box for crisp pointer coordinate projection.
  $effect(() => {
    const el = canvasEl;
    void frameWidth;
    void frameHeight;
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
  $effect(() => {
    const peerId = activePeerId;
    if (!peerId || isAirPlay) {
      dragOver = false;
      return;
    }
    return listenFileDrops(
      (paths) => void sendDroppedPaths(paths, peerId),
      (over) => (dragOver = over),
    );
  });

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

  onMount(() => {
    let unlistenMirrorPeer: (() => void) | null = null;
    let disposed = false;

    void listenMirrorPeer((payload) => {
      if (disposed) return;
      targetPeerId = payload.peer_id;
      if (payload.peer_name) targetPeerName = payload.peer_name;
      targetAutoAttach = payload.auto_attach;
      peerSwitchSeq += 1;
    }).then((fn) => {
      if (disposed) fn();
      else unlistenMirrorPeer = fn;
    });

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
        linkState = st;
      },
    );

    const onHashChange = () => {
      const parsed = parsePhoneMirrorHash(location.hash);
      if (parsed.isMirror && parsed.peerId) {
        targetPeerId = parsed.peerId;
        if (parsed.peerName) targetPeerName = parsed.peerName;
        targetAutoAttach = parsed.autoAttach;
        peerSwitchSeq += 1;
      }
    };

    const onWinResize = () => {
      if (Date.now() < selfResizeUntilMs || frameWidth <= 0 || frameHeight <= 0) return;
      if (resizeTimer !== null) clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        resizeTimer = null;
        if (Date.now() < selfResizeUntilMs || frameWidth <= 0 || frameHeight <= 0) return;
        const curW = window.innerWidth;
        const curH = window.innerHeight;
        const dw = Math.abs(curW - lastKnownWinW);
        const dh = Math.abs(curH - lastKnownWinH);
        if (dw <= 12 && dh <= 12) return;
        const basis: "width" | "height" = dw >= dh ? "width" : "height";
        const next = computeAspectLockedWindowSize(
          frameWidth,
          frameHeight,
          curW,
          curH,
          currentChromeHeight(),
          basis,
        );
        if (Math.abs(next.width - curW) > 12 || Math.abs(next.height - curH) > 12) {
          selfResizeUntilMs = Date.now() + 900;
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
      if (document.hidden && canControl) {
        sendImmediate([{ kind: "release_all" }]);
      }
    };

    const onBlur = () => {
      canvasFocused = false;
      dragAnchor = null;
      dragLastMapped = null;
      if (canControl) sendImmediate([{ kind: "release_all" }]);
    };

    const onDocPointerDown = (e: PointerEvent) => {
      if (!sensitivityOpen) return;
      if (e.target instanceof Element && e.target.closest('[data-mirror-sensitivity-root="1"]')) {
        return;
      }
      sensitivityOpen = false;
    };

    const onDocKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && sensitivityOpen) {
        sensitivityOpen = false;
        focusStageInput();
      }
    };

    window.addEventListener("hashchange", onHashChange);
    window.addEventListener("resize", onWinResize);
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVis);
    document.addEventListener("pointerdown", onDocPointerDown);
    document.addEventListener("keydown", onDocKeyDown);

    return () => {
      disposed = true;
      if (resizeTimer !== null) clearTimeout(resizeTimer);
      unlistenMirrorPeer?.();
      unsubTransport();
      window.removeEventListener("hashchange", onHashChange);
      window.removeEventListener("resize", onWinResize);
      window.removeEventListener("blur", onBlur);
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
  ondragenter={(e) => {
    if (!activePeerId || isAirPlay) return;
    e.preventDefault();
    htmlDragDepth += 1;
    dragOver = true;
  }}
  ondragover={(e) => {
    if (!activePeerId || isAirPlay) return;
    e.preventDefault();
    dragOver = true;
  }}
  ondragleave={() => {
    if (!activePeerId || isAirPlay) return;
    htmlDragDepth = Math.max(0, htmlDragDepth - 1);
    if (htmlDragDepth === 0) dragOver = false;
  }}
  ondrop={(e) => void onShellDrop(e)}
>
  <header
    bind:this={topBarEl}
    data-tauri-drag-region
    class="flex h-9 shrink-0 items-center gap-2 border-b border-[var(--line)] bg-[var(--card-2)] px-2.5"
  >
    <div class="flex min-w-0 flex-1 items-center gap-1.5" data-tauri-drag-region>
      <span class="dot" data-state={statusDotState}></span>
      <span class="truncate text-[12px] font-semibold" data-tauri-drag-region>{displayPeerName}</span>
      {#if frameWidth > 0 && frameHeight > 0}
        <span class="mono rounded bg-[var(--card)] px-1.5 py-0.5 text-[10px] text-[var(--muted)] border border-[var(--line-2)]">
          {frameWidth}×{frameHeight}
        </span>
      {/if}
      {#if active}
        <span class="mono rounded bg-[var(--card)] px-1.5 py-0.5 text-[10px] text-[var(--fg-2)] border border-[var(--line-2)]">
          {measuredFps} FPS · {decoderMode === "HW/WebCodecs" ? "H264" : "RGBA"}
        </span>
      {/if}
      {#if readOnly}
        <span class="badge badge-warn shrink-0" data-testid="mirror-readonly-badge">
          <Icon name="eye" size={11} />仅观看（无反控）
        </span>
      {/if}
    </div>

    <div class="flex shrink-0 items-center gap-1">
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
        onclick={() => (touchMode = !touchMode)}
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
        class="icon {audioMuted ? 'text-[var(--warn)]' : ''}"
        data-testid="mirror-audio-mute"
        title={audioMuted ? "电脑音频已静音（点击取消静音）" : "电脑播放手机音频中（点击静音）"}
        aria-label={audioMuted ? "取消静音" : "静音"}
        aria-pressed={audioMuted}
        disabled={!active || audioBusy}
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
          {#if audioMuted}
            <path d="M11 5 6 9H2v6h4l5 4V5Z" />
            <path d="m22 9-6 6" />
            <path d="m16 9 6 6" />
          {:else}
            <path d="M11 5 6 9H2v6h4l5 4V5Z" />
            <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
            <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
          {/if}
        </svg>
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

      <button
        type="button"
        class="icon hover:text-[var(--err)]"
        title="停止投屏并关闭小窗"
        aria-label="停止投屏并关闭小窗"
        onclick={() => void closeMirror()}
      >
        <Icon name="x" size={14} />
      </button>
    </div>
  </header>

  <div class="relative flex flex-1 min-h-0 items-center justify-center bg-black touch-none">
    <canvas
      bind:this={canvasEl}
      tabindex={readOnly ? -1 : 0}
      data-remote-canvas="1"
      aria-label="{displayPeerName} 手机投屏画面"
      class="block max-h-full max-w-full object-contain outline-none {readOnly ? 'cursor-default' : ''} {canvasFocused && !readOnly ? 'ring-1 ring-[var(--accent)]' : ''}"
      style="width: 100%; height: 100%; object-fit: contain;"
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

    <!-- Hidden IME bridge textarea for WebView CJK/Unicode text input -->
    <textarea
      bind:this={imeInputEl}
      data-ime-bridge="1"
      aria-hidden="true"
      tabindex="-1"
      autocapitalize="off"
      autocomplete="off"
      spellcheck="false"
      class="pointer-events-none fixed left-0 top-0 h-px w-px opacity-0"
      onkeydown={(e) => onKeyEvent(e, true)}
      onkeyup={(e) => onKeyEvent(e, false)}
      oninput={(e) => {
        const inputEv = e as unknown as InputEvent;
        if (!inputEv.isComposing && !isImeComposing && imeInputEl) {
          imeInputEl.value = "";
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

    {#if dragOver && !isAirPlay}
      <div
        data-testid="mirror-drop-overlay"
        class="pointer-events-none absolute inset-2 z-30 flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed border-[var(--accent)] bg-black/75 px-4 text-center text-xs font-medium text-white backdrop-blur-xs"
      >
        <Icon name="upload" size={22} />
        <span>松开以发送到手机（支持文件与 APK）</span>
      </div>
    {/if}

    {#if streamError}
      <div class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-2.5 bg-black/80 px-5 text-center text-white">
        <Icon name="alert-triangle" size={22} class="text-[var(--warn)]" />
        <div class="text-xs font-medium">手机投屏连接中断</div>
        <div class="max-w-[280px] text-[11px] text-white/75">{streamError}</div>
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
    {:else if frameSeq === 0}
      <div class="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 bg-black/60 text-xs text-white/80">
        <Icon name="smartphone" size={20} />
        <span>{isAirPlay ? `正在等待 ${displayPeerName} 屏幕镜像连接…` : `正在连接 ${displayPeerName} 画面…`}</span>
      </div>
    {/if}
  </div>

  <div
    bind:this={bottomBarEl}
    class="flex h-10 shrink-0 items-center justify-around gap-0.5 border-t border-[var(--line)] bg-[var(--card-2)] px-1.5 {readOnly ? 'opacity-50' : ''}"
    role="toolbar"
    tabindex="-1"
    aria-label="手机硬件与导航按键"
    aria-disabled={readOnly}
    onmousedown={(e) => e.preventDefault()}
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
    <button type="button" class="icon" title="电源 / 息屏" aria-label="电源 / 息屏" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.POWER)}>
      <Icon name="power" size={14} />
    </button>
    <button type="button" class="icon" title="锁屏" aria-label="锁屏" disabled={!canControl} onclick={() => sendDeviceAction(DEVICE_ACTION.LOCK_SCREEN)}>
      <Icon name="lock" size={14} />
    </button>
  </div>
</div>
