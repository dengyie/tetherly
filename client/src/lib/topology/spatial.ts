// Pure 2D spatial layout solver for multi-monitor & multi-hop topology (v0.4.6).
// Places the local monitor at origin (0, 0) and runs BFS across both local neighbor
// edges and peer-advertised neighbor edges (`PeerTopologyDto.neighbors`) so 3+ node
// chains (`mac-local <-> home-win <-> laptop-win`) render in accurate proportional 2D space.
import type { Device, DisplayRect, PeerTopologyDto, Topology, TopologyEdgeNeighbor } from "../api/gen/api";

export type EdgeName = "left" | "right" | "top" | "bottom";

export type SpatialNode = {
  id: string;
  label: string;
  platform: string;
  isLocal: boolean;
  online: boolean;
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
      const pos = neighborOffsetPos(cur, edge, disp, neighbor.offset ?? 0, gapPx);
      const node: SpatialNode = {
        id: targetId,
        label: pt?.peer_alias ?? dev?.alias ?? dev?.name ?? targetId.slice(0, 10),
        platform: dev?.platform ?? "unknown",
        isLocal: false,
        online: dev?.online ?? Boolean(pt),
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

  // Compute current bounding box of placed nodes, then park any remaining known peers neatly below.
  const placedList = Array.from(placed.values());
  let minX = Math.min(...placedList.map((n) => n.x));
  let minY = Math.min(...placedList.map((n) => n.y));
  let maxX = Math.max(...placedList.map((n) => n.x + n.width));
  let maxY = Math.max(...placedList.map((n) => n.y + n.height));

  let cursorX = minX;
  const dockY = maxY + Math.max(180, Math.round((maxY - minY) * 0.16));
  const extraIds = new Set<string>([
    ...params.devices.filter((d) => !d.blocked).map((d) => d.id),
    ...params.peerTopologies.map((p) => p.peer_id),
  ]);
  for (const id of extraIds) {
    if (placed.has(id)) continue;
    const pt = peerTopById.get(id);
    const dev = devById.get(id);
    const disp = rectDims(pt?.display ?? { width: 1440, height: 900, scale_factor: 1 }, scaleMode);
    const node: SpatialNode = {
      id,
      label: pt?.peer_alias ?? dev?.alias ?? dev?.name ?? id.slice(0, 10),
      platform: dev?.platform ?? "unknown",
      isLocal: false,
      online: dev?.online ?? false,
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
  minX = Math.min(...allNodes.map((n) => n.x));
  minY = Math.min(...allNodes.map((n) => n.y));
  maxX = Math.max(...allNodes.map((n) => n.x + n.width));
  maxY = Math.max(...allNodes.map((n) => n.y + n.height));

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
