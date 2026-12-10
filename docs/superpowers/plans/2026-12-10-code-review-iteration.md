# Tetherly Code Review Iteration Implementation Plan

> **For agentic workers:** This plan is executed inline in the current isolated worktree. Each task must complete its own failing evidence, minimal fix, and fresh verification before the next task starts.

**Goal:** Close the high-signal reliability, privacy, and release reproducibility gaps first identified on v0.6.4, then rebase and verify them against main commit `27bd59d` (workspace v0.6.6) while preserving existing behavior and project scope.

**Architecture:** Keep validation at the boundary where untrusted bytes, network waits, request execution, or user-visible reports enter the system. Reuse existing error and timeout abstractions, add only narrow constants/helpers, and keep the existing API paths and token tiers intact. Defer large-module splitting until behavior fixes are verified, then split only along existing ownership boundaries if a low-risk seam is clear.

**Tech Stack:** Rust workspace (`tetherly-core`, `tetherly-node`), TypeScript/Svelte client with Vitest, GitHub Actions YAML, Cargo and pnpm.

## Global Constraints

- Implement in the isolated `codex/docs-status-baseline` worktree. The user authorized a local merge to `main`; do not push or release.
- Use UTF-8 without BOM and `apply_patch` for manual edits.
- For each defect: add deterministic failing evidence first, run it red, implement the smallest root-cause fix, then rerun the same test and required regression checks.
- Preserve existing API routes, response shapes, token-tier semantics, and platform behavior unless a test proves the current contract unsafe.
- Do not add a new dependency when existing standard-library or repository helpers can express the boundary.

### Task 1: Bound TREC record allocations

**Files:**
- Modify: `crates/tetherly-core/src/screen/recording.rs`
- Test: `crates/tetherly-core/src/screen/tests_pipelines.rs`

**Interfaces:** `ScreenRecordingReader::next_record` and `extract_frame_with_pts` keep their current signatures and error types.

- [x] Write tests for a record length above the supported maximum, a length larger than remaining bytes, and a valid record at the limit.
- [x] Run the focused core recording test and confirm the oversized declaration fails before the guard exists.
- [x] Reuse `SCREEN_PAYLOAD_MAX`; sequential reads grow the payload buffer only from bytes actually read, while seek scans validate remaining file length from one end-position snapshot.
- [x] Run both new boundary tests and `cargo test -p tetherly-core screen::` (101 tests passed).
- [x] Add a seekable-reader regression for a container truncated below the header after `ScreenRecordingReader::new`; reproduce the old `(0, 0)` false success, then reject it explicitly in both seek-based paths and rerun the focused TREC tests.

### Task 2: Add a deadline to ordinary client HTTP requests

**Files:**
- Modify: `client/src/lib/transport/http.ts`
- Test: `client/src/lib/transport/http.test.ts`

**Interfaces:** Preserve `request` return values, 204 handling, JSON parsing, and the existing binary-frame signal path; ordinary `request` currently has no caller-provided signal parameter.

- [x] Add fake-timer tests proving an ordinary request aborts at the default deadline and 204 completion clears the timer.
- [x] Run the focused Vitest file and confirm the deadline test fails on the unbounded implementation.
- [x] Add a 30-second internal deadline, normalize deadline cancellation to `ApiError(408, "timeout", ...)`, and always clear the timer.
- [x] Run the focused transport tests (13 passed); run the full client unit suite in final verification.

### Task 3: Enforce a total UI handler budget

**Files:**
- Modify: `crates/tetherly-node/src/uihttp.rs`
- Modify: `crates/tetherly-api/src/common.rs` and `crates/tetherly-api/tests/contract.rs`
- Regenerate: `client/src/lib/api/gen/api.ts`
- Test: existing UI HTTP tests in `crates/tetherly-node/src/uihttp.rs` or the nearest module test file

**Interfaces:** Keep route matching, auth, response status conventions, and connection cleanup unchanged for requests completed within budget. Connection saturation uses immediate `try_acquire_owned()` and returns 503; it has no semaphore wait.

- [x] Add a deterministic pending-handler test for the total-budget timeout and 504 response.
- [x] Run the focused UI HTTP test and confirm it fails while the wrapper is absent.
- [x] Bound route execution at 25 seconds (100 ms in tests); timeout drops the future, returns the v1 JSON `gateway_timeout` envelope with status 504, closes keep-alive, and releases the connection permit. Add the new status mapping to the shared contract and regenerate its TypeScript binding.
- [x] Run the handler timeout and existing stalled-request 408 tests; run wider node tests in final verification.

### Task 4: Redact screen-media paths for non-admin reports

**Files:**
- Modify: `crates/tetherly-node/src/apiv1/model.rs`
- Modify: `crates/tetherly-node/src/uihttp/v1/mod.rs`
- Modify: `crates/tetherly-node/src/uihttp/v1/screen.rs`
- Test: HTTP integration test in `crates/tetherly-node/src/uihttp.rs`

**Interfaces:** Admin responses retain the canonical local path; read/write client tiers receive a stable non-sensitive path representation with the same field type.

- [x] Add an HTTP integration test comparing Admin and client-token responses across recording, replay, and playback reports.
- [x] Run the focused test and confirm the first low-tier report leaks its absolute path before the fix.
- [x] Centralize path representation at the API DTO boundary; Admin retains current paths and non-admin tiers receive `[redacted]` for non-empty paths.
- [x] Run the focused integration test and inspect all three serialized response paths.
- [x] Extend the same DTO policy to optional `ScreenSnapshot.path`; the current snapshot and recording extraction paths return `None`, so this closes a future disclosure edge rather than claiming a current leak. Unit-test Admin, non-admin, and absent-path mapping.

### Task 5: Pin release toolchain versions

**Files:**
- Modify: `rust-toolchain.toml`
- Modify: `.github/workflows/ci.yml`
- Modify: `.github/workflows/release.yml`
- Test: shell/YAML static checks and repository version assertions

**Interfaces:** Release jobs continue to use the currently supported Rust, Tauri CLI, and cargo-ndk major versions.

- [x] Read Rust version metadata, the Tauri lockfile, Cargo registry metadata, and release workflow; select Rust `1.100.0`, Tauri CLI `2.13.0`, and cargo-ndk `4.1.2`.
- [x] Pin `rust-toolchain.toml`, the `dtolnay/rust-toolchain` action commit, and release binary installers; print installed Rust/Cargo/tool versions in release jobs.
- [x] Use exact Cargo SemVer requirements (`=x.y.z`) for Tauri CLI and cargo-ndk; bare `x.y.z` permits compatible upgrades and is not an exact pin.
- [x] Run YAML parsing and shell syntax checks, and verify Rust, Tauri CLI, and cargo-ndk have no floating version selectors.

### Task 6: Review ownership boundaries in the largest modules

**Files:**
- Inspect first: `crates/tetherly-node/src/runtime/screen_stream.rs`, `crates/tetherly-node/src/store.rs`, `crates/tetherly-core/src/screen.rs`, `client/src/routes/RemoteDesktop.svelte`
- Modify only if a narrow, behavior-preserving seam is proven

- [x] Map public types, tests, and ownership boundaries before moving code.
- [x] Defer code movement: `screen_stream.rs` is one session-owned streaming lifecycle and encoding pipeline; `store.rs` groups persistence policies with shared load/save semantics; RemoteDesktop combines session, input and media state. No narrow change in this reliability review justifies changing those ownership boundaries.
- [x] Keep structural decomposition as a follow-up maintenance item tied to feature work; apply ADR-127/128/130 path-stability and behavior-equivalence checks when an independently testable boundary is established.

### Task 7: Preserve large file sends under the handler deadline

**Files:**
- Modify: `crates/tetherly-node/src/uihttp.rs`
- Modify: `crates/tetherly-node/src/runtime/files.rs`
- Modify: `crates/tetherly-loopback/src/lib.rs`
- Modify: `crates/tetherly-node/src/cli_common/cmd_files.rs`
- Modify: `client/src-tauri/src/main.rs`
- Modify: `client/src/lib/transport/http.ts`
- Test: route deadline, hash job cancellation, route timeout selection, browser transport

**Interfaces:** Preserve `/api/v1` routes and `FileSendReport`; keep short budgets for ordinary API calls and reserve the long budget for four POST routes that hash source files before creating offers.

- [x] Trace the send path and verify the daemon hashes up to `FILE_MAX` before `register_outbound_offer`; the existing CLI comment documents a 300-second requirement, conflicting with the new 25-second global handler budget.
- [x] Add a deterministic handler test showing a 150 ms file-send operation is answered with 504 under the old 100 ms test budget.
- [x] Give the four file-send routes a 300-second server budget and use a shared 360-second request budget in loopback, CLI, Tauri, and browser clients; ordinary routes retain 25/30 seconds.
- [x] Bound concurrent file hashes at four and move each owned permit into the blocking closure; a cancellation regression test failed before the ownership fix and passed after it.
- [x] Verify focused route tests, all 15 loopback tests, the Tauri shell tests (92), browser transport tests (14), and `pnpm check`; rerun repository-level checks after final edits.

### Final verification

- [x] Run `cargo fmt --all -- --check` using the repository-pinned Rust toolchain.
- [x] Run `cargo test --workspace --locked` using the repository-pinned Rust toolchain.
- [x] Run `cargo clippy --workspace --all-targets --locked -- -D warnings` using the repository-pinned Rust toolchain.
- [x] Run `cargo deny check advisories licenses bans sources` (passes with existing duplicate-version and unused-license-allowance notices).
- [x] Run `pnpm check` and `pnpm test` from `client/` (rebased main: 183 tests); run focused Tauri shell and shared loopback tests.
- [x] Run YAML parsing, verify every Rust toolchain action is pinned, run shell syntax checks, deterministic version searches and `git diff --check`; inspect the full diff and update the current docs/release index.

## Final review record

- Findings were initially identified against `v0.6.4`, then rebased onto `main` commit `27bd59d` (workspace `v0.6.6`) after upstream merged the Windows MSI short-path and verbatim-path fix. Final verification was run on that baseline, including main's updated updater code and iOS CI job.
- The full Rust workspace test passed (1364 tests); formatting, Clippy, cargo-deny, frontend type-check and Vitest also passed on the local macOS host (18 files / 183 frontend tests). Tests cover malformed TREC inputs, request/handler deadlines, file-send timeout selection, hash-job permit ownership after cancellation, and screen-media path visibility by token tier. Snapshot-path mapping covers Admin, non-admin and absent values; current snapshot extraction does not populate that field.
- CI and release workflow YAML parsed successfully; every Rust toolchain action is pinned to the same immutable commit and Rust version. Shell scripts passed `bash -n`; Tauri CLI and cargo-ndk use exact Cargo SemVer requirements; `git diff --check` passed.
- Rebase review found an iOS CI job inherited from v0.6.6 using floating Rust `stable`; it now uses the repository's pinned Rust version/action. The full workflow pin assertion was rerun after the correction.
- The v0.6.5 and v0.6.6 release notes were missing from `docs/releases/`; they have been restored from the corresponding tag history, ADR-140, updater implementation and release workflow. They avoid claiming unobserved platform acceptance.
- A remote `v0.6.7` release tag exists outside the current `main` history; its existing release note was restored from that immutable tag. Status documentation now distinguishes the `main` baseline from the latest release tag.
- `cargo clippy` emitted the existing `ts-rs` serde-attribute notice. `cargo deny` exited successfully with existing duplicate-version and unused license-allowance notices.
- Windows, Android/iOS device behavior, and platform release bundle jobs were not executed locally. Their platform CI and device evidence remain required before making platform-specific release claims.
- No P1/P2 finding remains in this iteration. Large-module decomposition is recorded as feature-led maintenance, not as a release blocker.
