<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type { AirPlayStatus, Device, LinkPath, PeerProfilePatch } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { deviceDisplayName, effectiveAlias, validateDisplayName } from "../lib/stores/devices";
  import { normalizeDialRequest } from "../lib/pairing";
  import { supportsPhoneMirror } from "../lib/remote/phoneMirror";
  import { openPhoneMirrorWindow } from "../lib/shell/bridge";
  import { pushToast, withToast } from "../lib/ui/toast";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import EditableHeading from "../lib/ui/EditableHeading.svelte";
  import SideDrawer from "../lib/ui/SideDrawer.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import SegmentedControl from "../lib/ui/SegmentedControl.svelte";
  import StatusIndicator from "../lib/ui/StatusIndicator.svelte";

  let {
    list,
    api,
    onRemote,
    onOpenPairing,
    initialDeviceId = null,
    onDeviceConsumed,
  }: {
    list: Device[];
    api: Api;
    onRemote?: (peerId: string) => void;
    onOpenPairing?: (tab?: "scan" | "dial") => void;
    initialDeviceId?: string | null;
    onDeviceConsumed?: () => void;
  } = $props();
  const trusted = $derived(list.filter((d) => d.trusted && !d.blocked));
  const untrusted = $derived(list.filter((d) => !d.trusted && !d.blocked));
  const blocked = $derived(list.filter((d) => d.blocked));

  let busyIds = $state(new Set<string>());
  let query = $state("");
  let statusFilter = $state("all");
  let lastProbe: Record<string, unknown> | null = $state(null);
  let dialTarget = $state("");
  let dialPin = $state("");
  let dialPinEl: HTMLInputElement | undefined = $state();
  let dialBusy = $state(false);

  let airplay = $state<AirPlayStatus | null>(null);
  let airplayBusy = $state(false);
  let airplayNameDraft = $state("");
  let airplayNameSynced = $state(false);
  const airplayRunning = $derived(Boolean(airplay?.running));

  async function loadAirplay(syncName = false) {
    try {
      const st = await api.airplayStatus();
      airplay = st;
      if ((!airplayNameSynced || syncName) && typeof st.service_name === "string") {
        airplayNameDraft = st.service_name;
        airplayNameSynced = true;
      }
    } catch {
      // Keep non-blocking when sidecar endpoint is unavailable.
    }
  }

  onMount(() => {
    void loadAirplay(true);
  });

  $effect(() => {
    if (!airplayRunning) return;
    let disposed = false;
    let inFlight = false;
    const timer = setInterval(() => {
      if (disposed || inFlight) return;
      inFlight = true;
      void loadAirplay(false).finally(() => {
        inFlight = false;
      });
    }, 2000);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  });

  async function handleStartAirplay() {
    if (airplayBusy) return;
    airplayBusy = true;
    try {
      const name = airplayNameDraft.trim();
      await withToast(async () => {
        const st = await api.startAirplay(name ? { service_name: name } : {});
        airplay = st;
        if (typeof st.service_name === "string" && st.service_name) {
          airplayNameDraft = st.service_name;
          airplayNameSynced = true;
        }
      }, "AirPlay 2 接收器已启动");
    } finally {
      airplayBusy = false;
    }
  }

  async function handleStopAirplay() {
    if (airplayBusy) return;
    airplayBusy = true;
    try {
      await withToast(async () => {
        airplay = await api.stopAirplay();
      }, "AirPlay 2 接收器已停止");
    } finally {
      airplayBusy = false;
    }
  }

  const visibleTrusted = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return trusted.filter((d) => {
      if (statusFilter === "online" && !d.online) return false;
      if (statusFilter === "offline" && d.online) return false;
      if (!q) return true;
      return (
        d.name.toLowerCase().includes(q) ||
        (effectiveAlias(d) ?? "").toLowerCase().includes(q) ||
        d.id.toLowerCase().includes(q) ||
        (d.addr ?? "").toLowerCase().includes(q)
      );
    });
  });

  let detailId: string | null = $state(null);
  const selectedDevice = $derived(detailId ? (list.find((d) => d.id === detailId) ?? null) : null);
  let aliasDraftId: string | null = null;
  let aliasEditing = $state(false);
  let groupDraft = $state("");
  let deviceTypeDraft = $state("other");
  let confirmForget: Device | null = $state(null);

  $effect(() => {
    if (initialDeviceId) {
      detailId = initialDeviceId;
      onDeviceConsumed?.();
    }
  });

  // Keyed solely on detailId change so periodic SSE RTT/status refreshes never overwrite user drafts.
  $effect(() => {
    const id = detailId;
    if (id !== aliasDraftId) {
      aliasDraftId = id;
      aliasEditing = false;
      lastProbe = null;
      const dev = id ? untrack(() => list.find((d) => d.id === id) ?? null) : null;
      groupDraft = dev?.group ?? "";
      deviceTypeDraft = dev?.device_type ?? "other";
    }
  });

  async function submitDial() {
    const t = dialTarget.trim();
    if (!t || dialBusy) return;
    dialBusy = true;
    const req = normalizeDialRequest(t, dialPin);
    await withToast(async () => {
      const rep = await api.dial(req);
      dialPin = "";
      return rep;
    }, `已向 ${req.addr ?? req.peer} 发起配对连接`);
    dialBusy = false;
  }

  function fillDiscovered(d: Device) {
    dialTarget = d.addr ?? d.id;
    queueMicrotask(() => dialPinEl?.focus());
  }
  function setBusy(id: string, on: boolean) {
    const next = new Set(busyIds);
    if (on) next.add(id);
    else next.delete(id);
    busyIds = next;
  }
  async function run(id: string, op: () => Promise<unknown>, ok: string) {
    setBusy(id, true);
    try {
      await withToast(op, ok);
    } finally {
      setBusy(id, false);
    }
  }
  const connect = (d: Device) => run(d.id, () => api.connectDevice(d.id), `正在连接 ${deviceDisplayName(d)}…`);
  const disconnect = (d: Device) => run(d.id, () => api.disconnectDevice(d.id), `已断开 ${deviceDisplayName(d)}`);
  const ping = (d: Device) => run(d.id, () => api.pingDevice(d.id), `已发送 Ping 至 ${deviceDisplayName(d)}`);
  const probe = (d: Device) =>
    run(d.id, async () => {
      const rep = await api.probeDevice(d.id);
      lastProbe = rep;
      return rep;
    }, `已完成链路探测：${deviceDisplayName(d)}`);
  const attach = (d: Device) => run(d.id, () => api.attachInput({ peer: d.id }), `正在将键鼠切入 ${deviceDisplayName(d)}`);
  const block = (d: Device) => run(d.id, () => api.blockDevice(d.id), `已屏蔽 ${deviceDisplayName(d)}`);
  const unblock = (d: Device) => run(d.id, () => api.unblockDevice(d.id), `已解除屏蔽 ${deviceDisplayName(d)}`);
  const forgetConfirmed = async () => {
    if (!confirmForget) return;
    const target = confirmForget;
    confirmForget = null;
    if (detailId === target.id) detailId = null;
    await run(target.id, () => api.forgetDevice(target.id), `已忘记 ${deviceDisplayName(target)}`);
  };
  async function commitAlias(d: Device, rawNext: string) {
    const trimmed = rawNext.trim();
    if (trimmed.length > 0) {
      const err = validateDisplayName(trimmed);
      if (err) {
        pushToast(err, "error");
        throw new Error(err);
      }
    }
    const currentAlias = effectiveAlias(d);
    const clearToDefault = trimmed.length === 0 || trimmed === d.name;
    if (clearToDefault && !currentAlias) return;
    if (!clearToDefault && trimmed === currentAlias) return;
    setBusy(d.id, true);
    try {
      await api.patchDevice(d.id, { alias: clearToDefault ? "" : trimmed });
      pushToast(clearToDefault ? "已清除设备备注" : `已更新备注为 ${trimmed}`, "success");
    } catch (e) {
      pushToast(e instanceof Error ? e.message : String(e), "error");
      throw e;
    } finally {
      setBusy(d.id, false);
    }
  }
  const DEVICE_TYPES: ReadonlyArray<{ value: string; label: string }> = [
    { value: "desktop", label: "桌面主机" },
    { value: "laptop", label: "笔记本" },
    { value: "phone", label: "手机" },
    { value: "tablet", label: "平板" },
    { value: "server", label: "服务器" },
    { value: "cloud", label: "云主机" },
    { value: "other", label: "其他" },
  ];
  const saveProfile = (d: Device) => {
    const group = groupDraft.trim() || null;
    const patch: PeerProfilePatch = {
      device_type: deviceTypeDraft || "other",
      group,
    };
    void run(d.id, () => api.patchProfile(d.id, patch), "设备档案已更新");
  };
  function parseProbeSummary(probeRep: Record<string, unknown>, dev: Device) {
    const rawAddr =
      (typeof probeRep.addr === "string" && probeRep.addr) ||
      (typeof probeRep.ip === "string" && probeRep.ip) ||
      dev.addr ||
      "";
    let ip = typeof probeRep.ip === "string" ? probeRep.ip : "";
    let port: string | number =
      typeof probeRep.port === "number" || typeof probeRep.port === "string" ? probeRep.port : "";
    if (!ip && rawAddr) {
      const idx = rawAddr.lastIndexOf(":");
      if (idx > 0 && !rawAddr.endsWith("]")) {
        ip = rawAddr.slice(0, idx);
        if (!port) port = rawAddr.slice(idx + 1);
      } else {
        ip = rawAddr;
      }
    }
    const rtt =
      typeof probeRep.avg_rtt_ms === "number"
        ? `${probeRep.avg_rtt_ms.toFixed(1)} ms`
        : typeof probeRep.rtt_ms === "number"
          ? `${probeRep.rtt_ms} ms`
          : dev.rtt_ms != null
            ? `${dev.rtt_ms} ms`
            : "—";
    const reachable =
      typeof probeRep.reachable === "boolean"
        ? probeRep.reachable
        : typeof probeRep.ok === "boolean"
          ? probeRep.ok
          : typeof probeRep.recv_count === "number"
            ? probeRep.recv_count > 0
            : dev.online;
    const grade = typeof probeRep.grade === "string" ? probeRep.grade : null;
    const lossPct =
      typeof probeRep.packet_loss_rate === "number" ? `${Math.round(probeRep.packet_loss_rate * 100)}%` : null;
    return {
      ip: ip || "—",
      port: port ? String(port) : "—",
      rtt,
      reachable,
      grade,
      lossPct,
    };
  }

  const CAP_LABEL: Record<string, string> = {
    draghop: "跨屏拖拽 draghop",
    roam: "键鼠漫游",
    input: "键鼠控制",
    clipboard: "剪贴板",
    clip: "剪贴板",
    files: "文件传输",
    file: "文件传输",
    screen: "屏幕流",
    notify: "通知",
    handoff: "接力",
  };
  const capLabel = (c: string) => CAP_LABEL[c.toLowerCase()] ?? c;
  const PATH_LABEL: Record<LinkPath, string> = {
    lan: "局域网",
    overlay: "Overlay",
    relay: "中继",
  };
  const pathLabel = (p: LinkPath | null | undefined) => (p ? (PATH_LABEL[p] ?? p) : "");
  const pathBadgeClass = (p: LinkPath | null | undefined) =>
    p === "relay" ? "badge-accent" : p === "overlay" ? "badge-ok" : "";
  const platformIcon = (p: string | null) =>
    p === "macos" ? "apple" : p === "windows" ? "windows" : p === "android" || p === "ios" ? "smartphone" : "desktop";
</script>

<PageHeader subtitle="配对新设备，或管理已配对设备的连接、能力探测、屏蔽与移除" />

<div class="list-title">配对新设备</div>
<div class="list">
  <div class="row flex-wrap gap-2.5">
    <span class="ic lg"><Icon name="qr-code" size={16} /></span>
    <div class="main min-w-[180px]">
      <div class="name">手机扫码 / 被动配对</div>
      <div class="sub">展示本机配对二维码与 8 位 PIN，供手机或另一台电脑直接配对。</div>
    </div>
    <div class="acts flex-wrap">
      <button
        type="button"
        class="btn btn-sm btn-primary"
        data-testid="devices-open-pair-qr"
        onclick={() => onOpenPairing?.("scan")}
      >
        <Icon name="qr-code" size={13} />展示配对二维码
      </button>
    </div>
  </div>
  <form
    class="row flex-wrap gap-2.5"
    onsubmit={(e) => {
      e.preventDefault();
      void submitDial();
    }}
  >
    <span class="ic lg"><Icon name="link" size={16} /></span>
    <div class="main min-w-[180px]">
      <div class="name">主动拨号配对</div>
      <div class="sub">输入对端局域网 / EasyTier 地址（如 10.126.126.13）及对端生成的 8 位 PIN。</div>
    </div>
    <div class="acts flex-wrap">
      <input
        aria-label="对端地址或设备 ID"
        class="input w-48 mono"
        bind:value={dialTarget}
        disabled={dialBusy}
        placeholder="IP:45717 或设备名"
      />
      <input
        bind:this={dialPinEl}
        aria-label="配对 PIN 码"
        class="input w-32 mono"
        bind:value={dialPin}
        maxlength={16}
        disabled={dialBusy}
        placeholder="8 位 PIN"
      />
      <button type="submit" class="btn btn-sm btn-primary" disabled={dialBusy || !dialTarget.trim()}>
        <Icon name="link" size={13} />配对连接
      </button>
    </div>
  </form>
</div>

<div class="list-title">
  AirPlay 2 接收器（iOS 镜像）
  <span class="acts">
    <button type="button" class="btn btn-sm" disabled={airplayBusy} onclick={() => void loadAirplay(false)}>
      <Icon name="refresh" size={12} />刷新状态
    </button>
  </span>
</div>
<div class="list" data-testid="airplay-receiver-card">
  {#if !airplay}
    <div class="empty">正在检测 AirPlay 接收器状态…</div>
  {:else}
    {@const binaryFound = Boolean(airplay.available)}
    {@const isRunning = Boolean(airplay.running)}
    {@const resolution = airplay.width > 0 && airplay.height > 0 ? `${airplay.width}×${airplay.height}` : "—"}
    <div class="row flex-wrap gap-2">
      <span class="ic lg"><Icon name="apple" size={16} /></span>
      <div class="main min-w-[200px]">
        <div class="name flex flex-wrap items-center gap-2">
          <span>uxplay 镜像接收器</span>
          <span class="badge {binaryFound ? 'badge-ok' : 'badge-warn'}">
            {binaryFound ? "已检测到 uxplay" : "未检测到 uxplay"}
          </span>
          <span class="badge {isRunning ? 'badge-ok' : ''}">
            {isRunning ? "运行中" : "未启动"}
          </span>
        </div>
        <div class="sub flex flex-wrap items-center gap-x-3 gap-y-0.5 mt-0.5">
          <span>广播名：<span class="mono">{airplay.service_name || "Tetherly AirPlay"}</span></span>
          <span>端口：<span class="mono">{airplay.rtp_port ?? "—"}</span></span>
          <span>分辨率：<span class="mono">{resolution}</span></span>
          <span>接收帧：<span class="mono">{airplay.frames_rx ?? 0}</span></span>
        </div>
        {#if airplay.binary_path}
          <div class="sub mono text-[11px] truncate">{airplay.binary_path}</div>
        {/if}
      </div>
      <div class="acts flex-wrap">
        {#if !isRunning}
          <input
            aria-label="AirPlay 广播名称"
            class="input w-40"
            bind:value={airplayNameDraft}
            disabled={airplayBusy || !binaryFound}
            placeholder="Tetherly AirPlay"
          />
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={airplayBusy || !binaryFound}
            onclick={() => void handleStartAirplay()}
          >
            <Icon name="play" size={12} />启动 AirPlay
          </button>
        {:else}
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={airplayBusy}
            onclick={() =>
              void openPhoneMirrorWindow({
                peerId: "airplay",
                peerName: airplay?.service_name || "AirPlay 2",
                width: airplay && airplay.width > 0 ? airplay.width : undefined,
                height: airplay && airplay.height > 0 ? airplay.height : undefined,
                autoAttach: true,
              })}
          >
            <Icon name="smartphone" size={12} />打开投屏小窗
          </button>
          <button type="button" class="btn btn-sm btn-danger" disabled={airplayBusy} onclick={() => void handleStopAirplay()}>
            <Icon name="square" size={12} />停止 AirPlay
          </button>
        {/if}
      </div>
    </div>

    {#if !binaryFound}
      <div class="row">
        <span class="ic text-[var(--warn)]"><Icon name="info" size={15} /></span>
        <div class="main">
          <div class="name">安装提示</div>
          <div class="sub">
            未找到 <span class="mono">uxplay-mini</span> / <span class="mono">uxplay</span> 可执行文件。安装并加入系统 <span class="mono">PATH</span> 后，iPhone/iPad 可通过控制中心「屏幕镜像」免装 App 投屏至本机；不会影响其他设备功能。
          </div>
        </div>
      </div>
    {/if}

    {#if airplay.last_error}
      <div class="row" role="alert">
        <span class="ic text-[var(--err)]"><Icon name="alert-triangle" size={15} /></span>
        <div class="main">
          <div class="name text-[var(--err)]">AirPlay 异常</div>
          <div class="sub break-all text-[var(--err)]">{airplay.last_error}</div>
        </div>
      </div>
    {/if}
  {/if}
</div>

{#if untrusted.length > 0}
  <div class="list-title">附近待配对设备 <span class="acts dim">{untrusted.length}</span></div>
  <div class="list">
    {#each untrusted as d (d.id)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name={platformIcon(d.platform)} size={16} /></span>
        <div class="main">
          <div class="name">{d.name}</div>
          <div class="sub">{d.platform ?? "?"}{d.addr ? ` · ${d.addr}` : ` · ${d.id}`}</div>
        </div>
        <div class="acts">
          <button type="button" class="btn btn-sm" onclick={() => fillDiscovered(d)}>填入地址</button>
        </div>
      </div>
    {/each}
  </div>
{/if}

<div class="list-title">已配对 <span class="acts dim">{visibleTrusted.length} / {trusted.length}</span></div>
<div class="flex flex-wrap items-center gap-2">
  <div class="relative flex items-center flex-1 min-w-[180px]">
    <span class="pointer-events-none absolute left-2.5 text-[var(--muted)] inline-flex"><Icon name="search" size={13} /></span>
    <input class="input w-full pl-7" bind:value={query} placeholder="按设备名、别名、地址过滤…" aria-label="过滤已配对设备" />
  </div>
  <SegmentedControl
    size="sm"
    bind:value={statusFilter}
    ariaLabel="在线状态过滤"
    options={[
      { value: "all", label: "全部", badge: trusted.length },
      { value: "online", label: "在线", badge: trusted.filter((d) => d.online).length },
      { value: "offline", label: "离线", badge: trusted.filter((d) => !d.online).length },
    ]}
  />
</div>
<div class="list">
  {#if trusted.length === 0}
    <EmptyState icon="link" title="还没有已配对设备" description="点击上方「展示配对二维码」用手机扫码，或输入对端 IP 与 PIN 完成配对。" />
  {:else if visibleTrusted.length === 0}
    <EmptyState compact icon="search" title="没有匹配的设备" description="请调整筛选条件。" />
  {:else}
    {#each visibleTrusted as d (d.id)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name={platformIcon(d.platform)} size={16} /></span>
        <div class="main cursor-pointer" role="button" tabindex="0" onclick={() => (detailId = d.id)} onkeydown={(e) => e.key === "Enter" && (detailId = d.id)}>
          <div class="flex items-center gap-2.5">
            <span class="name">{deviceDisplayName(d)}</span>
            {#if effectiveAlias(d) && effectiveAlias(d) !== d.name}
              <span class="dim text-[11px]">({d.name})</span>
            {/if}
            <StatusIndicator status={d.online ? "online" : "offline"} label={d.online ? "在线" : "离线"} pingMs={d.online ? d.rtt_ms : null} />
          </div>
          <div class="sub flex flex-wrap items-center gap-1.5">
            <span>{d.platform ?? "?"}</span>
            {#if d.online && d.path}<span class="badge {pathBadgeClass(d.path)}">{pathLabel(d.path)}</span>{/if}
            {#if d.group}<span class="badge">{d.group}</span>{/if}
            {#each d.caps as c (c)}<span class="badge {c === 'draghop' ? 'badge-accent' : ''}">{capLabel(c)}</span>{/each}
          </div>
        </div>
        <div class="acts flex-wrap">
          {#if !d.online}
            <button type="button" class="btn btn-sm btn-primary" disabled={busyIds.has(d.id)} onclick={() => connect(d)}>连接</button>
          {:else}
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => ping(d)}>Ping</button>
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => attach(d)}>切入键鼠</button>
            {#if supportsPhoneMirror(d)}
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={busyIds.has(d.id)}
                onclick={() => void openPhoneMirrorWindow({ peerId: d.id, peerName: deviceDisplayName(d), autoAttach: false })}
              >
                <Icon name="smartphone" size={14} />手机小窗
              </button>
            {/if}
            {#if onRemote}
              <button type="button" class="btn btn-sm btn-primary" disabled={busyIds.has(d.id)} onclick={() => onRemote(d.id)}>远程桌面</button>
            {/if}
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => disconnect(d)}>断开</button>
          {/if}
          <button type="button" class="btn btn-sm" onclick={() => (detailId = d.id)}>详情</button>
          <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => block(d)}>屏蔽</button>
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyIds.has(d.id)} onclick={() => (confirmForget = d)}>忘记</button>
        </div>
      </div>
    {/each}
  {/if}
</div>

{#if blocked.length > 0}
  <div class="list-title">已屏蔽 <span class="acts dim">{blocked.length}</span></div>
  <div class="list">
    {#each blocked as d (d.id)}
      <div class="row hov">
        <span class="ic lg"><Icon name="shield-off" size={15} /></span>
        <div class="main">
          <div class="name">{deviceDisplayName(d)}</div>
          {#if d.block_reason}<div class="sub">{d.block_reason}</div>{/if}
        </div>
        <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => unblock(d)}>解除屏蔽</button>
      </div>
    {/each}
  </div>
{/if}

<SideDrawer open={!!selectedDevice} title={(selectedDevice && deviceDisplayName(selectedDevice)) || "设备详情"} description={selectedDevice?.id ?? ""} onclose={() => (detailId = null)}>
  {#if selectedDevice}
    <div class="flex flex-col gap-3">
      <div class="list">
        <div class="row compact"><div class="main name">平台 / 类型</div><span class="val">{selectedDevice.platform} · {selectedDevice.device_type}</span></div>
        <div class="row compact"><div class="main name">地址</div><span class="val mono">{selectedDevice.addr ?? "—"}</span></div>
        <div class="row compact"><div class="main name">传输路径</div><span class="val">{selectedDevice.path ? pathLabel(selectedDevice.path) : "—"}</span></div>
        <div class="row compact"><div class="main name">往返延迟</div><span class="val mono">{selectedDevice.rtt_ms != null ? `${selectedDevice.rtt_ms} ms` : "—"}</span></div>
      </div>

      <div class="list">
        <div class="row compact gap-3">
          <span class="text-[12px] text-[var(--muted)] shrink-0">备注名</span>
          <div class="min-w-0 flex-1">
            <EditableHeading
              size="sm"
              value={effectiveAlias(selectedDevice) ?? selectedDevice.name}
              displayValue={deviceDisplayName(selectedDevice)}
              placeholder="设备备注名（留空可清除）"
              title="点击修改设备备注名"
              ariaLabel="设备备注名"
              disabled={busyIds.has(selectedDevice.id)}
              busy={busyIds.has(selectedDevice.id)}
              allowEmpty={true}
              showControls={true}
              bind:editing={aliasEditing}
              onCommit={(next) => commitAlias(selectedDevice, next)}
            />
          </div>
        </div>
      </div>

      <form class="list" onsubmit={(e) => { e.preventDefault(); saveProfile(selectedDevice); }}>
        <div class="row compact gap-2">
          <label class="text-[12px] text-[var(--muted)] shrink-0" for="profile-group">分组</label>
          <input id="profile-group" class="input flex-1 min-w-0" bind:value={groupDraft} placeholder="例如 office / lab" aria-label="设备分组" />
        </div>
        <div class="row compact gap-2">
          <label class="text-[12px] text-[var(--muted)] shrink-0" for="profile-type">类型</label>
          <select id="profile-type" class="field flex-1" bind:value={deviceTypeDraft} aria-label="设备类型">
            {#each DEVICE_TYPES as dt (dt.value)}
              <option value={dt.value}>{dt.label}</option>
            {/each}
          </select>
          <button type="submit" class="btn btn-sm" disabled={busyIds.has(selectedDevice.id)}>保存档案</button>
        </div>
      </form>

      <div>
        <div class="mb-1 text-[11px] font-medium text-[var(--muted)]">声明能力</div>
        <div class="flex flex-wrap gap-1.5">
          {#if selectedDevice.caps.length === 0}
            <span class="dim">暂无能力标签</span>
          {:else}
            {#each selectedDevice.caps as c (c)}
              <span class="badge {c === 'draghop' ? 'badge-accent' : ''}">{capLabel(c)}</span>
            {/each}
          {/if}
        </div>
      </div>

      {#if lastProbe}
        {@const ps = parseProbeSummary(lastProbe, selectedDevice)}
        <div class="list" data-testid="probe-summary">
          <div class="row compact">
            <div class="main name">最近探测结果</div>
            <span class="badge {ps.reachable ? 'badge-ok' : 'badge-err'}">{ps.reachable ? "可达" : "不可达"}</span>
          </div>
          <div class="row compact"><div class="main name">目标 IP</div><span class="val mono">{ps.ip}</span></div>
          <div class="row compact"><div class="main name">端口</div><span class="val mono">{ps.port}</span></div>
          <div class="row compact"><div class="main name">往返延迟 (RTT)</div><span class="val mono">{ps.rtt}</span></div>
          {#if ps.grade || ps.lossPct}
            <div class="row compact">
              <div class="main name">链路质量</div>
              <span class="val mono">{[ps.grade, ps.lossPct ? `丢包 ${ps.lossPct}` : ""].filter(Boolean).join(" · ")}</span>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
  {#snippet footer()}
    {#if selectedDevice}
      <div class="flex flex-wrap justify-between gap-2">
        <div class="flex flex-wrap gap-2">
          {#if selectedDevice.online && onRemote}
            <button
              type="button"
              class="btn btn-sm btn-primary"
              onclick={() => {
                const pid = selectedDevice.id;
                detailId = null;
                onRemote(pid);
              }}
            >
              <Icon name="desktop" size={12} />远程桌面
            </button>
          {/if}
          <button type="button" class="btn btn-sm" disabled={busyIds.has(selectedDevice.id) || !selectedDevice.online} onclick={() => probe(selectedDevice)}>
            <Icon name="activity" size={12} />探测链路质量
          </button>
        </div>
        <button type="button" class="btn btn-sm btn-danger" onclick={() => (confirmForget = selectedDevice)}>
          <Icon name="trash" size={12} />移除设备
        </button>
      </div>
    {/if}
  {/snippet}
</SideDrawer>

<ConfirmDialog
  open={!!confirmForget}
  title="确认忘记设备？"
  description={confirmForget ? `将移除对 ${deviceDisplayName(confirmForget)} 的信任与拓扑邻接记录，后续需重新配对。` : ""}
  confirmText="移除设备"
  tone="danger"
  onconfirm={() => void forgetConfirmed()}
  oncancel={() => (confirmForget = null)}
/>
