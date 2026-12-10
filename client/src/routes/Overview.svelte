<script lang="ts">
  import { deviceDisplayName, effectiveAlias, validateDisplayName, type DevicesState } from "../lib/stores/devices";
  import type { SystemState } from "../lib/stores/system";
  import type { InputState } from "../lib/stores/input";
  import { cursorAway, isDriven, isDriving, peerName } from "../lib/stores/input";
  import type { PairingState } from "../lib/stores/pairing";
  import type { Inbox, LinkPath, PinGrant, Transfers } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { encodeQrMatrix, qrMatrixToSvgPath } from "../lib/qr";
  import type { LinkState } from "../lib/transport/transport";
  import { isTauri, reconnectDaemon, restartDaemonService, type LinkDetail } from "../lib/shell/bridge";
  import { formatOfflineReason } from "../lib/stores/link";
  import { bytes, uptime } from "../lib/fmt";
  import { pushToast, withToast } from "../lib/ui/toast";
  import AgentErrorRecovery from "../lib/ui/AgentErrorRecovery.svelte";
  import EditableHeading from "../lib/ui/EditableHeading.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import AnimatedCounter from "../lib/ui/AnimatedCounter.svelte";
  import ProgressBar from "../lib/ui/ProgressBar.svelte";
  import StatusIndicator from "../lib/ui/StatusIndicator.svelte";

  let {
    devices,
    system,
    input,
    pairing,
    transfers = null,
    inbox = null,
    link = "live" as LinkState,
    linkDetail = null as LinkDetail | null,
    api,
    onRemote,
    onDevices,
    onLayout,
    onOpenDiagnostics,
    onReconnect,
    onRestartDaemon,
    onSystemRenamed,
  }: {
    devices: DevicesState;
    system: SystemState;
    input: InputState;
    pairing: PairingState;
    transfers?: Transfers | null;
    inbox?: Inbox | null;
    link?: LinkState;
    linkDetail?: LinkDetail | null;
    api: Api;
    onRemote?: (peerId?: string) => void;
    onDevices?: (peerId: string) => void;
    onLayout?: () => void;
    onOpenDiagnostics?: () => void;
    onReconnect?: () => void | Promise<void>;
    onRestartDaemon?: () => void | Promise<void>;
    onSystemRenamed?: (name: string) => void;
  } = $props();

  const all = $derived([...devices.byId.values()]);
  const online = $derived(all.filter((d) => d.online && d.trusted && !d.blocked));
  const trusted = $derived(all.filter((d) => d.trusted && !d.blocked));

  const away = $derived(cursorAway(input.input));
  const driving = $derived(isDriving(input.input));
  const driven = $derived(isDriven(input.input));
  const peer = $derived(peerName(input.input, devices.byId));
  const seatLabel = $derived.by(() => {
    if (!input.input) return "…";
    if (!away) return "本机";
    return peer ? `对端 ${peer}` : "对端";
  });
  const seatSub = $derived.by(() => {
    if (away) return driving ? "键鼠已跨到其他设备，可随时收回。" : "键鼠在对端本机，对端推到屏幕边缘即可跨到这里。";
    if (driven) return `${peer ?? "对端"} 正在控制本机。`;
    return "键鼠当前归本机，推到屏幕边缘即可跨屏。";
  });
  const canRelease = $derived(away && driving);

  let pin = $state("");
  let pinGrantMeta = $state<PinGrant | null>(null);
  let pinBusy = $state(false);
  let clipBusy = $state(false);
  let renamingLocal = $state(false);
  let recoveryBusy = $state(false);
  let pinInputEl: HTMLInputElement | undefined = $state();
  let totalWindowSecs = $state(180);
  let remainingSecs = $state(0);

  const hasRelay = $derived(
    online.some((d) => d.path === "relay") ||
      Boolean(pinGrantMeta?.relay_addr) ||
      Boolean(system.system?.features?.includes("relay")),
  );
  const PATH_LABEL: Record<LinkPath, string> = {
    lan: "局域网",
    overlay: "Overlay",
    relay: "中继",
  };
  const pathLabel = (p: LinkPath | null | undefined) => (p ? (PATH_LABEL[p] ?? p) : "");
  const pathBadgeClass = (p: LinkPath | null | undefined) =>
    p === "relay" ? "badge-accent" : p === "overlay" ? "badge-ok" : "";

  const pinActive = $derived(pairing.pairing?.pin_active === true);
  $effect(() => {
    const exp = pairing.pairing?.pin_expires_in_secs ?? 0;
    if (pinActive && exp > 0) {
      remainingSecs = exp;
      if (exp > totalWindowSecs) totalWindowSecs = exp;
    } else if (!pinActive) {
      remainingSecs = 0;
    }
  });

  const countingDown = $derived(pinActive && remainingSecs > 0);
  $effect(() => {
    if (!countingDown) return;
    const id = setInterval(() => {
      remainingSecs = Math.max(0, remainingSecs - 1);
    }, 1000);
    return () => clearInterval(id);
  });

  const qrSvg = $derived.by(() => {
    if (!pin || !pinGrantMeta?.pair_uri) return null;
    const matrix = encodeQrMatrix(pinGrantMeta.pair_uri);
    return matrix ? qrMatrixToSvgPath(matrix) : null;
  });

  async function runPin(op: () => Promise<PinGrant | null>) {
    pinBusy = true;
    await withToast(async () => {
      const rep = await op();
      if (rep) {
        pin = rep.pin;
        pinGrantMeta = rep;
        if (typeof rep.expires_in_secs === "number" && rep.expires_in_secs > 0) {
          remainingSecs = rep.expires_in_secs;
          totalWindowSecs = Math.max(rep.expires_in_secs, 60);
        }
      } else {
        pin = "";
        pinGrantMeta = null;
      }
    });
    pinBusy = false;
  }

  const showPin = () => runPin(async () => (pinActive ? await api.pin() : await api.rotatePin()));
  const rotatePin = () => runPin(async () => await api.rotatePin());
  const revokePin = () =>
    runPin(async () => {
      await api.revokePin();
      return null;
    });

  async function copyPin() {
    if (!pin) return;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(pin);
        pushToast("PIN 已复制到剪贴板", "success");
        return;
      } catch {
        // Fall through to execCommand / manual selection fallback.
      }
    }
    if (typeof document !== "undefined") {
      let ok = false;
      const ta = document.createElement("textarea");
      ta.value = pin;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      try {
        ta.select();
        ta.setSelectionRange(0, pin.length);
        ok = typeof document.execCommand === "function" && document.execCommand("copy");
      } catch {
        ok = false;
      } finally {
        ta.remove();
      }
      if (ok) {
        pushToast("PIN 已复制到剪贴板", "success");
        return;
      }
      pinInputEl?.focus();
      pinInputEl?.select();
    }
    pushToast("自动复制失败，已选中 PIN 请按 Ctrl/Cmd+C 手动复制", "warning", 5000);
  }

  async function copyPairUri() {
    const uri = pinGrantMeta?.pair_uri;
    if (!uri) return;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(uri);
        pushToast("配对链接已复制到剪贴板", "success");
        return;
      } catch {
        // Fall through to execCommand fallback.
      }
    }
    if (typeof document !== "undefined") {
      let ok = false;
      const ta = document.createElement("textarea");
      ta.value = uri;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      try {
        ta.select();
        ta.setSelectionRange(0, uri.length);
        ok = typeof document.execCommand === "function" && document.execCommand("copy");
      } catch {
        ok = false;
      } finally {
        ta.remove();
      }
      if (ok) {
        pushToast("配对链接已复制到剪贴板", "success");
        return;
      }
    }
    pushToast("复制配对链接失败，请手动复制", "warning", 5000);
  }

  async function syncClipboard() {
    if (clipBusy) return;
    clipBusy = true;
    try {
      await withToast(() => api.syncClip({}), "剪贴板同步请求已发送");
    } finally {
      clipBusy = false;
    }
  }

  let wasActive = false;
  $effect(() => {
    if (wasActive && !pinActive) {
      pin = "";
      pinGrantMeta = null;
    }
    wasActive = pinActive;
  });

  const pinPct = $derived(pinActive && totalWindowSecs > 0 ? Math.min(100, Math.round((remainingSecs / totalWindowSecs) * 100)) : 0);
  const releaseInput = () => withToast(() => api.releaseInput(), "已收回键鼠");

  async function renameLocal(rawNext: string) {
    const err = validateDisplayName(rawNext);
    if (err) {
      pushToast(err, "error");
      throw new Error(err);
    }
    const trimmed = rawNext.trim();
    if (trimmed === system.system?.name) return;
    renamingLocal = true;
    try {
      await api.patchSettings({ name: trimmed });
      onSystemRenamed?.(trimmed);
      pushToast("本机名称已更新", "success");
    } catch (e) {
      pushToast(e instanceof Error ? e.message : String(e), "error");
      throw e;
    } finally {
      renamingLocal = false;
    }
  }

  async function handleRestartDaemon() {
    if (recoveryBusy) return;
    recoveryBusy = true;
    try {
      if (onRestartDaemon) {
        await onRestartDaemon();
      } else if (isTauri()) {
        const res = await restartDaemonService();
        pushToast(res.message || (res.ok ? "已重启后台服务" : "重启失败"), res.ok ? "success" : "error");
      } else {
        pushToast("浏览器模式下请手动重启 Daemon 服务", "info");
      }
    } finally {
      recoveryBusy = false;
    }
  }

  async function handleReconnect() {
    if (recoveryBusy) return;
    recoveryBusy = true;
    try {
      if (onReconnect) {
        await onReconnect();
      } else if (isTauri()) {
        await reconnectDaemon();
      }
    } finally {
      recoveryBusy = false;
    }
  }
</script>

<PageHeader subtitle="本机状态、输入归属与配对入口" />

{#if link !== "live"}
  <div data-testid="overview-offline-recovery" class="flex flex-col gap-2">
    <AgentErrorRecovery
      title={link === "offline" ? "本机后台服务未连接" : "正在连接本机后台服务…"}
      badge={linkDetail?.reason ?? link}
      description={formatOfflineReason(linkDetail, link)}
      retryLabel="重启后台服务"
      resetLabel="立即重连"
      loading={recoveryBusy}
      supportText={onOpenDiagnostics ? "可前往「诊断」页查看本地日志与崩溃记录" : ""}
      onretry={() => void handleRestartDaemon()}
      onreset={() => void handleReconnect()}
    />
    {#if onOpenDiagnostics}
      <div class="flex justify-end">
        <button type="button" class="btn btn-sm" onclick={() => onOpenDiagnostics?.()}>
          <Icon name="terminal" size={12} />前往诊断页查看本地日志
        </button>
      </div>
    {/if}
  </div>
{/if}

<div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
  <div class="list row stat"><span class="k">在线设备</span><AnimatedCounter target={online.length} class="v" /></div>
  <div class="list row stat"><span class="k">已配对</span><AnimatedCounter target={trusted.length} class="v" /></div>
  <div class="list row stat">
    <span class="k">输入归属</span>
    <span class="v truncate {away || driven ? 'text-amber-600 dark:text-amber-400' : ''}" style="font-size: 16px">{seatLabel}</span>
  </div>
  <div class="list row stat">
    <span class="k">运行时长</span>
    <span class="v truncate" style="font-size: 16px">{system.system ? uptime(system.system.uptime_secs) : "…"}</span>
  </div>
</div>

<div class="list" data-testid="overview-quick-actions">
  <div class="row compact flex-wrap gap-2">
    <span class="dim text-[12px]">快捷操作</span>
    <div class="acts flex-wrap">
      <button type="button" class="btn btn-sm btn-primary" onclick={() => onRemote?.()}>
        <Icon name="desktop" size={13} />远程桌面
      </button>
      <button type="button" class="btn btn-sm" disabled={clipBusy} onclick={() => void syncClipboard()}>
        <Icon name="clipboard" size={13} />同步剪贴板
      </button>
      <button type="button" class="btn btn-sm" onclick={() => onLayout?.()}>
        <Icon name="layout" size={13} />布局拓扑
      </button>
    </div>
  </div>
</div>

<div class="grid gap-x-4 lg:grid-cols-2">
  <div>
    <div class="list-title">本机</div>
    <div class="list">
      {#if system.system}
        <div class="row compact">
          <div class="main name shrink-0">名称</div>
          <div class="min-w-0 max-w-[65%]">
            <EditableHeading
              size="sm"
              value={system.system.name}
              placeholder="输入本机名称"
              title="点击重命名本机"
              ariaLabel="重命名本机名称"
              disabled={link !== "live" || renamingLocal}
              busy={renamingLocal}
              showControls={true}
              onCommit={renameLocal}
            />
          </div>
        </div>
        <div class="row compact"><div class="main name">版本</div><span class="val">{system.system.version} <span class="dim">· api {system.system.api}</span></span></div>
        <div class="row compact"><div class="main name">平台</div><span class="val">{system.system.platform}</span></div>
        <div class="row compact"><div class="main name">对端</div><span class="val">{system.system.peers.live} 在线 · {system.system.peers.trusted} 已信任</span></div>
        {#if hasRelay}
          <div class="row compact" data-testid="overview-relay-status">
            <div class="main name">跨网中继</div>
            <span class="val flex items-center gap-1.5">
              <span class="badge badge-accent">含跨网中继</span>
              {#if pinGrantMeta?.relay_addr}
                <span class="mono text-[11px] dim">{pinGrantMeta.relay_addr}</span>
              {/if}
            </span>
          </div>
        {/if}
        <div class="row compact">
          <div class="main name">传输与收件</div>
          <span class="val mono text-[11.5px]">活跃 {transfers?.active_count ?? 0} · 收件 {inbox?.count ?? 0} ({bytes(inbox?.total_bytes ?? 0)})</span>
        </div>
        <div class="row compact"><div class="main name">设备 ID</div><span class="val mono break-all text-[11px]">{system.system.device_id}</span></div>
      {:else}
        <div class="empty">等待快照…</div>
      {/if}
    </div>
  </div>

  <div>
    <div class="list-title">输入归属</div>
    <div class="list">
      <div class="row">
        <span class="ic"><Icon name="keyboard" size={16} /></span>
        <div class="main">
          <div class="name">{seatLabel}</div>
          <div class="sub">{seatSub}</div>
        </div>
        {#if canRelease}
          <button type="button" class="btn btn-sm" onclick={releaseInput}><Icon name="arrow-left" size={13} />收回</button>
        {/if}
      </div>
    </div>

    <div class="list-title">
      配对
      <span class="acts">
        {#if pinActive}
          <StatusIndicator status="online" label="PIN 接受窗口开启中" />
          <span class="dim mono text-[11.5px]">{remainingSecs}s</span>
        {:else}
          <StatusIndicator status="offline" label="PIN 未激活" />
        {/if}
      </span>
    </div>
    <div class="list">
      {#if pinActive}
        <div class="px-3.5 pt-3">
          <ProgressBar value={pinPct} label="配对窗口剩余时间" status="streaming" />
        </div>
      {/if}
      {#if pin}
        <div class="row justify-center py-4">
          <div class="text-center">
            <div class="flex items-center justify-center gap-2">
              <div class="pin select-all">{pin}</div>
              <input
                bind:this={pinInputEl}
                type="text"
                readonly
                value={pin}
                aria-label="当前配对 PIN"
                class="sr-only"
                tabindex="-1"
              />
              <button type="button" class="icon" aria-label="复制 PIN" title="复制 PIN" onclick={() => void copyPin()}>
                <Icon name="copy" size={14} />
              </button>
            </div>
            <div class="sub mt-1">在另一台设备上输入此 PIN 完成配对</div>
            {#if qrSvg && pinGrantMeta?.pair_uri}
              <div class="mt-3 flex flex-col items-center gap-2" data-testid="pair-qr-panel">
                <div class="bg-white p-2.5 rounded-lg inline-flex shadow-xs">
                  <svg
                    width="148"
                    height="148"
                    viewBox="0 0 {qrSvg.viewBoxSize} {qrSvg.viewBoxSize}"
                    shape-rendering="crispEdges"
                    role="img"
                    aria-label="手机扫码配对二维码"
                    class="text-black"
                  >
                    <path d={qrSvg.path} fill="currentColor" />
                  </svg>
                </div>
                {#if pinGrantMeta.addrs && pinGrantMeta.addrs.length > 0}
                  <div class="flex flex-wrap items-center justify-center gap-1 text-[11px] text-[var(--muted)]">
                    <span>候选地址：</span>
                    {#each pinGrantMeta.addrs as addr (addr)}
                      <span class="badge mono">{addr}{pinGrantMeta.port ? `:${pinGrantMeta.port}` : ""}</span>
                    {/each}
                  </div>
                {/if}
                {#if pinGrantMeta.relay_addr}
                  <div class="flex flex-wrap items-center justify-center gap-1 text-[11px] text-[var(--muted)]" data-testid="pair-qr-relay">
                    <span class="badge badge-accent"><Icon name="globe" size={11} />二维码含盲中继兜底</span>
                    <span class="badge mono">{pinGrantMeta.relay_addr}</span>
                  </div>
                {/if}
                <button type="button" class="btn btn-sm" onclick={() => void copyPairUri()}>
                  <Icon name="qr-code" size={13} />复制配对链接
                </button>
              </div>
            {/if}
          </div>
        </div>
      {/if}
      <div class="row">
        <span class="ic"><Icon name="key" size={16} /></span>
        <div class="main">
          <div class="name">配对 PIN</div>
          <div class="sub">在另一台设备上输入 PIN 即可信任本机。</div>
        </div>
        <div class="acts">
          <button type="button" class="btn btn-sm btn-primary" disabled={pinBusy} onclick={showPin}><Icon name={pinActive ? "eye" : "key"} size={13} />{pinActive ? "显示 PIN" : "生成 PIN"}</button>
          <button type="button" class="btn btn-sm" disabled={pinBusy || !pinActive} onclick={rotatePin}>轮换</button>
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={pinBusy || !pinActive} onclick={revokePin}>撤销</button>
        </div>
      </div>
    </div>
  </div>
</div>

<div class="list-title">在线设备（{online.length}）</div>
<div class="list">
  {#if online.length === 0}
    <EmptyState compact icon="monitor" title="没有在线设备" description="已配对设备上线后会出现在这里。" />
  {:else}
    {#each online as d (d.id)}
      <div class="row hov flex-wrap" data-testid="overview-online-device">
        <span class="dot" data-state="online"></span>
        <div class="main">
          <div class="flex items-center gap-2">
            <span class="name">{deviceDisplayName(d)}</span>
            {#if effectiveAlias(d) && effectiveAlias(d) !== d.name}
              <span class="dim text-[11px]">({d.name})</span>
            {/if}
            {#if d.caps.includes("draghop")}
              <span class="badge badge-accent text-[10px]">多跳中继</span>
            {/if}
            {#if d.path === "relay"}
              <span class="badge {pathBadgeClass(d.path)} text-[10px]">{pathLabel(d.path)}</span>
            {/if}
          </div>
          <div class="sub">{d.platform ?? "?"}{d.path ? ` · ${pathLabel(d.path)}` : ""}{d.addr ? ` · ${d.addr}` : ""}</div>
        </div>
        <div class="acts">
          <span class="val mono mr-1">{d.rtt_ms ?? "—"} ms</span>
          <button type="button" class="btn btn-sm btn-primary" onclick={() => onRemote?.(d.id)}>
            <Icon name="desktop" size={12} />远程控制
          </button>
          <button type="button" class="btn btn-sm" onclick={() => onDevices?.(d.id)}>
            设备详情
          </button>
        </div>
      </div>
    {/each}
  {/if}
</div>
