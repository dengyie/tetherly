# Tetherly Self-Hosted Blind Relay (`tetherly-relay`)

`tetherly-relay` is a zero-knowledge, blind TCP rendezvous relay (`TRLY1`) for Tetherly Desktop and Android nodes behind strict NATs or across WAN networks.

All Control, Screen, Input, and File channels remain end-to-end encrypted with Noise inside the relayed TCP stream; the relay only reads bounded ASCII `TRLY1` control lines (`REGISTER`, `DIAL`, `ACCEPT`, `PING`/`PONG`) and forwards raw ciphertext bytes.

## 1. Quick Start (Binary)

Download `tetherly-relay-<platform>` from GitHub Releases (or build with `cargo build --release --locked -p tetherly-node --bin tetherly-relay`):

```bash
export TETHERLY_RELAY_TOKEN="replace-with-a-strong-random-token"
tetherly-relay \
  --listen 0.0.0.0:45721 \
  --metrics-listen 127.0.0.1:9090
```

CLI options:
- `--listen <addr>` (default `0.0.0.0:45721`): TCP rendezvous/data port.
- `--token <secret>` (or `TETHERLY_RELAY_TOKEN` env): optional shared access token.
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

1. Allow inbound TCP on port `45721` (`ufw allow 45721/tcp`). Keep `--metrics-listen` bound to `127.0.0.1:9090` unless scraped inside a private VPC.
2. On Tetherly Desktop (`Settings -> Network -> Self-hosted Blind Relay`), enter `<relay-host>:45721` and your optional token, then enable it.
3. Pair or reconnect from Tetherly Android; the pairing QR code embeds your configured relay address automatically.
