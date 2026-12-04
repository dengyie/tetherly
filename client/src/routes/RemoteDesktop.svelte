<script lang="ts">
  import type { Device, RemoteInputItem, RemoteSessionStatus } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import {
    computeContainRect,
    domCodeToWinVk,
    domEventMods,
    mapClientPointToRemote,
    parseBinaryFrame,
  } from "../lib/remote/keymap";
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
    initialPeer = null,
    onPeerConsumed,
  }: {
    devices: Device[];
    api: Api;
    initialPeer?: string | null;
    onPeerConsumed?: () => void;
  } = $props();

  const PRESETS: SegmentedOption[] = [
    { value: "ultra_smooth", label: "极速流畅" },
    { value: "smooth", label: "流畅" },
    { value: "balanced", label: "均衡" },
    { value: "sharp", label: "清晰" },
    { value: "lossless", label: "无损" },
  ];

  const onlineTrusted = $derived(devices.filter((d) => d.trusted && !d.blocked && d.online));

  let selectedPeer = $state("");
  let preset = $state("smooth");
  let keyboardEnabled = $state(true);
  let zoomPct = $state(100);
  let fitToContainer = $state(true);

  let status = $state<RemoteSessionStatus | null>(null);
  let busy = $state(false);
  let canvasFocused = $state(false);
  let isFullscreen = $state(false);
  let pageHidden = $state(typeof document !== "undefined" ? document.hidden : false);
  let sessionEpoch = 0;

  let frameSeq = $state(0);
  let frameWidth = $state(0);
  let frameHeight = $state(0);
  let measuredFps = $state(0);
  let measuredKbps = $state(0);

  let stageEl = $state<HTMLDivElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let imageDataCache: { w: number; h: number; img: ImageData } | null = null;

  // Pointer coalescing (~60Hz max) so mouse tracking never floods loopback POSTs.
  let pendingMove: { x: number; y: number } | null = null;
  let moveRafId: number | null = null;
  let inputInFlight = false;
  let queuedEvents: RemoteInputItem[] = [];

  const active = $derived(Boolean(status?.active));

  const sessionIndicator = $derived.by((): { tone: Status; label: string } => {
    if (busy) return { tone: "connecting", label: "连接中…" };
    if (active) {
      return frameWidth > 0 ? { tone: "online", label: "实时控制中" } : { tone: "connecting", label: "等待首帧…" };
    }
    return { tone: "offline", label: "未连接" };
  });

  const activeDeviceName = $derived.by(() => {
    const pid = status?.peer_id || selectedPeer;
    const match = devices.find((d) => d.id === pid);
    return match ? match.alias || match.name : pid || "远端主机";
  });

  // Auto-select initialPeer passed from Devices page, or fall back to first online trusted peer.
  $effect(() => {
    if (initialPeer) {
      selectedPeer = initialPeer;
      onPeerConsumed?.();
      if (!active && !busy) {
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
        if (s.preset) {
          preset = s.preset;
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });

  // Poll session status every 1500ms while active for RTT / throughput / disconnect detection.
  $effect(() => {
    if (!active) {
      measuredFps = 0;
      measuredKbps = 0;
      return;
    }
    let stopped = false;
    let prevBytes = status?.rx_bytes ?? 0;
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
          if (!next.active) {
            frameSeq = 0;
            frameWidth = 0;
            frameHeight = 0;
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

  // High-frequency binary frame loop (`GET /api/v1/screen/frame` / Tauri IPC).
  $effect(() => {
    if (!active || pageHidden) return;
    const ctrl = new AbortController();
    let cancelled = false;
    let cursorSeq = frameSeq;
    let windowCount = 0;
    let windowStart = performance.now();

    const pump = async () => {
      while (!cancelled && !ctrl.signal.aborted) {
        try {
          const pkt = await api.fetchScreenFrame(cursorSeq, 250, ctrl.signal);
          if (cancelled) break;
          if (!pkt) continue;
          const decoded = parseBinaryFrame(pkt);
          if (!decoded) continue;
          cursorSeq = decoded.seq;
          frameSeq = decoded.seq;
          frameWidth = decoded.width;
          frameHeight = decoded.height;
          paintFrame(decoded.width, decoded.height, decoded.rgba);

          windowCount += 1;
          const now = performance.now();
          if (now - windowStart >= 1000) {
            measuredFps = Math.round((windowCount * 1000) / (now - windowStart));
            windowCount = 0;
            windowStart = now;
          }
        } catch (err) {
          if (cancelled || ctrl.signal.aborted) break;
          if (err instanceof DOMException && err.name === "AbortError") break;
          await new Promise((r) => setTimeout(r, 150));
        }
      }
    };

    void pump();
    return () => {
      cancelled = true;
      ctrl.abort();
      if (moveRafId !== null) {
        cancelAnimationFrame(moveRafId);
        moveRafId = null;
      }
      pendingMove = null;
      queuedEvents = [];
      imageDataCache = null;
      void api.sendRemoteInput({ events: [{ kind: "release_all" }] }).catch(() => {});
    };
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

  function paintFrame(width: number, height: number, rgba: Uint8ClampedArray<ArrayBuffer>) {
    const el = canvasEl;
    if (!el) return;
    if (el.width !== width || el.height !== height) {
      el.width = width;
      el.height = height;
      imageDataCache = null;
    }
    const ctx = el.getContext("2d", { alpha: false });
    if (!ctx) return;
    if (!imageDataCache || imageDataCache.w !== width || imageDataCache.h !== height) {
      imageDataCache = { w: width, h: height, img: ctx.createImageData(width, height) };
    }
    imageDataCache.img.data.set(rgba);
    ctx.putImageData(imageDataCache.img, 0, 0);
  }

  async function flushInputQueue() {
    if (inputInFlight || queuedEvents.length === 0) return;
    inputInFlight = true;
    try {
      while (queuedEvents.length > 0 && active) {
        const batch = queuedEvents.splice(0, 32);
        await api.sendRemoteInput({ events: batch });
      }
    } catch {
      // Transient drop is ignored so interactive loop stays responsive.
    } finally {
      inputInFlight = false;
    }
  }

  function sendImmediate(events: RemoteInputItem[]) {
    if (!active || events.length === 0) return;
    if (queuedEvents.length > 64) {
      queuedEvents.splice(0, queuedEvents.length - 32);
    }
    queuedEvents.push(...events);
    void flushInputQueue();
  }

  function scheduleMove(x: number, y: number) {
    pendingMove = { x, y };
    if (moveRafId !== null) return;
    moveRafId = requestAnimationFrame(() => {
      moveRafId = null;
      if (!pendingMove || !active) return;
      const pt = pendingMove;
      pendingMove = null;
      sendImmediate([{ kind: "move", x: pt.x, y: pt.y }]);
    });
  }

  function buttonMaskOf(btn: number): number | null {
    if (btn === 0) return 1;
    if (btn === 2) return 2;
    if (btn === 1) return 4;
    return null;
  }

  function canvasContentRect() {
    if (!canvasEl) return null;
    const rect = canvasEl.getBoundingClientRect();
    if (fitToContainer && frameWidth > 0 && frameHeight > 0) {
      return computeContainRect(rect, frameWidth, frameHeight);
    }
    return rect;
  }

  function onPointerMove(e: PointerEvent) {
    if (!active || !canvasEl) return;
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    if (pt) scheduleMove(pt.x, pt.y);
  }

  function onPointerDown(e: PointerEvent) {
    if (!active || !canvasEl) return;
    canvasEl.focus();
    try {
      canvasEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore synthetic events without active pointer capture
    }
    const mask = buttonMaskOf(e.button);
    const rect = canvasContentRect();
    const pt = rect ? mapClientPointToRemote(e.clientX, e.clientY, rect) : null;
    const batch: RemoteInputItem[] = [];
    if (pt) batch.push({ kind: "move", x: pt.x, y: pt.y });
    if (mask !== null) {
      e.preventDefault();
      batch.push({ kind: "button", mask, down: true });
    }
    sendImmediate(batch);
  }

  function onPointerUp(e: PointerEvent) {
    if (!active || !canvasEl) return;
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
    if (!canvasEl) return;
    try {
      if (canvasEl.hasPointerCapture(e.pointerId)) {
        canvasEl.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }
    if (active) {
      sendImmediate([{ kind: "release_all" }]);
    }
  }

  function onWheel(e: WheelEvent) {
    if (!active) return;
    e.preventDefault();
    const scale = e.deltaMode === 1 ? 1 : 1 / 40;
    const dx = Math.max(-10, Math.min(10, Math.round(e.deltaX * scale)));
    const dy = Math.max(-10, Math.min(10, Math.round(-e.deltaY * scale)));
    if (dx !== 0 || dy !== 0) {
      sendImmediate([{ kind: "wheel", dx, dy }]);
    }
  }

  function onKeyEvent(e: KeyboardEvent, down: boolean) {
    if (!active || !keyboardEnabled) return;
    if (e.isComposing || e.keyCode === 229) return;
    const vk = domCodeToWinVk(e.code);
    if (vk === null) return;
    e.preventDefault();
    e.stopPropagation();
    sendImmediate([{ kind: "key", code: vk, down, mods: domEventMods(e) }]);
  }

  async function startSession(peerOverride?: string) {
    const peer = peerOverride || selectedPeer;
    if (!peer || busy) return;
    busy = true;
    sessionEpoch += 1;
    frameSeq = 0;
    frameWidth = 0;
    frameHeight = 0;
    try {
      const next = await api.startRemoteSession({ peer, preset, embedded_viewer: true });
      sessionEpoch += 1;
      status = next;
      if (next.preset) preset = next.preset;
      pushToast(`已连接到 ${activeDeviceName}`, "success");
      queueMicrotask(() => canvasEl?.focus());
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 6000);
    } finally {
      busy = false;
    }
  }

  async function stopSession() {
    if (busy) return;
    busy = true;
    sessionEpoch += 1;
    try {
      const next = await api.stopRemoteSession({ reason: "user disconnected" });
      sessionEpoch += 1;
      status = next;
      frameSeq = 0;
      frameWidth = 0;
      frameHeight = 0;
      pushToast("已断开远程桌面", "info");
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      busy = false;
    }
  }

  async function onPresetChange(nextPreset: string) {
    preset = nextPreset;
    if (!active) return;
    await withToast(async () => {
      status = await api.patchRemotePreset({ preset: nextPreset });
    }, "画质预设已切换");
  }

  async function toggleFullscreen() {
    if (!stageEl || typeof document === "undefined") return;
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else {
        await stageEl.requestFullscreen();
      }
    } catch {
      // ignore fullscreen rejection in headless WebViews
    }
  }
</script>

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
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <label class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--fg-2)]">
        <Switch checked={keyboardEnabled} label="转发键盘输入" onchange={(v) => (keyboardEnabled = v)} />
        <span>键盘转发</span>
      </label>

      <ZoomControlBar
        bind:value={zoomPct}
        min={50}
        max={200}
        step={25}
        presets={[50, 75, 100, 125, 150]}
        onchange={() => (fitToContainer = false)}
        onfit={() => {
          fitToContainer = true;
          zoomPct = 100;
        }}
      />

      {#if active}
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
      <span class="ml-auto flex items-center gap-1 text-[11px]">
        <Icon name="cursor" size={12} />
        {canvasFocused ? "画布已聚焦（按键直通远端）" : "点击画面即可发送键盘输入"}
      </span>
    {/if}
  </div>
</section>

<div
  bind:this={stageEl}
  class="panel relative flex min-h-[440px] flex-1 items-center justify-center overflow-auto bg-[#0b0e14] p-2"
>
  {#if !active}
    <EmptyState
      icon="desktop"
      title={onlineTrusted.length > 0 ? "准备就绪，选择设备即可开启远程桌面" : "暂无在线的可信设备"}
      description={onlineTrusted.length > 0
        ? "默认使用 H.264 流畅模式（75% 缩放 · 24 FPS），可随时无感切换清晰度或极速流畅。"
        : "请先在「设备」页面连接一台已配对的 Windows 或 macOS 主机。"}
    >
    </EmptyState>
    {#if onlineTrusted.length > 0}
      <div class="absolute bottom-5 flex flex-wrap justify-center gap-2">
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
  {:else}
    <canvas
      bind:this={canvasEl}
      tabindex="0"
      data-remote-canvas="1"
      aria-label="{activeDeviceName} 远程桌面画布"
      class="block cursor-crosshair rounded border border-white/10 outline-none focus:ring-2 focus:ring-[var(--accent)] {fitToContainer
        ? 'max-h-full max-w-full object-contain'
        : ''}"
      style={fitToContainer
        ? "width: 100%; height: 100%; object-fit: contain;"
        : frameWidth > 0 && frameHeight > 0
          ? `width: ${Math.round((frameWidth * zoomPct) / 100)}px; height: ${Math.round((frameHeight * zoomPct) / 100)}px;`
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
      onblur={() => {
        canvasFocused = false;
        sendImmediate([{ kind: "release_all" }]);
      }}
    ></canvas>

    {#if frameSeq === 0}
      <div class="pointer-events-none absolute inset-0 flex items-center justify-center bg-black/55 text-xs text-white/80">
        正在请求 {activeDeviceName} 的 H.264 画面…
      </div>
    {/if}
  {/if}
</div>
