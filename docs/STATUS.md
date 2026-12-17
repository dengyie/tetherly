# Tetherly 当前状态

> 这是仓库唯一的当前事实入口。维护于 **2026-12-18**；下列 commit 和 CI 是注明日期的已核验快照，不承诺等于阅读时的 `main` HEAD。最新提交与检查请查 [main 提交](https://github.com/dengyie/tetherly/commits/main/) 和 [CI](https://github.com/dengyie/tetherly/actions/workflows/ci.yml?query=branch%3Amain)。不要为追逐文档合入产生的新 SHA 再开文档 PR；实现、验收结果或风险变化时再更新本页。

**已核验源码基线：** `fb484966dd73be6ca1db6994cd0ec778e3d3b8b0`（[PR #106](https://github.com/dengyie/tetherly/pull/106)）及 Wave 6B Android/文档对齐。此前 Wave 0 `v0.6.14` 跨平台现场核验、PR #71–#76（`v0.6.15` 已发布）、Wave 1（[PR #77](https://github.com/dengyie/tetherly/pull/77)，`984c281`）、Wave 2（[PR #78](https://github.com/dengyie/tetherly/pull/78)，`cb2bb22`）、Wave 3（[PR #79](https://github.com/dengyie/tetherly/pull/79)，`3fe344f`）、Wave 4（[PR #80](https://github.com/dengyie/tetherly/pull/80)，`f5e7582`）、PR #81（`dbc228a`）、PR #85（`c88e1e0`，含 `v0.6.16` 发布）、PR #84（`a197b01`）、PR #82（`7cdab08`）、PR #83（`6ed7695`）、移动/桌面 Wave 1 批次 [PR #86](https://github.com/dengyie/tetherly/pull/86)–[PR #90](https://github.com/dengyie/tetherly/pull/90)（`98cf671`、`a6db844`、`70134fb`、`9b58f27`、`62c6e70`）、移动 Wave 2 批次 [PR #91](https://github.com/dengyie/tetherly/pull/91)（`8d04e76`）& [PR #92](https://github.com/dengyie/tetherly/pull/92)（`eb38a22`）、**Wave 3 批次** [PR #93](https://github.com/dengyie/tetherly/pull/93)–[PR #97](https://github.com/dengyie/tetherly/pull/97)（`77ac545`、`651b868`、`40a892e`、`d86628b`、`5741c50`）、**Wave 4 移动接线** [PR #98](https://github.com/dengyie/tetherly/pull/98)（`1baf9e3`，iOS）& [PR #99](https://github.com/dengyie/tetherly/pull/99)（`320f4de`，Android），以及 **Wave 5 全端加固批次**——[PR #100](https://github.com/dengyie/tetherly/pull/100)（`7559fb8`，Track 5E iOS）、[PR #101](https://github.com/dengyie/tetherly/pull/101)（`58a7303`，Track 5D Android）、[PR #102](https://github.com/dengyie/tetherly/pull/102)（`6160bf1`，Track 5C Mobile Rust `56` 项导出 C-ABI 符号与 JNI 及 CI/release 脚本加固）、[PR #103](https://github.com/dengyie/tetherly/pull/103)（`4552dde`，Track 5B Desktop client & Tauri）与 [PR #105](https://github.com/dengyie/tetherly/pull/105)（`90cf0ec`，Track 5A Core/Net/Node/CLI）均已合入 `main`。在此基础上，**Wave 6 桌面→移动端对齐**：**Wave 6A**（iOS Desktop→Mobile Handoff / Media Now Playing / Locate Alert，[PR #106](https://github.com/dengyie/tetherly/pull/106)，`fb48496`，已合入 `main`，GitHub 15/15 CI 通过）与 **Wave 6B**（Android Desktop→Mobile URL Handoff / Media Now Playing / Alarm-usage Locate Ring 与文档同步，分支 `iter/w6-android-parity-docs`，本地 `gradle :app:testDebugUnitTest :app:assembleDebug` 通过 **31 suites / 173 tests**，0 failures/errors/skipped）。注意：**`v0.6.17` 尚未切出 release tag**，GitHub Release `v0.6.16`（`c88e1e0`，`2026-12-16T10:24:21Z`）早于 PR #84/#82/#83/#86–#106 与 Wave 6B 发布，上述改动将在后续 `v0.6.17` 打包发布；现有运行 `v0.6.14`–`v0.6.16` 的 macOS 宿主在自动升级至 `v0.6.17+` 前须先关闭 `auto_install` 并通过 `deploy.sh` 或手工过渡，避免旧版 `updater.rs` 覆盖 `/Applications/Tetherly.app`。Relay TLS staging E2E 现场演练、实体 Android/iOS 硬件 smoke/APK sideload/响铃定位与 CoreAudio/loopback 实时音频采样验证仍保持 **OPEN**。

**未关闭的失败证据：** [main CI 48968240898，attempt 1](https://github.com/dengyie/tetherly/actions/runs/48968240898/attempts/1) 的 Windows `streamed_folder_resumes_from_a_kept_prefix` 在接收端返回 `File("sha256")`（566 passed / 1 failed）。重跑成功、本地 macOS 单项成功均不能证明根因消除；保留为 P2 调查项。

## 项目目标与边界

Tetherly 是 LAN 优先的个人多设备互联运行时：Rust daemon 负责加密对端会话、本机鉴权控制面和跨平台媒体/输入能力；桌面与移动客户端提供配对、键鼠漫游、远程桌面、文件、剪贴板、通知和移动投屏。迭代顺序固定为：先保证既有能力的正确性、鉴权、资源上界和故障恢复，再做体验或模块化改进；ADR 与长篇历史流水不能替代已实现的代码和测试。

## 当前版本与发布事实

| 项目 | 当前事实 |
|---|---|
| `main` workspace 版本 | `0.6.16`；`Cargo.toml`、`Cargo.lock`、`client/package.json`、`client/src-tauri/tauri.conf.json` 一致；Android `versionName` 从 workspace 版本注入 |
| 已核验源码快照（2026-12-18） | `fb484966dd73be6ca1db6994cd0ec778e3d3b8b0`（PR #106 已合入 `main`）；前置已合入 PR #71–#85（含 `v0.6.16` 与 PR #83 `6ed7695`）、Wave 1 PR #86–#90（`98cf671`–`62c6e70`）、Wave 2 PR #91–#92（`8d04e76`、`eb38a22`）、Wave 3 PR #93–#97（`77ac545`–`5741c50`）、Wave 4 PR #98–#99（`1baf9e3`、`320f4de`）、Wave 5 PR #100–#103/#105（`7559fb8`、`58a7303`、`6160bf1`、`4552dde`、`90cf0ec`）及 Wave 6A（[PR #106](https://github.com/dengyie/tetherly/pull/106)，`fb48496`，iOS）。Wave 6B（Android，`iter/w6-android-parity-docs`）对齐 Desktop→Mobile URL Handoff / Media Now Playing / Locate Ring；**`v0.6.17` 尚未打 tag**，PR #82–#84/#86–#106 与 Wave 6B 改动将在后续 `v0.6.17` 打包发布 |
| 最新已核验 Release 构建 | `v0.6.14`，发布构建 commit `44759767c74c04bbd16f3fd3f6812d7ddbdf95b7`；详见 [`releases/v0.6.14.md`](releases/v0.6.14.md)。（注：GitHub Releases 另已发布 `v0.6.15`（`2026-12-13T12:38:33Z`）与 `v0.6.16`（`c88e1e063ef5ca1bee11a7e66dc6a5216bca9066`，`2026-12-16T10:24:21Z`，早于 PR #84/#82/#83），尚未完成跨四端现场全量核验，且 macOS `v0.6.14`–`v0.6.16` 宿主升级 `v0.6.17+` 前须先停 `auto_install` 过渡） |
| 最新已核验 Release tag | `v0.6.14`，annotated tag object `dce6ebdc4590e84b56ee2a7a5d0a1c787fa729f9`，指向 `44759767c74c04bbd16f3fd3f6812d7ddbdf95b7` |
| 最新已核验 GitHub Release | [`v0.6.14`](https://github.com/dengyie/tetherly/releases/tag/v0.6.14)，于 `2026-12-12T19:40:43Z` 发布；release workflow `49014596408` 成功，共 15 项资产（14 个安装/运行产物 + `SHA256SUMS`） |
| 已核验 CI（2026-12-13） | Wave 1 PR #77（PR run `49113115685` & push run `49113109219`）、Wave 2 PR #78（PR run `49121828909` & push run `49121822608`）、Wave 3 PR #79（PR run `49127020513` & push run `49127008519`，其中 push `windows-latest` 因 `phase5.rs` 瞬时超时重跑后通过）全部 7 项作业（`frontend`、`ubuntu-latest`、`windows-latest`、`macos-latest`、`android`、`ios`、`deny`）+ GitGuardian 通过；Wave 3 本地验证亦通过（`pnpm check` 0 errors/0 warnings、`pnpm test` 22 files / 213 tests、`cargo clippy -p tetherly-shell` 0 warnings、`cargo test -p tetherly-shell` 110 tests）。较早 `f41383d` 的 [main CI 48973280784](https://github.com/dengyie/tetherly/actions/runs/48973280784) 全绿，run `48968240898` 首次 Windows SHA 失败仍待调查 |
| CI 时序修复 | tag run `48646378523` 的 Linux `phase5` 中 `m8_1_relay_full_duplex_mobile_mirror_and_remote_control` 在 input attach 前发送 action；PR #42 测试等待匹配 session 到 `controlling`。PR #42 旧 HEAD 的 push run `48656855577` 又在 `m6_5_remote_session_screen_failure_returns_to_idle` 观察到 `Remote` 座位；同 SHA 的 PR run `48656927983` 成功。根因是会话槽清空与输入泵恢复座位是两个异步步骤；测试现在分别等待 session slot 清空与座位返回 `Local`。本地 phase5 为 41/41，PR #42 两套 CI 和合入后的 main CI 全部成功；只改测试，无生产运行时代码变更 |
| H.264 keyframe debounce 修复 | main CI `48674880272` 的 Windows `cargo test --workspace --locked` 暴露 `wait_screen_h264_chunk_packs_and_triggers_keyframe_request`：进程级裸地址去重表在 Node 地址复用时误抑制请求。PR #44 将时间戳移入 `Shared` 的原子字段，并以 CAS 保持每节点 500ms 去重；新增独立实例回归测试。PR #44 两套 CI 与 main CI `48683087888` 全绿；本地 node 583/583、phase5 41/41 |
| OTP 日志隐私回归测试隔离 | PR #45 首次 Windows CI 的 `m1_6_logs_do_not_contain_otp_digits` 失败输出没有保留命中的日志行，因此无法据此判断是日志泄露还是测试捕获范围干扰。旧测试在并行的 `phase1` binary 中安装进程级全局 tracing subscriber，并扫描整个捕获缓冲；同进程其他用例的日志有机会进入断言范围。通知 ingest 当前只记录 `uid`、`app_id`、`has_otp` 等元数据。PR #46 将双节点回归移入独立 `notify_privacy` integration-test binary，在 subscriber 安装成功后经通知会话和 ingest 路径检查日志；push/PR run `48717411565`/`48717417000` 与合入后的 main CI `48719068003` 的全平台检查均通过。 |
| 本轮配对功能 | PR #35 / `2a1e85c` 已合入：桌面二维码/PIN 配对、Tauri 深链接与托盘入口、Android CameraX + ZXing 离线扫码和一步自动配对 |
| 本轮修复 | PR #41 将测试构建的普通 UI handler timeout 从 `100 ms` 提高到 `1 s`，避免双层 loopback HTTP 测试被本机调度抖动击穿；生产 timeout 仍为 `25 s`，既有 HTTP 504 超时测试保留 |
| 本轮脚本改动 | `scripts/verify_cross_platform_smoke.sh` 的 PowerShell `EncodedCommand` 兼容性修复；已在三个 Windows 节点 smoke 验证 |
| 当前现场发布与部署 | `v0.6.14` 已发布并完成 Wave 0 跨平台现场验证：Windows `home-win`、`laptop-win`、`cucloud-win` 执行 `verify_cross_platform_smoke.sh --win` 均 `19/19 PASS`（daemon 为 `LocalSystem` / Session 1，tray 交互/服务检查通过，`easytier-core` & `komari-agent` 完整）；`mac-local` 实机 `tetherly` PID `88191`、RSS ~22–23 MB、辅助功能 TCC 已授权、3 对端在线，用户现场确认全屏 Chrome 上菜单栏 popover 直接渲染于全屏空间而不切回桌面。详见 [`releases/v0.6.14.md`](releases/v0.6.14.md) |
| 上一轮归档发布与部署 | `v0.6.13` 曾完成四端部署与 `19/19` smoke 归档，Release digest 与进程身份见 [`releases/v0.6.13.md`](releases/v0.6.13.md) |

## 运行面与接口

默认端口：Loopback UI/API `45716`、Control `45717`、File `45718`、Input `45719`、Screen `45720`，自建 blind relay `45721`。健康探针是无需 token 的 `GET /api/v1/health`；其余 `/api/v1/*` 按 Read / Write / Admin token tier 鉴权，事件流是 `GET /api/v1/events` SSE。旧 `/api/*` 路由是迁移历史，不能作为新开发入口。

## 配对、PIN 与中继安全边界

- 初次配对使用活节点的短期 8 位 PIN；PIN 只在 SPAKE2/Argon2id 流程中使用，不进入 SSE 事件。PIN 有效期为 180 秒，可通过 v1 pairing API 轮换或撤销。
- 桌面生成的 `tetherly://pair?...` URI 包含地址、控制端口、PIN、设备名和可选 `device_id`。启用 self-hosted blind relay 时，URI 会附带 `relay` 与 `device_id`；只有桌面配置了非空 token 时才会附带 `relay_token`，即使同时有 LAN 地址也一样。Android 解析后把 token 保存到匹配的主机配置，重新扫码会按 `device_id` 更新已有主机。
- Relay 是盲转发：服务端解析有界的明文 `TRLY1 REGISTER` / `DIAL` / `ACCEPT` / `PING` 控制行，再桥接 Noise 加密的会话数据。legacy `host[:port]` listener 仍通过明文 TCP 发送控制行与共享 token；`v0.6.14` 与当前 `main` 的 `relay+tls://` listener/API 与 Desktop/Android wiring 已能保护这段传输，Control/Screen/Input/File 的 Noise IK 本地回归也已通过。仍缺 staging live drill/rollback、桌面/Android 实机互通验收。能监听 legacy 链路的攻击者可窃取长期共享 token，之后注册任意 device ID、替换相同 ID 的当前路由并造成路由劫持、拒绝服务或资源消耗；token 本身仍不能伪造 Noise 设备身份。token 配置可选，未配置时控制命令不做身份校验。强 token 不能抵御 legacy 链路监听；在 TLS 门禁完成前，relay 只应经受信任的加密网络/隧道访问，不能把裸 TCP 公网暴露视为安全部署。含 token 的二维码/链接也按敏感凭据传递；泄露后协调轮换服务端与所有客户端 token、撤销 PIN、重生成 QR 并重新配对。
- `relay_token` 目前不会从 `GET /api/v1/relay` 返回，UI 只显示是否已配置；日志、SSE 和错误响应不得包含 token 或 PIN。Relay metrics 也只报告计数，不报告凭据或载荷。
- PR #58 已落地 TLS client primitive：`RelayStream` 同时承载 plain/TLS，并实现 `SessionIo`；`connect_relay_tls` 只接受显式 `relay+tls://`，TLS 1.3 client 使用 rustls 标准 DNS/IP SAN 校验和 Mozilla roots，证书错误不会回落明文。后续 PR #61 / #63 / #65（已随 `v0.6.14` 打包）与 Wave 2 PR #78 进一步完善了双 listener、`run_relay_server_with_tls`、TLS 1.3 server PEM loader、`tetherly-relay --tls-listen/--tls-cert/--tls-key`、Desktop/Android 接线及回归测试；`relay_tls` 集成测试覆盖 TLS listener 登记、TLS↔TLS 双向二进制 bridge、TLS host↔legacy plaintext dialer 共享 rendezvous、TLS listener 拒绝明文、client no-downgrade，以及同一 TLS relay 上 Control/Screen/Input/File 四个真实 Noise IK session 的握手和 ping/pong。staging live drill / rollback、桌面 relay pair 和 Android relay-only 实机验收仍未完成，当前线上 relay 仍只能置于受信任加密网络/隧道后。
- Android 扫码器先做轻量前缀分类，最终由 Rust `parse_pair_uri` 严格校验 authority、端口、PIN、地址和 relay 字段；不支持的二维码会回退到手动输入。当前没有实体相机/真实配对设备证据，发布验收不能把 JVM parser/前端 E2E 当作实机证明。

## 代码与平台边界

- Android Standard 依赖 `MediaProjection` / `AccessibilityService`；Android Pro 通过 Shizuku UserService 使用系统输入注入、熄屏和虚拟显示。PR #66 已把 Pro 输入派发、Enter/Leave、Binder death、虚拟屏销毁和重连状态收敛到 `ProSessionCoordinator`，释放鼠标、键盘和多点触控状态并清空旧 session；CI 已覆盖中途 binder 失败、重复触摸、Enter 收口和释放顺序。远端 `Leave` 与 Binder 断开释放仍需实体 Shizuku 设备证据，Accessibility live-drag 离场时丢弃未执行手势，并在当前 continued stroke 完成后发送关闭段，避免指针滞留。
- macOS CoreAudio Process Tap / AudioQueue 是实时回调路径；PR #90（`62c6e70`）已在 `crates/tetherly-node/src/screen/audio.rs` 加入 CoreAudio RT ring buffer 以消除实时回调分配风险，但实体设备实时音频采样验证仍未完成，保留在 P3 取证队列。
- Android updater 通过 GitHub Releases、HTTPS host allowlist、重定向限制和 `SHA256SUMS` 校验下载 APK；PR #67 的取消/断网/截断/并发单测及 Android CI 已通过，实体设备验收仍未完成。
- `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 仍是大模块；没有清晰 ownership 边界时不做机械拆分。

## 已归档验证与现场证据（执行时快照）

### 2026-12-13 至 2026-12-16 Wave 0–4 与后续稳定化执行基线

- **Wave 0（`v0.6.14` 跨平台现场验证）：**
  - **Windows（`home-win`、`laptop-win`、`cucloud-win`）：** `verify_cross_platform_smoke.sh --win` 全部通过（每台 `19/19 PASS`），daemon 运行于 `LocalSystem` / Session 1，tray 交互/服务检查通过，`easytier-core` 与 `komari-agent` 保持完整。
  - **macOS（`mac-local`）：** 实机运行 `tetherly` PID `88191`、RSS ~22–23 MB、辅助功能 TCC 已授权、3 个对端在线；用户现场确认菜单栏 popover 在全屏 Chrome 应用上方直接渲染于全屏空间，不再切回桌面。
- **Wave 1（`fix/security-integrity-p0`，[PR #77](https://github.com/dengyie/tetherly/pull/77) — 已合入）：** squash SHA `984c281be61ea2d724d49b0c4afe5ad24045ebd0`，合入于 `2026-12-13T13:21:21Z`。加固 Windows `LocalSystem` AirPlay/updater、移动端 SHA-256/deep-link/iOS 密钥存储与 C-ABI 内存安全。GitHub CI runs `49113115685`（PR）与 `49113109219`（push）全部 7 项作业（`frontend`、`ubuntu-latest`、`windows-latest`、`macos-latest`、`android`、`ios`、`deny`）+ GitGuardian 通过。
- **Wave 2（`fix/core-relay-mobile-stability-p1`，[PR #78](https://github.com/dengyie/tetherly/pull/78) — 已合入）：** squash SHA `cb2bb2229576c5044ca9bcd34a8d18ddd35599ba`，合入于 `2026-12-13T14:45:37Z`。加固 relay、pairing/block 竞态、`screen_stream`、`bundle`、Cargo 平台 gating 与 Android Pro/encoder/MainActivity 稳定性。GitHub CI runs `49121828909`（PR）与 `49121822608`（push）全部 7 项作业 + GitGuardian 通过。
- **Wave 3（`fix/desktop-shell-frontend-p1`，[PR #79](https://github.com/dengyie/tetherly/pull/79) — 已合入）：** squash SHA `3fe344f4cdd7b86c2df914ef463777df74c40088`，合入于 `2026-12-13T15:48:56Z`。加固 Tauri IPC、SSE 重连与 Svelte 远程控制器。本地验证通过（`pnpm check` 0 errors/0 warnings、`pnpm test` 22 files / 213 tests、`cargo clippy -p tetherly-shell` 0 warnings、`cargo test -p tetherly-shell` 110 tests）；GitHub CI runs `49127020513`（PR）与 `49127008519`（push，其中失败的 `windows-latest` 在 `phase5.rs` 瞬时超时后重跑通过）全部 7 项作业 + GitGuardian 通过。
- **Wave 4（`chore/ci-deploy-hardening-and-status`，[PR #80](https://github.com/dengyie/tetherly/pull/80) — 已合入）：** squash SHA `f5e7582c47ad7382dcff2d76f6291fa7cda029d9`，合入于 `2026-12-13T16:15:52Z`。补充 CI 权限/版本锁定/门禁、`.dockerignore`、Windows/macOS 部署脚本加固（`%ProgramData%\Tetherly\updates`、`Get-DaemonAuthHeaders`、`ps_quote()`、macOS 原子替换与 viewer 校验 fail-closed）以及状态/计划文档同步。
- **后续稳定化（[PR #81](https://github.com/dengyie/tetherly/pull/81) — 已合入）：** squash SHA `dbc228a0b11f01d34fac455d09f15cb8c3dba92b`，合入于 `2026-12-14T00:26:13Z`。修复 macOS WKWebView 工具栏点击与移动端左键拖拽/DeviceAction 释放滞留。
- **框选与输入注入优化（[PR #85](https://github.com/dengyie/tetherly/pull/85) — 已合入并发布 `v0.6.16`）：** squash SHA `c88e1e063ef5ca1bee11a7e66dc6a5216bca9066`，合入于 `2026-12-16T09:53:08Z`（[`releases/v0.6.16.md`](releases/v0.6.16.md)，Release 于 `2026-12-16T10:24:21Z` 发布）。优化 Windows `SendInput` 退化快路径、三层滚轮合并与 macOS 采集降 IPC，并将工作区版本升至 `0.6.16`。
- **全面 Review P0–P2 根因修复（[PR #84](https://github.com/dengyie/tetherly/pull/84) & [PR #82](https://github.com/dengyie/tetherly/pull/82) — 已合入）：**
  - **PR #84**（squash SHA `a197b0136d45a73d22096b3256a9a562873a7cf8`）：拆分 macOS `/Applications/Tetherly Client.app` 与守护进程原子重签/`--help` preflight 替换、修复 `%ProgramData%\Tetherly` 父目录及句柄级 ACL、放行 AirPlay 默认写权限并封顶 RTP 缓冲、重构 iOS `MirrorSocketServer` 非阻塞唤醒管道与 `O_NONBLOCK` 清理，并加固部署脚本（支持 `< 0.6.16` 一跳升级）与 Action SHA pinning；GitHub 15/15 CI 通过。
  - **PR #82**（squash SHA `7cdab08c3a1e95e1e610ce647c6d9dc195bf6f77`）：重做桌面端鼠标按键位掩码与组合键状态追踪、修正焦点/平移收口、加固 `shelllog` 轮转失败退避并补齐悬浮手机窗冷启动切换队列；GitHub 15/15 CI 通过。
- **Android 稳定化波次（[PR #83](https://github.com/dengyie/tetherly/pull/83) — 已合入）：** commit `6ed769573cf460b23fac6f24cd69a3900f28576d`。加固 Android MediaProjection/PullMirror 授权状态机与同中继 `hostId` 区分、Pro 剪贴板专用 `HandlerThread` 消解三方死锁及非阻塞 `isReady()`/异步应用启动、ScreenEncoder/ProjectionService/Accessibility 生命周期与超时保护、`AndroidUpdater` 分代 `.part` 清理及 `.sha256` sidecar 缓存校验，并同步文档。
- **Wave 1 跨端能力与稳定性批次（`#86`–`#90` @ `62c6e70` — 已合入 `main`）：**
  - **PR #86**（`98cf671c5e7ea8e04abf5512f0a40b6e1198afec`）：加固 iOS ReplayKit 旋转与编码指令、补齐虚拟键盘、方向控制、`StreamTelemetryTracker` 与 `TetherlyIOSCoreTests`。
  - **PR #87**（`a6db8440e95ce4149f06fc129094a259c1e7b48d`）：修复 `tetherly-android` 无损 H.264/单调 generation/mirror 停止时序，新增控制通道 RTT（`tetherly_rtt_ms` / `nativeRttMs`）、网络切换唤醒（`tetherly_on_network_changed` / `nativeOnNetworkChanged`）及文件传输进度/取消（`tetherly_file_transfers_json`、`tetherly_cancel_file_transfer` / `nativeFileTransfersJson`、`nativeCancelFileTransfer`）C-ABI 与 JNI 契约及 `client_e2e` 回归。
  - **PR #88**（`70134fb9ecd317bbdc87cc7e203aa7ff7c2fb06a`）：加固 Android Pro 熄屏看门狗与显示指标、远控自动重连/缩放/状态 HUD、虚拟副屏应用选择器与收件箱 UI 及 JVM 单测。
  - **PR #89**（`9b58f27ea3c9bdfe1e091697c297722fdb23e295`）：补齐桌面/Tauri PhoneMirror 冻屏恢复/HUD/DPI 调整、远控多屏/HUD/快捷键、配对与 Relay TLS UX 及 SSE patch。
  - **PR #90**（`62c6e7019590b86e67a44f2c347ca02ac65f7a99`）：消除核心/节点 CI 偶发 flake、在 `screen/audio.rs` 落地 CoreAudio RT ring buffer 并加固 relay 边界与 updater 恢复。
- **Wave 2 移动 ABI 接线（已合入 `main`，PR #91–#92）：**
  - **Android（[PR #92](https://github.com/dengyie/tetherly/pull/92)，`eb38a2249fefaa722f51433d0ae4e810c1dff5a0`）：** 在 `NativeBridge.kt` 暴露 `FileTransferStatus`、`rttMs()`、`onNetworkChanged()`、`fileTransfers()`、`cancelFileTransfer()`，新增 `NetworkTransitionMonitor`/`NetworkTransitionPolicy`，接入 `RemoteDesktopActivity` RTT HUD 与 `MainActivity` 入站文件传输进度/取消，并补齐 JVM 单测。
  - **iOS（[PR #91](https://github.com/dengyie/tetherly/pull/91)，`8d04e76264f2a9fca84a2918d128303651cdde65`）：** 在纯 Foundation `TetherlyIOSCore` 补齐 `FileTransferStatus`/`FileTransferParser`、`formatRttLabel` 与 `NetworkPathTransitionPolicy` 及单测，并在 `TetherlyBridge`、`RemoteDesktopView` 与 `MainHubView` 接线 `NWPathMonitor`、RTT HUD 与文件传输进度/取消。
- **Wave 3 跨端可靠性与 53 项移动 C-ABI/JNI 批次（`#93`–`#97` @ `5741c50` — 已合入 `main`，`main` CI `49960972921`、`PR #97` 15/15 CI 通过）：**
  - **PR #93**（`77ac545b8da437ebad2f648d728a81940888030b`，Wave 3E iOS）：加固 ReplayKit UAF/OOM/EOF、音频中断恢复、远控重连、缩放平移手势、H.264 竞态与生命周期。
  - **PR #94**（`651b8689a0715a369c013443ea2dbc20213d57ac`，Wave 3D Android）：消除远控 H.264 轮询 CPU 空转、修复触控/IME/剪贴板/AudioFocus 竞态并补齐实时投屏编码控制。
  - **PR #95**（`40a892ebae92708055b095b5b5ed3ba36ada0c3c`，Wave 3C Mobile Rust）：加固存活探测与双向文件传输生命周期，导出 53 项 C-ABI + JNI 接口（含 `nativeSendFile`、`nativeSendHandoff`、`nativeSendMediaCommand`、`nativeRdSetAudioEnabled` 与双向 `nativeFileTransfersJson`）。
  - **PR #96**（`d86628bc705bd6b131519d2fcd3fd09ba9c20f1e`，Wave 3B Desktop/Tauri shell）：加固 Tauri ACL 与镜像关闭、对齐 IME/RD 行为、支持 OTP 一键复制与文件拖放路由。
  - **PR #97**（`5741c5013adc638e6fa9d96ac0bf29b8b15095d1`，Wave 3A Core/Crypto/Net/Node）：收敛 rekey/action 边界、加固文件通道与音频恢复并完善 blind-relay 回落。
- **Wave 4 移动发送/分享/Handoff/媒体/音频能力接线（已合入 `main`，PR #98–#99）：**
  - **iOS（[PR #98](https://github.com/dengyie/tetherly/pull/98)，`1baf9e3`）：** 接入 PR #95 对应 C-ABI 能力（出站文件发送与 `fileImporter`、URL handoff、媒体快捷指令、远控音频流开关及统一双向传输方向/进度展示）。
  - **Android（[PR #99](https://github.com/dengyie/tetherly/pull/99)，`320f4de`）：** 在 `NativeBridge.kt`、`NodeSession.kt`、`AndroidManifest.xml`、`ShareIntentPolicy.kt`、`MainActivity.kt`、`Prefs.kt` 与 `RemoteDesktopActivity.kt` 接入系统分享接收、多文件发送与暂存、URL Handoff、媒体快捷键与 `rdAudioEnabled` 开关，并补齐 `ShareIntentPolicyTest` / `InboxFilePolicyTest`。
- **Wave 5 全端深度加固与 56 项 C-ABI/JNI 批次（已合入 `main`，`90cf0ec`）：**
  - **PR #100（`7559fb8`，Track 5E iOS）：** 纯 iOS 可靠性与 UX 修复（`ConnectionPolicies.swift`、`RelayEndpointClassifier`、异步文件暂存、ReplayKit 回退、音频与 IME），验证 `swift test` **51/51**、`xcodebuild` 与 `SampleHandler.swift` 类型检查通过。
  - **PR #101（`58a7303`，Track 5D Android）：** 纯 Android 修复（出站暂存缓存 `OutboundStagedCacheTracker` 生命周期、解码恢复、外接鼠标键盘与编码策略、音频焦点与 Pro Shizuku 剪贴板/输入），验证 `:app:testDebugUnitTest` **166 tests** 与 `:app:assembleDebug` 通过。
  - **PR #102（`6160bf1`，Track 5C Mobile Rust）：** 将移动 C-ABI 扩展至 **56** 项导出符号（新增 `tetherly_take_handoffs_json`、`tetherly_media_state_json`、`tetherly_take_locate_events_json` 及对应 JNI `nativeTakeHandoffs`、`nativeMediaState`、`nativeTakeLocateEvents`），并加固 CI 与 release C-ABI 检查脚本（`scripts/verify-mobile-cabi.sh` 等）。
  - **PR #103（`4552dde`，Track 5B Desktop client & Tauri）：** 加固 offers/handoffs/QR/media/mirror 行为、确定性 `client/dist` 构建与 Tauri 最小权限 capabilities 拆分，验证 `pnpm test` **249/249**、Playwright E2E **18/18** 与 Tauri `cargo test` **123/123** 通过。
  - **PR #105（`90cf0ec`，Track 5A Core/Net/Node/CLI）：** 修复远控 idle-kill 竞态、新增 `MediaExecutor`、加固文件 cancel/resume 与 `bundle.rs` TOCTOU、补齐 AirPlay 退出清理钩子及 ADR-141 `tetherly_relay` plain/TLS 指标与 `tetherly relay status/config` CLI，验证 `tetherly-net` **72**、`tetherly-api` **46**、`tetherly-cli` **4**、`tetherly-node` **650+13+4** tests 通过。
- **Wave 6 桌面→移动端双向 Handoff / Media Now Playing / Locate 响铃对齐（推进中，未切 `v0.6.17` tag）：**
  - **Wave 6A（iOS，[PR #106](https://github.com/dengyie/tetherly/pull/106)，`fb484966dd73be6ca1db6994cd0ec778e3d3b8b0`，已合入 `main`）：** iOS Desktop→Mobile Handoff / Media Now Playing / Locate Alert 接线（`DesktopParityModels.swift`、`LocateAlertController.swift`、`TetherlyAudioSessionCoordinator`、`TetherlyBridge.swift`、`MainHubView.swift` 与 `ios/README.md`，GitHub 15/15 CI 通过，含 macOS `swift test` / `xcodebuild` / `SampleHandler.swift` 类型检查）。
  - **Wave 6B（Android，分支 `iter/w6-android-parity-docs`）：**
    - 在 `NativeBridge.kt` 声明 `nativeTakeHandoffs`、`nativeMediaState`、`nativeTakeLocateEvents` 并暴露安全包装（`takeHandoffsJson`/`takeHandoffs`、`mediaStateJson`/`mediaState`、`takeLocateEventsJson`/`takeLocateEvents`，未加载或异常时安全返回 `"[]"`/`""`）；
    - 新增纯 JVM `DesktopParityPolicy.kt`（`ReceivedHandoff`、`RemoteMediaState`、`MediaPlaybackState`、`LocateEvent.Start/Stop`、`LocateAlertState`、严格 `http://`/`https://` URL 校验、`BoundedNotificationIdPool`、`DesktopInboundCoordinator`）与 `DesktopParityPolicyTest.kt`；
    - 在 `NodeSession.kt` 轮询/消费三项入站通道并暴露 `receivedHandoffs`、`mediaState`、`activeLocateAlert` `StateFlow`，按 `handoff.id` 去重前台 `auto_open`，并在 `stop()` 重置瞬态 handoff/media/locate 状态及停响铃；
    - 在 `MainActivity.kt` 新增置顶 `LocateAlertBanner`（显示消息与「停止响铃」按钮）、入站 URL Handoff 卡片（「打开」/「忽略」+ 校验后前台单次 `auto_open`）与「桌面正在播放」`NowPlayingCard`（标题/艺人/专辑/进度/音量/静音与 `previous`/`play_pause`/`next`/`volume_down`/`volume_up`/`mute` 控制）；
    - 在 `ForegroundKeep.kt` 与 `AndroidManifest.xml`（`VIBRATE` 权限与未导出 `LocateStopReceiver`）实现后台 URL Handoff 通知（每条独立限容通知 ID、`ACTION_VIEW`）与基于 `AudioAttributes.USAGE_ALARM` + `RingtoneManager` fallback + `Vibrator`/`VibrationEffect` + 限幅计时器 + 「停止响铃」通知动作的查找手机响铃清理（点击停止、收到 `stop` 事件、超时、`NodeSession.stop()` 与 `onDestroy()` 全路径释放）；
    - 本地 `gradle :app:testDebugUnitTest :app:assembleDebug` 通过 **31 suites / 173 tests（0 failures / 0 errors / 0 skipped，含新增 `DesktopParityPolicyTest` 7 项测试）** 与 Debug APK 构建；实体 Android/iOS 设备硬件与 staging relay TLS E2E 仍 **OPEN**。
- **运维备注：** `mac-local` 主机当前仍存在过期 `gh auth`（401）以及 5 个未推送的旧 `v0.6.4` 提交（保持未动）。

### 历史快照（2026-12-11 至 2026-12-12）

- PR #42 已于 `2026-12-10T22:43:25Z` 合入，merge commit `f7080791535f321cda5eb7fe8c3ea4309c15ed4f`；main CI `48665221310` 全部成功。PR #42 的 push/PR CI `48662872252` / `48662882479` 也全部成功。
- PR #44 已合入，merge commit `5e364d4bf63da764c32bddfb532bfe5287325d51`；main CI `48683087888` 全部成功。PR #44 的 push/PR CI `48680591208` / `48680710329` 也全部成功。Windows CI 的原始失败已由节点级 H.264 debounce 修复清除。
- PR #45 版本同步 run `48688659665`（Windows attempt 2）/ PR CI `48688919500`、发布构建 main CI `48692672140`、tag CI `48695176646` 与 release workflow `48695176695` 均成功。首次 Windows attempt 的 `m1_6` 失败输出未保留 OTP 命中行，历史失败原因仍未定。代码检查确认原测试使用进程级 subscriber 扫描同一 `phase1` binary 的完整捕获内容；该范围允许并发用例日志进入断言，但不能证明那次失败由此造成。PR #46 后续 push run `48713435269` 与 PR run `48713656813` 的 Linux/Windows/macOS、Android、iOS、frontend、deny 和 GitGuardian 检查均成功；新增 `notify_privacy` 用例 Windows 1/1、调整后的 phase1 9/9。
- `v0.6.13` Release tag 与 15 项资产已核验。`SHA256SUMS` 的 GitHub API digest 为 `66d4400fb46a06b298b525d0d44045680625daeaae84692bc472265a9b6de2b1`，14 个条目全部匹配 API 对应资产 digest，清单自身 digest 也匹配。三台 Windows daemon 的 SHA-256 均为 `91c3783516e6e6afc03a53d9fd0dbd0f26ef82fdd0409097368f09ad4cb35572`，与 Release API 一致。
- 四端部署完成：Mac daemon PID `83860`（`2026-12-11 10:40:31 +08:00`；health `0.6.13`、3 live / 5 trusted peers），Tauri client `0.6.13`；bundle deep/strict codesign 通过并满足稳定 Designated Requirement `identifier "dev.tetherly.tetherly"`。换包前脚本验证了 Release daemon、viewer 和 DMG 的 SHA256。
- 三台 Windows daemon 均以 SYSTEM 运行，health 与 Tauri client 均为 `0.6.13`：`home-win` PID `25836`（启动 `2026-12-11T02:42:31Z`）、`laptop-win` PID `22232`（`02:49:11Z`）、`cucloud-win` PID `11560`（`02:56:26Z`）。Windows 保护进程在部署前后保持同一实例：home-win `easytier-core:5060`、`komari-agent:15100`、`verge-mihomo:35068`、`sshd:4160`；laptop-win `easytier-core:31208`、`komari-agent:7068`、`verge-mihomo:29784`、`sshd:33456`；cucloud-win `easytier-core:1072`、`komari-agent:6524`，没有运行 `verge-mihomo` 或 `sshd`。
- 部署后 `scripts/verify_cross_platform_smoke.sh` 对 home-win、laptop-win、cucloud-win 串行运行，三台均 `19/19`；覆盖 health、Mac 辅助功能与输入采集、Windows SYSTEM、输入策略恢复、Noise peer、双向 UTF-8/emoji 剪贴板、文件存储、屏幕端口、保护进程和内存。Smoke 临时改写剪贴板和 wheel speed 后完成恢复，wheel speed 恢复为 `1.2x`。
- smoke 与 health 不等于设备全覆盖：Android 实体相机扫码、relay-only 网络、Shizuku 断连释放、macOS 音频实时性和 updater 取消语义仍保留在当前队列。

## 历史合入证据（非当前队列）

- PR #53 `docs(net): record relay endpoint transport boundary` 已于 2026-12-11 合入 `main`，merge commit 为 `acc5505f87c7751928ca852406a3fdd333f6a59c`；PR workflow 两次 CI（原始 macOS 单测偶发失败后仅重跑失败 job）与合入后的 main CI `48833305972` 均全绿。
- PR #54 `docs: close out relay endpoint merge status` 已于 2026-12-11 合入 `main`，merge commit 为 `38effa4062268a3bfb662c55ebed856cdfe1d92d`；PR workflow 首次 Windows phase3 出现 4 个既有输入漫游超时，重跑失败 job 后七项全绿；合入后的 main CI `48842479578` 七项全绿。该 PR 只同步文档事实，没有产品代码、Release 资产或线上二进制变更。
- PR #55 `docs: record post-merge main baseline` 已于 2026-12-11 合入 `main`，merge commit 为 `c67cea0ced1501aac21a5a8e0ee77b9e88637ff9`；PR workflow 与合入后的 main CI `48851247198` 的 Ubuntu、macOS、Windows、Android、iOS、frontend、deny 七项全部成功。该 PR 只把 PR #54 之后的主线证据回写到权威文档，没有产品代码、Release 资产或线上二进制变更。
- PR #56 `docs: record final main CI baseline` 已于 2026-12-11 合入 `main`，merge commit 为 `355d1a747c4ba0d7b49ec7b7bf1ef43199b37b55`；其 PR 检查的第二次完整运行七项成功，第一次 Windows 运行记录 4 个既有 Android integration-test 时序失败，重跑后成功；合入后的 main CI `48860971124` 七项成功。该 PR 只回写 PR #55 合入后的最终 main 事实，没有产品代码、Release 资产或线上二进制变更。
- 原始 macOS 失败为 `instance_lock::tests::second_acquire_is_held_until_first_drops` 的一次性失败（582 passed / 1 failed）；本地专项 30 次、node library 5 次、PR workflow 重跑及 main CI 均通过，未修改产品代码，保留原始失败与重跑证据。
- 2026-12-13 长期队列代码批次：PR #71（Windows 文件夹续传：`write_tar` 校验目录 mtime/类型漂移、`scan_dir` 改用 `symlink_metadata`、接收端先关闭句柄再校验/删除 `.part`，merge `bbf87634d4c5464cd63c29d68b0511e150f651a5`）、PR #72（Android `Notify` 停止唤醒丢失修复、`ReceivedFile` 先入队再回 `FileDone`、client_e2e 并发/超时与 fake server 生命周期竞态修复，merge `fede89f3b2ee38396dbc6250682d43b732aa877c`）、PR #73（relay TLS listener 回滚与 token 脱敏集成测试 + `scripts/verify_relay_tls_staging.sh`，merge `28ed5bb3fbd58d149e5d3b5e40e286053c8f8244`）、PR #74（默认关闭的 CoreAudio 回调遥测 `TETHERLY_AUDIO_TELEMETRY=1`，merge `c6d23d359f9e157a453bc5f0638dd6224781c5b0`）均在 PR CI 七项全绿后合入。Windows SHA 原始失败在本地 80 次专项运行中未自然复现，PR #71 修复的是可确定性复现的目录漂移缺口，原始触发条件仍未被证明。
- PR #58 合入了 TLS client 依赖、`RelayStream` 与证书验证 fixture；本轮分支补齐了 server listener/共享 bridge primitive 和 CLI 证书加载，但没有跨端业务接线、发布资产或线上部署。线上 relay 仍只能置于受信任的加密网络/隧道后。

## 当前队列

1. **P1：relay TLS 迁移验收（OPEN / 未执行 live drill）。** 本地 `relay_tls` 与跨平台 CI 已通过（Wave 2 PR #78 进一步加固 `relay.rs`/`relay_tls.rs`/`verify_relay_tls_staging.sh`）；[`scripts/verify_relay_tls_staging.sh`](../scripts/verify_relay_tls_staging.sh) 已在 `mac-local` 通过语法检查，但 **relay TLS staging 现场演练（live drill）尚未执行**。仍需按 [runbook](../deploy/relay/README.md) 执行私有 staging 双监听、证书校验、旧客户端可信隧道兼容、TLS listener 回滚和重启恢复，再取得桌面与实体 Android relay-only 证据。产品客户端使用 Mozilla roots，staging 必须准备受信任证书。证据齐全前不发布此 TLS 变更或开放公网 listener；决策见 [ADR-141](adr/141-relay-transport-and-token-evolution.md)。
2. **P2：实体 Android/iOS 硬件 smoke / APK sideload 与真机配对/响应（OPEN / 未执行）。** Wave 1 PR #77、Wave 2 PR #78、PR #81、PR #83、Wave 4 PR #98/#99、Wave 5 PR #100/#101 与 Wave 6（[PR #106](https://github.com/dengyie/tetherly/pull/106) `fb48496` / `iter/w6-android-parity-docs`）已加固移动端完整性/deep-link/投屏授权状态机/Pro/encoder/MainActivity/Handoff/Media/Locate 响铃，但 **实体 Android 与 iOS 设备硬件 smoke / APK sideload 测试尚未执行**；有相机/无相机真机的相机权限拒绝、手动/深链 fallback、relay-only、保存、重启恢复、重扫更新、token 持久化与 Desktop→Mobile 实机 Handoff/Now Playing/Alarm 响铃仍缺设备证据。Rust parser、JVM/Swift tests、CI 不能代替实体设备验收。
3. **P2：Android Pro 输入释放（代码修复与 JVM 单测已合入/补齐，实体 Shizuku 设备验收仍 OPEN）。** PR #66 已落地 `ProSessionCoordinator` 共享释放出口（Wave 2 PR #78、PR #81 与当前稳定化波次进一步加固 Pro 死锁、按键/锁屏状态同步、`ACTION_POINTER_UP` 压感与输入/编码器退出路径），覆盖 held key、mouse button、multi-touch、远端 Leave、Enter 收口、Binder death、session supersession、虚拟屏销毁前释放和重连清零。剩余工作只针对实体 Shizuku/Pro 设备：复现 Binder death/session supersession 的真实注入顺序、确认 seat 恢复与重连不继承旧状态，并保留日志或录屏索引；若发现失败，再补红测试和最小修复。
4. **P3：Android updater 取消/断网（代码与 JVM 回归已加固，实体设备验收仍 OPEN）。** PR #67（及 Wave 1/2 与当前分代 `.part` 并发清理 / `.sha256` sidecar 缓存校验加固）已补齐单测；剩余为实体设备取消、断网、截断、重复点击、`.part` 清理、重试和安装前退出验收。保持 host allowlist、重定向限制、摘要校验与 sidecar 复验规则。
5. **P3：macOS CoreAudio / loopback 实时音频采样验证（OPEN / 未执行）。** PR #74 已加入默认关闭的无锁回调遥测（callback 间隔、pending PCM 峰值、drop/underrun 计数，停止时汇总日志），以 `TETHERLY_AUDIO_TELEMETRY=1` 开启；PR #90（`62c6e70`）进一步以无锁 `SpscByteRing` 与零分配格式转换替换实时回调里的堆分配与互斥锁，**CoreAudio / loopback 实体设备实时音频采样验证仍未执行**。没有可复核现场异常采样前不再调整回调热路径。
6. **P2：Windows 文件夹续传 SHA 失败调查（加固已合入，原始根因仍 OPEN）。** PR #71、Wave 2 PR #78、PR #90（`62c6e70` 规范化 `EntryKind::Dir` tar `mtime` 与指纹）与 Wave 5 PR #105（`90cf0ec` 加固 cancel/resume 与 `bundle.rs` TOCTOU）已持续加固目录漂移检测与续传竞争窗口，摘要校验未放宽。原始 CI 失败在本地 80 次运行中未复现，若 main CI 再次出现 `File("sha256")`，保留日志并对照两次 scan 元数据继续调查。
7. **维护性评估（已完成）：** 结论见 [ownership 审计](superpowers/specs/2026-12-12-large-module-ownership-audit.md)：`screen_stream.rs`、`store.rs` 保留现状；`RemoteDesktop.svelte` 只抽出偏好设置切片 `client/src/lib/remote/prefs.ts`（含 5 个单测），行为等价。

长期执行顺序、每阶段的代码入口、失败证据、设备前置条件、停止条件和发布门禁见 [`superpowers/plans/2026-12-11-long-term-review-and-repair.md`](superpowers/plans/2026-12-11-long-term-review-and-repair.md)。Relay 的公网部署边界须先满足传输机密性要求，再评估 token 协议演进。

## 文档权威层级

1. 实现、契约、测试、workflow 与脚本。
2. 本页 `STATUS.md` 与 [`INDEX.md`](INDEX.md) 当前导航。
3. `docs/releases/` 与 GitHub release/CI 作为不可回写的发布证据。
4. ADR 作为设计决策；实现不符合时必须更新决策或代码。
5. `DEVELOPMENT.md`、控制客户端、legacy map 和历史 review 作为背景材料，旧版本措辞不覆盖当前事实。

## 验证入口

以下是代码变更的完整回归入口；按影响面选择本地验证，跨平台检查由 CI 覆盖。纯文档变更检查 UTF-8/无 BOM、链接与 `git diff --check`；涉及知识库时另跑 vault `doc-check`。合入和发布门禁分别见长期计划。

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
(cd client && pnpm check && pnpm test)
for f in scripts/*.sh; do bash -n "$f"; done
git diff --check
```

Android Gradle tests are run by GitHub CI on JDK 17 (this checkout does not include a committed `gradlew` wrapper). On a configured machine with JDK 17, Android SDK, and Gradle 8.13, run:

```bash
gradle -p android :app:testDebugUnitTest :app:assembleDebug
gradle -p android :app:assembleRelease
```

Windows、Android/iOS 真机、macOS 音频权限和现场部署必须保留对应 CI/设备 health/readiness 证据。部署使用 `scripts/deploy.sh`，只允许从带 `SHA256SUMS` 的 GitHub Release 或已验证 staging 目录取产物；每台 Windows 主机需显式传 `--remote-host` 单独部署。部署前要求 `easytier-core` 与 `komari-agent`，其它受保护进程按主机配置记录；任何部署前已运行实例都必须在部署后保持相同 PID 与启动时间。完整规则见 [`DEVELOPMENT.md`](DEVELOPMENT.md#当前-windows-部署保护契约)。

## 相关入口

- [`INDEX.md`](INDEX.md) 文档地图
- [`DEVELOPMENT.md`](DEVELOPMENT.md) 开发与架构规则
- [`adr/141-relay-transport-and-token-evolution.md`](adr/141-relay-transport-and-token-evolution.md) relay 传输机密性、TLS 迁移和 token 演进决策
- [`releases/v0.6.16.md`](releases/v0.6.16.md) v0.6.16 发布说明（框选/拖拽输入注入深度优化与累积更新）
- [`releases/v0.6.15.md`](releases/v0.6.15.md) v0.6.15 发布说明
- [`releases/v0.6.14.md`](releases/v0.6.14.md) v0.6.14 tag、Release 与 Wave 0 跨平台现场核验
- [`releases/v0.6.13.md`](releases/v0.6.13.md) v0.6.13 tag、资产 digest 与四端部署归档
- [`releases/v0.6.12.md`](releases/v0.6.12.md) v0.6.12 历史发布与部署记录
- [`releases/v0.6.11.md`](releases/v0.6.11.md) v0.6.11 release 记录
- [`superpowers/plans/2026-12-11-review-and-deployment-iteration.md`](superpowers/plans/2026-12-11-review-and-deployment-iteration.md) 本轮 review、smoke 和待验收边界
- [`superpowers/plans/2026-12-11-long-term-review-and-repair.md`](superpowers/plans/2026-12-11-long-term-review-and-repair.md) 长期 review、取证、修复、合入和发布执行计划
