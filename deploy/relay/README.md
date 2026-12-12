# Tetherly Self-Hosted Blind Relay (`tetherly-relay`)

`tetherly-relay` is a blind TCP rendezvous relay (`TRLY1`) for Tetherly Desktop and Android nodes behind strict NATs or across WAN networks. It does not terminate the Noise session data, but its legacy control lines and shared token are plaintext TCP.

All Control, Screen, Input, and File channels remain end-to-end encrypted with Noise inside the relayed TCP stream; the relay only reads bounded ASCII `TRLY1` control lines (`REGISTER`, `DIAL`, `ACCEPT`, `PING`/`PONG`) and forwards raw ciphertext bytes.

The shared access token is optional for compatibility. When it is unset, relay control commands are unauthenticated. The legacy `TRLY1` client sends this long-lived shared token in plaintext TCP control lines; Noise protects the relayed session data but does not protect the token in transit. The default `45721` listener therefore remains behind a trusted encrypted network or tunnel. An explicit TLS 1.3 listener is available on `45722` when configured with a certificate chain and private key; it protects the same `TRLY1` control and bridge bytes without changing Noise semantics. A configured token is also included in pairing QR codes and links, so treat them as credentials.

**Release boundary (2026-12-12):** the latest public release is still `v0.6.13`; it does not contain the TLS listener flags or the current Desktop/Android transport wiring. The TLS examples below require a source build from the current `main` (HEAD `67f4325`, with TLS feature baseline `49330a3`) or a later release that explicitly includes it. The relay API and channel transport wiring are implemented and locally regression-tested, but staging rollback and physical-device acceptance are still open; the four-channel Noise IK path has local regression coverage, so do not expose a new public TLS relay or create a release from this document alone.

## 1. Quick Start (Binary)

For the legacy listener, download `tetherly-relay-<platform>` from the current GitHub Release. For the TLS listener, build from `main` at or after the TLS feature baseline `49330a3` (the current main HEAD is `67f4325`) with `cargo build --release --locked -p tetherly-node --bin tetherly-relay`; the current `v0.6.13` binaries do not accept `--tls-listen`, `--tls-cert`, or `--tls-key`.

```bash
export TETHERLY_RELAY_TOKEN="replace-with-a-strong-random-token"
tetherly-relay \
  --listen 0.0.0.0:45721 \
  --tls-listen 0.0.0.0:45722 \
  --tls-cert /etc/tetherly/relay/fullchain.pem \
  --tls-key /etc/tetherly/relay/privkey.pem \
  --metrics-listen 127.0.0.1:9090
```

CLI options:
- `--listen <addr>` (default `0.0.0.0:45721`): TCP rendezvous/data port.
- `--tls-listen <addr>` (default `0.0.0.0:45722` when TLS files are set): explicit TLS 1.3 rendezvous/data port. It must differ from `--listen`.
- `--tls-cert <path>` and `--tls-key <path>`: PEM certificate chain and private key. They must be supplied together; startup fails on empty, malformed, or mismatched files. Keep the key readable only by the relay service account.
- `--token <secret>` (or `TETHERLY_RELAY_TOKEN` env): optional shared access token; configure a high-entropy value for any deployment, but remember that it does not provide transport confidentiality or make a public plaintext listener safe.
- `--max-pending <n>` (default `32`): max pending rendezvous requests per host.
- `--max-connections <n>` (default `4096`): max concurrent TCP sockets.
- `--max-hosts <n>` (default `1024`): max simultaneously registered host devices.
- `--idle-tunnel-secs <secs>` (default `300`, `0` disables): closes silent dead tunnels.
- `--metrics-listen <addr>` (optional, disabled unless set): HTTP endpoint serving `GET /health` and Prometheus `GET /metrics`.

## 2. Docker & Docker Compose

From the repository root:

```bash
TETHERLY_RELAY_TOKEN="replace-with-a-strong-random-token" \
  docker compose -f deploy/relay/docker-compose.yml up -d --build
```

The checked-in Compose file is a legacy/plaintext baseline: it publishes `45721` and the local metrics port, and it does not mount certificates or publish `45722`. It is therefore suitable only for a trusted encrypted network or tunnel. Enabling TLS in Compose requires an explicit read-only certificate/key mount, `--tls-listen 0.0.0.0:45722`, `--tls-cert`, `--tls-key`, and a published `45722` port; perform that change only after the client migration and staging rollback gates in [`docs/STATUS.md`](../../docs/STATUS.md) pass.

Verify health & metrics locally:

```bash
curl -fsS http://127.0.0.1:9090/health
curl -fsS http://127.0.0.1:9090/metrics
```

## 3. systemd Service (Linux)

```bash
sudo useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin tetherly || true
sudo install -m 0755 tetherly-relay-linux-x86_64 /usr/local/bin/tetherly-relay
sudo mkdir -p /etc/tetherly
printf 'TETHERLY_RELAY_TOKEN=replace-with-a-strong-random-token\n' | sudo tee /etc/tetherly/relay.env >/dev/null
sudo chmod 0600 /etc/tetherly/relay.env
sudo chown root:tetherly /etc/tetherly/relay.env
sudo chmod 0640 /etc/tetherly/relay.env

sudo install -m 0644 deploy/relay/tetherly-relay.service /etc/systemd/system/tetherly-relay.service
sudo systemctl daemon-reload
sudo systemctl enable --now tetherly-relay
sudo systemctl status tetherly-relay
```

The checked-in `tetherly-relay.service` intentionally starts only the legacy `45721` listener and local metrics. It does not install certificates or enable `45722`; keep `45721` private. A TLS rollout needs a separate service override that supplies the certificate paths and `--tls-listen`, followed by staging and rollback verification before opening the TLS port.

## 4. Firewall & Client Setup

1. Keep inbound TCP on port `45721` limited to the trusted encrypted network/tunnel. If exposing a relay directly, expose only the TLS listener on `45722` after the client transport migration is deployed. Keep `--metrics-listen` bound to `127.0.0.1:9090` unless scraped inside a private VPC.
2. New clients use an explicit `relay+tls://<relay-host>:45722` endpoint after the Desktop/Android transport wiring is deployed and staging passes. Existing clients continue to use `<relay-host>:45721` through the trusted tunnel; there is no automatic TLS-to-plaintext fallback.
3. Pair or reconnect from Tetherly Android. The pairing QR/link includes the configured relay address and, when set on Desktop, the shared token. Android saves the token with the matching host; rescanning a QR with the same `device_id` updates that saved host.

## 5. Token Rotation & Exposure Response

The relay accepts one configured token at a time; it does not support an overlap period for old and new tokens. Coordinate rotation as a maintenance change because clients using the old token cannot register or reconnect after the server switches.

1. Generate a new high-entropy token and update `TETHERLY_RELAY_TOKEN` (or `--token`) in the relay service configuration.
2. Restart the relay service so it loads the new token. Active relay tunnels will close during the restart.
3. Update the token in every connected Tetherly Desktop node under `Settings -> Network -> Self-hosted Blind Relay`. The node persists the configuration and retries registration with the new token.
4. Rotate the pairing PIN on each Desktop node and issue a fresh QR/link. On Android, scan the new QR to replace the saved host credentials and reconnect; matching `device_id` updates the existing entry rather than creating a duplicate.

If a QR or link may have leaked, rotate the relay token even if its PIN has expired or been revoked: PIN revocation does not invalidate the shared relay token. Do not put the token in logs, screenshots, tickets, or chat messages.
