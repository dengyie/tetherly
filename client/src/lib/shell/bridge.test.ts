import { afterEach, describe, expect, it, vi } from "vitest";
import {
  buildPairDialTarget,
  normalizeDialRequest,
  pairUriContainsRelayToken,
  parsePairDialTargets,
  parsePairingUri,
} from "../pairing";
import {
  getLinkState,
  getNativeFullscreen,
  listenFileDrops,
  listenNativeFullscreen,
  parseNavTarget,
  pickSendFiles,
  takePendingNav,
  unstageSendFiles,
} from "./bridge";
import type { TauriBridge } from "../transport/tauri";

describe("shell bridge helpers (nav + native fullscreen)", () => {
  afterEach(() => {
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = undefined;
    vi.restoreAllMocks();
  });

  it("takePendingNav returns null outside Tauri or on non-string/empty/error replies, and trims strings", async () => {
    expect(await takePendingNav()).toBeNull();

    let reply: unknown = {};
    let shouldThrow = false;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          expect(cmd).toBe("take_pending_nav");
          if (shouldThrow) throw new Error("ipc failed");
          return reply as T;
        },
      },
      event: { listen: async () => () => {} },
    };

    expect(await takePendingNav()).toBeNull();

    reply = "   ";
    expect(await takePendingNav()).toBeNull();

    reply = "  tetherly://pair?pin=1234  ";
    expect(await takePendingNav()).toBe("tetherly://pair?pin=1234");

    reply = { route: "remote", peer: "peer-1" };
    expect(await takePendingNav()).toBe("remote?peer=peer-1");

    shouldThrow = true;
    expect(await takePendingNav()).toBeNull();
  });

  it("getNativeFullscreen returns strict boolean in Tauri and false otherwise", async () => {
    expect(await getNativeFullscreen()).toBe(false);

    let reply: unknown = {};
    let shouldThrow = false;
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          expect(cmd).toBe("get_fullscreen");
          if (shouldThrow) throw new Error("window missing");
          return reply as T;
        },
      },
      event: { listen: async () => () => {} },
    };

    // Unhandled mock object `{}` must NOT be coerced to true!
    expect(await getNativeFullscreen()).toBe(false);

    reply = true;
    expect(await getNativeFullscreen()).toBe(true);

    reply = false;
    expect(await getNativeFullscreen()).toBe(false);

    shouldThrow = true;
    expect(await getNativeFullscreen()).toBe(false);
  });

  it("listenNativeFullscreen subscribes to tetherly://fullscreen, handles boolean & object payloads, and unlistens", async () => {
    const noop = await listenNativeFullscreen(() => {});
    noop();

    const listeners = new Map<string, Set<(e: { payload: unknown }) => void>>();
    const unlistenSpy = vi.fn();
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: { invoke: async <T,>() => ({}) as T },
      event: {
        listen(event, handler) {
          let set = listeners.get(event);
          if (!set) listeners.set(event, (set = new Set()));
          set.add(handler);
          return Promise.resolve(() => {
            unlistenSpy();
            set!.delete(handler);
          });
        },
      },
    };

    const seen: boolean[] = [];
    const unsub = await listenNativeFullscreen((fs) => seen.push(fs));
    for (const h of listeners.get("tetherly://fullscreen") ?? []) {
      h({ payload: true });
      h({ payload: { fullscreen: false } });
      h({ payload: "invalid" });
      h({ payload: {} });
    }
    expect(seen).toEqual([true, false]);

    unsub();
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
    for (const h of listeners.get("tetherly://fullscreen") ?? []) {
      h({ payload: true });
    }
    expect(seen).toEqual([true, false]);
  });

  it("parseNavTarget normalizes tetherly:// deep links, tray routes, and JSON payloads", () => {
    expect(parseNavTarget(null)).toBeNull();
    expect(parseNavTarget("  ")).toBeNull();
    expect(parseNavTarget("tetherly://pair?addrs=1.2.3.4&pin=1234")).toEqual({
      route: "pair",
      addrs: "1.2.3.4",
      pin: "1234",
    });
    expect(
      parseNavTarget("tetherly://pair?addrs=192.168.1.10,10.0.0.9&port=45718&pin=12345678&name=Studio"),
    ).toEqual({
      route: "pair",
      addrs: "192.168.1.10,10.0.0.9",
      port: "45718",
      pin: "12345678",
      name: "Studio",
    });
    expect(
      parseNavTarget({ route: "pair?addrs=10.0.0.3&port=45717&pin=87654321&name=Lab" }),
    ).toEqual({
      route: "pair",
      addrs: "10.0.0.3",
      port: "45717",
      pin: "87654321",
      name: "Lab",
    });
    expect(parseNavTarget("tetherly://dial")).toEqual({ route: "pair-dial" });
    expect(parseNavTarget("tetherly://remote?peer=d1")).toEqual({ route: "remote", peer: "d1" });
    expect(parseNavTarget("tetherly://remote/d2")).toEqual({ route: "remote", peer: "d2" });
    expect(parseNavTarget("tetherly://navigate?route=remote&peer=d3")).toEqual({ route: "remote", peer: "d3" });
    expect(parseNavTarget("tetherly://navigate?route=pair&addrs=10.1.1.2&pin=5555")).toEqual({
      route: "pair",
      addrs: "10.1.1.2",
      pin: "5555",
    });
    expect(parseNavTarget("remote:d4")).toEqual({ route: "remote", peer: "d4" });
    expect(parseNavTarget("remote?peer=d5")).toEqual({ route: "remote", peer: "d5" });
    expect(parseNavTarget('{"route":"pair-dial"}')).toEqual({ route: "pair-dial" });
    expect(parseNavTarget("devices")).toEqual({ route: "devices" });

    expect(buildPairDialTarget("192.168.1.10,10.0.0.2", "45718")).toBe("192.168.1.10:45718");
    expect(buildPairDialTarget("192.168.1.10:45999", "45718")).toBe("192.168.1.10:45999");
    expect(buildPairDialTarget("fe80::1", "45717")).toBe("[fe80::1]:45717");
    expect(buildPairDialTarget("", "45717")).toBe("");
    expect(
      parsePairDialTargets(
        "192.168.1.10, [fe80::1], 10.0.0.2, 192.168.1.10",
        "45718",
        "tdev_01JABCDEF0123456789",
      ),
    ).toEqual([
      "192.168.1.10:45718",
      "[fe80::1]:45718",
      "10.0.0.2:45718",
      "tdev_01JABCDEF0123456789",
    ]);
    expect(buildPairDialTarget("", "45717", "tdev_relay_only")).toBe("tdev_relay_only");
    expect(parseNavTarget("tetherly://open")).toEqual({ route: "overview" });
    expect(parseNavTarget("tetherly://open?route=devices")).toEqual({ route: "devices" });
    expect(
      parseNavTarget(
        "tetherly://pair?addrs=1.2.3.4&relay=relay%2Btls%3A%2F%2Frelay.example.com%3A45718&device_id=tdev_abc123&pin=9999",
      ),
    ).toEqual({
      route: "pair",
      addrs: "1.2.3.4",
      relay: "relay+tls://relay.example.com:45718",
      device_id: "tdev_abc123",
      pin: "9999",
    });
    expect(pairUriContainsRelayToken("tetherly://pair?pin=12345678&relay_token=secret123")).toBe(true);
    expect(pairUriContainsRelayToken("tetherly://pair?pin=12345678&relay_token=")).toBe(false);
    expect(pairUriContainsRelayToken("tetherly://pair?pin=12345678&relay_token=%20")).toBe(false);
    expect(pairUriContainsRelayToken("tetherly://pair?pin=12345678")).toBe(false);
  });

  it("threads DPR-normalized drop coordinates via listenFileDrops and invokes pickSendFiles / getLinkState", async () => {
    const prevDpr = window.devicePixelRatio;
    Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true });
    let dragHandler: ((e: { payload: { type: string; paths?: string[]; position?: { x: number; y: number } } }) => void) | null = null;
    (globalThis as { __TAURI__?: unknown }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string) => {
          if (cmd === "pick_send_files") return ["C:\\picked\\a.txt", "  "] as T;
          if (cmd === "link_state") return "resyncing" as T;
          return {} as T;
        },
      },
      event: { listen: async () => () => {} },
      webview: {
        getCurrentWebview: () => ({
          onDragDropEvent(handler: (e: { payload: { type: string; paths?: string[]; position?: { x: number; y: number } } }) => void) {
            dragHandler = handler;
            return Promise.resolve(() => {
              dragHandler = null;
            });
          },
        }),
      },
    };
    try {
      expect(await pickSendFiles()).toEqual(["C:\\picked\\a.txt"]);
      expect(await getLinkState()).toBe("resyncing");

      const hovers: Array<{ over: boolean; pos: { x: number; y: number } | null }> = [];
      const drops: Array<{ paths: string[]; pos: { x: number; y: number } | null }> = [];
      const unlisten = listenFileDrops(
        (paths, pos) => drops.push({ paths, pos }),
        (over, pos) => hovers.push({ over, pos }),
      );
      await vi.waitFor(() => expect(dragHandler).not.toBeNull());
      dragHandler!({ payload: { type: "over", position: { x: 300, y: 400 } } });
      dragHandler!({ payload: { type: "drop", paths: ["C:\\temp\\doc.pdf"], position: { x: 300, y: 400 } } });
      expect(hovers).toEqual([
        { over: true, pos: { x: 150, y: 200 } },
        { over: false, pos: { x: 150, y: 200 } },
      ]);
      expect(drops).toEqual([{ paths: ["C:\\temp\\doc.pdf"], pos: { x: 150, y: 200 } }]);
      unlisten();
    } finally {
      Object.defineProperty(window, "devicePixelRatio", { value: prevDpr, configurable: true });
    }
  });

  it("parses pasted tetherly://pair?... URIs in parsePairingUri & normalizeDialRequest and invokes unstage_send_files", async () => {
    expect(
      parsePairingUri(
        "tetherly://pair?addrs=192.168.1.10,10.0.0.5&port=45718&pin=1234%205678&name=Studio&device_id=dev-1&relay=relay%2Btls%3A%2F%2Fr.example%3A45721",
      ),
    ).toEqual({
      targets: ["192.168.1.10:45718", "10.0.0.5:45718", "dev-1"],
      primaryTarget: "192.168.1.10:45718",
      addrs: "192.168.1.10,10.0.0.5",
      port: "45718",
      pin: "12345678",
      name: "Studio",
      device_id: "dev-1",
      relay: "relay+tls://r.example:45721",
    });

    expect(
      normalizeDialRequest(
        "tetherly://pair?addrs=192.168.1.10,10.0.0.5&port=45718&pin=12345678&device_id=dev-1",
        "",
      ),
    ).toEqual({
      addr: "192.168.1.10:45718",
      peer: null,
      pin: "12345678",
    });

    // Explicit manual PIN overrides the URI's embedded PIN.
    expect(
      normalizeDialRequest("tetherly://pair?addrs=fe80::1&port=45717&pin=11112222", "9999 8888"),
    ).toEqual({
      addr: "[fe80::1]:45717",
      peer: null,
      pin: "99998888",
    });

    // Relay-only URI with device_id and no addrs dials by peer ID.
    expect(normalizeDialRequest("tetherly://pair?device_id=tdev_relay_1&pin=87654321", "")).toEqual({
      addr: null,
      peer: "tdev_relay_1",
      pin: "87654321",
    });

    const invoked: Array<[string, Record<string, unknown> | undefined]> = [];
    (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ = {
      core: {
        invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
          invoked.push([cmd, args]);
          return 2 as T;
        },
      },
      event: { listen: async () => () => {} },
    };
    await unstageSendFiles(["rel_1", "rel_2"]);
    await unstageSendFiles([]);
    expect(invoked).toEqual([["unstage_send_files", { stagedRels: ["rel_1", "rel_2"] }]]);
  });
});
