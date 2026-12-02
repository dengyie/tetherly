<script lang="ts">
  // Spatial 2D Topology & Roaming Configurator (v0.4.6):
  // Uses GET /api/v1/topology + GET /api/v1/topology/peers (`PeerTopologyDto.neighbors`)
  // together with the pure BFS solver in `lib/topology/spatial.ts` to render all local,
  // 1-hop, and multi-hop screens in proportional 2D coordinates, while preserving exact
  // edge-group semantics (`role="group" aria-label="{左|右|上|下}侧"`).
  import type { CrossingConfig, Layout, PeerTopologyDto, System, Topology, TopologyPolicy } from "../lib/api/gen/api";
  import type { DevicesState } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import { cursorAway, peerName as activePeerName } from "../lib/stores/input";
  import type { Api } from "../lib/api/client";
  import { computeSpatialLayout, oppositeEdge, type EdgeName, type SpatialNode } from "../lib/topology/spatial";
  import { withToast } from "../lib/ui/toast";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import Switch from "../lib/ui/Switch.svelte";

  let {
    data,
    devices,
    input,
    system,
    api,
    domainTick = 0,
  }: {
    data: Layout | null;
    devices: DevicesState;
    input?: InputState;
    system?: { system: System | null };
    api: Api;
    domainTick?: number;
  } = $props();

  const EDGES: EdgeName[] = ["left", "right", "top", "bottom"];
  const edgeLabel: Record<EdgeName, string> = { left: "左", right: "右", top: "上", bottom: "下" };

  const allDevices = $derived([...devices.byId.values()]);
  const trusted = $derived(allDevices.filter((d) => d.trusted && !d.blocked));

  let topoDetail = $state<Topology | null>(null);
  let peerTopos = $state<PeerTopologyDto[]>([]);
  let policyDetail = $state<TopologyPolicy | null>(null);

  async function refreshSpatial() {
    try {
      const [t, pt, tp] = await Promise.all([
        api.topology().catch(() => null),
        api.peerTopologies().catch(() => null),
        api.topologyPolicy().catch(() => null),
      ]);
      if (t && Array.isArray(t.neighbors)) topoDetail = t;
      if (pt && Array.isArray(pt.peers)) peerTopos = pt.peers;
      if (tp && typeof tp.enabled === "boolean") policyDetail = tp;
    } catch {
      // Fallback gracefully to store-fed Layout slice in minimal mocks.
    }
  }

  $effect(() => {
    void data;
    void domainTick;
    if (system !== undefined) {
      void refreshSpatial();
    }
  });

  // Merge store `Layout` (authoritative for immediate SSE `layout.changed`) with richer
  // `Topology` details (`peer_edge`, `offset`) whenever available.
  const effectiveTopology = $derived.by((): Topology | null => {
    if (!data) return topoDetail;
    const neighborMap = new Map<string, { peer_id: string; peer_edge: string; offset: number }>();
    if (topoDetail) {
      const count = Math.min(topoDetail.neighbor_edges.length, topoDetail.neighbors.length);
      for (let i = 0; i < count; i++) {
        neighborMap.set(topoDetail.neighbor_edges[i], topoDetail.neighbors[i]);
      }
    }
    const neighbor_edges: string[] = [];
    const neighbors: { peer_id: string; peer_edge: string; offset: number }[] = [];
    for (const e of data.edges) {
      if (!e.peer) continue;
      const existing = neighborMap.get(e.edge);
      neighbor_edges.push(e.edge);
      neighbors.push({
        peer_id: e.peer,
        peer_edge: existing && existing.peer_id === e.peer ? existing.peer_edge : oppositeEdge(e.edge as EdgeName),
        offset: existing && existing.peer_id === e.peer ? existing.offset : 0,
      });
    }
    return {
      display: data.display,
      neighbor_edges,
      neighbors,
      config: data.config,
      peer_count: trusted.length,
    };
  });

  const peerOf = $derived.by(() => {
    const m = new Map<EdgeName, string | null>();
    for (const e of EDGES) m.set(e, null);
    for (const e of data?.edges ?? []) m.set(e.edge as EdgeName, e.peer);
    return m;
  });

  const neighborMeta = $derived.by(() => {
    const m = new Map<EdgeName, { peer_id: string; peer_edge: EdgeName; offset: number }>();
    const top = effectiveTopology;
    if (!top) return m;
    const n = Math.min(top.neighbor_edges.length, top.neighbors.length);
    for (let i = 0; i < n; i++) {
      const e = top.neighbor_edges[i] as EdgeName;
      const nb = top.neighbors[i];
      if (EDGES.includes(e) && nb?.peer_id) {
        m.set(e, {
          peer_id: nb.peer_id,
          peer_edge: (EDGES.includes(nb.peer_edge as EdgeName) ? nb.peer_edge : oppositeEdge(e)) as EdgeName,
          offset: nb.offset ?? 0,
        });
      }
    }
    return m;
  });

  const spatial = $derived(
    computeSpatialLayout({
      localId: system?.system?.device_id ?? "local",
      localName: system?.system?.name ?? "本机",
      localPlatform: system?.system?.platform ?? "unknown",
      localCaps: system?.system?.caps ?? [],
      topology: effectiveTopology,
      peerTopologies: peerTopos,
      devices: allDevices,
      gapPx: 64,
    }),
  );

  // Fit 2D spatial stage cleanly inside a 560x260 canvas.
  const STAGE_W = 540;
  const STAGE_H = 250;
  const stageScale = $derived.by(() => {
    const bw = Math.max(1, spatial.bounds.width);
    const bh = Math.max(1, spatial.bounds.height);
    return Math.min((STAGE_W - 24) / bw, (STAGE_H - 24) / bh);
  });

  function stageRect(n: SpatialNode) {
    const s = stageScale;
    const contentW = spatial.bounds.width * s;
    const contentH = spatial.bounds.height * s;
    const ox = Math.round((STAGE_W - contentW) / 2);
    const oy = Math.round((STAGE_H - contentH) / 2);
    return {
      left: Math.round(ox + (n.x - spatial.bounds.minX) * s),
      top: Math.round(oy + (n.y - spatial.bounds.minY) * s),
      width: Math.max(54, Math.round(n.width * s)),
      height: Math.max(36, Math.round(n.height * s)),
    };
  }

  function peerName(id: string | null): string {
    if (!id) return "";
    return devices.byId.get(id)?.name ?? id;
  }
  const linkedEdges = $derived(EDGES.filter((e) => peerOf.get(e)));
  const box = $derived.by(() => {
    const w = data?.display.width || 16;
    const h = data?.display.height || 9;
    const k = Math.min(220 / w, 132 / h);
    return { w: Math.round(w * k), h: Math.round(h * k) };
  });

  const away = $derived(cursorAway(input?.input ?? null));
  const seatPeerId = $derived(input?.input?.peer ?? null);
  const seatPeerLabel = $derived(activePeerName(input?.input ?? null, devices.byId));

  let busy = $state(false);
  let picking: EdgeName | null = $state(null);
  let selectedEdge: EdgeName = $state("right");
  let dragOver: EdgeName | null = $state(null);
  let offsetDraft = $state(0);
  let peerEdgeDraft = $state<EdgeName>("left");

  $effect(() => {
    const meta = neighborMeta.get(selectedEdge);
    if (meta) {
      offsetDraft = meta.offset;
      peerEdgeDraft = meta.peer_edge;
    } else {
      offsetDraft = 0;
      peerEdgeDraft = oppositeEdge(selectedEdge);
    }
  });

  async function run(op: () => Promise<unknown>, ok?: string) {
    busy = true;
    const r = await withToast(op, ok);
    busy = false;
    if (system !== undefined) await refreshSpatial();
    return r;
  }
  function link(edge: EdgeName, peer: string, peer_edge?: EdgeName, offset?: number) {
    picking = null;
    selectedEdge = edge;
    const req: { edge: EdgeName; peer: string; peer_edge?: EdgeName; offset?: number } = { edge, peer };
    if (peer_edge !== undefined) req.peer_edge = peer_edge;
    if (offset !== undefined) req.offset = offset;
    void run(() => api.linkEdge(req), `已将 ${edgeLabel[edge]}侧连接到 ${peerName(peer)}`);
  }
  function unlink(edge: EdgeName) {
    void run(() => api.unlinkEdge({ edge }), `已断开 ${edgeLabel[edge]}侧`);
  }
  const sync = () => run(() => api.syncTopology(), "已向对端同步布局");
  const release = () => run(() => api.releaseInput(), "已收回键鼠");

  function saveSelectedEdgeTuning() {
    const meta = neighborMeta.get(selectedEdge);
    if (!meta) return;
    void link(selectedEdge, meta.peer_id, peerEdgeDraft, Number(offsetDraft) || 0);
  }

  function onDrop(e: DragEvent, edge: EdgeName) {
    e.preventDefault();
    dragOver = null;
    const id = e.dataTransfer?.getData("text/tetherly-device");
    if (id) link(edge, id);
  }
  function onDragStart(e: DragEvent, id: string) {
    e.dataTransfer?.setData("text/tetherly-device", id);
    if (e.dataTransfer) e.dataTransfer.effectAllowed = "link";
  }

  function num(e: Event): number {
    return Number((e.currentTarget as HTMLInputElement).value);
  }
  const cfg = (patch: Parameters<Api["patchTopologyConfig"]>[0]) => run(() => api.patchTopologyConfig(patch));
  const pol = (patch: Parameters<Api["patchTopologyPolicy"]>[0]) => run(() => api.patchTopologyPolicy(patch));
  const cfgTyped = $derived(data?.config as CrossingConfig | undefined);
</script>

<PageHeader subtitle="可视化 2D 跨屏拓扑（含多跳链路）、像素对齐与穿越调优">
  {#if away}
    <button type="button" class="btn btn-sm" disabled={busy} onclick={release}><Icon name="arrow-left" size={12} />收回键鼠</button>
  {/if}
  <button type="button" class="btn btn-sm" disabled={busy || !data} onclick={sync}><Icon name="refresh" size={12} />同步到对端</button>
</PageHeader>

{#if !data}
  <div class="list"><EmptyState icon="layout" title="等待布局数据…" description="daemon 推送 layout.changed 后会显示屏幕与边缘配置。" /></div>
{:else}
  <div class="list-title">
    2D 空间拓扑画布
    <span class="acts dim">
      {spatial.nodes.length} 块屏幕 · {spatial.links.length} 条邻接
      {#if away && seatPeerLabel}
        · 键鼠当前在 <strong class="text-[var(--fg)]">{seatPeerLabel}</strong>
      {:else}
        · 键鼠在本机
      {/if}
    </span>
  </div>
  <div class="list pad">
    <div
      class="relative mx-auto overflow-hidden rounded-xl border border-[var(--line)] bg-[var(--card-2)]"
      style="width: 100%; max-width: {STAGE_W}px; height: {STAGE_H}px"
      data-testid="spatial-canvas"
    >
      {#each spatial.nodes as n (n.id)}
        {@const r = stageRect(n)}
        {@const cursorActive = (n.isLocal && !away) || (!n.isLocal && away && seatPeerId === n.id)}
        <div
          class="absolute flex flex-col justify-between rounded-lg border px-2 py-1.5 shadow-xs transition-all {cursorActive
            ? 'border-[var(--accent)] bg-[var(--accent-soft)] ring-1 ring-[var(--accent)]'
            : n.unplaced
              ? 'border-dashed border-[var(--line)] bg-[var(--card)] opacity-75'
              : 'border-[var(--line)] bg-[var(--card)]'}"
          style="left: {r.left}px; top: {r.top}px; width: {r.width}px; height: {r.height}px"
          title="{n.label} ({n.width}×{n.height} · {Math.round(n.scaleFactor * 100)}%)"
        >
          <div class="flex items-center justify-between gap-1 text-[10.5px] leading-tight">
            <span class="inline-flex items-center gap-1 min-w-0 font-semibold truncate">
              <span class="dot shrink-0" data-state={n.online ? "online" : "offline"}></span>
              <span class="truncate">{n.label}</span>
            </span>
            {#if n.isLocal}
              <span class="badge shrink-0 text-[9px]">本机</span>
            {:else if n.hop > 1}
              <span class="badge badge-accent shrink-0 text-[9px]">{n.hop}跳</span>
            {/if}
          </div>
          <div class="flex items-center justify-between gap-1 text-[9.5px] text-[var(--muted)] mono">
            <span class="truncate">{n.width}×{n.height} · {Math.round(n.scaleFactor * 100)}%</span>
            {#if cursorActive}
              <span class="inline-flex items-center gap-0.5 text-[var(--accent)] font-sans font-medium shrink-0">
                <Icon name="cursor" size={10} />焦点
              </span>
            {:else if n.hasDraghop}
              <span class="badge shrink-0 text-[8.5px]" title="支持跨三端文件拖拽中继">draghop</span>
            {/if}
          </div>
        </div>
      {/each}
    </div>
    <p class="dim m-0 mt-2 text-[11px]">依据各端分辨率、DPI 缩放及对端邻接关系（PeerTopology.neighbors）按比例实时推演。</p>
  </div>

  <div class="grid gap-x-4 lg:grid-cols-[1fr_280px]">
    <div>
      <div class="list-title">屏幕边缘与对接微调 <span class="acts dim">已连接 {linkedEdges.length} / 4</span></div>
      <div class="list pad">
        <div class="grid grid-cols-[128px_1fr_128px] grid-rows-[56px_1fr_56px] items-center justify-items-center gap-2" style="min-height: 260px">
          {#snippet slot(edge: EdgeName)}
            {@const peer = peerOf.get(edge) ?? null}
            <div
              class="group relative flex min-h-11 w-full max-w-48 items-center justify-center rounded-[9px] border border-dashed px-2 py-1.5 text-[12px] transition
                {dragOver === edge ? 'border-[var(--accent)] bg-[var(--accent-soft)]' : peer ? 'border-solid border-[var(--line)] bg-[var(--pill)]' : 'border-[var(--line)]'}
                {selectedEdge === edge && peer ? 'ring-1 ring-[var(--accent)]' : ''}"
              data-edge={edge}
              role="group"
              aria-label="{edgeLabel[edge]}侧"
              ondragover={(e) => { e.preventDefault(); dragOver = edge; }}
              ondragleave={() => (dragOver = null)}
              ondrop={(e) => onDrop(e, edge)}
            >
              {#if peer}
                <button
                  type="button"
                  class="inline-flex items-center gap-1.5 truncate font-medium cursor-pointer bg-transparent border-0 p-0 text-inherit"
                  onclick={() => (selectedEdge = edge)}
                >
                  <Icon name="link" size={12} class="text-[var(--accent)]" />{peerName(peer)}
                </button>
                <button type="button" class="icon absolute -right-2 -top-2 !h-5 !w-5 bg-[var(--card)] shadow-[var(--seg-edge)] opacity-0 transition group-hover:opacity-100 focus:opacity-100" aria-label="断开{edgeLabel[edge]}侧" disabled={busy} onclick={() => unlink(edge)}><Icon name="x" size={11} /></button>
              {:else}
                <button type="button" class="dim inline-flex items-center gap-1 hover:text-[var(--fg)]" disabled={busy} onclick={() => (picking = picking === edge ? null : edge)}><Icon name="plus" size={12} /><span class="whitespace-nowrap">{edgeLabel[edge]}侧 · 未配置</span></button>
              {/if}
              {#if picking === edge}
                <div class="menu absolute left-1/2 top-full z-30 mt-1 w-44 -translate-x-1/2" role="menu">
                  {#if trusted.length === 0}
                    <div class="dim px-2 py-1.5 text-[12px]">没有可用的已配对设备</div>
                  {:else}
                    {#each trusted as d (d.id)}
                      <button type="button" role="menuitem" class="menu-item" onclick={() => link(edge, d.id)}>
                        <span class="dot" data-state={d.online ? "online" : ""}></span>{d.name}
                      </button>
                    {/each}
                  {/if}
                </div>
              {/if}
            </div>
          {/snippet}

          <div></div>
          {@render slot("top")}
          <div></div>

          {@render slot("left")}
          <div class="relative flex items-center justify-center rounded-[10px] border border-[var(--line)] bg-[var(--pill)]" style="width: {box.w}px; height: {box.h}px" data-testid="layout-display">
            <div class="text-center">
              <div class="text-[12px] font-semibold">本机</div>
              <div class="dim mono text-[11px]">{data.display.width} × {data.display.height}</div>
              <div class="dim text-[10.5px]">缩放 {Math.round(data.display.scale_factor * 100)}%</div>
              {#if data.display_auto === true}
                <span class="badge badge-accent mt-1"><Icon name="monitor" size={10} />自动检测</span>
              {:else if data.display_auto === false}
                <span class="badge mt-1">手动设置</span>
                <button type="button" class="btn btn-sm btn-text mt-1 block w-full" disabled={busy} onclick={() => cfg({ display_auto: true })}><Icon name="refresh" size={11} />恢复自动</button>
              {/if}
            </div>
          </div>
          {@render slot("right")}

          <div></div>
          {@render slot("bottom")}
          <div></div>
        </div>

        {#if neighborMeta.get(selectedEdge)}
          {@const meta = neighborMeta.get(selectedEdge)!}
          <div class="mt-3 flex flex-wrap items-center gap-2 rounded-lg border border-[var(--line-2)] bg-[var(--card-2)] px-3 py-2 text-xs">
            <span class="font-medium">{edgeLabel[selectedEdge]}侧 → {peerName(meta.peer_id)}</span>
            <label class="inline-flex items-center gap-1 text-[var(--muted)]">
              对端对接边
              <select class="field mono" bind:value={peerEdgeDraft} aria-label="对端对接边">
                {#each EDGES as pe (pe)}
                  <option value={pe}>{edgeLabel[pe]}侧</option>
                {/each}
              </select>
            </label>
            <label class="inline-flex items-center gap-1 text-[var(--muted)]">
              像素偏移
              <input type="number" class="input w-20 mono" bind:value={offsetDraft} aria-label="边缘像素偏移" />
              px
            </label>
            <button type="button" class="btn btn-sm" disabled={busy} onclick={() => (offsetDraft = 0)}>归中</button>
            <button type="button" class="btn btn-sm btn-primary ml-auto" disabled={busy} onclick={saveSelectedEdgeTuning}>应用对接</button>
          </div>
        {:else}
          <p class="dim m-0 mt-2 text-[11.5px]">点击边缘可选择设备，或从右侧列表拖动设备到边缘；选中已连接边缘可调节像素对齐。</p>
        {/if}
      </div>
    </div>

    <div>
      <div class="list-title">已配对设备 <span class="acts dim">{trusted.length}</span></div>
      <div class="list">
        {#if trusted.length === 0}
          <EmptyState compact icon="link" title="还没有已配对设备" />
        {:else}
          {#each trusted as d (d.id)}
            <div class="row hov cursor-grab active:cursor-grabbing" draggable="true" ondragstart={(e) => onDragStart(e, d.id)} data-device-chip={d.id} role="listitem">
              <span class="dot" data-state={d.online ? "online" : ""}></span>
              <span class="name truncate">{d.name}</span>
              <span class="val">{EDGES.filter((e) => peerOf.get(e) === d.id).map((e) => edgeLabel[e]).join("") || ""}</span>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  </div>

  <div class="grid gap-x-4 lg:grid-cols-2">
    <div>
      <div class="list-title">跨屏参数</div>
      <div class="list">
        <div class="row">
          <div class="main"><div class="name">推动阻力</div><div class="sub mono">{data.config.resistance_px} px</div></div>
          <input type="range" class="w-36" min="0" max="200" step="5" value={data.config.resistance_px} aria-busy={busy} onchange={(e) => cfg({ resistance_px: num(e) })} aria-label="推动阻力" />
        </div>
        <div class="row">
          <div class="main"><div class="name">边缘停留</div><div class="sub mono">{data.config.delay_ms} ms</div></div>
          <input type="range" class="w-36" min="0" max="1000" step="25" value={data.config.delay_ms} aria-busy={busy} onchange={(e) => cfg({ delay_ms: num(e) })} aria-label="边缘停留" />
        </div>
        <div class="row">
          <div class="main"><div class="name">角落锁定</div><div class="sub mono">{data.config.corner_lock_size_px} px</div></div>
          <input type="range" class="w-36" min="0" max="200" step="5" value={data.config.corner_lock_size_px} aria-busy={busy} onchange={(e) => cfg({ corner_lock_size_px: num(e) })} aria-label="角落锁定" />
        </div>
        <div class="row">
          <div class="main"><div class="name">远端指针速度</div><div class="sub mono">{data.config.remote_speed_percent}%</div></div>
          <input type="range" class="w-36" min="25" max="300" step="5" value={data.config.remote_speed_percent} aria-busy={busy} onchange={(e) => cfg({ remote_speed_percent: num(e) })} aria-label="远端指针速度" />
        </div>
        {#if cfgTyped && typeof cfgTyped.slow_dwell_ms === "number"}
          <div class="row">
            <div class="main"><div class="name">慢速穿边驻留</div><div class="sub mono">{cfgTyped.slow_dwell_ms} ms</div></div>
            <input type="range" class="w-36" min="0" max="1000" step="25" value={cfgTyped.slow_dwell_ms} aria-busy={busy} onchange={(e) => cfg({ slow_dwell_ms: num(e) })} aria-label="慢速穿边驻留" />
          </div>
          <div class="row">
            <div class="main"><div class="name">快速猛推阈值</div><div class="sub mono">{cfgTyped.fast_push_delta_px} px</div></div>
            <input type="range" class="w-36" min="0" max="200" step="5" value={cfgTyped.fast_push_delta_px} aria-busy={busy} onchange={(e) => cfg({ fast_push_delta_px: num(e) })} aria-label="快速猛推阈值" />
          </div>
          <div class="row">
            <div class="main"><div class="name">切屏冗余带</div><div class="sub mono">{cfgTyped.redundancy_band_px} px</div></div>
            <input type="range" class="w-36" min="0" max="80" step="2" value={cfgTyped.redundancy_band_px} aria-busy={busy} onchange={(e) => cfg({ redundancy_band_px: num(e) })} aria-label="切屏冗余带" />
          </div>
          <div class="row">
            <div class="main"><div class="name">返程宽限期</div><div class="sub mono">{cfgTyped.entry_return_grace_ms} ms</div></div>
            <input type="range" class="w-36" min="0" max="1500" step="50" value={cfgTyped.entry_return_grace_ms} aria-busy={busy} onchange={(e) => cfg({ entry_return_grace_ms: num(e) })} aria-label="返程宽限期" />
          </div>
        {/if}
        <div class="row">
          <div class="main"><div class="name">边缘环绕</div><div class="sub">从最后一侧推出时回到第一侧。</div></div>
          <Switch checked={data.config.wrap_around} aria-busy={busy} label="边缘环绕" onchange={(v) => cfg({ wrap_around: v })} />
        </div>
      </div>
    </div>

    <div>
      <div class="list-title">策略与边界</div>
      <div class="list">
        <div class="row">
          <div class="main"><div class="name">启用跨屏</div><div class="sub">关闭后键鼠不会离开本机。</div></div>
          <Switch checked={data.policy.enabled} aria-busy={busy} label="启用跨屏" onchange={(v) => pol({ enabled: v })} />
        </div>
        <div class="row">
          <div class="main"><div class="name">允许被远端控制</div><div class="sub">其他设备的键鼠可以跨进本机。</div></div>
          <Switch checked={data.policy.allow_inbound_control} aria-busy={busy} label="允许被远端控制" onchange={(v) => pol({ allow_inbound_control: v })} />
        </div>
        <div class="row">
          <div class="main"><div class="name">自动连接已配对设备</div><div class="sub">新配对的设备自动占用一个空闲边缘。</div></div>
          <Switch checked={data.policy.auto_link_paired_peers} aria-busy={busy} label="自动连接已配对设备" onchange={(v) => pol({ auto_link_paired_peers: v })} />
        </div>
        {#if policyDetail}
          <div class="row compact">
            <div class="main name">拓扑过滤范围</div>
            <span class="val dim">
              {policyDetail.allowed_groups.length || policyDetail.allowed_tags.length || policyDetail.allowed_types.length
                ? `组:${policyDetail.allowed_groups.length} 标签:${policyDetail.allowed_tags.length} 类型:${policyDetail.allowed_types.length}`
                : "不限制"}
            </span>
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
