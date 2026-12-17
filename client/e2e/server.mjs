// Static server for Playwright e2e: serves client/dist at /next/ and answers
// the /api/v1 endpoints the SPA asks for with deterministic fixture JSON (no
// SSE loopback needed — the mock daemon pushes events via /api/v1/events as
// an infinite SSE stream that replays a scripted list then idles).
import http from "node:http";
import { readFileSync, existsSync } from "node:fs";
import { join, extname } from "node:path";
import { fileURLToPath } from "node:url";

const DIST = fileURLToPath(new URL("../dist", import.meta.url));
const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
};

const layout = {
  display: { width: 1920, height: 1080, scale_factor: 1 },
  display_auto: true,
  edges: [
    { edge: "left", peer: null },
    { edge: "right", peer: "d1" },
    { edge: "top", peer: null },
    { edge: "bottom", peer: null },
  ],
  config: {
    resistance_px: 40,
    delay_ms: 150,
    corner_lock_size_px: 20,
    wrap_around: false,
    redundancy_band_px: 6,
    slow_dwell_ms: 200,
    fast_push_delta_px: 30,
    entry_return_grace_ms: 300,
    remote_speed_percent: 100,
  },
  policy: { enabled: true, allow_inbound_control: true, auto_link_paired_peers: false },
};

const settings = {
  general: { name: "e2e-mac", advertise: true, reconnect: true, loopback_only: false, overlay_enabled: false, tray_owner: "client" },
  transfer: { auto_accept: false },
};
const transfers = {
  active_count: 1,
  terminal_count: 1,
  transfers: [
    { transfer_id: "t1", peer: "d1", direction: "inbound", filename: "report.pdf", total: 1000, transferred: 620, speed_bps: 120000, phase: "transferring", error: null, started_ms: 0, updated_ms: 0 },
    { transfer_id: "t2", peer: "d1", direction: "outbound", filename: "photo.jpg", total: 2048, transferred: 2048, speed_bps: 0, phase: "completed", error: null, started_ms: 0, updated_ms: 0 },
  ],
  stats: { bytes_sent: 2048, bytes_received: 620, completed_count: 1, failed_count: 0 },
};
const inbox = { count: 1, total_bytes: 2048, files: [{ name: "photo.jpg", size: 2048, modified_at_secs: 1700000000, is_safe: true }] };

const snapshot = {
  system: {
    device_id: "self",
    name: "e2e-mac",
    platform: "macos",
    version: "0.2.58",
    api: 1,
    pid: 1,
    uptime_secs: 90,
    ports: { control: 45717, file: 45718, input: 45719, screen: 45720, ui: 4173 },
    peers: { live: 1, trusted: 1 },
    caps: [],
    features: [],
  },
  devices: [
    {
      id: "d1",
      name: "E2E-WIN",
      alias: null,
      platform: "windows",
      device_type: "desktop",
      online: true,
      trusted: true,
      blocked: false,
      path: "lan",
      addr: "192.168.1.9:45717",
      rtt_ms: 3,
      last_seen_ms: 1,
      caps: [],
      features: [],
      tags: [],
    },
  ],
  pairing: { pin_active: false, pin_expires_in_secs: 0 },
  input: { seat: "local", channel_open: false, peer: null, role: null, cursor_here: true },
};

let activity = createActivity();
let pendingOffers = createOffers();

function createOffers() {
  return [
    {
      transfer_id: "o1",
      filename: "invoice.pdf",
      total_bytes: 4096,
      resume_from: 0,
      source: "d1",
      peer: "d1",
      peer_alias: "E2E-WIN",
      size: 4096,
      sha256: "abc",
      timestamp_ms: Date.now() - 3000,
      offered_ms: Date.now() - 3000,
    },
  ];
}

function createActivity() {
  return {
    candidates: [
      {
        id: "c1",
        source: "d1",
        app_id: "com.bank",
        app_name: "Bank",
        uid: "42",
        title: "Your login code",
        has_otp: true,
        created_ms: Date.now() - 5000,
        expires_ms: Date.now() + 60000,
        actions: ["open"],
      },
    ],
    replies: [],
    messages: [
      {
        id: "m1",
        peer: "d1",
        direction: "inbound",
        text: "hello from e2e",
        timestamp_ms: Date.now() - 1000,
        read: false,
      },
    ],
    handoffs: [
      {
        id: "h1",
        sender_id: "d1",
        sender_alias: "E2E-WIN",
        url: "https://example.test/page",
        title: "a page",
        status: "pending",
        received_ms: Date.now() - 2000,
        opened_ms: null,
      },
    ],
  };
}

function readJsonBody(req) {
  return new Promise((resolve) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      try {
        const raw = Buffer.concat(chunks).toString("utf8").trim();
        resolve(raw ? JSON.parse(raw) : {});
      } catch {
        resolve({});
      }
    });
  });
}

let seq = 1;

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");
  const p = url.pathname;

  if (p === "/__e2e/reset" && req.method === "POST") {
    activity = createActivity();
    pendingOffers = createOffers();
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true }));
    return;
  }

  if (p === "/api/v1/events") {
    res.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
      connection: "keep-alive",
    });
    // Scripted stream, mirroring the real daemon (§220): the subscribe burst
    // is the Snapshot ONLY — layout/settings/transfers/inbox/activity are
    // served by the GET routes below and pushed as `*.changed` only on
    // change. Frames use the real EventEnvelope wire shape
    // {"seq","type","data"} (§4.3), where `data` is the serde-tagged event
    // minus `type`, so the payload sits under its wrapper key
    // (`{snapshot: …}`, `{activity: …}` …), exactly as the daemon emits it.
    const frames = [{ type: "snapshot", data: { snapshot } }];
    for (const f of frames) {
      res.write(`id: ${seq}\nevent: ${f.type}\ndata: ${JSON.stringify({ seq, type: f.type, data: f.data })}\n\n`);
      seq += 1;
    }
    const keep = setInterval(() => res.write(": ping\n\n"), 5000);
    req.on("close", () => clearInterval(keep));
    return;
  }

  const sections = { layout, settings, transfers, inbox, activity };
  const sec = p.match(/^\/api\/v1\/(layout|settings|transfers|inbox|activity)$/);
  if (sec && req.method === "GET") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify(sections[sec[1]]));
    return;
  }

  if (p === "/api/v1/health") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true, api: 1, version: "0.2.58" }));
    return;
  }
  if (p === "/api/v1/topology/peers") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        count: 1,
        peers: [
          {
            peer_id: "d1",
            peer_alias: "E2E-WIN",
            display: { width: 1920, height: 1080, scale_factor: 1 },
            config: layout.config,
            timestamp_ms: 1,
            neighbors_count: 1,
            neighbors: [{ peer_id: "self", peer_edge: "right", offset: 0 }],
            neighbor_edges: ["left"],
          },
        ],
      }),
    );
    return;
  }
  if (p === "/api/v1/pairing/pin/rotate" && req.method === "POST") {
    res.writeHead(201, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        pin: "84920193",
        expires_in_secs: 180,
        pair_uri: "tetherly://pair?addrs=192.168.1.9&port=45717&pin=84920193&name=e2e-mac",
        addrs: ["192.168.1.9"],
        port: 45717,
      }),
    );
    return;
  }
  if (p === "/api/v1/pairing/pin" && req.method === "GET") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        pin: "84920193",
        expires_in_secs: 175,
        pair_uri: "tetherly://pair?addrs=192.168.1.9&port=45717&pin=84920193&name=e2e-mac",
        addrs: ["192.168.1.9"],
        port: 45717,
      }),
    );
    return;
  }
  if (p === "/api/v1/pairing/pin" && req.method === "DELETE") {
    res.writeHead(204);
    res.end();
    return;
  }
  if (p === "/api/v1/notify/copies" && req.method === "POST") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true }));
    return;
  }
  if (p === "/api/v1/notify/open" && req.method === "POST") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ url: "https://example.test/open" }));
    return;
  }
  if ((p === "/api/v1/replies" || p === "/api/v1/notify/insertions") && req.method === "POST") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true }));
    return;
  }
  if (p === "/api/v1/replies/take" && req.method === "POST") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ id: "r1", uid: "u1", app_id: "chat", text: "e2e reply" }));
    return;
  }
  if (p === "/api/v1/screen/privacy") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ enabled: req.method === "PATCH", lock_input: false, blanking_method: "blackout", last_change_us: 1 }));
    return;
  }
  if (p === "/api/v1/display/virtual") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ active: false, policy: { enabled: true, allow_hosting: true, allow_remote_extend: true, max_resolution_width: 3840, max_resolution_height: 2160, max_fps: 60, idle_timeout_secs: 300, allowed_groups: [], allowed_tags: [], allowed_types: [] }, timestamp_ms: 1 }));
    return;
  }
  if (p === "/api/v1/offers" && req.method === "GET") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ count: pendingOffers.length, auto_accept_trusted: false, offers: pendingOffers }));
    return;
  }
  if ((p === "/api/v1/offers/accept" || p === "/api/v1/offers/reject") && req.method === "POST") {
    const body = await readJsonBody(req);
    const accepted = p.endsWith("/accept");
    const targetId = body?.id;
    const matched = body?.all ? pendingOffers : pendingOffers.filter((o) => o.transfer_id === targetId);
    pendingOffers = body?.all ? [] : pendingOffers.filter((o) => o.transfer_id !== targetId);
    res.writeHead(200, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        accepted,
        accepted_count: accepted ? matched.length : 0,
        rejected_count: accepted ? 0 : matched.length,
        total_evaluated: matched.length,
        decisions: matched.map((o) => ({
          accepted,
          action: accepted ? "accept" : "reject",
          transfer_id: o.transfer_id,
          peer: o.peer,
          filename: o.filename,
          total_bytes: o.total_bytes,
          resume_from: 0,
          timestamp_ms: Date.now(),
        })),
      }),
    );
    return;
  }
  if (p === "/api/v1/handoff/inbox" && req.method === "GET") {
    const statusFilter = url.searchParams.get("status");
    const entries = activity.handoffs
      .filter((h) => !statusFilter || h.status === statusFilter)
      .map((h) => ({
        id: h.id,
        from_peer: h.sender_id,
        from_alias: h.sender_alias,
        url: h.url,
        title: h.title,
        status: h.status,
        received_at_ms: h.received_ms,
      }));
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ count: entries.length, entries }));
    return;
  }
  if ((p === "/api/v1/handoff/inbox/open" || p === "/api/v1/handoff/inbox/dismiss") && req.method === "POST") {
    const body = await readJsonBody(req);
    const nextStatus = p.endsWith("/open") ? "opened" : "dismissed";
    activity.handoffs = activity.handoffs.map((h) =>
      h.id === body?.id ? { ...h, status: nextStatus, opened_ms: nextStatus === "opened" ? Date.now() : h.opened_ms } : h,
    );
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true, id: body?.id ?? "", status: nextStatus }));
    return;
  }
  if (p === "/api/v1/action/local" || p === "/api/v1/action/history") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ count: 0, actions: [], results: [] }));
    return;
  }
  if (p.startsWith("/api/")) {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({}));
    return;
  }

  // SPA: served at / like the daemon (M4), with /next/ kept as an alias for
  // the historical e2e entry. Anything that is not a built file falls back
  // to the entry document.
  let rel = p.startsWith("/next/") ? p.slice("/next/".length) : p.replace(/^\//, "");
  if (p === "/next" || p === "/next/" || rel === "") rel = "index.html";
  const file = join(DIST, rel);
  if (existsSync(file)) {
    res.writeHead(200, { "content-type": MIME[extname(file)] || "application/octet-stream" });
    res.end(readFileSync(file));
  } else {
    res.writeHead(200, { "content-type": MIME[".html"] });
    res.end(readFileSync(join(DIST, "index.html")));
  }
});

const E2E_PORT = Number(process.env.E2E_PORT || 4173);
server.listen(E2E_PORT, "127.0.0.1", () => console.log(`e2e server on ${E2E_PORT}`));
