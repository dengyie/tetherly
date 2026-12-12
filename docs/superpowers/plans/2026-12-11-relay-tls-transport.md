# Relay TLS Transport Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Current baseline:** `main` is at PR #69's documentation closeout merge `f41383d` (PR #68 baseline `bd0df71`, PR #67 product baseline `f78e74f`); PR #66's Android Pro input-release merge is `22ac151`; PR #65's four-channel TLS Noise regression merge is `371d993`; the PR #63 relay TLS wiring merge is `2110bba` and the TLS feature baseline is PR #61 merge `49330a3`. Task 1 session I/O abstraction was merged by PR #52; endpoint parser by PR #53; TLS client primitive by PR #58 (`fab71ff`); and TLS server listener/shared bridge, strict PEM loader, and relay CLI configuration by PR #61. The current working slice routes public `relay_register` / `relay_dial` / `relay_accept` through endpoint-selected `RelayStream`, preserves TLS endpoints through Desktop/Android pairing and storage, and accepts the stream across Control, Screen, Input, and File dispatch boundaries. The relay API implementation path's TLS register→dial→accept binary regression, relay unit/TLS fixtures, and Node/Android checks pass; PR #65 adds local Noise IK handshake and ping/pong coverage for all four channels. PR #61, PR #63, PR #64, PR #65, PR #66, and PR #67 checks passed across Ubuntu, macOS, Windows, Android, iOS, frontend, deny, and GitGuardian coverage; post-merge main CI `48943552244`, `48948794787`, `48960439034`, `48961764410`, `48968240898`, and `48973280784` are recorded. No Release or production deployment has been made for this transport slice. Staging, rollback, and physical acceptance remain open.

**Goal:** Add an explicit, certificate-verified TLS 1.3 transport for self-hosted relay while preserving old plaintext `TRLY1` clients on the trusted-network listener.

**Architecture:** Keep the `TRLY1` control grammar and Noise session semantics unchanged. Introduce a stream boundary that preserves the optimized owned TCP split for direct connections, supports TLS streams for relay connections, and shares the same parser, admission limits, timeouts, and bridge code on both relay listeners. Parse `relay+tls://` explicitly and validate DNS/IP server names against the configured public trust roots; a TLS error must end the attempt without retrying plaintext.

**Tech Stack:** Rust workspace, Tokio 1, `tokio-rustls` with Rustls 0.23 / TLS 1.3, Mozilla `webpki-roots`, `rustls-pki-types::pem::PemObject` for server certificate loading, and `rcgen` only for local test fixtures.

## Global Constraints

- Preserve old `host:port` relay configuration as plaintext `TRLY1` on the existing listener.
- Use `relay+tls://host:port` to opt into TLS; reject malformed TLS URIs and never downgrade after a TLS error.
- Keep `TRLY1` wire fields, Noise identity checks, token comparison, admission limits, timeouts, and metrics semantics unchanged.
- Use TLS 1.3 only and validate the server certificate chain plus DNS or IP subject name.
- Keep the TLS listener separate from the legacy listener; use port `45722` as the documented default and allow operators to configure another bind address.
- Do not log tokens, private key material, certificates' PEM bodies, or control payloads.
- Keep the default deployment on the legacy listener until operators explicitly configure TLS certificates and new clients.
- Do not issue a release or label public relay deployment supported until the full CI and staged deployment gates pass.

## File Map

- `crates/tetherly-net/src/codec.rs`: make the session's buffered reader work with any asynchronous read half while retaining cancellation-safe partial-frame state. Generic halves must perform one immediate `poll_read` with a no-op waker; returning `WouldBlock` is allowed only when that poll is pending.
- `crates/tetherly-net/src/session.rs`: accept generic session streams and preserve direct `TcpStream::into_split` behavior.
- `crates/tetherly-net/src/relay.rs`: parse explicit relay transport addresses, connect with verified TLS, use shared generic control parsing and bridging, and expose the shared-listener TLS server entry point.
- `crates/tetherly-net/src/lib.rs` and `crates/tetherly-net/Cargo.toml`: export the stream type and add only the TLS dependencies needed by production and tests.
- `crates/tetherly-node/src/bin/tetherly_relay.rs`: configure the optional TLS listener and load certificate/key files without changing legacy defaults.
- `crates/tetherly-node/src/runtime/relay.rs`, `runtime/session.rs`, `runtime/screen_stream.rs`, `runtime/input/client_pump.rs`, and `runtime/files.rs`: accept relay streams for the same control, screen, input, and file handling paths.
- `crates/tetherly-android/src/client.rs`, `mirror_host.rs`, `rd_viewer.rs`, `store.rs`, `qr.rs`, and `jni.rs`: carry the explicit TLS URI through saved-host, reconnect, and subchannel flows.
- `crates/tetherly-node/src/uihttp/v1/devices_mesh.rs` and the desktop relay settings component/API types: preserve a configured TLS URI in status and pairing links and validate it through the shared Rust parser.
- `crates/tetherly-net/tests/relay_tls.rs` and test-only certificate helpers: cover certificate validation, no-downgrade behavior, shared relay semantics, and all relay channels.
- `deploy/relay/README.md`, `deploy/relay/docker-compose.yml`, `deploy/relay/tetherly-relay.service`, `docs/STATUS.md`, `docs/DEVELOPMENT.md`, and ADR-141: document TLS configuration, migration, rollback, and evidence.

## Task 1: Generalize session I/O without changing the direct TCP path — **merged in PR #52 (`9a805c4`)**

**Interfaces:** `accept_session` and `dial_session` accept `S: SessionIo`; `SessionIo::into_session_parts` returns a boxed `SessionRead` and boxed asynchronous writer. Direct `TcpStream` uses `into_split`; the `RelayStream` TLS variant added in Task 2 uses Tokio's asynchronous split. `ActiveSession` remains non-generic.

- [x] Add codec tests for partial tagged headers, partial bodies, and two coalesced frames delivered through a generic `tokio::io::DuplexStream` reader.
- [x] Run `cargo test -p tetherly-net --locked codec::tests`; the original concrete `OwnedReadHalf` boundary could not accept the generic duplex reader, establishing the pre-change boundary.
- [x] Add an internal `SessionRead: AsyncRead + Send + Unpin` trait with `try_read_nonblocking(&mut [u8])`; `OwnedReadHalf` uses Tokio `try_read`, while generic halves perform one immediate `poll_read` with `futures_task::noop_waker_ref()` and return `WouldBlock` only when pending.
- [x] Generalize `BufferedTcpReader` to hold `Box<dyn SessionRead>`; its read-ahead buffer preserves surplus bytes for synchronous `TaggedReader` draining.
- [x] Preserve `TaggedReader`'s partial header/body state across cancelled `recv_inner` futures; added separate header and body cancellation regressions without changing wire framing or `MAX_OUTER`.
- [x] Add the `SessionIo` trait and its `TcpStream` implementation; direct TCP still uses `TcpStream::into_split`, while `RelayStream` TLS uses Tokio's split and retains the immediate-poll behavior above.
- [x] Make handshake helpers consume boxed halves and keep `ActiveSession` fields concrete and non-generic.
- [x] Run `cargo test -p tetherly-net --locked` and `cargo test --workspace --locked`; direct pairing, rekey, backpressure, cancellation, phase5 and Android tests remained green.

## Task 2: Add explicit relay transport address and verified TLS client

**Current interfaces:** `RelayEndpoint::parse(&str) -> Result<RelayEndpoint, NetError>` returns either `Plain { address }` for legacy input or `Tls { address, server_name }` for `relay+tls://...`. `RelayStream` implements `AsyncRead + AsyncWrite + Unpin + Send`, wraps either `TcpStream` or `TlsStream<TcpStream>`, and implements `SessionIo`; `connect_relay_tls`, `relay_dial`, `relay_register`, and `relay_accept` all select this transport explicitly. Direct TCP retains low-latency socket configuration; TLS streams never call TCP-only socket methods. Desktop/Android channel boundaries consume the same stream type. PR #65 covers the four channel-level Noise paths locally; physical device evidence remains a separate gate.

- [x] Add address parser tests for legacy DNS, IPv4, bracketed IPv6, explicit ports, omitted default ports, malformed authorities, whitespace, and unknown schemes. `RelayEndpoint::parse` keeps legacy `host[:port]` plaintext selection explicit and accepts TLS only through `relay+tls://`.
- [x] Add a local TLS fixture with generated certificates and an explicit test trust store; valid DNS, unknown CA, expired certificate, and DNS mismatch are covered by `crates/tetherly-net/tests/relay_tls.rs`.
- [x] Add an IP SAN fixture and assert IP configuration succeeds only when the certificate carries the exact IP SAN.
- [x] Add a regression test with a plaintext listener at a TLS URI; assert the handshake fails and the client sends no plaintext `TRLY1` bytes after that failure.
- [x] Add Rustls `0.23.46` / `tokio-rustls 0.26.4` production dependencies, `webpki-roots 0.26.11` for public roots, and test-only `rcgen 0.13.2`; keep dependency features limited to ring crypto and Tokio runtime support.
- [x] Implement TLS 1.3 client config using the public root store and Rustls's standard DNS/IP verification; no custom verifier or certificate-skip option exists.
- [x] Keep legacy address parsing and plain `TcpStream::connect` unchanged; the parser selects TLS only for the exact `relay+tls://` scheme and rejects other explicit schemes. `connect_relay_tls` consumes only the explicit TLS endpoint and never downgrades.
- [x] Run `cargo test -p tetherly-net --locked relay::tests` and `cargo test -p tetherly-net --locked --test relay_tls`; 13 relay unit tests and 7 TLS integration tests pass.

## Task 3: Add the second TLS listener to the relay server — **merged in PR #61 (`49330a3`); release/deployment pending**

**Interfaces:** add `run_relay_server_with_tls(plain_listener, Option<(tls_listener, Arc<ServerConfig>)>, cfg, shutdown, stats)`; both listeners share one relay state, one host/device map, one pending-rendezvous table, the same connection semaphore, and the same metrics.

- [x] Add server configuration tests that reject TLS-only flags without both a certificate chain and private key. Address collision is rejected by `run_relay_server_with_tls` before serving; CLI binding is still kept explicit.
- [x] Add an in-process test that registers a host over TLS, dials it over TLS, accepts the rendezvous over TLS, and exchanges binary payloads in both directions.
- [x] Add a mixed-version test where a TLS host and plaintext legacy dialer share the same rendezvous/state, and assert plaintext bytes bridge to the TLS acceptor.
- [x] Extract one generic `handle_client` / bridge path over asynchronous streams; existing line-size bounds, handshake timeout, connection semaphore, pending limits, idle timeout, shutdown cleanup, and counters remain on the shared path.
- [x] Load PEM certificate chains and exactly one supported private key from configured files with `rustls-pki-types::pem::PemObject`; fail startup on empty, malformed, mismatched, multiple, or unsupported keys. The previously tried `rustls-pemfile` dependency was removed after `cargo deny` reported it unmaintained.
- [x] Add optional `--tls-listen`, `--tls-cert`, and `--tls-key` relay CLI flags; when certificate and key paths are configured without `--tls-listen`, bind TLS on `0.0.0.0:45722`. With no certificate/key paths, do not start a TLS listener.
- [x] Run `cargo test -p tetherly-net --locked --test relay_tls`, `cargo test -p tetherly-net --locked relay::tests`, and `cargo test -p tetherly-node --locked --bin tetherly-relay`.
- [x] Run `cargo deny check advisories licenses bans sources`; no advisory, license, ban, or source error remains after removing `rustls-pemfile`.

## Task 4: Carry TLS relay endpoints through Desktop and Android — **transport wiring complete; acceptance pending**

- [x] Add parser tests proving `relay+tls://relay.test:45722` survives pairing URI encoding/decoding and is persisted by Android `SavedHost` across JSON round trips and legacy-host migration.
- [x] Add a desktop pairing/configuration regression proving the configured endpoint is validated by `RelayEndpoint::parse` and copied into pairing URI without stripping the scheme; token status remains boolean-only.
- [x] Preserve direct socket tuning while keeping TLS relay streams generic: direct TCP retains low-latency configuration, while TLS streams do not call TCP-only socket methods.
- [x] Update Desktop relay registration/incoming dispatch and Android control, remote desktop, mirror, input, and file relay paths to accept `RelayStream` through the existing `SessionIo`/`AsyncRead`/`AsyncWrite` boundaries.
- [x] Keep reconnect and subchannel dialing on the same explicit endpoint; certificate failure remains a connection error with no plaintext retry.
- [x] Run targeted Android parser/store tests, the relay API implementation path's TLS register→dial→accept bridge regression, relay TLS fixtures, Node/Android checks, and Node relay tests.
- [x] Run local four-channel Noise IK integration for Control/Screen/Input/File; physical desktop/Android relay-only acceptance remains manual-required.

## Task 5: Prove compatibility and deployment rollback — **open**

- [x] Extend relay integration coverage to Control, File, Input, and Screen channels over TLS and assert binary Noise payload bytes pass unchanged through the blind relay. The API implementation path's TLS register→dial→accept bridge and all four channel-level Noise paths are covered in `crates/tetherly-net/tests/relay_tls.rs`; physical device evidence remains open.
- [x] Add a TLS server test that rejects legacy plaintext on the TLS listener and retain the TLS client test that rejects the plaintext listener with a certificate/handshake error and never retries.
- [x] Run the local merge gate before rebasing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, frontend `pnpm check && pnpm test`, shell syntax checks, `git diff --check`, and `cargo deny check advisories licenses bans sources` all pass in this worktree on 2026-12-12. Re-run the required subset after rebasing onto the latest `main`; CI remains the cross-platform gate. A prior local workspace run had one intermittent `instance_lock` failure under full parallel load; the complete rerun passed.
- [ ] Run Android and iOS CI builds to prove the TLS dependency graph compiles for both mobile targets; emulator success does not replace physical camera/pairing acceptance.
- [x] Add a staging procedure that enables both listeners, verifies new clients on TLS, verifies an old client on plaintext over the trusted tunnel, disables the TLS listener for rollback, and confirms existing plaintext behavior remains available. The canonical systemd procedure, certificate permissions, health/metrics checks, wrong-certificate/no-downgrade row, reboot recovery, evidence bundle, and release stop conditions are in [`deploy/relay/README.md`](../../../deploy/relay/README.md).
- [x] Update `deploy/relay/README.md` with certificate/key permissions, firewall exposure, port `45722`, TLS URI examples, and explicit old-listener tunnel restrictions. Compose and the checked-in systemd unit remain the legacy-only baseline until this staging gate is complete.
- [ ] Keep production rollout and release blocked until at least one real desktop relay pair and one physical Android relay-only pair have been exercised; record devices, TLS hostname, certificate result, app versions, logs/screenshots, and rollback outcome.

## Stop Conditions

- Stop if the TLS crate graph breaks any supported mobile target, requires disabling certificate validation, or adds a custom TLS verifier.
- Stop if the current session rekey/cancellation/backpressure guarantees cannot be retained by the stream abstraction without changing Noise semantics.
- Stop if old plaintext clients cease to work on the existing trusted-network listener.
- Stop if certificate errors trigger a plaintext attempt, or if token/control data appears in logs, metrics, or errors.
- Do not create a release or expose the TLS listener publicly until all code, CI, staging, desktop, and physical Android gates pass.
