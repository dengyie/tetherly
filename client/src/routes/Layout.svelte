<script lang="ts">
  // Spatial 2D Topology & Roaming Configurator (v0.4.6):
  // Uses GET /api/v1/topology + GET /api/v1/topology/peers (`PeerTopologyDto.neighbors`)
  // together with the pure BFS solver in `lib/topology/spatial.ts` to render all local,
  // 1-hop, and multi-hop screens in proportional 2D coordinates, while preserving exact
  // edge-group semantics (`role="group" aria-label="{左|右|上|下}侧"`).
  import { untrack } from "svelte";
  import type {
    CrossingConfig,
    InputPolicyDto,
    Layout,
    PeerTopologyDto,
    System,
    Topology,
    TopologyLayoutEdgeInput,
    TopologyPolicy,
  } from "../lib/api/gen/api";
  import { deviceDisplayName, type DevicesState } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import { cursorAway, peerName as activePeerName } from "../lib/stores/input";
  import type { Api } from "../lib/api/client";
  import {
    computeCanvasSnap,
    computeSpatialLayout,
    oppositeEdge,
    type EdgeName,
    type ScaleMode,
    type SnapCandidate,
    type SpatialNode,
    type StageRect,
  } from "../lib/topology/spatial";
  import { pushToast, withToast } from "../lib/ui/toast";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import SegmentedControl from "../lib/ui/SegmentedControl.svelte";
  import Switch from "../lib/ui/Switch.svelte";
  import ZoomControlBar from "../lib/ui/ZoomControlBar.svelte";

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
  let inputPol = $state<InputPolicyDto | null>(null);
  let scaleMode = $state<ScaleMode>("logical");
  let zoomPct = $state(100);

  let spatialBusy = false;
  let spatialQueued = false;
  let spatialDirtyHidden = false;
  let spatialTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  async function refreshSpatial() {
    if (disposed) return;
    if (spatialBusy) {
      spatialQueued = true;
      return;
    }
    spatialBusy = true;
    try {
      const [t, pt, tp, ip] = await Promise.all([
        api.topology().catch(() => null),
        api.peerTopologies().catch(() => null),
        api.topologyPolicy().catch(() => null),
        api.inputPolicy().catch(() => null),
      ]);
      if (disposed) return;
      if (t && Array.isArray(t.neighbors)) topoDetail = t;
      if (pt && Array.isArray(pt.peers)) peerTopos = pt.peers;
      if (tp && typeof tp.enabled === "boolean") policyDetail = tp;
      if (ip && typeof ip.allow_keyboard === "boolean") inputPol = ip;
    } catch {
      // Fallback gracefully to store-fed Layout slice in minimal mocks.
    } finally {
      spatialBusy = false;
      if (!disposed && spatialQueued) {
        spatialQueued = false;
        scheduleRefreshSpatial();
      }
    }
  }

  function scheduleRefreshSpatial() {
    if (disposed) return;
    if (typeof document !== "undefined" && document.hidden) {
      spatialDirtyHidden = true;
      return;
    }
    if (spatialTimer) clearTimeout(spatialTimer);
    spatialTimer = setTimeout(() => {
      spatialTimer = null;
      if (!disposed) void refreshSpatial();
    }, 250);
  }

  $effect(() => {
    void data;
    void domainTick;
    if (!disposed && system !== undefined) {
      scheduleRefreshSpatial();
    }
  });

  $effect(() => {
    disposed = false;
    const onVis = () => {
      if (!disposed && typeof document !== "undefined" && !document.hidden && spatialDirtyHidden) {
        spatialDirtyHidden = false;
        scheduleRefreshSpatial();
      }
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVis);
    }
    return () => {
      disposed = true;
      spatialQueued = false;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVis);
      }
      if (spatialTimer) {
        clearTimeout(spatialTimer);
        spatialTimer = null;
      }
      if (dragRaf && typeof cancelAnimationFrame === "function") {
        cancelAnimationFrame(dragRaf);
        dragRaf = 0;
      }
    };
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
      scaleMode,
    }),
  );

  // Fit 2D spatial stage cleanly inside a responsive full-width canvas.
  const STAGE_H = 300;
  let stageEl = $state<HTMLDivElement | null>(null);
  let dockChipEls = new Map<string, HTMLElement>();
  let stageWidth = $state(0);
  const stageW = $derived(Math.max(560, stageWidth || 760));

  function registerDockChip(node: HTMLElement, id: string) {
    dockChipEls.set(id, node);
    return {
      update(nextId: string) {
        if (nextId !== id) {
          dockChipEls.delete(id);
          id = nextId;
          dockChipEls.set(id, node);
        }
      },
      destroy() {
        dockChipEls.delete(id);
      },
    };
  }

  $effect(() => {
    const el = stageEl;
    if (!el) return;
    const syncWidth = () => {
      if (el.clientWidth > 0) stageWidth = el.clientWidth;
    };
    syncWidth();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(syncWidth) : null;
    ro?.observe(el);
    window.addEventListener("resize", syncWidth);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", syncWidth);
    };
  });
  const stageScale = $derived.by(() => {
    const bw = Math.max(1, spatial.bounds.width);
    const bh = Math.max(1, spatial.bounds.height);
    return Math.min((stageW - 28) / bw, (STAGE_H - 28) / bh) * (zoomPct / 100);
  });
  const stageSurfaceW = $derived(Math.max(stageW, Math.round(spatial.bounds.width * stageScale + 48)));
  const stageSurfaceH = $derived(Math.max(STAGE_H, Math.round(spatial.bounds.height * stageScale + 48)));

  const placedNodes = $derived(spatial.nodes.filter((n) => !n.unplaced));
  const unplacedNodes = $derived(spatial.nodes.filter((n) => n.unplaced));

  function stageRect(n: SpatialNode): StageRect {
    const s = stageScale;
    const contentW = spatial.bounds.width * s;
    const contentH = spatial.bounds.height * s;
    const ox = Math.round((stageSurfaceW - contentW) / 2);
    const oy = Math.round((stageSurfaceH - contentH) / 2);
    return {
      left: Math.round(ox + (n.x - spatial.bounds.minX) * s),
      top: Math.round(oy + (n.y - spatial.bounds.minY) * s),
      width: Math.max(54, Math.round(n.width * s)),
      height: Math.max(36, Math.round(n.height * s)),
    };
  }

  function dockRectForNode(n: SpatialNode, idx: number): StageRect {
    const stageBounds = stageEl?.getBoundingClientRect();
    const chipEl = dockChipEls.get(n.id);
    if (stageEl && stageBounds && stageBounds.width > 0 && chipEl) {
      const cr = chipEl.getBoundingClientRect();
      if (cr.width > 0 && cr.height > 0) {
        return {
          left: Math.round(cr.left - stageBounds.left + stageEl.scrollLeft),
          top: Math.round(cr.top - stageBounds.top + stageEl.scrollTop),
          width: Math.round(cr.width),
          height: Math.round(cr.height),
        };
      }
    }
    return {
      left: 16 + idx * 156,
      top: stageSurfaceH + 24,
      width: 144,
      height: 44,
    };
  }

  let draggingNode = $state<{
    id: string;
    isLocal: boolean;
    startX: number;
    startY: number;
    dx: number;
    dy: number;
    snap: SnapCandidate | null;
  } | null>(null);

  const stageRectMap = $derived.by(() => {
    const m = new Map<string, StageRect>();
    for (const n of placedNodes) m.set(n.id, stageRect(n));
    unplacedNodes.forEach((n, idx) => m.set(n.id, dockRectForNode(n, idx)));
    return m;
  });

  let dragRaf = 0;
  let pendingClientPt = { x: 0, y: 0 };
  let hasPendingPt = false;

  function commitDragPoint() {
    if (!draggingNode || !hasPendingPt) return;
    hasPendingPt = false;
    const dragged = spatial.nodes.find((x) => x.id === draggingNode!.id);
    if (!dragged) return;
    const dx = pendingClientPt.x - draggingNode.startX;
    const dy = pendingClientPt.y - draggingNode.startY;
    const snap = computeCanvasSnap({
      dragged,
      dx,
      dy,
      nodes: spatial.nodes,
      rectMap: stageRectMap,
      stageScale,
      scaleMode,
    });
    draggingNode = { ...draggingNode, dx, dy, snap };
  }

  function startCanvasDrag(e: PointerEvent, n: SpatialNode) {
    if (e.button !== 0 || busy) return;
    if (n.isLocal && !spatial.nodes.some((x) => !x.isLocal && x.trusted !== false)) return;
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
    pendingClientPt = { x: e.clientX, y: e.clientY };
    hasPendingPt = false;
    const initialSnap = computeCanvasSnap({
      dragged: n,
      dx: 0,
      dy: 0,
      nodes: spatial.nodes,
      rectMap: stageRectMap,
      stageScale,
      scaleMode,
    });
    draggingNode = {
      id: n.id,
      isLocal: n.isLocal,
      startX: e.clientX,
      startY: e.clientY,
      dx: 0,
      dy: 0,
      snap: initialSnap,
    };
  }

  function moveCanvasDrag(e: PointerEvent) {
    if (!draggingNode) return;
    pendingClientPt.x = e.clientX;
    pendingClientPt.y = e.clientY;
    hasPendingPt = true;
    if (dragRaf) return;
    const commit = () => {
      dragRaf = 0;
      commitDragPoint();
    };
    if (typeof requestAnimationFrame === "function") {
      dragRaf = requestAnimationFrame(commit);
    } else {
      commit();
    }
  }

  function endCanvasDrag() {
    if (dragRaf && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(dragRaf);
      dragRaf = 0;
    }
    if (!draggingNode) return;
    commitDragPoint();
    const d = draggingNode;
    draggingNode = null;
    hasPendingPt = false;
    if (Math.hypot(d.dx, d.dy) < 12 || !d.snap) return;
    if (!d.isLocal) {
      void link(d.snap.localEdge, d.snap.targetPeerId, d.snap.peerEdge, d.snap.offset);
      return;
    }
    const alreadyDirectNeighbor = EDGES.some((e) => peerOf.get(e) === d.snap!.targetPeerId);
    void moveLocal(d.snap, !alreadyDirectNeighbor);
  }

  function cancelCanvasDrag() {
    if (dragRaf && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(dragRaf);
      dragRaf = 0;
    }
    hasPendingPt = false;
    draggingNode = null;
  }

  function edgeAnchor(r: StageRect, edge: EdgeName) {
    if (edge === "left") return { x: r.left, y: r.top + r.height / 2 };
    if (edge === "right") return { x: r.left + r.width, y: r.top + r.height / 2 };
    if (edge === "top") return { x: r.left + r.width / 2, y: r.top };
    return { x: r.left + r.width / 2, y: r.top + r.height };
  }

  function peerName(id: string | null): string {
    if (!id) return "";
    const dev = devices.byId.get(id);
    if (dev) return deviceDisplayName(dev);
    const pt = peerTopos.find((p) => p.peer_id === id);
    const alias = pt?.peer_alias?.trim();
    return alias && alias !== id ? alias : id;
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
  const seatPeerLabel = $derived(seatPeerId ? peerName(seatPeerId) : activePeerName(input?.input ?? null, devices.byId));

  let busy = $state(false);
  let picking: EdgeName | null = $state(null);
  let selectedEdge: EdgeName = $state("right");
  let dragOver: EdgeName | null = $state(null);
  let offsetDraft = $state(0);
  let peerEdgeDraft = $state<EdgeName>("left");
  let undoSnapshot = $state<TopologyLayoutEdgeInput[] | null>(null);

  function captureEdgeSnapshot(): TopologyLayoutEdgeInput[] {
    const edges: TopologyLayoutEdgeInput[] = [];
    for (const e of EDGES) {
      const meta = neighborMeta.get(e);
      const p = meta?.peer_id ?? peerOf.get(e);
      if (!p) continue;
      edges.push({
        edge: e,
        peer: p,
        peer_edge: meta?.peer_edge ?? oppositeEdge(e),
        offset: meta?.offset ?? 0,
      });
    }
    return edges;
  }

  $effect(() => {
    if (!picking || typeof document === "undefined") return;
    const activeEdge = picking;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        picking = null;
      }
    };
    const onClick = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target?.closest?.(`[data-edge="${activeEdge}"]`)) {
        picking = null;
      }
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("click", onClick);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("click", onClick);
    };
  });

  const selectedPeerId = $derived(neighborMeta.get(selectedEdge)?.peer_id ?? null);
  let lastDraftKey: string | null = null;
  $effect(() => {
    const edge = selectedEdge;
    const peerId = selectedPeerId;
    const key = `${edge}:${peerId ?? ""}`;
    if (key === lastDraftKey) return;
    lastDraftKey = key;
    const meta = untrack(() => neighborMeta.get(edge));
    if (meta) {
      offsetDraft = meta.offset;
      peerEdgeDraft = meta.peer_edge;
    } else {
      offsetDraft = 0;
      peerEdgeDraft = oppositeEdge(edge);
    }
  });

  async function run(op: () => Promise<unknown>, ok?: string) {
    busy = true;
    const r = await withToast(op, ok);
    busy = false;
    if (system !== undefined) await refreshSpatial();
    return r;
  }
  async function link(edge: EdgeName, peer: string, peer_edge?: EdgeName, offset?: number) {
    picking = null;
    selectedEdge = edge;
    const prev = captureEdgeSnapshot();
    const req: { edge: EdgeName; peer: string; peer_edge?: EdgeName; offset?: number } = { edge, peer };
    if (peer_edge !== undefined) req.peer_edge = peer_edge;
    if (offset !== undefined) req.offset = offset;
    const ok = await run(async () => {
      const rep = await api.linkEdge(req);
      if (rep?.conflict) {
        pushToast(`拓扑冲突提示：${rep.conflict}`, "warning", 6000);
      }
      return rep;
    }, `已将 ${edgeLabel[edge]}侧连接到 ${peerName(peer)}`);
    if (ok) undoSnapshot = prev;
  }
  async function unlink(edge: EdgeName) {
    const prev = captureEdgeSnapshot();
    const ok = await run(() => api.unlinkEdge({ edge }), `已断开 ${edgeLabel[edge]}侧`);
    if (ok) undoSnapshot = prev;
  }
  async function moveLocal(snap: SnapCandidate, replaceOtherEdges: boolean) {
    picking = null;
    selectedEdge = snap.localEdge;
    const prev = captureEdgeSnapshot();
    const ok = await run(async () => {
      const rep = await api.linkEdge({
        edge: snap.localEdge,
        peer: snap.targetPeerId,
        peer_edge: snap.peerEdge,
        offset: snap.offset,
        replace_other_edges: replaceOtherEdges,
      });
      if (rep?.conflict) {
        pushToast(`拓扑冲突提示：${rep.conflict}`, "warning", 6000);
      }
      return rep;
    }, `已将本机置于 ${peerName(snap.targetPeerId)} ${edgeLabel[snap.visualSideOnAnchor]}侧`);
    if (ok) undoSnapshot = prev;
  }
  async function undoLastLayout() {
    if (!undoSnapshot || busy) return;
    const targetSnap = undoSnapshot;
    const ok = await run(async () => {
      const rep = await api.putTopologyLayout({ edges: targetSnap });
      if (rep?.conflicts?.length) {
        pushToast(`拓扑冲突提示：${rep.conflicts.join("；")}`, "warning", 6000);
      }
      return rep;
    }, "已撤销上次拓扑调整");
    if (ok) undoSnapshot = null;
  }
  function linkedEdgeOfNode(n: SpatialNode): EdgeName | null {
    if (n.isLocal || n.hop !== 1) return null;
    return EDGES.find((e) => peerOf.get(e) === n.id) ?? null;
  }
  function onNodeKeyDown(e: KeyboardEvent, n: SpatialNode) {
    if (busy) return;
    const edge = linkedEdgeOfNode(n);
    if (!edge) return;
    const meta = neighborMeta.get(edge);
    if (!meta) return;
    if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      void unlink(edge);
      return;
    }
    let delta = 0;
    if ((edge === "left" || edge === "right") && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      delta = e.key === "ArrowUp" ? -10 : 10;
    } else if ((edge === "top" || edge === "bottom") && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      delta = e.key === "ArrowLeft" ? -10 : 10;
    }
    if (delta !== 0) {
      e.preventDefault();
      const nextOffset = meta.offset + delta;
      offsetDraft = nextOffset;
      void link(edge, meta.peer_id, meta.peer_edge, nextOffset);
    }
  }
  const sync = () => run(() => api.syncTopology(), "已向对端同步布局");
  const release = () => run(() => api.releaseInput(), "已收回键鼠");
  const toggleLocalLock = () =>
    run(
      () => api.setInputLock({ toggle: true }),
      input?.input?.locked ? "已解除键鼠锁定" : "已锁定键鼠在本机",
    );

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
  const ipol = (patch: Parameters<Api["patchInputPolicy"]>[0]) =>
    run(() =>
      api.patchInputPolicy(patch).then((ip) => {
        if (ip && typeof ip.allow_keyboard === "boolean") inputPol = ip;
        return ip;
      }),
    );
  const cfgTyped = $derived(data?.config as CrossingConfig | undefined);
</script>

<svelte:window
  onpointermove={moveCanvasDrag}
  onpointerup={endCanvasDrag}
  onpointercancel={cancelCanvasDrag}
/>

<PageHeader subtitle="可视化 2D 跨屏拓扑（支持拖拽磁吸对齐、多跳链路与像素调优）">
  {#if undoSnapshot}
    <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void undoLastLayout()} data-testid="undo-layout-btn">
      <Icon name="rotate" size={12} />撤销上次调整
    </button>
  {/if}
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
    <span class="acts flex flex-wrap items-center gap-2 dim">
      <span>
        {spatial.nodes.length} 块屏幕 · {spatial.links.length} 条邻接
        {#if away && seatPeerLabel}
          · 键鼠当前在 <strong class="text-[var(--fg)]">{seatPeerLabel}</strong>
        {:else}
          · 键鼠在本机
        {/if}
      </span>
      <SegmentedControl
        size="sm"
        bind:value={scaleMode}
        ariaLabel="画布尺寸模式"
        options={[
          { value: "logical", label: "逻辑尺寸" },
          { value: "physical", label: "物理像素" },
        ]}
      />
      <ZoomControlBar bind:value={zoomPct} min={50} max={160} step={10} presets={[60, 80, 100, 120, 150]} onfit={() => (zoomPct = 100)} />
    </span>
  </div>
  <div class="list pad">
    <div
      bind:this={stageEl}
      class="relative w-full max-w-full min-h-[300px] overflow-auto rounded-xl border border-[var(--line)] bg-[var(--card-2)] select-none touch-none"
      style="height: {STAGE_H}px"
      role="region"
      aria-label="2D 空间拓扑画布"
      data-testid="spatial-canvas"
    >
      <div
        class="relative"
        style="width: {stageSurfaceW}px; height: {stageSurfaceH}px; min-width: 100%; min-height: 100%"
      >
        <svg class="pointer-events-none absolute inset-0 h-full w-full" aria-hidden="true">
          {#each spatial.links as lnk (`${lnk.fromId}:${lnk.fromEdge}->${lnk.toId}:${lnk.toEdge}`)}
            {@const rf = stageRectMap.get(lnk.fromId)}
            {@const rt = stageRectMap.get(lnk.toId)}
            {#if rf && rt}
              {@const p1 = edgeAnchor(rf, lnk.fromEdge)}
              {@const p2 = edgeAnchor(rt, lnk.toEdge)}
              <line
                x1={p1.x}
                y1={p1.y}
                x2={p2.x}
                y2={p2.y}
                stroke="var(--accent)"
                stroke-width="1.5"
                stroke-dasharray="4 3"
                stroke-opacity="0.7"
              />
            {/if}
          {/each}

          {#if draggingNode && Math.hypot(draggingNode.dx, draggingNode.dy) >= 12}
            {@const draggedRect = stageRectMap.get(draggingNode.id)}
            {@const anchorRect = draggingNode.snap ? stageRectMap.get(draggingNode.snap.anchorId) : undefined}
            {#if draggedRect && anchorRect}
              {@const dcx = draggedRect.left + draggedRect.width / 2 + draggingNode.dx}
              {@const dcy = draggedRect.top + draggedRect.height / 2 + draggingNode.dy}
              {@const acx = anchorRect.left + anchorRect.width / 2}
              {@const acy = anchorRect.top + anchorRect.height / 2}
              <line
                data-testid="drag-connector"
                x1={acx}
                y1={acy}
                x2={dcx}
                y2={dcy}
                stroke="var(--accent)"
                stroke-width="1.5"
                stroke-dasharray="5 4"
                stroke-opacity="0.85"
              />
              {#if draggingNode.snap && draggingNode.snap.offset === 0}
                {@const pr = draggingNode.snap.previewRect}
                {@const horiz = draggingNode.snap.localEdge === "left" || draggingNode.snap.localEdge === "right"}
                <line
                  data-testid="snap-align-guide"
                  x1={horiz ? Math.min(anchorRect.left, pr.left) - 16 : pr.left + pr.width / 2}
                  y1={horiz ? pr.top + pr.height / 2 : Math.min(anchorRect.top, pr.top) - 16}
                  x2={horiz ? Math.max(anchorRect.left + anchorRect.width, pr.left + pr.width) + 16 : pr.left + pr.width / 2}
                  y2={horiz ? pr.top + pr.height / 2 : Math.max(anchorRect.top + anchorRect.height, pr.top + pr.height) + 16}
                  stroke="var(--accent)"
                  stroke-width="1.5"
                  stroke-dasharray="3 3"
                />
              {/if}
            {/if}
          {/if}
        </svg>

        {#if draggingNode?.snap && Math.hypot(draggingNode.dx, draggingNode.dy) >= 12}
          {@const pr = draggingNode.snap.previewRect}
          <div
            data-testid="snap-preview"
            class="pointer-events-none absolute z-10 rounded-lg border-2 border-dashed border-[var(--accent)] bg-[var(--accent-soft)]/45 transition-all duration-75"
            style="left: {pr.left}px; top: {pr.top}px; width: {pr.width}px; height: {pr.height}px"
            aria-hidden="true"
          ></div>
        {/if}

        {#each placedNodes as n (n.id)}
          {@const r = stageRect(n)}
          {@const isDragging = draggingNode?.id === n.id}
          {@const dx = isDragging ? draggingNode!.dx : 0}
          {@const dy = isDragging ? draggingNode!.dy : 0}
          {@const cursorActive = (n.isLocal && !away) || (!n.isLocal && away && seatPeerId === n.id)}
          {@const draggable = !n.isLocal || spatial.nodes.some((x) => !x.isLocal && x.trusted !== false)}
          {@const nodeEdge = linkedEdgeOfNode(n)}
          <div
            class="group absolute rounded-lg border shadow-xs transition-colors {draggable ? 'cursor-grab active:cursor-grabbing' : ''} {isDragging
              ? 'z-20 border-[var(--accent)] bg-[var(--accent-soft)] shadow-md'
              : cursorActive || (nodeEdge && selectedEdge === nodeEdge)
                ? 'border-[var(--accent)] bg-[var(--accent-soft)] ring-1 ring-[var(--accent)]'
                : 'border-[var(--line)] bg-[var(--card)]'}"
            role="region"
            aria-label="{n.label} 屏幕节点"
            style="left: {r.left + dx}px; top: {r.top + dy}px; width: {r.width}px; height: {r.height}px"
            title="{n.label} ({n.width}×{n.height} · {Math.round(n.scaleFactor * 100)}%)"
            onpointerdown={(e) => startCanvasDrag(e, n)}
          >
            {#if nodeEdge}
              <button
                type="button"
                class="icon absolute -right-2 -top-2 z-10 !h-5 !w-5 bg-[var(--card)] shadow-[var(--seg-edge)] opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100 focus:opacity-100"
                aria-label="断开画布节点 {n.label}"
                disabled={busy}
                onpointerdown={(e) => e.stopPropagation()}
                onclick={(e) => {
                  e.stopPropagation();
                  void unlink(nodeEdge);
                }}
              >
                <Icon name="x" size={11} />
              </button>
            {/if}
            <div
              role="button"
              tabindex="0"
              aria-label="选择或微调 {n.label}"
              class="flex h-full w-full flex-col justify-between rounded-lg px-2 py-1.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
              onclick={() => {
                if (nodeEdge) selectedEdge = nodeEdge;
              }}
              onkeydown={(e) => onNodeKeyDown(e, n)}
            >
              <div class="flex items-center justify-between gap-1 text-[10.5px] leading-tight">
                <span class="inline-flex items-center gap-1 min-w-0 font-semibold truncate">
                  <span class="dot shrink-0" data-state={n.online ? "online" : "offline"}></span>
                  <span class="truncate">{n.label}</span>
                </span>
                {#if isDragging && draggingNode?.snap}
                  {#if n.isLocal}
                    <span class="badge badge-accent shrink-0 text-[9px]">置于{peerName(draggingNode.snap.anchorId)}{edgeLabel[draggingNode.snap.visualSideOnAnchor]}侧 ({draggingNode.snap.offset}px)</span>
                  {:else}
                    <span class="badge badge-accent shrink-0 text-[9px]">吸至{edgeLabel[draggingNode.snap.localEdge]}侧 ({draggingNode.snap.offset}px)</span>
                  {/if}
                {:else if n.isLocal}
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
          </div>
        {/each}
      </div>
    </div>

    {#if unplacedNodes.length > 0}
      <div class="mt-2.5 flex flex-wrap items-center gap-2 rounded-lg border border-dashed border-[var(--line)] bg-[var(--card-2)] px-2.5 py-2" data-testid="unplaced-dock">
        <span class="text-[11px] font-medium text-[var(--muted)] shrink-0">未接入设备</span>
        {#each unplacedNodes as n (n.id)}
          {@const isDragging = draggingNode?.id === n.id}
          {@const dx = isDragging ? draggingNode!.dx : 0}
          {@const dy = isDragging ? draggingNode!.dy : 0}
          <div
            use:registerDockChip={n.id}
            role="region"
            aria-label="{n.label} 屏幕节点"
            data-unplaced-node={n.id}
            class="relative inline-flex items-center gap-2 rounded-lg border border-dashed border-[var(--line)] bg-[var(--card)] px-2.5 py-1.5 text-[11px] cursor-grab active:cursor-grabbing select-none touch-none {isDragging ? 'z-30 border-[var(--accent)] bg-[var(--accent-soft)] shadow-md' : 'hover:border-[var(--accent)]/60'}"
            style={isDragging ? `transform: translate(${dx}px, ${dy}px);` : undefined}
            onpointerdown={(e) => startCanvasDrag(e, n)}
          >
            <span class="dot shrink-0" data-state={n.online ? "online" : "offline"}></span>
            <span class="font-semibold">{n.label}</span>
            <span class="dim mono text-[10px]">{n.width}×{n.height}</span>
            {#if isDragging && draggingNode?.snap}
              <span class="badge badge-accent text-[9px]">吸至{edgeLabel[draggingNode.snap.localEdge]}侧</span>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    <p class="dim m-0 mt-2 text-[11px]">支持直接在画布上拖动本机或任意对端屏幕进行边缘磁吸连接与偏移对齐（方向键微调 10px，Delete 断开）；切换「逻辑尺寸 / 物理像素」可核对高分屏映射比例。</p>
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
                        <span class="dot" data-state={d.online ? "online" : ""}></span>{deviceDisplayName(d)}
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
              <div class="text-[12px] font-semibold truncate max-w-[140px]">{system?.system?.name || "本机"}</div>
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
              <span class="name truncate">{deviceDisplayName(d)}</span>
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

      {#if inputPol}
        <div class="list-title">键鼠通道控制策略</div>
        <div class="list">
          <div class="row">
            <div class="main">
              <div class="name">锁定键鼠在本机</div>
              <div class="sub">
                {#if input?.input?.locked}
                  {input.input.lock_reason === "fullscreen"
                    ? "当前因前景全屏应用自动锁定中"
                    : "已手动锁定，按键或切换跨屏暂不离屏"}
                {:else}
                  游戏、全屏演示或专注输入时一键防误触跨屏
                {/if}
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm {input?.input?.locked ? 'btn-primary' : ''}"
              aria-busy={busy}
              onclick={() => void toggleLocalLock()}
              data-testid="layout-lock-toggle"
            >
              <Icon name={input?.input?.locked ? "unlock" : "lock"} size={12} />
              <span>{input?.input?.locked ? "解锁跨屏" : "锁定在本机"}</span>
            </button>
          </div>
          <div class="row flex-wrap gap-2">
            <div class="main"><div class="name">锁定范围</div><div class="sub">选择仅阻止本机跨出，或同时拒绝对端跨入控制。</div></div>
            <SegmentedControl
              ariaLabel="锁定范围"
              size="sm"
              value={inputPol.lock_mode || "outbound_only"}
              options={[
                { value: "outbound_only", label: "仅锁本机不跨出" },
                { value: "both", label: "双向全锁" },
              ]}
              onchange={(v) => void ipol({ lock_mode: v })}
            />
          </div>
          <div class="row flex-wrap gap-2">
            <div class="main"><div class="name">跨屏修饰键门控</div><div class="sub">非“无”时，只有按住对应修饰键推到边缘才允许跨屏。</div></div>
            <SegmentedControl
              ariaLabel="跨屏修饰键门控"
              size="sm"
              value={inputPol.crossing_modifier || "none"}
              options={[
                { value: "none", label: "无" },
                { value: "ctrl", label: "Ctrl" },
                { value: "alt", label: "Alt" },
                { value: "shift", label: "Shift" },
              ]}
              onchange={(v) => void ipol({ crossing_modifier: v })}
            />
          </div>
          <div class="row">
            <div class="main"><div class="name">全屏应用自动锁定</div><div class="sub">前台处于全屏视频或游戏窗口时，自动锁定在本机防误触。</div></div>
            <Switch checked={Boolean(inputPol.auto_lock_fullscreen)} aria-busy={busy} label="全屏应用自动锁定" onchange={(v) => ipol({ auto_lock_fullscreen: v })} />
          </div>
          <div class="row">
            <div class="main"><div class="name">允许键盘事件穿透</div><div class="sub">关闭后仅传输鼠标，丢弃远程键盘输入。</div></div>
            <Switch checked={inputPol.allow_keyboard} aria-busy={busy} label="允许键盘事件穿透" onchange={(v) => ipol({ allow_keyboard: v })} />
          </div>
          <div class="row">
            <div class="main"><div class="name">允许鼠标事件穿透</div><div class="sub">关闭后阻断鼠标移动、点击与滚轮注入。</div></div>
            <Switch checked={inputPol.allow_mouse} aria-busy={busy} label="允许鼠标事件穿透" onchange={(v) => ipol({ allow_mouse: v })} />
          </div>
          <div class="row">
            <div class="main"><div class="name">滚轮速度倍率</div><div class="sub mono">{inputPol.wheel_speed.toFixed(2)}x</div></div>
            <input type="range" class="w-32" min="0.25" max="3" step="0.25" value={inputPol.wheel_speed} aria-busy={busy} onchange={(e) => ipol({ wheel_speed: num(e) })} aria-label="滚轮速度倍率" />
          </div>
          <div class="row">
            <div class="main"><div class="name">快捷键紧急收回</div><div class="sub">允许通过 Ctrl+Alt+Esc 立即将键鼠焦点收归本机。</div></div>
            <Switch checked={inputPol.hotkey_release_enabled} aria-busy={busy} label="快捷键紧急收回" onchange={(v) => ipol({ hotkey_release_enabled: v })} />
          </div>
          <div class="row">
            <div class="main"><div class="name">按键映射策略</div><div class="sub">跨系统漫游时修饰键（Command / Ctrl）的转换方式。</div></div>
            <select
              class="field"
              aria-label="按键映射策略"
              value={inputPol.keymap || "identity"}
              onchange={(e) => ipol({ keymap: e.currentTarget.value })}
            >
              <option value="auto">默认自动</option>
              <option value="identity">原样</option>
              <option value="mac_to_windows">Mac→Win</option>
              <option value="windows_to_mac">Win→Mac</option>
            </select>
          </div>
        </div>
      {/if}
    </div>
  </div>
{/if}
