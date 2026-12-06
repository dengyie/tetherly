<script module lang="ts">
  export const TRAY_RESIZE_EPSILON_PX = 1;

  export type TraySize = { width: number; height: number };

  /**
   * Coalesce ResizeObserver / wake resize checks into one requestAnimationFrame
   * per frame and suppress redundant IPC emissions when (width, height) change
   * is within `epsilonPx` (preventing Win32 SetWindowPos / Tauri IPC storms).
   */
  export function createTrayResizeCoalescer(opts: {
    measure: () => TraySize | null;
    emit: (height: number) => void;
    scheduleFrame?: (cb: () => void) => number;
    cancelFrame?: (id: number) => void;
    epsilonPx?: number;
  }) {
    const epsilon = Math.max(1, opts.epsilonPx ?? TRAY_RESIZE_EPSILON_PX);
    const scheduleFrame =
      opts.scheduleFrame ??
      ((cb: () => void) =>
        typeof requestAnimationFrame === "function"
          ? requestAnimationFrame(cb)
          : (setTimeout(cb, 16) as unknown as number));
    const cancelFrame =
      opts.cancelFrame ??
      ((id: number) => {
        if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id);
        else clearTimeout(id);
      });

    let rafId: number | null = null;
    let lastSent: TraySize | null = null;
    let disposed = false;

    const flush = () => {
      rafId = null;
      if (disposed) return;
      const next = opts.measure();
      if (!next || next.height <= 0) return;
      if (
        lastSent !== null &&
        Math.abs(next.width - lastSent.width) <= epsilon &&
        Math.abs(next.height - lastSent.height) <= epsilon
      ) {
        return;
      }
      lastSent = { width: next.width, height: next.height };
      opts.emit(next.height);
    };

    const schedule = () => {
      if (disposed || rafId !== null) return;
      rafId = scheduleFrame(flush);
    };

    const dispose = () => {
      disposed = true;
      if (rafId !== null) {
        cancelFrame(rafId);
        rafId = null;
      }
    };

    return { schedule, flush, dispose };
  }
</script>

<script lang="ts">
  // Menubar panel (§6.3 / §225): frameless 380-wide popover in Tauri / daemon NSPanel.
  import type { DevicesState } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import { cursorAway, isDriven, isDriving, peerName } from "../lib/stores/input";
  import type { TransfersState } from "../lib/stores/transfers";
  import type { LinkState } from "../lib/transport/transport";
  import type { SettingsState } from "../lib/stores/settings";
  import type { Api } from "../lib/api/client";
  import { onMount } from "svelte";
  import { emitter } from "../lib/transport/traybridge";
  import { isTauri, listenWindowVisibility } from "../lib/transport/tauri";
  import { brandLogo, brandName } from "../lib/brand";
  import Icon from "../lib/ui/Icon.svelte";

  let {
    devices,
    input,
    transfers,
    settings,
    link,
    api,
    onRefresh,
  }: {
    devices: DevicesState;
    input: InputState;
    transfers: TransfersState;
    settings: SettingsState;
    link: LinkState;
    api: Api | null;
    onRefresh?: () => void;
  } = $props();

  const online = $derived([...devices.byId.values()].filter((d) => d.online && d.trusted));
  const activeTransfers = $derived(
    transfers.transfers?.transfers.filter((t) => t.phase === "transferring" || t.phase === "verifying") ?? [],
  );
  const paused = $derived(!!settings.settings && !settings.settings.general.advertise);

  const away = $derived(cursorAway(input.input));
  const driving = $derived(isDriving(input.input));
  const driven = $derived(isDriven(input.input));
  const peer = $derived(peerName(input.input, devices.byId));
  const stateLine = $derived.by(() => {
    if (link !== "live") return link === "offline" ? "daemon 未连接" : "重新同步…";
    if (!input.input) return "…";
    if (away) return peer ? `键鼠在 ${peer}` : "键鼠在对端";
    if (paused) return "共享已暂停";
    return "键鼠在本机";
  });
  const stateSub = $derived.by(() => {
    if (link !== "live") return "等待本机 daemon";
    if (paused) return "设备对局域网不可见";
    if (away) return driving ? "点击「收回键鼠」或 Ctrl+Alt+Esc 收回" : "对端推到屏幕边缘即可跨到本机";
    if (driven) return `${peer ?? "对端"} 正在控制本机`;
    return online.length === 0 ? "共享中 · 等待设备" : `共享中 · ${online.length} 台在线`;
  });
  const tone = $derived(link !== "live" ? "err" : paused ? "warn" : away || driven ? "info" : "ok");

  let toggling = $state(false);
  let reclaiming = $state(false);
  let syncing = $state(false);
  let attachingPeer = $state<string | null>(null);
  let actionError = $state<string | null>(null);

  async function toggleShare() {
    if (!api || toggling) return;
    const on = settings.settings?.general.advertise ?? true;
    toggling = true;
    actionError = null;
    try {
      await api.patchSettings({ advertise: !on });
      emitter.send("tray-action", { action: "toggled", value: !on });
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      actionError = msg;
      emitter.send("tray-action", { action: "error", message: msg });
    } finally {
      toggling = false;
    }
  }

  async function reclaimInput() {
    if (!api || reclaiming) return;
    reclaiming = true;
    actionError = null;
    try {
      await api.releaseInput();
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      reclaiming = false;
    }
  }

  async function syncClipboard() {
    if (!api || syncing) return;
    syncing = true;
    actionError = null;
    try {
      await api.syncClip({});
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      syncing = false;
    }
  }

  async function attachPeer(id: string) {
    if (!api || attachingPeer !== null) return;
    attachingPeer = id;
    actionError = null;
    try {
      await api.attachInput({ peer: id });
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      attachingPeer = null;
    }
  }

  const pct = (t: { transferred: number; total: number }) => (t.total > 0 ? Math.floor((t.transferred / t.total) * 100) : 0);
  const openMain = () => emitter.send("tray-action", { action: "open-main" });
  const quit = () => emitter.send("tray-action", { action: "quit" });
  const refresh = () => {
    if (onRefresh) {
      onRefresh();
      reportHeight();
    } else {
      location.reload();
    }
  };

  let panelEl = $state<HTMLElement | null>(null);
  let topEl = $state<HTMLElement | null>(null);
  let viewEl = $state<HTMLElement | null>(null);
  let stackEl = $state<HTMLElement | null>(null);
  let footEl = $state<HTMLElement | null>(null);
  let scheduleResize: (() => void) | null = null;
  function reportHeight() {
    scheduleResize?.();
  }
  function measureTraySize(): TraySize | null {
    if (typeof document !== "undefined" && document.hidden) return null;
    if (!topEl || !viewEl || !stackEl || !footEl) return null;
    const cs = getComputedStyle(viewEl);
    const pad = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.paddingBottom) || 0);
    const height = Math.ceil(topEl.offsetHeight + stackEl.offsetHeight + pad + footEl.offsetHeight);
    const width = Math.ceil(panelEl?.offsetWidth ?? viewEl.offsetWidth ?? 0);
    return { width, height };
  }
  onMount(() => {
    const coalescer = createTrayResizeCoalescer({
      measure: measureTraySize,
      emit: (height) => emitter.send("tray-action", { action: "resize", height }),
    });
    scheduleResize = coalescer.schedule;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        emitter.send("tray-action", { action: "close" });
      }
    };
    const onWake = () => {
      if (typeof document === "undefined" || !document.hidden) reportHeight();
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("focus", onWake);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onWake);
    }
    const unsubVis = isTauri()
      ? listenWindowVisibility((visible) => {
          if (visible) reportHeight();
        })
      : null;
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => reportHeight()) : null;
    if (ro) {
      for (const el of [topEl, stackEl, footEl]) if (el) ro.observe(el);
      reportHeight();
    }
    return () => {
      scheduleResize = null;
      coalescer.dispose();
      ro?.disconnect();
      unsubVis?.();
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("focus", onWake);
      if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onWake);
    };
  });
</script>

<div class="tp" bind:this={panelEl} data-testid="tray-panel">
  <header class="tp-top" bind:this={topEl}>
    <div class="tp-brand">
      <img src={brandLogo} alt="" width="18" height="18" draggable="false" />
      <span>{brandName}</span>
    </div>
    <div class="tp-actions">
      <button type="button" class="tp-ic" title="同步剪贴板" aria-label="同步剪贴板" disabled={!api || syncing || link !== "live"} onclick={syncClipboard}><Icon name="clipboard" size={14} /></button>
      <button type="button" class="tp-ic" title="刷新" aria-label="刷新" onclick={refresh}><Icon name="refresh" size={14} /></button>
      <button type="button" class="tp-ic" title="打开主窗口" aria-label="打开主窗口" onclick={openMain}><Icon name="external-link" size={14} /></button>
    </div>
  </header>

  <main class="tp-view" bind:this={viewEl}>
    <div class="tp-stack" bind:this={stackEl}>
      {#if actionError}
        <div class="rounded-lg border border-[var(--err)]/40 bg-[var(--err)]/10 px-2.5 py-1.5 text-[11.5px] text-[var(--err)]" role="alert">
          操作失败：{actionError}
        </div>
      {/if}
      <section class="list">
        <div class="row">
          <span class="tp-dot {tone}"></span>
          <div class="main">
            <div class="name" data-testid="tray-state">{stateLine}</div>
            <div class="sub" data-testid="tray-sub">{stateSub}</div>
          </div>
          <div class="acts">
            {#if away && driving}
              <button type="button" class="btn btn-primary" disabled={!api || reclaiming} onclick={reclaimInput} data-testid="tray-reclaim">收回键鼠</button>
            {/if}
            <button type="button" class="btn {paused ? 'btn-primary' : ''}" disabled={!api} aria-busy={toggling} onclick={toggleShare} data-testid="tray-toggle">{paused ? "恢复共享" : "暂停共享"}</button>
          </div>
        </div>
      </section>

      <section class="list">
        <div class="list-title">设备</div>
        {#if online.length === 0}
          <div class="empty">没有在线设备</div>
        {:else}
          {#each online as d (d.id)}
            <div class="row compact hov" data-testid="tray-device">
              <span class="ic"><Icon name="monitor" size={14} /></span>
              <div class="main"><div class="name truncate">{d.alias || d.name}</div></div>
              <span class="val mono mr-1">{d.rtt_ms != null ? `${d.rtt_ms}ms` : ""}</span>
              <div class="acts">
                <button
                  type="button"
                  class="btn btn-sm"
                  title="打开远程桌面"
                  data-testid="tray-remote"
                  onclick={() => emitter.send("tray-action", { action: "open-main", route: "remote", peer: d.id })}
                >远程</button>
                <button type="button" class="btn btn-sm" disabled={!api || attachingPeer !== null || link !== "live"} onclick={() => attachPeer(d.id)}>切入</button>
              </div>
            </div>
          {/each}
        {/if}
      </section>

      <section class="list">
        <div class="list-title">传输</div>
        {#if activeTransfers.length === 0}
          <div class="empty">没有进行中的传输</div>
        {:else}
          {#each activeTransfers as t (t.transfer_id)}
            <div class="row" data-testid="tray-transfer">
              <span class="ic"><Icon name={t.direction === "inbound" ? "download" : "upload"} size={14} /></span>
              <div class="main">
                <div class="name truncate">{t.filename}</div>
                <div class="tp-bar"><i style="width: {pct(t)}%"></i></div>
              </div>
              <span class="val mono">{pct(t)}%</span>
            </div>
          {/each}
        {/if}
      </section>
    </div>
  </main>

  <footer class="tp-foot" bind:this={footEl}>
    <button type="button" class="tp-txt" onclick={openMain} data-testid="tray-open">打开主窗口</button>
    <button type="button" class="tp-txt" onclick={quit} data-testid="tray-quit">退出</button>
  </footer>
</div>

<style>
  .tp {
    --card-edge: 0 0 0 1px rgba(0, 0, 0, 0.05), 0 1px 2px rgba(0, 0, 0, 0.04);
    display: flex;
    flex-direction: column;
    height: 100%;
    background: color-mix(in srgb, var(--bg) 93%, transparent);
    color: var(--fg);
    font-size: 13px;
    border-radius: 12px;
    overflow: hidden;
    contain: layout style;
    box-shadow: inset 0 0 0 1px var(--line-2);
  }
  :global(html.dark) .tp {
    --card-edge: inset 0 0 0 1px rgba(255, 255, 255, 0.06);
  }
  .tp-top {
    display: flex;
    align-items: center;
    min-height: 46px;
    padding: 6px 6px 4px 12px;
  }
  .tp-brand { display: flex; align-items: center; gap: 7px; font-weight: 600; font-size: 13px; }
  .tp-brand img { border-radius: 5px; }
  .tp-actions { margin-left: auto; display: flex; align-items: center; gap: 2px; }
  .tp-ic {
    width: 28px; height: 28px; display: inline-flex; align-items: center; justify-content: center;
    border: 0; border-radius: 7px; background: transparent; color: var(--muted); cursor: pointer;
  }
  .tp-ic:hover:not(:disabled) { background: var(--pill); color: var(--fg); }
  .tp-ic:disabled { opacity: 0.4; cursor: not-allowed; }
  .tp-view { flex: 1; min-height: 0; overflow-y: auto; padding: 2px 10px 8px; }
  .tp-stack { display: flex; flex-direction: column; gap: 8px; }
  .tp-dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; background: var(--offline); }
  .tp-dot.ok { background: var(--ok); }
  .tp-dot.warn { background: var(--warn); }
  .tp-dot.err { background: var(--err); }
  .tp-dot.info { background: var(--accent); }
  .tp-bar { height: 4px; margin-top: 5px; border-radius: 2px; background: var(--seg-track); overflow: hidden; }
  .tp-bar > i { display: block; height: 100%; background: var(--accent); border-radius: 2px; }
  .tp-foot {
    display: flex; align-items: center; justify-content: space-between;
    padding: 8px 14px 10px; border-top: 1px solid var(--line-2);
  }
  .tp-txt {
    border: 0; background: transparent; padding: 4px 6px; border-radius: 6px;
    color: var(--fg-2); font: inherit; font-size: 12.5px; cursor: pointer;
  }
  .tp-txt:hover { background: var(--pill); color: var(--fg); }
</style>
