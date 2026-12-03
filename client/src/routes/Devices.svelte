<script lang="ts">
  import type { Device } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { withToast } from "../lib/ui/toast";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import SideDrawer from "../lib/ui/SideDrawer.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import SegmentedControl from "../lib/ui/SegmentedControl.svelte";
  import StatusIndicator from "../lib/ui/StatusIndicator.svelte";

  let { list, api, onRemote }: { list: Device[]; api: Api; onRemote?: (peerId: string) => void } = $props();
  const trusted = $derived(list.filter((d) => d.trusted && !d.blocked));
  const untrusted = $derived(list.filter((d) => !d.trusted && !d.blocked));
  const blocked = $derived(list.filter((d) => d.blocked));

  let busyId: string | null = $state(null);
  let query = $state("");
  let statusFilter = $state("all");
  let lastProbe: Record<string, unknown> | null = $state(null);
  let dialTarget = $state("");
  let dialPin = $state("");
  let dialBusy = $state(false);

  const visibleTrusted = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return trusted.filter((d) => {
      if (statusFilter === "online" && !d.online) return false;
      if (statusFilter === "offline" && d.online) return false;
      if (!q) return true;
      return (
        d.name.toLowerCase().includes(q) ||
        (d.alias ?? "").toLowerCase().includes(q) ||
        d.id.toLowerCase().includes(q) ||
        (d.addr ?? "").toLowerCase().includes(q)
      );
    });
  });

  let detailId: string | null = $state(null);
  const selectedDevice = $derived(detailId ? (list.find((d) => d.id === detailId) ?? null) : null);
  let aliasDraft = $state("");
  let confirmForget: Device | null = $state(null);

  $effect(() => {
    if (selectedDevice) {
      aliasDraft = selectedDevice.alias ?? selectedDevice.name;
    }
  });

  function normalizeDialRequest(rawTarget: string, rawPin: string) {
    const t = rawTarget.trim();
    const cleanedPin = rawPin.replace(/\s+/g, "");
    const pin = cleanedPin.length > 0 ? cleanedPin : null;
    if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(t)) {
      return { addr: `${t}:45717`, peer: null, pin };
    }
    if (t.includes(":")) {
      return { addr: t, peer: null, pin };
    }
    return { addr: null, peer: t, pin };
  }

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
  }
  async function run(id: string, op: () => Promise<unknown>, ok: string) {
    busyId = id;
    await withToast(op, ok);
    busyId = null;
  }
  const connect = (d: Device) => run(d.id, () => api.connectDevice(d.id), `正在连接 ${d.name}…`);
  const disconnect = (d: Device) => run(d.id, () => api.disconnectDevice(d.id), `已断开 ${d.name}`);
  const ping = (d: Device) => run(d.id, () => api.pingDevice(d.id), `已发送 Ping 至 ${d.name}`);
  const probe = (d: Device) =>
    run(d.id, async () => {
      const rep = await api.probeDevice(d.id);
      lastProbe = rep;
      return rep;
    }, `已完成链路探测：${d.name}`);
  const attach = (d: Device) => run(d.id, () => api.attachInput({ peer: d.id }), `正在将键鼠切入 ${d.name}`);
  const block = (d: Device) => run(d.id, () => api.blockDevice(d.id), `已屏蔽 ${d.name}`);
  const unblock = (d: Device) => run(d.id, () => api.unblockDevice(d.id), `已解除屏蔽 ${d.name}`);
  const forgetConfirmed = async () => {
    if (!confirmForget) return;
    const target = confirmForget;
    confirmForget = null;
    if (detailId === target.id) detailId = null;
    await run(target.id, () => api.forgetDevice(target.id), `已忘记 ${target.name}`);
  };
  const saveAlias = (d: Device) => {
    const next = aliasDraft.trim();
    if (!next) return;
    void run(d.id, () => api.patchDevice(d.id, { alias: next }), `已更新备注为 ${next}`);
  };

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
  const platformIcon = (p: string | null) =>
    p === "macos" ? "apple" : p === "windows" ? "windows" : p === "android" || p === "ios" ? "mouse" : "desktop";
</script>

<PageHeader subtitle="配对新设备，或管理已配对设备的连接、能力探测、屏蔽与移除" />

<div class="list-title">配对新设备</div>
<div class="list">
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
    <EmptyState icon="link" title="还没有已配对设备" description="在另一台设备上拨号即可配对。" />
  {:else if visibleTrusted.length === 0}
    <EmptyState compact icon="search" title="没有匹配的设备" description="请调整筛选条件。" />
  {:else}
    {#each visibleTrusted as d (d.id)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name={platformIcon(d.platform)} size={16} /></span>
        <div class="main cursor-pointer" role="button" tabindex="0" onclick={() => (detailId = d.id)} onkeydown={(e) => e.key === "Enter" && (detailId = d.id)}>
          <div class="flex items-center gap-2.5">
            <span class="name">{d.alias || d.name}</span>
            {#if d.alias && d.alias !== d.name}
              <span class="dim text-[11px]">({d.name})</span>
            {/if}
            <StatusIndicator status={d.online ? "online" : "offline"} label={d.online ? "在线" : "离线"} pingMs={d.online ? d.rtt_ms : null} />
          </div>
          <div class="sub flex flex-wrap items-center gap-1.5">
            <span>{d.platform ?? "?"}</span>
            {#if d.online && d.path}<span>· {d.path}</span>{/if}
            {#if d.group}<span class="badge">{d.group}</span>{/if}
            {#each d.caps as c (c)}<span class="badge {c === 'draghop' ? 'badge-accent' : ''}">{capLabel(c)}</span>{/each}
          </div>
        </div>
        <div class="acts flex-wrap">
          {#if !d.online}
            <button type="button" class="btn btn-sm btn-primary" disabled={busyId === d.id} onclick={() => connect(d)}>连接</button>
          {:else}
            <button type="button" class="btn btn-sm" disabled={busyId === d.id} onclick={() => ping(d)}>Ping</button>
            <button type="button" class="btn btn-sm" disabled={busyId === d.id} onclick={() => attach(d)}>切入键鼠</button>
            {#if onRemote}
              <button type="button" class="btn btn-sm btn-primary" disabled={busyId === d.id} onclick={() => onRemote(d.id)}>远程桌面</button>
            {/if}
            <button type="button" class="btn btn-sm" disabled={busyId === d.id} onclick={() => disconnect(d)}>断开</button>
          {/if}
          <button type="button" class="btn btn-sm" onclick={() => (detailId = d.id)}>详情</button>
          <button type="button" class="btn btn-sm" disabled={busyId === d.id} onclick={() => block(d)}>屏蔽</button>
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyId === d.id} onclick={() => (confirmForget = d)}>忘记</button>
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
          <div class="name">{d.name}</div>
          {#if d.block_reason}<div class="sub">{d.block_reason}</div>{/if}
        </div>
        <button type="button" class="btn btn-sm" disabled={busyId === d.id} onclick={() => unblock(d)}>解除屏蔽</button>
      </div>
    {/each}
  </div>
{/if}

<SideDrawer open={!!selectedDevice} title={selectedDevice?.alias || selectedDevice?.name || "设备详情"} description={selectedDevice?.id ?? ""} onclose={() => (detailId = null)}>
  {#if selectedDevice}
    <div class="flex flex-col gap-3">
      <div class="list">
        <div class="row compact"><div class="main name">平台 / 类型</div><span class="val">{selectedDevice.platform} · {selectedDevice.device_type}</span></div>
        <div class="row compact"><div class="main name">地址</div><span class="val mono">{selectedDevice.addr ?? "—"}</span></div>
        <div class="row compact"><div class="main name">传输路径</div><span class="val">{selectedDevice.path ?? "—"}</span></div>
        <div class="row compact"><div class="main name">往返延迟</div><span class="val mono">{selectedDevice.rtt_ms != null ? `${selectedDevice.rtt_ms} ms` : "—"}</span></div>
      </div>

      <form class="flex items-center gap-2" onsubmit={(e) => { e.preventDefault(); saveAlias(selectedDevice); }}>
        <input class="input flex-1" bind:value={aliasDraft} placeholder="设备备注名" aria-label="设备备注名" />
        <button type="submit" class="btn btn-sm btn-primary" disabled={busyId === selectedDevice.id || !aliasDraft.trim()}>保存备注</button>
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
        <div class="rounded-lg border border-[var(--line-2)] bg-[var(--card-2)] p-2.5 text-[11.5px] mono">
          <div class="mb-1 text-[10.5px] font-sans font-medium text-[var(--muted)]">最近探测结果</div>
          <div class="break-words">{JSON.stringify(lastProbe)}</div>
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
          <button type="button" class="btn btn-sm" disabled={busyId === selectedDevice.id || !selectedDevice.online} onclick={() => probe(selectedDevice)}>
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
  description={confirmForget ? `将移除对 ${confirmForget.name} 的信任与拓扑邻接记录，后续需重新配对。` : ""}
  confirmText="移除设备"
  tone="danger"
  onconfirm={() => void forgetConfirmed()}
  oncancel={() => (confirmForget = null)}
/>
