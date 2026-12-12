# Tetherly Self-Hosted Blind Relay (`tetherly-relay`)

`tetherly-relay` is a blind TCP rendezvous relay (`TRLY1`) for Tetherly Desktop and Android nodes behind strict NATs or across WAN networks. It does not terminate the Noise session data, but its control lines and shared token are currently plaintext TCP.

All Control, Screen, Input, and File channels remain end-to-end encrypted with Noise inside the relayed TCP stream; the relay only reads bounded ASCII `TRLY1` control lines (`REGISTER`, `DIAL`, `ACCEPT`, `PING`/`PONG`) and forwards raw ciphertext bytes.

The shared access token is optional for compatibility. When it is unset, relay control commands are unauthenticated. The legacy `TRLY1` client sends this long-lived shared token in plaintext TCP control lines; Noise protects the relayed session data but does not protect the token in transit. The default `45721` listener therefore remains behind a trusted encrypted network or tunnel. An explicit TLS 1.3 listener is available on `45722` when configured with a certificate chain and private key; it protects the same `TRLY1` control and bridge bytes without changing Noise semantics. A configured token is also included in pairing QR codes and links, so treat them as credentials.

## 1. Quick Start (Binary)

Download `tetherly-relay-<platform>` from GitHub Releases (or build with `cargo build --release --locked -p tetherly-node --bin tetherly-relay`):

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

## 4. Firewall & Client Setup

1. Keep inbound TCP on port `45721` limited to the trusted encrypted network/tunnel. If exposing a relay directly, expose only the TLS listener on `45722` after the client transport migration is deployed. Keep `--metrics-listen` bound to `127.0.0.1:9090` unless scraped inside a private VPC.
2. New clients will use an explicit `relay+tls://<relay-host>:45722` endpoint after the Desktop/Android API migration lands. Existing clients continue to use `<relay-host>:45721` through the trusted tunnel; there is no automatic TLS-to-plaintext fallback.
3. Pair or reconnect from Tetherly Android. The pairing QR/link includes the configured relay address and, when set on Desktop, the shared token. Android saves the token with the matching host; rescanning a QR with the same `device_id` updates that saved host.

## 5. Token Rotation & Exposure Response

The relay accepts one configured token at a time; it does not support an overlap period for old and new tokens. Coordinate rotation as a maintenance change because clients using the old token cannot register or reconnect after the server switches.

1. Generate a new high-entropy token and update `TETHERLY_RELAY_TOKEN` (or `--token`) in the relay service configuration.
2. Restart the relay service so it loads the new token. Active relay tunnels will close during the restart.
3. Update the token in every connected Tetherly Desktop node under `Settings -> Network -> Self-hosted Blind Relay`. The node persists the configuration and retries registration with the new token.
4. Rotate the pairing PIN on each Desktop node and issue a fresh QR/link. On Android, scan the new QR to replace the saved host credentials and reconnect; matching `device_id` updates the existing entry rather than creating a duplicate.

If a QR or link may have leaked, rotate the relay token even if its PIN has expired or been revoked: PIN revocation does not invalidate the shared relay token. Do not put the token in logs, screenshots, tickets, or chat messages.
