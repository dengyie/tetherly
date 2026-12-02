import { describe, expect, it } from "vitest";
import { computeSpatialLayout } from "./spatial";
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
});
