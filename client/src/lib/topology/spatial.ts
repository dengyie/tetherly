// Pure 2D spatial layout solver for multi-monitor & multi-hop topology (v0.4.6).
// Places the local monitor at origin (0, 0) and runs BFS across both local neighbor
// edges and peer-advertised neighbor edges (`PeerTopologyDto.neighbors`) so 3+ node
// chains (`mac-local <-> home-win <-> laptop-win`) render in accurate proportional 2D space.
import type { Device, DisplayRect, PeerTopologyDto, Topology, TopologyEdgeNeighbor } from "../api/gen/api";
import { deviceDisplayName } from "../stores/devices";

export type EdgeName = "left" | "right" | "top" | "bottom";

export type SpatialNode = {
  id: string;
  label: string;
  platform: string;
  isLocal: boolean;
  online: boolean;
  trusted?: boolean;
  hasDraghop: boolean;
  width: number;
  height: number;
  scaleFactor: number;
  x: number;
  y: number;
  hop: number;
  unplaced: boolean;
};

export type SpatialLink = {
  fromId: string;
  fromEdge: EdgeName;
  toId: string;
  toEdge: EdgeName;
  offset: number;
};

export type SpatialLayoutResult = {
  nodes: SpatialNode[];
  links: SpatialLink[];
  bounds: { minX: number; minY: number; maxX: number; maxY: number; width: number; height: number };
};

export function oppositeEdge(edge: EdgeName): EdgeName {
  switch (edge) {
    case "left":
      return "right";
    case "right":
      return "left";
    case "top":
      return "bottom";
    case "bottom":
      return "top";
  }
}

export function normalizeEdge(edge: string | null | undefined): EdgeName | null {
  if (edge === "left" || edge === "right" || edge === "top" || edge === "bottom") return edge;
  return null;
}

function neighborOffsetPos(
  anchor: { x: number; y: number; width: number; height: number },
  edge: EdgeName,
  target: DisplayRect,
  offset: number,
  gapPx: number,
): { x: number; y: number } {
  const tw = Math.max(1, target.width);
  const th = Math.max(1, target.height);
  switch (edge) {
    case "right":
      return {
        x: anchor.x + anchor.width + gapPx,
        y: anchor.y + Math.round((anchor.height - th) / 2) + offset,
      };
    case "left":
      return {
        x: anchor.x - tw - gapPx,
        y: anchor.y + Math.round((anchor.height - th) / 2) + offset,
      };
    case "bottom":
      return {
        x: anchor.x + Math.round((anchor.width - tw) / 2) + offset,
        y: anchor.y + anchor.height + gapPx,
      };
    case "top":
      return {
        x: anchor.x + Math.round((anchor.width - tw) / 2) + offset,
        y: anchor.y - th - gapPx,
      };
  }
}

function edgePairs(
  edges: string[] | undefined,
  neighbors: TopologyEdgeNeighbor[] | undefined,
): Array<{ edge: EdgeName; neighbor: TopologyEdgeNeighbor }> {
  if (!edges || !neighbors) return [];
  const out: Array<{ edge: EdgeName; neighbor: TopologyEdgeNeighbor }> = [];
  const count = Math.min(edges.length, neighbors.length);
  for (let i = 0; i < count; i++) {
    const edge = normalizeEdge(edges[i]);
    const neighbor = neighbors[i];
    if (edge && neighbor?.peer_id) out.push({ edge, neighbor });
  }
  return out;
}

export type ScaleMode = "logical" | "physical";

function rectDims(d: DisplayRect, scaleMode: ScaleMode): DisplayRect {
  const sf = d.scale_factor && d.scale_factor > 0 ? d.scale_factor : 1;
  if (scaleMode === "physical") {
    return {
      width: Math.max(1, Math.round(d.width * sf)),
      height: Math.max(1, Math.round(d.height * sf)),
      scale_factor: sf,
    };
  }
  return {
    width: Math.max(1, d.width),
    height: Math.max(1, d.height),
    scale_factor: sf,
  };
}

export function computeSpatialLayout(params: {
  localId: string;
  localName: string;
  localPlatform: string;
  localCaps?: string[];
  topology: Topology | null;
  peerTopologies: PeerTopologyDto[];
  devices: Device[];
  gapPx?: number;
  scaleMode?: ScaleMode;
}): SpatialLayoutResult {
  const gapPx = params.gapPx ?? 48;
  const scaleMode: ScaleMode = params.scaleMode ?? "logical";
  const devById = new Map<string, Device>();
  for (const d of params.devices) devById.set(d.id, d);

  const peerTopById = new Map<string, PeerTopologyDto>();
  for (const p of params.peerTopologies) peerTopById.set(p.peer_id, p);

  const localDisplay = rectDims(params.topology?.display ?? { width: 1920, height: 1080, scale_factor: 1 }, scaleMode);
  const placed = new Map<string, SpatialNode>();
  const links: SpatialLink[] = [];
  const linkSeen = new Set<string>();

  const localNode: SpatialNode = {
    id: params.localId || "local",
    label: params.localName || "本机",
    platform: params.localPlatform || "unknown",
    isLocal: true,
    online: true,
    trusted: true,
    hasDraghop: (params.localCaps ?? []).includes("draghop"),
    width: localDisplay.width,
    height: localDisplay.height,
    scaleFactor: localDisplay.scale_factor || 1,
    x: 0,
    y: 0,
    hop: 0,
    unplaced: false,
  };
  placed.set(localNode.id, localNode);

  const queue: SpatialNode[] = [localNode];

  const getEdgesFor = (id: string) => {
    if (id === localNode.id) {
      return edgePairs(params.topology?.neighbor_edges, params.topology?.neighbors);
    }
    const pt = peerTopById.get(id);
    return pt ? edgePairs(pt.neighbor_edges, pt.neighbors) : [];
  };

  while (queue.length > 0) {
    const cur = queue.shift()!;
    for (const { edge, neighbor } of getEdgesFor(cur.id)) {
      const targetId = neighbor.peer_id;
      const toEdge = normalizeEdge(neighbor.peer_edge) ?? oppositeEdge(edge);
      const key = `${cur.id}:${edge}->${targetId}:${toEdge}`;
      if (!linkSeen.has(key)) {
        linkSeen.add(key);
        links.push({ fromId: cur.id, fromEdge: edge, toId: targetId, toEdge, offset: neighbor.offset ?? 0 });
      }
      if (placed.has(targetId)) continue;

      const pt = peerTopById.get(targetId);
      const dev = devById.get(targetId);
      const disp = rectDims(pt?.display ?? { width: 1920, height: 1080, scale_factor: 1 }, scaleMode);
      const scaledOffset = Math.round((neighbor.offset ?? 0) * (scaleMode === "physical" ? cur.scaleFactor : 1));
      const pos = neighborOffsetPos(cur, edge, disp, scaledOffset, gapPx);
      const fallbackAlias = pt?.peer_alias?.trim();
      const label = dev
        ? deviceDisplayName(dev)
        : fallbackAlias && fallbackAlias !== targetId
          ? fallbackAlias
          : targetId.slice(0, 10);
      const node: SpatialNode = {
        id: targetId,
        label,
        platform: dev?.platform ?? "unknown",
        isLocal: false,
        online: dev?.online ?? Boolean(pt),
        trusted: Boolean(dev && dev.trusted && !dev.blocked),
        hasDraghop: (dev?.caps ?? []).includes("draghop"),
        width: disp.width,
        height: disp.height,
        scaleFactor: disp.scale_factor || 1,
        x: pos.x,
        y: pos.y,
        hop: cur.hop + 1,
        unplaced: false,
      };
      placed.set(targetId, node);
      queue.push(node);
    }
  }

  // Compute bounding box strictly over placed nodes so unplaced dock items never compress canvas scale.
  const placedList = Array.from(placed.values());
  const minX = Math.min(...placedList.map((n) => n.x));
  const minY = Math.min(...placedList.map((n) => n.y));
  const maxX = Math.max(...placedList.map((n) => n.x + n.width));
  const maxY = Math.max(...placedList.map((n) => n.y + n.height));

  let cursorX = minX;
  const dockY = maxY + Math.max(180, Math.round((maxY - minY) * 0.16));
  const extraIds = new Set<string>([
    ...params.devices.filter((d) => d.trusted && !d.blocked).map((d) => d.id),
    ...params.peerTopologies
      .filter((p) => {
        const d = devById.get(p.peer_id);
        return d ? d.trusted && !d.blocked : false;
      })
      .map((p) => p.peer_id),
  ]);
  for (const id of extraIds) {
    if (placed.has(id)) continue;
    const pt = peerTopById.get(id);
    const dev = devById.get(id);
    const disp = rectDims(pt?.display ?? { width: 1440, height: 900, scale_factor: 1 }, scaleMode);
    const fallbackAlias = pt?.peer_alias?.trim();
    const label = dev
      ? deviceDisplayName(dev)
      : fallbackAlias && fallbackAlias !== id
        ? fallbackAlias
        : id.slice(0, 10);
    const node: SpatialNode = {
      id,
      label,
      platform: dev?.platform ?? "unknown",
      isLocal: false,
      online: dev?.online ?? false,
      trusted: Boolean(dev && dev.trusted && !dev.blocked),
      hasDraghop: (dev?.caps ?? []).includes("draghop"),
      width: Math.max(1, disp.width),
      height: Math.max(1, disp.height),
      scaleFactor: disp.scale_factor || 1,
      x: cursorX,
      y: dockY,
      hop: -1,
      unplaced: true,
    };
    placed.set(id, node);
    cursorX += node.width + gapPx;
  }

  const allNodes = Array.from(placed.values());

  return {
    nodes: allNodes,
    links,
    bounds: {
      minX,
      minY,
      maxX,
      maxY,
      width: Math.max(1, maxX - minX),
      height: Math.max(1, maxY - minY),
    },
  };
}

export type StageRect = { left: number; top: number; width: number; height: number };

export type SnapCandidate = {
  targetPeerId: string;
  localEdge: EdgeName;
  peerEdge: EdgeName;
  offset: number;
  anchorId: string;
  visualSideOnAnchor: EdgeName;
  previewRect: StageRect;
};

function snapRectToAnchorSide(
  anchor: StageRect,
  w: number,
  h: number,
  sideOnAnchor: EdgeName,
  gapStagePx: number,
  tangentialStageDelta: number,
): StageRect {
  switch (sideOnAnchor) {
    case "right":
      return {
        left: Math.round(anchor.left + anchor.width + gapStagePx),
        top: Math.round(anchor.top + (anchor.height - h) / 2 + tangentialStageDelta),
        width: w,
        height: h,
      };
    case "left":
      return {
        left: Math.round(anchor.left - w - gapStagePx),
        top: Math.round(anchor.top + (anchor.height - h) / 2 + tangentialStageDelta),
        width: w,
        height: h,
      };
    case "bottom":
      return {
        left: Math.round(anchor.left + (anchor.width - w) / 2 + tangentialStageDelta),
        top: Math.round(anchor.top + anchor.height + gapStagePx),
        width: w,
        height: h,
      };
    case "top":
      return {
        left: Math.round(anchor.left + (anchor.width - w) / 2 + tangentialStageDelta),
        top: Math.round(anchor.top - h - gapStagePx),
        width: w,
        height: h,
      };
  }
}

function finalizeOffset(
  rawPx: number,
  axisEdge: EdgeName,
  rA: StageRect,
  rB: StageRect,
  logicalScale: number,
  centerSnapPx: number,
): number {
  const maxSpan =
    axisEdge === "left" || axisEdge === "right" ? rA.height + rB.height : rA.width + rB.width;
  const maxOff = Math.min(4096, Math.max(1, Math.round((maxSpan / logicalScale) * 0.85)));
  const clamped = Math.max(-maxOff, Math.min(maxOff, Math.round(rawPx)));
  return Math.abs(clamped) <= centerSnapPx ? 0 : clamped;
}

/**
 * Resolve magnetic edge snapping & logical pixel offset while dragging either a peer
 * node around the local display or the local display relative to peer screens.
 */
export function computeCanvasSnap(params: {
  dragged: SpatialNode;
  dx: number;
  dy: number;
  nodes: SpatialNode[];
  rectMap: Map<string, StageRect>;
  stageScale: number;
  scaleMode: ScaleMode;
  gapStagePx?: number;
  centerSnapPx?: number;
}): SnapCandidate | null {
  const { dragged, dx, dy, nodes, rectMap, stageScale, scaleMode } = params;
  const localNode = nodes.find((x) => x.isLocal);
  if (!localNode) return null;
  const rDragged = rectMap.get(dragged.id);
  if (!rDragged) return null;

  const logicalScale = Math.max(
    0.01,
    stageScale * (scaleMode === "physical" ? localNode.scaleFactor || 1 : 1),
  );
  const gap = params.gapStagePx ?? Math.max(8, Math.round(64 * stageScale));
  const centerSnap = params.centerSnapPx ?? 24;

  if (!dragged.isLocal) {
    const rAnchor = rectMap.get(localNode.id);
    if (!rAnchor) return null;
    const pcx = rDragged.left + rDragged.width / 2 + dx;
    const pcy = rDragged.top + rDragged.height / 2 + dy;
    const lcx = rAnchor.left + rAnchor.width / 2;
    const lcy = rAnchor.top + rAnchor.height / 2;
    const halfW = Math.max(1, (rAnchor.width + rDragged.width) / 2);
    const halfH = Math.max(1, (rAnchor.height + rDragged.height) / 2);
    const nx = (pcx - lcx) / halfW;
    const ny = (pcy - lcy) / halfH;
    const localEdge: EdgeName =
      Math.abs(nx) >= Math.abs(ny) ? (nx >= 0 ? "right" : "left") : ny >= 0 ? "bottom" : "top";
    const peerEdge = oppositeEdge(localEdge);
    const rawOffset =
      localEdge === "left" || localEdge === "right"
        ? (pcy - lcy) / logicalScale
        : (pcx - lcx) / logicalScale;
    const offset = finalizeOffset(rawOffset, localEdge, rAnchor, rDragged, logicalScale, centerSnap);
    return {
      targetPeerId: dragged.id,
      localEdge,
      peerEdge,
      offset,
      anchorId: localNode.id,
      visualSideOnAnchor: localEdge,
      previewRect: snapRectToAnchorSide(
        rAnchor,
        rDragged.width,
        rDragged.height,
        localEdge,
        gap,
        offset * logicalScale,
      ),
    };
  }

  const candidates = nodes.filter((x) => !x.isLocal && x.trusted !== false);
  if (candidates.length === 0) return null;

  const lcx = rDragged.left + rDragged.width / 2 + dx;
  const lcy = rDragged.top + rDragged.height / 2 + dy;

  let best: {
    anchor: SpatialNode;
    rAnchor: StageRect;
    halfW: number;
    halfH: number;
    acx: number;
    acy: number;
    score: number;
  } | null = null;

  for (const anchor of candidates) {
    const rAnchor = rectMap.get(anchor.id);
    if (!rAnchor) continue;
    const acx = rAnchor.left + rAnchor.width / 2;
    const acy = rAnchor.top + rAnchor.height / 2;
    const halfW = Math.max(1, (rAnchor.width + rDragged.width) / 2);
    const halfH = Math.max(1, (rAnchor.height + rDragged.height) / 2);
    const gapX = Math.max(0, Math.abs(lcx - acx) - halfW);
    const gapY = Math.max(0, Math.abs(lcy - acy) - halfH);
    const gapDist = Math.hypot(gapX, gapY);
    const normCenterDist = Math.hypot((lcx - acx) / halfW, (lcy - acy) / halfH);
    const score = gapDist + 0.01 * normCenterDist;
    if (!best || score < best.score) {
      best = { anchor, rAnchor, halfW, halfH, acx, acy, score };
    }
  }
  if (!best) return null;

  const nx = (lcx - best.acx) / best.halfW;
  const ny = (lcy - best.acy) / best.halfH;
  const visualSideOnAnchor: EdgeName =
    Math.abs(nx) >= Math.abs(ny) ? (nx >= 0 ? "right" : "left") : ny >= 0 ? "bottom" : "top";
  const peerEdge = visualSideOnAnchor;
  const localEdge = oppositeEdge(visualSideOnAnchor);
  const rawOffset =
    localEdge === "left" || localEdge === "right"
      ? (best.acy - lcy) / logicalScale
      : (best.acx - lcx) / logicalScale;
  const offset = finalizeOffset(
    rawOffset,
    localEdge,
    best.rAnchor,
    rDragged,
    logicalScale,
    centerSnap,
  );

  return {
    targetPeerId: best.anchor.id,
    localEdge,
    peerEdge,
    offset,
    anchorId: best.anchor.id,
    visualSideOnAnchor,
    previewRect: snapRectToAnchorSide(
      best.rAnchor,
      rDragged.width,
      rDragged.height,
      visualSideOnAnchor,
      gap,
      -offset * logicalScale,
    ),
  };
}
