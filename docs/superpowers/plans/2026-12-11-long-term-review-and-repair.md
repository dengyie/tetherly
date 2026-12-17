# Tetherly 长期 Review 与修复执行计划

> **执行方式：** 使用 `executing-plans` 按下列可独立验收的阶段在当前会话执行；勾选代表对应证据已经取得。状态、发布和部署事实统一见 [`STATUS.md`](../../STATUS.md)，本计划不追踪移动的 main HEAD。

**目标：** 以现有 LAN 优先、多设备互联能力为边界，优先解决传输安全、数据完整性和故障恢复，再做有证据支持的体验与维护性改进。

**架构：** 保持 Rust daemon、Svelte/Tauri 客户端、Android Kotlin/JNI 的现有职责；协议决策进 ADR，当前事实进 STATUS，操作步骤进 runbook，发布证据进 release 记录。先诊断、再建立失败回归、最后做最小根因修复；不为文件长度或推测性能问题重写模块。

**技术栈：** Rust workspace、Tokio/Noise/rustls、Svelte 5 + Tauri 2、Kotlin/Compose + JNI、macOS CoreAudio、GitHub Actions/Release。

## 全局约束与执行节奏

- 每次开始先检查分支、工作树和未提交差异；主工作树 `/Users/mango/project/tetherly` 受保护，功能修改在隔离分支完成。合入前先 fetch 并 rebase 最新 `origin/main`。
- 代码和文档使用 UTF-8、无 BOM；Obsidian 只在 vault 主工作树 `master` 修改，保留他人改动。
- 每个切片必须交付可评审的修复或取证结论；先完成一个切片的验证和合入，再开始下一处生产修改。设备阻塞不妨碍独立的代码调查和 ownership 评估。
- 状态记录分为 `代码完成`、`CI 通过`、`现场待验收`、`已发布`、`已部署`；任何前一层都不自动满足后一层。
- `STATUS.md` 保存带日期的已核验快照；最新 main/CI 查 GitHub。仅 SHA 因文档合入发生变化时不再开 PR，同一事实不复制到多个入口。
- 不放宽 Noise 身份校验、TLS 证书校验、token 脱敏或文件摘要校验来使测试通过。历史 OTP 与 Windows SHA 失败没有复现证据时不推断根因。
- 生产只部署校验过 `SHA256SUMS` 的 Release，或部署脚本允许且已经验证的 staging 产物；当前 TLS 切片必须满足下方发布门禁。下载政策和现场进程保护规则继续适用。

## 已完成的实现基线（2026-12-12 核验）

- [x] 统一当前文档入口：[`STATUS.md`](../../STATUS.md)、[`DEVELOPMENT.md`](../../DEVELOPMENT.md)、[`INDEX.md`](../../INDEX.md)；历史流水保留在各自历史区域。
- [x] Relay 传输决策和实现：session I/O（PR #52）、endpoint parser（#53）、TLS client（#58）、双 listener/shared bridge 与 CLI（#61）、Desktop/Android 接线（#63）、四通道 Noise IK 回归（#65）。执行细节见 [TLS 子计划](2026-12-11-relay-tls-transport.md) 和 [ADR-141](../../adr/141-relay-transport-and-token-evolution.md)。
- [x] Android Pro 共享释放协调器和回归已由 PR #66 合入（`22ac151`）；updater 并发取消状态机和回归由 PR #67 合入（`f78e74f`）。两项仍需实体设备验收。
- [x] 已核验快照 `f41383d` 的 [main CI 48973280784](https://github.com/dengyie/tetherly/actions/runs/48973280784) 七项成功；Android JNI/JVM/debug APK、iOS simulator/C ABI/Swift、三桌面平台、frontend 和 deny 均覆盖。
- [x] `v0.6.13` 发布与四端部署历史证据保存在 [release 记录](../../releases/v0.6.13.md)。上述 TLS/Android 代码尚未形成新 Release；已核验的旧部署不能证明新代码现场可用。

## Wave 0–6 执行与核验基线（2026-12-18）

- [x] **Wave 0（`v0.6.14` 跨平台现场验证）：** `v0.6.14`（`4475976` / annotated tag `dce6ebd` / release workflow `49014596408`，详见 [`releases/v0.6.14.md`](../../releases/v0.6.14.md)）已完成跨平台现场核验——Windows（`home-win`、`laptop-win`、`cucloud-win`）执行 `verify_cross_platform_smoke.sh --win` 均 `19/19 PASS`（Daemon 以 `LocalSystem` / Session 1 运行，tray 交互/服务检查通过，`easytier-core` & `komari-agent` 保持完整）；`mac-local` 实机运行 `tetherly` PID `88191`、RSS ~22–23 MB、辅助功能 TCC 已授权、3 个对端在线，用户现场验证菜单栏 popover 在全屏 Chrome 上直接渲染于全屏空间而不切回桌面。
- [x] **Wave 1（`fix/security-integrity-p0`，[PR #77](https://github.com/dengyie/tetherly/pull/77) — 已合入）：** squash SHA `984c281be61ea2d724d49b0c4afe5ad24045ebd0`，合入于 `2026-12-13T13:21:21Z`。加固 Windows `LocalSystem` AirPlay/updater、移动端 SHA-256/deep-link/iOS 密钥存储与 C-ABI 内存安全；GitHub CI `49113115685`（PR）与 `49113109219`（push）全部 7 项作业（`frontend`、`ubuntu-latest`、`windows-latest`、`macos-latest`、`android`、`ios`、`deny`）+ GitGuardian 通过。
- [x] **Wave 2（`fix/core-relay-mobile-stability-p1`，[PR #78](https://github.com/dengyie/tetherly/pull/78) — 已合入）：** squash SHA `cb2bb2229576c5044ca9bcd34a8d18ddd35599ba`，合入于 `2026-12-13T14:45:37Z`。加固 relay、pairing/block 竞态、`screen_stream`、`bundle`、Cargo 平台 gating 与 Android Pro/encoder/MainActivity 稳定性；GitHub CI `49121828909`（PR）与 `49121822608`（push）全部 7 项作业 + GitGuardian 通过。
- [x] **Wave 3（`fix/desktop-shell-frontend-p1`，[PR #79](https://github.com/dengyie/tetherly/pull/79) — 已合入）：** squash SHA `3fe344f4cdd7b86c2df914ef463777df74c40088`，合入于 `2026-12-13T15:48:56Z`。加固 Tauri IPC、SSE 重连与 Svelte 远程控制器；本地 `pnpm check`（0 errors/0 warnings）、`pnpm test`（22 files / 213 tests）、`cargo clippy -p tetherly-shell`（0 warnings）、`cargo test -p tetherly-shell`（110 tests）通过；GitHub CI `49127020513`（PR）与 `49127008519`（push，其中 `windows-latest` 因 `phase5.rs` 瞬时超时重跑后通过）全部 7 项作业 + GitGuardian 通过。
- [x] **Wave 4（`chore/ci-deploy-hardening-and-status`，[PR #80](https://github.com/dengyie/tetherly/pull/80) — 已合入）：** squash SHA `f5e7582c47ad7382dcff2d76f6291fa7cda029d9`，合入于 `2026-12-13T16:15:52Z`。完成 CI 权限/pinning/门禁、`.dockerignore`、Windows/macOS 部署脚本加固（`%ProgramData%\Tetherly\updates`、`Get-DaemonAuthHeaders`、`ps_quote()`、macOS 原子替换与 viewer 校验 fail-closed）以及状态/计划文档同步。
- [x] **后续稳定化（[PR #81](https://github.com/dengyie/tetherly/pull/81) — 已合入）：** squash SHA `dbc228a0b11f01d34fac455d09f15cb8c3dba92b`，合入于 `2026-12-14T00:26:13Z`。修复 macOS WKWebView 工具栏点击与移动端左键拖拽/DeviceAction 释放滞留。
- [x] **框选与输入注入优化（[PR #85](https://github.com/dengyie/tetherly/pull/85) — 已合入并发布 `v0.6.16`）：** squash SHA `c88e1e063ef5ca1bee11a7e66dc6a5216bca9066`，合入于 `2026-12-16T09:53:08Z`（[`releases/v0.6.16.md`](../../releases/v0.6.16.md)，GitHub Release 于 `2026-12-16T10:24:21Z` 发布），优化 Windows `SendInput` 退化自适应快路径、三层滚轮合并与 macOS 采集降 IPC 并将工作区版本升至 `0.6.16`。
- [x] **全面 Review P0–P2 根因修复（[PR #84](https://github.com/dengyie/tetherly/pull/84) & [PR #82](https://github.com/dengyie/tetherly/pull/82) — 已合入）：** PR #84（squash SHA `a197b0136d45a73d22096b3256a9a562873a7cf8`）与 PR #82（squash SHA `7cdab08c3a1e95e1e610ce647c6d9dc195bf6f77`）均已在本地全量校验及 GitHub 15/15 CI 通过后合入 `main`（覆盖 macOS 双应用升级隔离与重签、NTFS/ACL 加固、AirPlay 权限与 RTP 上界、iOS socket 管道与非阻塞标志、部署与 CI workflow 加固、桌面鼠标位掩码与悬浮窗冷启动队列）。
- [x] **Android 稳定化波次（[PR #83](https://github.com/dengyie/tetherly/pull/83) — 已合入）：** commit `6ed769573cf460b23fac6f24cd69a3900f28576d`。加固 Android MediaProjection/PullMirror 授权状态机与同中继 `hostId` 区分、Pro 专用剪贴板 `HandlerThread` 消解死锁及非阻塞 `isReady()`/异步应用启动/held-key 与锁屏同步/`ACTION_POINTER_UP` 压感、ScreenEncoder/ProjectionService/Accessibility 生命周期与超时保护、`AndroidUpdater` 分代 `.part` 清理与 `.sha256` sidecar 缓存校验，并同步文档。
- [x] **Wave 1–3 跨端能力、53 项 C-ABI/JNI 与可靠性批次（PR #86–#97 — 已合入）：** Wave 1（PR #86–#90 @ `62c6e70`）、Wave 2（PR #91–#92 @ `eb38a22`）与 Wave 3（PR #93–#97 @ `5741c50`）已合入 `main`，落地 RTT HUD、`ConnectivityManager` 网络唤醒、53 项 C-ABI/JNI、Tauri shell/IME 对齐、CoreAudio RT ring buffer 与盲中继回落。
- [x] **Wave 4 移动发送/分享/Handoff/媒体/音频能力接线（[PR #98](https://github.com/dengyie/tetherly/pull/98) `1baf9e3` & [PR #99](https://github.com/dengyie/tetherly/pull/99) `320f4de` — 已合入）：** 完成 Android/iOS 出站文件发送、系统分享/`fileImporter`、URL Handoff、媒体快捷指令、远控音频流能力开关及统一双向传输进度 UI。
- [x] **Wave 5 全端深度加固与 56 项 C-ABI/JNI 批次（已合入 `main` 至 `90cf0ec`）：**
  - [x] [PR #100](https://github.com/dengyie/tetherly/pull/100)（`7559fb8`，Track 5E iOS）：纯可靠性/UX 修复（`ConnectionPolicies.swift`、`swift test` 51/51、`xcodebuild`、`SampleHandler.swift` 类型检查）。
  - [x] [PR #101](https://github.com/dengyie/tetherly/pull/101)（`58a7303`，Track 5D Android）：纯修复（`:app:testDebugUnitTest` 166 tests、`:app:assembleDebug`）。
  - [x] [PR #102](https://github.com/dengyie/tetherly/pull/102)（`6160bf1`，Track 5C Mobile Rust）：扩展至 **56** 项导出 C-ABI 符号（新增 `tetherly_take_handoffs_json`、`tetherly_media_state_json`、`tetherly_take_locate_events_json` 与对应 JNI `nativeTakeHandoffs`/`nativeMediaState`/`nativeTakeLocateEvents`）及 CI/release 脚本加固。
  - [x] [PR #103](https://github.com/dengyie/tetherly/pull/103)（`4552dde`，Track 5B Desktop）：`pnpm test` 249/249、Playwright E2E 18/18、Tauri `cargo test` 123/123，确定性 `client/dist`、最小权限 capabilities 与 offers/handoffs/QR/media/mirror 修复。
  - [x] [PR #105](https://github.com/dengyie/tetherly/pull/105)（`90cf0ec`，Track 5A Core/Net/Node/CLI）：`tetherly-net` 72、`tetherly-api` 46、`tetherly-cli` 4、`tetherly-node` 650+13+4 tests；idle-kill 修复、`MediaExecutor`、cancel/resume/bundle TOCTOU、AirPlay 退出钩子与 ADR-141 relay 指标/CLI。
- [ ] **Wave 6 桌面→移动端反向能力对齐（分支推进中；`v0.6.17` 尚未打 tag）：** Wave 6A（iOS [PR #106](https://github.com/dengyie/tetherly/pull/106)，`fb48496`，已合入 `main`）与 Wave 6B（Android `iter/w6-android-parity-docs`：Handoff / Media Now Playing / Alarm-usage Locate Ring 与文档同步，本地 `:app:testDebugUnitTest` 31 suites / 173 tests 与 `:app:assembleDebug` 通过）仍待实机硬件验收；注意升级现有 macOS `v0.6.14`–`v0.6.16` 宿主至 `v0.6.17+` 前须先停 `auto_install` 并经 `deploy.sh`/手工过渡，避免旧版 `updater.rs` 覆盖 `/Applications/Tetherly.app`。
- **未执行手工硬件与 staging 门禁（保持 OPEN）：** Relay TLS staging 现场演练（`scripts/verify_relay_tls_staging.sh` 仅完成脚本/语法级检查）、实体 Android/iOS 设备硬件 smoke / APK sideload / 扫码配对 / Pro / Updater / Locate 响铃、CoreAudio / loopback 实时音频采样验证。`v0.6.17` release tag 尚未切出。
- **运维备注：** `mac-local` 主机仍存在过期 `gh auth`（401）以及 5 个未推送的旧 `v0.6.4` 提交（保持未动）。

## 下一轮执行队列

| 顺序 | 交付物 | 前置条件 | 完成标准 / 暂停条件 |
|---|---|---|---|
| 1 · P2 | Windows 续传 SHA 失败诊断或最小修复 | 原始失败日志、本地 fixture；Windows 复验需要对应执行环境 | 区分 fixture 与生产路径；无复现时保留开放调查，不标 fixed |
| 2 · P1 | Relay staging 与跨端验收证据包 | 隔离 Linux relay、受信任证书、可信隧道、桌面和实体 Android | 双监听、证书拒绝、旧客户端、回滚与重启均通过；缺任一项不发布 TLS |
| 3 · P2 | Android 配对与 Pro 输入矩阵 | 相机/无相机能力、权限控制、Shizuku、已校验 APK | 保存/重扫/重启、Leave/Binder death/会话替换均通过 |
| 4 · P3 | Android updater 实机恢复矩阵 | 实体 Android、可控网络与更新资产 | 取消/断网/截断/重复触发/重试不留下可安装的损坏 APK |
| 5 · P3 | macOS 音频测量结论 | 已授权音频输入与采集权限 | 稳定输入/高负载数据可复核；只有测得问题才进入优化 |
| 可独立进行 | 三个大模块 ownership 与测试边界表 | 代码与历史，无设备依赖 | 明确状态所有者、清理责任和独立测试面；没有收益就不拆分 |

风险优先级与执行顺序分开：relay 是 P1 发布阻断，Windows 已有失败记录可立即调查。每轮结尾记录已验证结果、剩余风险、下一项具体动作；现场缺设备或证书时写明缺项，不循环重跑无关 CI。

## 阶段 1：Windows 文件夹续传 SHA 失败调查

**文件与责任：**

- `crates/tetherly-node/src/runtime/files.rs`：`stream_folder_tests::streamed_folder_resumes_from_a_kept_prefix` 的 fixture、续传前缀、发送与接收结果。
- `crates/tetherly-node/src/runtime/bundle.rs`：`scan_dir` 元数据快照、`pack_dir`、`write_tar` 与 `spawn_dir_stream` 的确定性输出。
- `docs/STATUS.md`：只记录证据和结论，不把猜测写成根因。

**已知证据：** [CI 48968240898 attempt 1](https://github.com/dengyie/tetherly/actions/runs/48968240898/attempts/1) 的 Windows node library 为 566 passed / 1 failed，接收端 `got.unwrap()` 返回 `File("sha256")`。同次运行重跑成功，本地 macOS 单项成功。测试先 `scan_dir`，再由 `pack_dir` 重新扫描生成前缀，最后使用第一次 scan 流式续传；两次 scan 是否不同尚未证明。

> 2026-12-18 进度：PR #71（merge `bbf8763`）、Wave 2 PR #78（`cb2bb22`）、Wave 3 PR #97（`5741c50`）与 Wave 5 PR #105（`90cf0ec`）已持续加固 `bundle.rs` / `files.rs` 目录漂移、cancel/resume TOCTOU 与接收端句柄关闭顺序，摘要校验未放宽。本地未自然复现原始失败，阶段保持开放取证。

- [x] 保存原始失败日志与 SHA/OS/attempt，定位失败在接收端完整摘要验证；不记录源文件内容或个人目录。
- [x] 对照两次 scan 的路径、类型、长度、mtime、mode 与 tar 前缀/整体 digest。先使用临时诊断区分元数据变化、非确定性打包、前缀偏移和接收写入；不要先改生产校验。
- [ ] 在 macOS 和可用的 Windows 环境执行同一专项；记录次数与环境。只允许因复现目标进行有界重复，重跑通过不关闭原始失败：

  ```bash
  cargo test -p tetherly-node --lib --locked runtime::files::stream_folder_tests::streamed_folder_resumes_from_a_kept_prefix -- --exact --nocapture
  ```

- [x] 若找到根因，补能稳定失败的最小回归（已对可确定性复现的目录漂移缺口补回归；原始触发条件未证明）：fixture 问题修 fixture，生产序列化或续传问题修对应边界。记录旧实现失败、新实现通过的相同输入证据；不能跳过、放宽摘要断言或增加等待掩盖问题。
- [ ] 修复后运行相关 bundle/stream folder 测试和三平台 CI；未复现则交付诊断结论、缺失证据与下次取证入口，状态保持开放。

**退出标准：** 原始错误有可解释、可复现的触发条件，修复后同一回归通过且 corrupt-prefix 拒绝仍有效。仅文档说明或 CI 重跑成功不算修复完成。

## 阶段 2：Relay staging 与迁移验收

**文件与接口：** `crates/tetherly-net/src/relay.rs` 负责 `RelayStream`、TLS 验证与双 listener；`crates/tetherly-net/tests/relay_tls.rs` 负责本地 fixture；`crates/tetherly-node/src/bin/tetherly_relay.rs` 加载证书和绑定端口；操作步骤使用 [`deploy/relay/README.md`](../../../deploy/relay/README.md)，不另建一份 runbook。

- [ ] 确认隔离 staging 主机、hostname、证书链/私钥、legacy 可信隧道和回滚资产。产品固定使用 Mozilla roots，不能把 `openssl -CAfile` 或测试专用 roots 当作 Desktop/Android 私有 CA 配置；可使用公网信任证书配合私有 DNS/私有端口。
- [ ] 选定经过 review/CI 的 commit，构建并记录 relay、桌面、Android 各自 SHA 与二进制 digest；版本号相同不能替代 commit。执行 runbook 4.1–4.2 的双监听启动并记录 health、监听地址和时间。
- [ ] 执行 runbook 4.3：真实桌面与实体 Android relay-only 的 register/reconnect、Control/Screen/Input/File；错误 CA/hostname 明确拒绝，不能降级明文；旧客户端仅通过 trusted tunnel 使用 legacy listener。
- [ ] 执行 runbook 4.4：禁用 TLS listener、恢复旧客户端，再重启 staging 主机验证持久恢复。保留旧 binary、unit、证书配置和精确回滚命令。
- [ ] 把设备型号/OS、build SHA、TLS hostname/校验结果、网络限制、日志或截图索引与回滚结果写入 STATUS 所链接的验收记录。不得保存 token、PIN、私钥或控制载荷。

**本地回归入口（实现变化后运行）：**

```bash
cargo test -p tetherly-net --locked relay::tests
cargo test -p tetherly-net --locked --test relay_tls
cargo test -p tetherly-node --locked --bin tetherly-relay
```

PR #73（merge `28ed5bb`）新增 TLS listener 回滚与 token 脱敏集成测试，以及 runbook 4.3/4.4 的取证脚本 [`verify_relay_tls_staging.sh`](../../../scripts/verify_relay_tls_staging.sh)；Wave 2 PR #78（`cb2bb22`）进一步加固 `relay.rs`、`relay_tls.rs` 与该脚本，且 `scripts/verify_relay_tls_staging.sh` 已在 `mac-local` 通过语法检查。**relay TLS staging 现场演练（live drill）仍未执行**，状态保持 `OPEN` / `Manual-required`。

已实现的 server 控制面和 bridge 为 generic async transport；plain/TLS 共用状态、限流与 shutdown。Direct TCP 仍保留 owned split，TLS 使用 generic split；既有 cancellation/partial-frame 回归须继续通过。不要把已完成的抽象重新列为开发工作。

**退出标准：** runbook 所有现场行通过后才允许发布 TLS 变更。缺 hostname/证书/设备时保留 `Manual-required`，继续阶段 1 或维护性评估，不开放公网 listener。

## 阶段 3：Android 配对与 Pro 输入验收

**配对入口：** `android/app/src/main/java/app/tetherly/QrCodeScanner.kt`、`android/app/src/test/java/app/tetherly/QrPayloadDecoderTest.kt`、`crates/tetherly-android/src/qr.rs`、`crates/tetherly-android/src/store.rs`、`client/src/lib/ui/PairingModal.svelte`。

- [ ] 建立设备矩阵：Android 版本、相机可用/不可用、权限拒绝、LAN/relay-only、APK SHA 与日期（当前 **实体 Android/iOS 设备硬件 smoke / APK sideload / 响铃定位测试仍未执行，保持 OPEN**）。LAN/相机项可先做，TLS relay-only 行依赖阶段 2。Wave 1 PR #77（`984c281`）、Wave 2 PR #78（`cb2bb22`）、PR #81（`dbc228a`）、PR #83（`6ed7695`）与 Waves 4–6（PR #99/#101/`iter/w6-android-parity-docs`）已加固移动端 SHA-256/deep-link/C-ABI/投屏授权状态机/Pro/encoder/Handoff/Media/Locate，但不替代实体硬件验证。
- [ ] 实测扫码或手动/深链输入 → 保存主机 → 连接 → 关闭/重启 → 恢复连接；重扫同 `device_id` 更新原主机，token 只记录持久化是否成功。
- [ ] 拒绝相机权限并验证 fallback；非法 authority、端口、PIN、缺 direct/relay 地址应由 Rust parser 拒绝；错误反馈不泄露凭据。

**Pro 入口：** `android/app/src/main/java/app/tetherly/pro/ProEngineManager.kt`（`ProSessionCoordinator`）、`android/app/src/main/java/app/tetherly/pro/TetherlyProService.kt`、`android/app/src/test/java/app/tetherly/pro/ProInputDispatcherTest.kt`。

- [x] PR #66 已实现共享释放出口、Enter 清零、Binder death、虚拟屏销毁前释放与中途注入失败回归（PR #81、PR #83 与 PR #101 补充 DeviceAction held-key、锁屏同步、剪贴板防死锁、外接鼠标键盘与 `ACTION_POINTER_UP` 压感加固/回归）。
- [ ] 在实体 Shizuku 设备分别保持按键、鼠标按钮和多点触控，再触发远端 Leave、Binder death、会话替换和重连；记录释放顺序、seat 恢复与新会话不继承旧状态。
- [ ] 若失败，用可控 Binder/dispatcher 边界建立红测试再修复；不在 cleanup 增加固定延迟。JVM stub 可以验证顺序，不能替代真实系统输入释放证据。

**验证入口：** Rust parser/store 的现有专项及 Android CI；配置了 JDK 17、Gradle 8.13、SDK/NDK 的开发环境可执行：

```bash
cd android
gradle :app:testDebugUnitTest --no-daemon --stacktrace
gradle :app:assembleDebug --no-daemon --stacktrace
```

**退出标准：** 配对和 Pro 两张矩阵分别有设备证据；其中一张完成不代替另一张。设备缺失时只声明代码/CI 完成。

## 阶段 4：Android updater 现场恢复

**入口：** `android/app/src/main/java/app/tetherly/AndroidUpdater.kt` 与 `android/app/src/test/java/app/tetherly/AndroidUpdaterTest.kt`。

- [x] PR #67（及 Wave 1 PR #77 / Wave 2 PR #78 / PR #83 / PR #101 分代 `.part` 并发清理 / `.sha256` sidecar 校验加固）已覆盖取消、断网、截断响应、重复触发、并发任务状态、损坏缓存拒绝与 `.part` 清理。
- [ ] 至少一台实体 Android 上执行检查前取消、下载中取消、断网、响应截断、双击触发、失败后重试和安装前退出（**实体设备验证与 APK sideload smoke 仍未执行，保持 OPEN**）；记录状态提示、临时文件结果、APK digest 与恢复结果。
- [ ] 只有出现新失败时才修改状态机并补同边界红测试，保持 GitHub host allowlist、重定向限制、版本选择和 `SHA256SUMS` 校验不变。

**退出标准：** 失败/取消不将 `.part` 视为可安装 APK，不显示安装成功；新任务可以重试，旧任务不能删除新任务产物。验证命令复用阶段 3 的 Android 单测和构建。

## 阶段 5：macOS CoreAudio 先测量后优化

**入口：** `crates/tetherly-node/src/screen/audio.rs` 的 Process Tap、pending PCM 与 AudioQueue callback；回归入口为现有 audio 测试。

- [x] 先 review 回调线程与缓冲所有者，设计默认关闭或采样的测量点（PR #74，merge `c6d23d3`，`TETHERLY_AUDIO_TELEMETRY=1` 开启）：callback 间隔、分配次数、pending PCM 峰值、drop/underrun、CPU 和运行时长。记录采样开销，不在实时回调中写日志或执行阻塞 I/O。
- [ ] 在已授权设备和权限下分别采集稳定输入与高负载输入，保留运行环境与可复核数据（**CoreAudio / loopback 实时音频采样验证仍未执行，保持 OPEN**）。没有测量前不宣称存在设备丢帧。
- [ ] 只有测得异常后，写复现缓冲峰值/丢帧的回归并实施预分配或有界缓冲等单一修复；复跑同负载对照，确认无新增锁等待或无界增长。

**退出标准：** 交付可复核性能结论；无异常时允许以“保持现状”结束取证，不为完成计划制造优化。

## 阶段 6：维护性评估（可独立执行）

**候选：** `crates/tetherly-node/src/runtime/screen_stream.rs`、`crates/tetherly-node/src/store.rs`、`client/src/routes/RemoteDesktop.svelte`。

> 2026-12-13 结论：见 [ownership 审计](../specs/2026-12-12-large-module-ownership-audit.md)；`screen_stream.rs`、`store.rs` 保留现状，`RemoteDesktop.svelte` 抽出 `prefs.ts` 单一切片（Wave 3 PR #79 `3fe344f` 进一步抽出 `fileDrop.svelte.ts` / `videoStream.svelte.ts` 并加固 Tauri shell IPC 与 SSE 重连）。

- [x] 对每个模块记录状态所有者、外部入口、任务/资源清理责任、跨线程共享字段、共同变更热点和现有测试文件；先核实真实路径。
- [x] 根据实际缺陷或评审成本选择一个有独立测试面的垂直切片。没有边界则只交付 ownership 表，不要求必须拆分。
- [x] 若拆分，先锁定协议/API/日志行为，在同一 PR 保留前后测试和等价证据；避免同时调整状态机语义。收益小于 review 噪声时撤回拆分方案。

**退出标准：** 一个明确的“保留/拆分”结论及证据；不把三处大模块重写作为长期任务的默认目标。

## 合入、发布与部署分别验收

### 允许合入 main

- [ ] 功能分支已 rebase 最新 `origin/main`，diff 只包含目标变更，完成自审和相关回归。
- [ ] Bug 修复有失败证据和同输入修复后验证；纯文档变更只需 UTF-8/无 BOM、链接、`git diff --check`，修改 vault 时运行其 `python3 .local/bin/doc-check`。
- [ ] 按影响面执行本地测试；跨模块 Rust 变更执行下列完整回归，Android/桌面/脚本变更增加对应检查。每次 rebase 若有相关变化须重新验证。

  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  cargo test --workspace --locked
  (cd client && pnpm check && pnpm test)
  for f in scripts/*.sh; do bash -n "$f"; done
  git diff --check
  ```

- [ ] 新提交的必需 CI 均通过，未解释失败有明确风险处置。设备验收未完成但尚未发布的代码可保留显式限制合入；涉及安全、数据完整性或默认行为回归的未解决问题不得靠文档绕过。
- [ ] 合入后确认 main CI 并向用户报告结果。不要再为记录该 docs merge 的 SHA 创建下一份 docs-only PR。

### 允许发布和上线

- [ ] 拟发布范围的 staging/设备门禁通过；TLS 必须满足阶段 2，Android 新行为分别满足阶段 3/4。已观察的文件完整性失败须有复现结论或明确发布风险评审，不能仅以重跑绿灯消除风险。
- [ ] 同步版本与发布说明，从经过验证的 commit 构建 tag/Release；检查所有产物及 `SHA256SUMS`，保留已知可用回滚资产。Release 资产在构建后验证，不作为合入前条件。
- [ ] 每台主机按既有部署脚本逐台执行，记录版本、digest、PID/启动时间、health/readiness、保护进程连续性和 smoke；失败立即按既定资产回滚。不得把构建/CI 成功报告为已部署。
- [ ] 实际能力、风险或部署发生变化时更新仓库文档与 Obsidian canonical 入口、项目索引和两层路由，运行治理检查。未完成项保留下一步与缺失证据，不通过重复状态 PR 制造进展。
