# Tetherly Self-Hosted Blind Relay (`tetherly-relay`)

`tetherly-relay` is a blind TCP rendezvous relay (`TRLY1`) for Tetherly Desktop and Android nodes behind strict NATs or across WAN networks. It does not terminate the Noise session data, but its legacy control lines and shared token are plaintext TCP.

All Control, Screen, Input, and File channels remain end-to-end encrypted with Noise inside the relayed TCP stream; the relay only reads bounded ASCII `TRLY1` control lines (`REGISTER`, `DIAL`, `ACCEPT`, `PING`/`PONG`) and forwards raw ciphertext bytes.

The shared access token is optional for compatibility. When it is unset, relay control commands are unauthenticated. The legacy `TRLY1` client sends this long-lived shared token in plaintext TCP control lines; Noise protects the relayed session data but does not protect the token in transit. The default `45721` listener therefore remains behind a trusted encrypted network or tunnel. An explicit TLS 1.3 listener is available on `45722` when configured with a certificate chain and private key; it protects the same `TRLY1` control and bridge bytes without changing Noise semantics. A configured token is also included in pairing QR codes and links, so treat them as credentials.

**Release boundary (2026-12-14):** `v0.6.14` (`4475976`, the latest verified & deployed release) and current `main` already include the TLS 1.3 listener (`--tls-listen`, `--tls-cert`, `--tls-key`) and Desktop/Android transport wiring (with Wave 2 PR #78 hardening `relay.rs`/`relay_tls.rs`/`verify_relay_tls_staging.sh`). Legacy `v0.6.13` binaries did not include those TLS flags. However, the staging live drill/rollback and physical-device acceptance gates in [`docs/STATUS.md`](../../docs/STATUS.md) remain **OPEN**, so do not expose a new public TLS relay on `45722` or create a release from this document alone; keep production relays restricted behind a trusted encrypted network or tunnel until those gates pass.

## 1. Quick Start (Binary)

For the legacy listener, download `tetherly-relay-<platform>` from `v0.6.14`+ GitHub Releases. The `v0.6.14+` release binaries accept `--tls-listen`, `--tls-cert`, and `--tls-key` (whereas legacy `v0.6.13` binaries did not); to include post-`v0.6.14` PR #73/#78 relay hardening during staging validation, build from a reviewed `main` commit with `cargo build --release --locked -p tetherly-node --bin tetherly-relay`.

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

## 4. Staging 双监听与回滚演练

The systemd procedure below is the canonical staging runbook. Run it on a disposable staging relay or an isolated staging hostname. Do not point a production DNS name at the staging listener, reuse a production private key, or open either relay port to the public Internet during this exercise. Keep the existing production service and its rollback asset untouched until the entire matrix is recorded.

### 4.1 Prepare an auditable staging artifact

Use a `v0.6.14+` release binary or build the relay from a reviewed `main` commit that contains the TLS flags and PR #73/#78 hardening (legacy `v0.6.13` binaries did not contain them). Record the commit and digest before copying the binary to the staging host:

```bash
git rev-parse HEAD
cargo build --release --locked -p tetherly-node --bin tetherly-relay
sha256sum target/release/tetherly-relay
```

On the staging host, keep the binary and TLS material in separate locations. The service account must be able to read the certificate chain and key, while other users must not be able to read the key:

```bash
sudo install -d -o root -g tetherly -m 0750 /etc/tetherly/relay
sudo install -d -o root -g tetherly -m 0750 /var/lib/tetherly-relay/staging
sudo install -o root -g tetherly -m 0640 fullchain.pem /etc/tetherly/relay/fullchain.pem
sudo install -o root -g tetherly -m 0640 privkey.pem /etc/tetherly/relay/privkey.pem
sudo install -o root -g tetherly -m 0755 tetherly-relay /var/lib/tetherly-relay/staging/tetherly-relay
sudo sha256sum /var/lib/tetherly-relay/staging/tetherly-relay
sudo openssl x509 -in /etc/tetherly/relay/fullchain.pem -noout -subject -issuer -dates -ext subjectAltName
```

The certificate SAN must contain the exact DNS name or IP address used by `relay+tls://`; the client performs standard DNS/IP verification. Stock Desktop/Android clients use Mozilla public roots via `default_tls_client_config`; they expose no private-CA configuration. Product acceptance therefore needs a chain trusted by those roots for the staging hostname, even when DNS resolves privately and both ports remain private. An OpenSSL private-CA diagnostic or the custom-root test helper does not change the product trust store. Store the token in `/etc/tetherly/relay.env` with mode `0600` or `0640` and do not paste it into commands, logs, screenshots, or evidence files.

### 4.2 Enable both listeners in a systemd drop-in

Save the current unit and the exact rollback command before changing it:

```bash
sudo systemctl cat tetherly-relay | sudo tee /var/lib/tetherly-relay/staging/unit-before-tls.txt >/dev/null
sudo systemctl show tetherly-relay -p FragmentPath -p ExecStart -p EnvironmentFiles
sudo cp --preserve=mode,ownership,timestamps \
  /etc/systemd/system/tetherly-relay.service \
  /var/lib/tetherly-relay/staging/tetherly-relay.service.before-tls
```

Create a temporary drop-in. Clearing `ExecStart` is required because systemd does not merge `ExecStart` values:

```bash
sudo install -d -m 0755 /etc/systemd/system/tetherly-relay.service.d
sudo tee /etc/systemd/system/tetherly-relay.service.d/staging-tls.conf >/dev/null <<'EOF'
[Service]
ExecStart=
ExecStart=/var/lib/tetherly-relay/staging/tetherly-relay --listen 0.0.0.0:45721 --tls-listen 0.0.0.0:45722 --tls-cert /etc/tetherly/relay/fullchain.pem --tls-key /etc/tetherly/relay/privkey.pem --metrics-listen 127.0.0.1:9090
EOF
sudo systemctl daemon-reload
sudo systemctl restart tetherly-relay
sudo systemctl is-active --quiet tetherly-relay
sudo systemctl show tetherly-relay -p ExecMainPID -p ActiveEnterTimestamp
sudo ss -ltnp | grep -E ':(45721|45722|9090)\b'
```

The expected listener set is legacy `45721`, TLS `45722`, and loopback-only metrics `127.0.0.1:9090`. If the service does not become active, if the certificate/key cannot be read, or if any listener binds a public metrics address, stop and remove the drop-in; do not continue with client testing.

### 4.3 Verify health, TLS, and both client generations

First check the non-secret health and counters:

```bash
curl -fsS http://127.0.0.1:9090/health
set -o pipefail
curl -fsS http://127.0.0.1:9090/metrics | sudo tee /var/lib/tetherly-relay/staging/metrics-after-start.txt >/dev/null
sudo journalctl -u tetherly-relay --since '10 minutes ago' --no-pager
```

Verify the certificate and TLS version from the staging client network. Run this on the staging client, saving the transcript in its writable working directory. Use the exact DNS hostname from the product endpoint; SNI alone does not verify that name:

```bash
set -o pipefail
openssl s_client -connect STAGING_RELAY_HOST:45722 \
  -servername STAGING_RELAY_HOST -verify_hostname STAGING_RELAY_HOST \
  -tls1_3 -verify_return_error </dev/null 2>&1 \
  | tee tls-handshake.txt
```

The transcript must show a TLS 1.3 session and a successful certificate/name verification. OpenSSL uses its own trust store; success here does not prove the product accepted the chain. A private-CA diagnostic can add `-CAfile /path/to/staging-ca.pem`, but cannot satisfy the product acceptance rows. See the [OpenSSL s_client documentation](https://docs.openssl.org/3.0/man1/openssl-s_client/) for verification options. It must not contain a token or a control payload. To automate the non-secret `/health`, `/metrics`, local socket, and OpenSSL TLS 1.3 checks above without reading any tokens or keys, run [`scripts/verify_relay_tls_staging.sh`](../../scripts/verify_relay_tls_staging.sh) (`--mode dual --host STAGING_RELAY_HOST --check-local-sockets --out-dir ./staging-evidence`). Then run the product matrix and record the client build, endpoint, hostname, result, and timestamp:

| Case | Endpoint and network | Required result |
|---|---|---|
| New desktop relay pair | `relay+tls://STAGING_RELAY_HOST:45722`, staging network | register, reconnect, and Control/Screen/Input/File sessions all succeed |
| New Android relay-only pair | same TLS endpoint, no LAN route | scan or fallback pairing, save, reconnect, and all required channels succeed |
| Existing client compatibility | legacy `STAGING_RELAY_HOST:45721` through the trusted tunnel only | register, dial, reconnect, and existing plaintext behavior remain available |
| Wrong certificate or hostname | TLS endpoint with a deliberately non-matching/unknown certificate | connection fails and the client does not retry plaintext |
| Plain client on TLS port | old `host:port` client pointed at `45722` | handshake fails; no `TRLY1` session is established |

Use application logs, the relay counters, and a non-sensitive screenshot or recording index as evidence. Do not treat `relay_tls` local tests, JVM parser tests, or CI as a substitute for the desktop and physical Android rows.

### 4.4 Roll back the TLS listener and prove recovery

Rollback is an explicit configuration change. It must leave the legacy listener usable through the trusted tunnel and must remove the TLS socket after restart:

```bash
sudo rm /etc/systemd/system/tetherly-relay.service.d/staging-tls.conf
sudo systemctl daemon-reload
sudo systemctl restart tetherly-relay
sudo systemctl is-active --quiet tetherly-relay
! sudo ss -ltn | grep -qE ':(45722)\b'
sudo ss -ltnp | grep -E ':(45721|9090)\b'
curl -fsS http://127.0.0.1:9090/health
```

Run the existing-client row again through the trusted tunnel, confirm the TLS client now reports an explicit connection failure, and capture the post-rollback metrics and service `ActiveEnterTimestamp` (you can automate the non-secret rollback health, metrics, loopback-only socket, and closed-TLS-port checks with [`scripts/verify_relay_tls_staging.sh`](../../scripts/verify_relay_tls_staging.sh) `--mode rollback --host STAGING_RELAY_HOST --check-local-sockets --out-dir ./staging-evidence`). Finally, reboot the staging host once and repeat the listener, health, and legacy compatibility checks; a rollback that only works until reboot is a failed gate. Remove the temporary staging binary and certificate copies only after the evidence bundle has been archived according to the host's retention policy.

### 4.5 Release and production stop conditions

Do not create a Release, publish a `relay+tls://` production endpoint, or expose `45722` until the evidence bundle contains the reviewed commit and SHA-256 digest, certificate SAN/expiry, both listener states, metrics and health output, desktop and physical Android results, wrong-certificate/no-downgrade result, legacy trusted-tunnel result, rollback and reboot result, and the exact rollback asset. A missing row, an unexplained connection drop, a token in any captured output, or any plaintext exposure of `45721` is a stop condition. Keep production on the current `v0.6.14` legacy trusted-tunnel boundary (behind a trusted encrypted network or tunnel) while any gate is open.

## 5. Firewall & Client Setup

1. Keep inbound TCP on port `45721` limited to the trusted encrypted network/tunnel. If exposing a relay directly, expose only the TLS listener on `45722` after the client transport migration is deployed. Keep `--metrics-listen` bound to `127.0.0.1:9090` unless scraped inside a private VPC.
2. New clients use an explicit `relay+tls://<relay-host>:45722` endpoint after the Desktop/Android transport wiring is deployed and staging passes. Existing clients continue to use `<relay-host>:45721` through the trusted tunnel; there is no automatic TLS-to-plaintext fallback.
3. Pair or reconnect from Tetherly Android. The pairing QR/link includes the configured relay address and, when set on Desktop, the shared token. Android saves the token with the matching host; rescanning a QR with the same `device_id` updates that saved host.

## 6. Token Rotation & Exposure Response

The relay accepts one configured token at a time; it does not support an overlap period for old and new tokens. Coordinate rotation as a maintenance change because clients using the old token cannot register or reconnect after the server switches.

1. Generate a new high-entropy token and update `TETHERLY_RELAY_TOKEN` (or `--token`) in the relay service configuration.
2. Restart the relay service so it loads the new token. Active relay tunnels will close during the restart.
3. Update the token in every connected Tetherly Desktop node under `Settings -> Network -> Self-hosted Blind Relay`. The node persists the configuration and retries registration with the new token.
4. Rotate the pairing PIN on each Desktop node and issue a fresh QR/link. On Android, scan the new QR to replace the saved host credentials and reconnect; matching `device_id` updates the existing entry rather than creating a duplicate.

If a QR or link may have leaked, rotate the relay token even if its PIN has expired or been revoked: PIN revocation does not invalidate the shared relay token. Do not put the token in logs, screenshots, tickets, or chat messages.
