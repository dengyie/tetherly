import { describe, expect, it } from "vitest";
import { computeCanvasSnap, computeSpatialLayout, type StageRect } from "./spatial";
import type { CrossingConfig, Device, PeerTopologyDto, Topology } from "../api/gen/api";

const cfg: CrossingConfig = {
  resistance_px: 40,
  delay_ms: 150,
  corner_lock_size_px: 20,
  wrap_around: false,
  redundancy_band_px: 6,
  slow_dwell_ms: 200,
  fast_push_delta_px: 30,
  entry_return_grace_ms: 300,
  remote_speed_percent: 100,
};

const dev = (id: string, name: string, caps: string[] = []): Device => ({
  id,
  name,
  alias: null,
  platform: "windows",
  device_type: "desktop",
  online: true,
  trusted: true,
  blocked: false,
  path: "lan",
  addr: null,
  rtt_ms: 2,
  last_seen_ms: 1,
  caps,
  features: [],
  tags: [],
  group: null,
});

describe("computeSpatialLayout", () => {
  it("positions a 3-node multi-hop chain (mac-local top of home-win, laptop-win right of home-win)", () => {
    const localTopology: Topology = {
      display: { width: 1920, height: 1080, scale_factor: 1 },
      neighbor_edges: ["top", "right"],
      neighbors: [
        { peer_id: "mac", peer_edge: "bottom", offset: -40 },
        { peer_id: "lap", peer_edge: "left", offset: 0 },
      ],
      config: cfg,
      peer_count: 2,
    };

    const peerTopologies: PeerTopologyDto[] = [
      {
        peer_id: "mac",
        peer_alias: "mac-local",
        display: { width: 1470, height: 956, scale_factor: 2 },
        config: cfg,
        timestamp_ms: 1,
        neighbors_count: 1,
        neighbor_edges: ["bottom"],
        neighbors: [{ peer_id: "home", peer_edge: "top", offset: 40 }],
      },
      {
        peer_id: "lap",
        peer_alias: "laptop-win",
        display: { width: 2560, height: 1600, scale_factor: 1.5 },
        config: cfg,
        timestamp_ms: 1,
        neighbors_count: 1,
        neighbor_edges: ["left"],
        neighbors: [{ peer_id: "home", peer_edge: "right", offset: 0 }],
      },
    ];

    const res = computeSpatialLayout({
      localId: "home",
      localName: "home-win",
      localPlatform: "windows",
      localCaps: ["draghop"],
      topology: localTopology,
      peerTopologies,
      devices: [dev("mac", "mac-local"), dev("lap", "laptop-win", ["draghop"])],
      gapPx: 50,
    });

    const home = res.nodes.find((n) => n.id === "home")!;
    const mac = res.nodes.find((n) => n.id === "mac")!;
    const lap = res.nodes.find((n) => n.id === "lap")!;

    expect(home.x).toBe(0);
    expect(home.y).toBe(0);
    expect(home.hasDraghop).toBe(true);
    expect(mac.y).toBe(-956 - 50);
    expect(lap.x).toBe(1920 + 50);
    expect(lap.hop).toBe(1);
    expect(res.links.length).toBeGreaterThanOrEqual(2);
  });

  it("discovers 2-hop neighbors through PeerTopologyDto and ignores cycles", () => {
    const localTopology: Topology = {
      display: { width: 1470, height: 956, scale_factor: 2 },
      neighbor_edges: ["bottom"],
      neighbors: [{ peer_id: "home", peer_edge: "top", offset: 0 }],
      config: cfg,
      peer_count: 2,
    };

    const peerTopologies: PeerTopologyDto[] = [
      {
        peer_id: "home",
        peer_alias: "home-win",
        display: { width: 1920, height: 1080, scale_factor: 1 },
        config: cfg,
        timestamp_ms: 1,
        neighbors_count: 2,
        neighbor_edges: ["top", "right"],
        neighbors: [
          { peer_id: "mac", peer_edge: "bottom", offset: 0 },
          { peer_id: "lap", peer_edge: "left", offset: 0 },
        ],
      },
      {
        peer_id: "lap",
        peer_alias: "laptop-win",
        display: { width: 2560, height: 1600, scale_factor: 1.5 },
        config: cfg,
        timestamp_ms: 1,
        neighbors_count: 1,
        neighbor_edges: ["left"],
        neighbors: [{ peer_id: "home", peer_edge: "right", offset: 0 }],
      },
    ];

    const res = computeSpatialLayout({
      localId: "mac",
      localName: "mac-local",
      localPlatform: "macos",
      topology: localTopology,
      peerTopologies,
      devices: [dev("home", "home-win", ["draghop"]), dev("lap", "laptop-win")],
      gapPx: 40,
    });

    const lap = res.nodes.find((n) => n.id === "lap")!;
    expect(lap.hop).toBe(2);
    expect(lap.unplaced).toBe(false);
    expect(lap.x).toBeGreaterThan(1000);
  });

  it("scales dimensions by scale_factor when scaleMode is physical", () => {
    const localTopology: Topology = {
      display: { width: 1470, height: 956, scale_factor: 2 },
      neighbor_edges: [],
      neighbors: [],
      config: cfg,
      peer_count: 0,
    };
    const res = computeSpatialLayout({
      localId: "mac",
      localName: "mac-local",
      localPlatform: "macos",
      topology: localTopology,
      peerTopologies: [],
      devices: [],
      scaleMode: "physical",
    });
    expect(res.nodes[0].width).toBe(2940);
    expect(res.nodes[0].height).toBe(1912);
  });

  it("prefers local device alias over remote hostname and ignores placeholder tdev_* aliases", () => {
    const res = computeSpatialLayout({
      localId: "mac",
      localName: "mac-local",
      localPlatform: "macos",
      topology: {
        display: { width: 1470, height: 956, scale_factor: 1 },
        neighbor_edges: ["top"],
        neighbors: [{ peer_id: "tdev_win1", peer_edge: "bottom", offset: 0 }],
        config: cfg,
        peer_count: 1,
      },
      peerTopologies: [
        {
          peer_id: "tdev_win1",
          peer_alias: "DESKTOP-VST7EIE",
          display: { width: 1920, height: 1080, scale_factor: 1 },
          config: cfg,
          timestamp_ms: 1,
          neighbors_count: 0,
          neighbor_edges: [],
          neighbors: [],
        },
      ],
      devices: [
        dev("tdev_win1", "DESKTOP-VST7EIE", []),
        { ...dev("tdev_win1", "DESKTOP-VST7EIE", []), alias: "家用台式机" },
      ],
    });
    expect(res.nodes.find((n) => n.id === "tdev_win1")?.label).toBe("家用台式机");

    const placeholderOnly = computeSpatialLayout({
      localId: "mac",
      localName: "mac-local",
      localPlatform: "macos",
      topology: {
        display: { width: 1470, height: 956, scale_factor: 1 },
        neighbor_edges: ["top"],
        neighbors: [{ peer_id: "tdev_win1", peer_edge: "bottom", offset: 0 }],
        config: cfg,
        peer_count: 1,
      },
      peerTopologies: [
        {
          peer_id: "tdev_win1",
          peer_alias: "tdev_win1",
          display: { width: 1920, height: 1080, scale_factor: 1 },
          config: cfg,
          timestamp_ms: 1,
          neighbors_count: 0,
          neighbor_edges: [],
          neighbors: [],
        },
      ],
      devices: [{ ...dev("tdev_win1", "DESKTOP-VST7EIE", []), alias: "tdev_win1" }],
    });
    expect(placeholderOnly.nodes.find((n) => n.id === "tdev_win1")?.label).toBe("DESKTOP-VST7EIE");
  });

  it("normalizes wide-aspect peer drag so horizontal offset above Mac stays top, supports center magnetic snap, and drags local node with inverted offset", () => {
    const mac = {
      id: "mac",
      label: "mac-local",
      platform: "macos",
      isLocal: true,
      online: true,
      hasDraghop: false,
      width: 1470,
      height: 956,
      scaleFactor: 1,
      x: 0,
      y: 0,
      hop: 0,
      unplaced: false,
    };
    const win = {
      id: "win",
      label: "家用台式机",
      platform: "windows",
      isLocal: false,
      online: true,
      hasDraghop: false,
      width: 1920,
      height: 1080,
      scaleFactor: 1,
      x: 1534,
      y: -62,
      hop: 1,
      unplaced: false,
    };
    const lap = {
      id: "lap",
      label: "笔记本",
      platform: "windows",
      isLocal: false,
      online: true,
      hasDraghop: false,
      width: 2560,
      height: 1600,
      scaleFactor: 1.5,
      x: 3600,
      y: -300,
      hop: 2,
      unplaced: false,
    };
    // 1:10 scale stage rects (stageScale = 0.1)
    const rectMap = new Map<string, StageRect>([
      ["mac", { left: 100, top: 200, width: 147, height: 96 }],
      ["win", { left: 253, top: 194, width: 192, height: 108 }],
      ["lap", { left: 460, top: 170, width: 256, height: 160 }],
    ]);

    // Case A: Move wide 1920x1080 Win above Mac AND shifted +12px in stage coords (= +120px logical -> nx=120/169.5=0.71, ny=-110/102=-1.08 => top, NOT right!).
    // Center of mac is (173.5, 248); center of win initially is (349, 248). Move win center to (173.5 + 12, 248 - 110) => dx = -163.5, dy = -110.
    const snapPeerTop = computeCanvasSnap({
      dragged: win,
      dx: -163.5,
      dy: -110,
      nodes: [mac, win, lap],
      rectMap,
      stageScale: 0.1,
      scaleMode: "logical",
    })!;
    expect(snapPeerTop.localEdge).toBe("top");
    expect(snapPeerTop.peerEdge).toBe("bottom");
    expect(snapPeerTop.offset).toBe(120);

    // Within +-24px snaps magnetically to 0.
    const snapCenter = computeCanvasSnap({
      dragged: win,
      dx: -174,
      dy: -110,
      nodes: [mac, win, lap],
      rectMap,
      stageScale: 0.1,
      scaleMode: "logical",
    })!;
    expect(snapCenter.localEdge).toBe("top");
    expect(snapCenter.offset).toBe(0);

    // Case B: Dragging local (`mac`) directly near `win` below win (center at win.x + 12, win.y + 110):
    // mac center starts at (173.5, 248); move to (349 + 12, 248 + 110) => dx = +187.5, dy = +110.
    // Because mac sits +12 stage px (+120 logical px) RIGHT of win, win sits -120 logical px relative to mac!
    const snapLocalUnderWin = computeCanvasSnap({
      dragged: mac,
      dx: 187.5,
      dy: 110,
      nodes: [mac, win, lap],
      rectMap,
      stageScale: 0.1,
      scaleMode: "logical",
    })!;
    expect(snapLocalUnderWin.anchorId).toBe("win");
    expect(snapLocalUnderWin.visualSideOnAnchor).toBe("bottom");
    expect(snapLocalUnderWin.localEdge).toBe("top");
    expect(snapLocalUnderWin.peerEdge).toBe("bottom");
    expect(snapLocalUnderWin.offset).toBe(-120);

    // Case C: Dragging local (`mac`) far right next to 2-hop `lap` picks `lap` as anchor!
    const snapLocalRightOfLap = computeCanvasSnap({
      dragged: mac,
      dx: 620,
      dy: 0,
      nodes: [mac, win, lap],
      rectMap,
      stageScale: 0.1,
      scaleMode: "logical",
    })!;
    expect(snapLocalRightOfLap.anchorId).toBe("lap");
    expect(snapLocalRightOfLap.visualSideOnAnchor).toBe("right");
    expect(snapLocalRightOfLap.localEdge).toBe("left");
    expect(snapLocalRightOfLap.peerEdge).toBe("right");

    // Case D: Dragging local (`mac`) onto an unplaced trusted peer (`cucloud-win`) snaps cleanly!
    const cucloud = {
      id: "cucloud-win",
      label: "联通云Win",
      platform: "windows",
      isLocal: false,
      trusted: true,
      online: true,
      hasDraghop: false,
      width: 1920,
      height: 1080,
      scaleFactor: 1,
      x: 5000,
      y: 0,
      hop: 0,
      unplaced: true,
    };
    const rectMapWithUnplaced = new Map<string, StageRect>(rectMap);
    rectMapWithUnplaced.set("cucloud-win", { left: 500, top: 200, width: 192, height: 108 });
    const snapUnplaced = computeCanvasSnap({
      dragged: mac,
      dx: 130,
      dy: 6,
      nodes: [mac, cucloud],
      rectMap: rectMapWithUnplaced,
      stageScale: 0.1,
      scaleMode: "logical",
    });
    expect(snapUnplaced).not.toBeNull();
    expect(snapUnplaced!.anchorId).toBe("cucloud-win");
    expect(snapUnplaced!.visualSideOnAnchor).toBe("left");
    expect(snapUnplaced!.localEdge).toBe("right");
  });

  it("filters untrusted/blocked peers and scales neighbor offsets in physical mode", () => {
    const res = computeSpatialLayout({
      localId: "mac",
      localName: "mac-local",
      localPlatform: "macos",
      scaleMode: "physical",
      topology: {
        display: { width: 1470, height: 956, scale_factor: 2 },
        neighbor_edges: ["right"],
        neighbors: [{ peer_id: "win", peer_edge: "left", offset: 100 }],
        config: cfg,
        peer_count: 1,
      },
      peerTopologies: [
        {
          peer_id: "win",
          peer_alias: "WIN",
          display: { width: 1920, height: 1080, scale_factor: 1 },
          config: cfg,
          timestamp_ms: 1,
          neighbors_count: 0,
          neighbor_edges: [],
          neighbors: [],
        },
      ],
      devices: [
        dev("win", "WIN"),
        { ...dev("untrusted", "UNTRUSTED"), trusted: false },
        { ...dev("blocked", "BLOCKED"), blocked: true },
      ],
    });
    expect(res.nodes.some((n) => n.id === "untrusted")).toBe(false);
    expect(res.nodes.some((n) => n.id === "blocked")).toBe(false);
    const localNode = res.nodes.find((n) => n.isLocal);
    const winNode = res.nodes.find((n) => n.id === "win");
    expect(localNode).toBeTruthy();
    expect(winNode).toBeTruthy();
    // Centered Y offset between 956*2 (1912) local and 1080*1 peer is (1912-1080)/2 = 416,
    // plus neighbor.offset (100) * local scaleFactor (2) = 200 => 616.
    expect(winNode!.y).toBe(616);
  });
});
