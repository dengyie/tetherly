# Tetherly 当前状态

> 这是仓库唯一的当前事实入口。维护于 2026-12-12；`v0.6.13` 由 PR #45 合入 main 的 `1a2155fac7c16618993fbc8c1fd6eff9652753a1` 构建、发布并部署到 Mac 与三台 Windows 主机。tag、15 项 Release 资产及 digest 核验、四端 health、Windows SYSTEM 与保护进程连续性、三台 `19/19` smoke 均已闭环。PR #44 的 H.264 keyframe debounce 修复保持每节点 500ms 契约；PR #46 只隔离 OTP 日志回归测试的全局 tracing 捕获，不改运行时代码；PR #47 文档 closeout、PR #48 长期 review 基线、PR #49 main closeout 和 PR #50 relay 传输决策均已合入 main。PR #52、PR #53、PR #54、PR #55、PR #56、PR #58、PR #59、PR #61、PR #62、PR #63、PR #64、PR #65、PR #66、PR #67、PR #68 与 PR #69 已合入 `main`；当前 main HEAD 为 PR #69 文档 closeout 的 squash merge commit `f41383ddad34cfc5c9b93795f7f54afbdeed3861`；此前 PR #68 文档与部署门禁 closeout merge 为 `bd0df7111840566f30f8042a975fa334c64b6c3a`；此前 PR #67 Android updater 并发取消修复 merge 为 `f78e74f30e9c89aa10932989df3c2bb68eb42df0`；PR #66 Android Pro 输入释放 merge 为 `22ac1516dfe8dd168003f2970cca17e43cbeb0e9`；PR #64 文档合入 commit 为 `67f4325f2249a0b5c86028c181c9228760db133e`；PR #63 产品合入 commit 为 `2110bbac3f324c4f07da72f034dba63816f013cb`，TLS 功能基线仍为 PR #61 的 `49330a3e225b79b6d7ae90057d41e5d7975d055d`。PR #58 的两套 workflow（push `48883158435`、pull request `48883170057`）15 项检查全部通过；PR #59 与 PR #61 的两套 workflow 也全部通过；PR #61 合入后的 main CI `48916524708` 的 Ubuntu、macOS、Windows、Android、iOS、frontend、deny 七项检查全部成功。当前事实以实现、契约、CI、Release 与现场证据为准；本页只作权威摘要。

> **最近主线变更（PR #69）：** PR #69 已将 PR #68 合入后的 main 基线同步到权威文档，squash merge commit 为 `f41383ddad34cfc5c9b93795f7f54afbdeed3861`；合入后的 main CI `48973280784` 正在运行。此前 PR #68 已将 relay staging/runbook、post-merge 状态和剩余 TODO 文档合入 `main`，merge commit 为 `bd0df7111840566f30f8042a975fa334c64b6c3a`；此前 PR #67 Android updater 并发取消修复已合入 `main`，merge commit 为 `f78e74f30e9c89aa10932989df3c2bb68eb42df0`；它收紧下载取消、断网、响应截断、重复触发、`.part` 清理和双击并发状态机，并补齐 Android 单测。PR #66 Android Pro 输入释放 merge 为 `22ac1516dfe8dd168003f2970cca17e43cbeb0e9`；PR #65 的四通道 TLS Noise 回归 merge 为 `371d993c3f3ada37aa4f8a227b7d06374b097dba`；PR #67 合入后的 main CI `48961764410`、PR #68 合入后的 main CI `48968240898`、PR #69 合入后的 main CI `48973280784`、PR #66 合入后的 main CI `48960439034`、PR #65 合入后的 main CI `48948794787` 和 PR #64 合入后的 main CI `48943552244` 均已成功。PR #67、PR #68 与 PR #69 均没有新增 Release 资产或线上部署；updater 代码与 CI 回归已完成，但取消/断网真机证据仍未完成；Android Pro 的 Shizuku 实机断连/会话替换证据、relay staging rollback、桌面/Android relay 实机验收仍未完成；下文凡写“当前线上”仍指 `v0.6.13` 基线。

## 项目目标与边界

Tetherly 是 LAN 优先的个人多设备互联运行时：Rust daemon 负责加密对端会话、本机鉴权控制面和跨平台媒体/输入能力；桌面与移动客户端提供配对、键鼠漫游、远程桌面、文件、剪贴板、通知和移动投屏。迭代顺序固定为：先保证既有能力的正确性、鉴权、资源上界和故障恢复，再做体验或模块化改进；ADR 与长篇历史流水不能替代已实现的代码和测试。

## 当前版本与发布事实

| 项目 | 当前事实 |
|---|---|
| `main` workspace 版本 | `0.6.13`；`Cargo.toml`、`Cargo.lock`、`client/package.json`、`client/src-tauri/tauri.conf.json` 一致；Android `versionName` 从 workspace 版本注入 |
| `main` 源码基线 | 当前 HEAD `f41383ddad34cfc5c9b93795f7f54afbdeed3861`（PR #69 文档 closeout 合入；PR #68 文档与部署门禁 closeout merge 为 `bd0df711`；此前 PR #67 Android updater 并发取消修复 merge 为 `f78e74f`；PR #66 Android Pro 输入释放为 `22ac151`；PR #65 四通道 TLS Noise 回归为 `371d993`，文档基线为 PR #64 的 `67f4325`，产品基线为 PR #63 的 `2110bba`）；TLS 功能基线为 `49330a3e225b79b6d7ae90057d41e5d7975d055d`（PR #61），workspace 版本仍为 `0.6.13`，尚未形成 TLS Release 资产 |
| 最新发布构建 | `v0.6.13` 的发布构建 commit `1a2155fac7c16618993fbc8c1fd6eff9652753a1`；PR #45 同步 Cargo、Tauri、Android 与客户端版本并补齐发布文档；此前 PR #39、#41、#42、#44 的可靠性与安全修复均已合入 |
| 最新 tag | `v0.6.13`，annotated tag object `bba8274360d57cc14eb4172326ec41fbf4373128`，指向发布构建 commit `1a2155fac7c16618993fbc8c1fd6eff9652753a1` |
| 最新 GitHub Release | [`v0.6.13`](https://github.com/dengyie/tetherly/releases/tag/v0.6.13)，于 `2026-12-11T02:29:51Z` 发布；release workflow `48695176695` 与 tag CI `48695176646` 全部成功，共 15 项资产（14 个安装/运行产物 + `SHA256SUMS`） |
| main / PR CI | PR #63 relay TLS wiring、PR #64 文档同步、PR #65 四通道 TLS Noise 回归、PR #66 Android Pro 输入释放、PR #67 Android updater 并发取消修复和 PR #68 文档/部署门禁 closeout 均已合入；当前 main HEAD 为 `bd0df71`，产品代码的最新功能 merge 仍为 PR #67（Android updater），Android Pro merge 为 PR #66（`22ac151`），TLS/relay 测试证据 merge 为 PR #65（`371d993`）。PR #63–#67 的 push/PR workflow 均通过；PR #64 合入后的 main CI `48943552244`、PR #65 合入后的 main CI `48948794787`、PR #66 合入后的 main CI `48960439034`、PR #67 合入后的 main CI `48961764410`、PR #68 合入后的 main CI `48968240898` 和 PR #69 合入后的 main CI `48973280784` 已记录。PR #59 的文档 closeout 与合入后的 main CI `48894754115` 作为上一轮证据保留；更早的 PR #50、#49、#48、#47、#46 及发布构建 CI 作为历史证据保留 |
| CI 时序修复 | tag run `48646378523` 的 Linux `phase5` 中 `m8_1_relay_full_duplex_mobile_mirror_and_remote_control` 在 input attach 前发送 action；PR #42 测试等待匹配 session 到 `controlling`。PR #42 旧 HEAD 的 push run `48656855577` 又在 `m6_5_remote_session_screen_failure_returns_to_idle` 观察到 `Remote` 座位；同 SHA 的 PR run `48656927983` 成功。根因是会话槽清空与输入泵恢复座位是两个异步步骤；测试现在分别等待 session slot 清空与座位返回 `Local`。本地 phase5 为 41/41，PR #42 两套 CI 和合入后的 main CI 全部成功；只改测试，无生产运行时代码变更 |
| H.264 keyframe debounce 修复 | main CI `48674880272` 的 Windows `cargo test --workspace --locked` 暴露 `wait_screen_h264_chunk_packs_and_triggers_keyframe_request`：进程级裸地址去重表在 Node 地址复用时误抑制请求。PR #44 将时间戳移入 `Shared` 的原子字段，并以 CAS 保持每节点 500ms 去重；新增独立实例回归测试。PR #44 两套 CI 与 main CI `48683087888` 全绿；本地 node 583/583、phase5 41/41 |
| OTP 日志隐私回归测试隔离 | PR #45 首次 Windows CI 的 `m1_6_logs_do_not_contain_otp_digits` 失败输出没有保留命中的日志行，因此无法据此判断是日志泄露还是测试捕获范围干扰。旧测试在并行的 `phase1` binary 中安装进程级全局 tracing subscriber，并扫描整个捕获缓冲；同进程其他用例的日志有机会进入断言范围。通知 ingest 当前只记录 `uid`、`app_id`、`has_otp` 等元数据。PR #46 将双节点回归移入独立 `notify_privacy` integration-test binary，在 subscriber 安装成功后经通知会话和 ingest 路径检查日志；push/PR run `48717411565`/`48717417000` 与合入后的 main CI `48719068003` 的全平台检查均通过。 |
| 本轮配对功能 | PR #35 / `2a1e85c` 已合入：桌面二维码/PIN 配对、Tauri 深链接与托盘入口、Android CameraX + ZXing 离线扫码和一步自动配对 |
| 本轮修复 | PR #41 将测试构建的普通 UI handler timeout 从 `100 ms` 提高到 `1 s`，避免双层 loopback HTTP 测试被本机调度抖动击穿；生产 timeout 仍为 `25 s`，既有 HTTP 504 超时测试保留 |
| 本轮脚本改动 | `scripts/verify_cross_platform_smoke.sh` 的 PowerShell `EncodedCommand` 兼容性修复；已在三个 Windows 节点 smoke 验证 |
| 当前发布与部署 | `v0.6.13` 已发布并部署到 Mac、`home-win`、`laptop-win`、`cucloud-win`；四端 daemon/client health 版本均为 `0.6.13`。Release digest、进程身份与 smoke 证据见 [`releases/v0.6.13.md`](releases/v0.6.13.md) |

## 运行面与接口

默认端口：Loopback UI/API `45716`、Control `45717`、File `45718`、Input `45719`、Screen `45720`，自建 blind relay `45721`。健康探针是无需 token 的 `GET /api/v1/health`；其余 `/api/v1/*` 按 Read / Write / Admin token tier 鉴权，事件流是 `GET /api/v1/events` SSE。旧 `/api/*` 路由是迁移历史，不能作为新开发入口。

## 配对、PIN 与中继安全边界

- 初次配对使用活节点的短期 8 位 PIN；PIN 只在 SPAKE2/Argon2id 流程中使用，不进入 SSE 事件。PIN 有效期为 180 秒，可通过 v1 pairing API 轮换或撤销。
- 桌面生成的 `tetherly://pair?...` URI 包含地址、控制端口、PIN、设备名和可选 `device_id`。启用 self-hosted blind relay 时，URI 会附带 `relay` 与 `device_id`；只有桌面配置了非空 token 时才会附带 `relay_token`，即使同时有 LAN 地址也一样。Android 解析后把 token 保存到匹配的主机配置，重新扫码会按 `device_id` 更新已有主机。
- Relay 是盲转发：服务端解析有界的明文 `TRLY1 REGISTER` / `DIAL` / `ACCEPT` / `PING` 控制行，再桥接 Noise 加密的会话数据。`v0.6.13` 线上路径和 legacy `host[:port]` listener 仍通过明文 TCP 发送控制行与共享 token；当前 main 的 `relay+tls://` listener/API 与 Desktop/Android wiring 已能保护这段传输，Control/Screen/Input/File 的 Noise IK 本地回归也已通过。仍缺 staging rollback、桌面/Android 实机互通验收。能监听 legacy 链路的攻击者可窃取长期共享 token，之后注册任意 device ID、替换相同 ID 的当前路由并造成路由劫持、拒绝服务或资源消耗；token 本身仍不能伪造 Noise 设备身份。token 配置可选，未配置时控制命令不做身份校验。强 token 不能抵御 legacy 链路监听；在 TLS 门禁完成前，relay 只应经受信任的加密网络/隧道访问，不能把裸 TCP 公网暴露视为安全部署。含 token 的二维码/链接也按敏感凭据传递；泄露后协调轮换服务端与所有客户端 token、撤销 PIN、重生成 QR 并重新配对。
- `relay_token` 目前不会从 `GET /api/v1/relay` 返回，UI 只显示是否已配置；日志、SSE 和错误响应不得包含 token 或 PIN。Relay metrics 也只报告计数，不报告凭据或载荷。
- PR #58 已落地 TLS client primitive：`RelayStream` 同时承载 plain/TLS，并实现 `SessionIo`；`connect_relay_tls` 只接受显式 `relay+tls://`，TLS 1.3 client 使用 rustls 标准 DNS/IP SAN 校验和 Mozilla roots，证书错误不会回落明文。本轮进一步把 relay server 控制面和 bridge 泛化为异步 transport，新增 `run_relay_server_with_tls` 双 listener 入口、共享 host/pending/semaphore/metrics/shutdown 状态、TLS 1.3 server PEM loader，以及 `tetherly-relay --tls-listen/--tls-cert/--tls-key` 配置。`relay_tls` 集成测试现覆盖 TLS listener 登记、TLS↔TLS 双向二进制 bridge、TLS host↔legacy plaintext dialer 共享 rendezvous、TLS listener 拒绝明文、client no-downgrade，以及同一 TLS relay 上 Control/Screen/Input/File 四个真实 Noise IK session 的握手和 ping/pong（本地 `8/8` 通过）。`relay_register` / `relay_dial` / `relay_accept` 已统一返回 `RelayStream` 并按 endpoint 选择明文或 TLS；Desktop relay 注册/接收与 Android 控制、Screen、Input、File 子通道已接线，配对 URI、SavedHost 和桌面配置会保留并校验 `relay+tls://`。relay API 的 TLS register→dial→accept implementation path 二进制回归和四通道 Noise IK 本地回归已通过；staging rollback、桌面 relay pair 和 Android relay-only 实机验收仍未完成。这组改动尚未形成 Release，当前线上 relay 仍只能置于受信任加密网络/隧道后。
- Android 扫码器先做轻量前缀分类，最终由 Rust `parse_pair_uri` 严格校验 authority、端口、PIN、地址和 relay 字段；不支持的二维码会回退到手动输入。当前没有实体相机/真实配对设备证据，发布验收不能把 JVM parser/前端 E2E 当作实机证明。

## 代码与平台边界

- Android Standard 依赖 `MediaProjection` / `AccessibilityService`；Android Pro 通过 Shizuku UserService 使用系统输入注入、熄屏和虚拟显示。PR #66 已把 Pro 输入派发、Enter/Leave、Binder death、虚拟屏销毁和重连状态收敛到 `ProSessionCoordinator`，释放鼠标、键盘和多点触控状态并清空旧 session；CI 已覆盖中途 binder 失败、重复触摸、Enter 收口和释放顺序。远端 `Leave` 与 Binder 断开释放仍需实体 Shizuku 设备证据，Accessibility live-drag 离场时丢弃未执行手势，并在当前 continued stroke 完成后发送关闭段，避免指针滞留。
- macOS CoreAudio Process Tap / AudioQueue 是实时回调路径；当前实现会在 tap 回调中构造临时 buffer、扩展 pending PCM 并切出音频块。它有实时线程分配风险，当前没有设备丢帧证据，仍是 P3 取证队列。
- Android updater 通过 GitHub Releases、HTTPS host allowlist、重定向限制和 `SHA256SUMS` 校验下载 APK；检查/下载取消和断网语义仍需 Android CI/真机证据。
- `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 仍是大模块；没有清晰 ownership 边界时不做机械拆分。

## 本轮验证与现场证据

- PR #42 已于 `2026-12-10T22:43:25Z` 合入，merge commit `f7080791535f321cda5eb7fe8c3ea4309c15ed4f`；main CI `48665221310` 全部成功。PR #42 的 push/PR CI `48662872252` / `48662882479` 也全部成功。
- PR #44 已合入，merge commit `5e364d4bf63da764c32bddfb532bfe5287325d51`；main CI `48683087888` 全部成功。PR #44 的 push/PR CI `48680591208` / `48680710329` 也全部成功。Windows CI 的原始失败已由节点级 H.264 debounce 修复清除。
- PR #45 版本同步 run `48688659665`（Windows attempt 2）/ PR CI `48688919500`、发布构建 main CI `48692672140`、tag CI `48695176646` 与 release workflow `48695176695` 均成功。首次 Windows attempt 的 `m1_6` 失败输出未保留 OTP 命中行，历史失败原因仍未定。代码检查确认原测试使用进程级 subscriber 扫描同一 `phase1` binary 的完整捕获内容；该范围允许并发用例日志进入断言，但不能证明那次失败由此造成。PR #46 后续 push run `48713435269` 与 PR run `48713656813` 的 Linux/Windows/macOS、Android、iOS、frontend、deny 和 GitGuardian 检查均成功；新增 `notify_privacy` 用例 Windows 1/1、调整后的 phase1 9/9。
- `v0.6.13` Release tag 与 15 项资产已核验。`SHA256SUMS` 的 GitHub API digest 为 `66d4400fb46a06b298b525d0d44045680625daeaae84692bc472265a9b6de2b1`，14 个条目全部匹配 API 对应资产 digest，清单自身 digest 也匹配。三台 Windows daemon 的 SHA-256 均为 `91c3783516e6e6afc03a53d9fd0dbd0f26ef82fdd0409097368f09ad4cb35572`，与 Release API 一致。
- 四端部署完成：Mac daemon PID `83860`（`2026-12-11 10:40:31 +08:00`；health `0.6.13`、3 live / 5 trusted peers），Tauri client `0.6.13`；bundle deep/strict codesign 通过并满足稳定 Designated Requirement `identifier "dev.tetherly.tetherly"`。换包前脚本验证了 Release daemon、viewer 和 DMG 的 SHA256。
- 三台 Windows daemon 均以 SYSTEM 运行，health 与 Tauri client 均为 `0.6.13`：`home-win` PID `25836`（启动 `2026-12-11T02:42:31Z`）、`laptop-win` PID `22232`（`02:49:11Z`）、`cucloud-win` PID `11560`（`02:56:26Z`）。Windows 保护进程在部署前后保持同一实例：home-win `easytier-core:5060`、`komari-agent:15100`、`verge-mihomo:35068`、`sshd:4160`；laptop-win `easytier-core:31208`、`komari-agent:7068`、`verge-mihomo:29784`、`sshd:33456`；cucloud-win `easytier-core:1072`、`komari-agent:6524`，没有运行 `verge-mihomo` 或 `sshd`。
- 部署后 `scripts/verify_cross_platform_smoke.sh` 对 home-win、laptop-win、cucloud-win 串行运行，三台均 `19/19`；覆盖 health、Mac 辅助功能与输入采集、Windows SYSTEM、输入策略恢复、Noise peer、双向 UTF-8/emoji 剪贴板、文件存储、屏幕端口、保护进程和内存。Smoke 临时改写剪贴板和 wheel speed 后完成恢复，wheel speed 恢复为 `1.2x`。
- smoke 与 health 不等于设备全覆盖：Android 实体相机扫码、relay-only 网络、Shizuku 断连释放、macOS 音频实时性和 updater 取消语义仍保留在当前队列。

## 本轮合入证据

- PR #53 `docs(net): record relay endpoint transport boundary` 已于 2026-12-11 合入 `main`，merge commit 为 `acc5505f87c7751928ca852406a3fdd333f6a59c`；PR workflow 两次 CI（原始 macOS 单测偶发失败后仅重跑失败 job）与合入后的 main CI `48833305972` 均全绿。
- PR #54 `docs: close out relay endpoint merge status` 已于 2026-12-11 合入 `main`，merge commit 为 `38effa4062268a3bfb662c55ebed856cdfe1d92d`；PR workflow 首次 Windows phase3 出现 4 个既有输入漫游超时，重跑失败 job 后七项全绿；合入后的 main CI `48842479578` 七项全绿。该 PR 只同步文档事实，没有产品代码、Release 资产或线上二进制变更。
- PR #55 `docs: record post-merge main baseline` 已于 2026-12-11 合入 `main`，merge commit 为 `c67cea0ced1501aac21a5a8e0ee77b9e88637ff9`；PR workflow 与合入后的 main CI `48851247198` 的 Ubuntu、macOS、Windows、Android、iOS、frontend、deny 七项全部成功。该 PR 只把 PR #54 之后的主线证据回写到权威文档，没有产品代码、Release 资产或线上二进制变更。
- PR #56 `docs: record final main CI baseline` 已于 2026-12-11 合入 `main`，merge commit 为 `355d1a747c4ba0d7b49ec7b7bf1ef43199b37b55`；其 PR 检查的第二次完整运行七项成功，第一次 Windows 运行记录 4 个既有 Android integration-test 时序失败，重跑后成功；合入后的 main CI `48860971124` 七项成功。该 PR 只回写 PR #55 合入后的最终 main 事实，没有产品代码、Release 资产或线上二进制变更。
- 原始 macOS 失败为 `instance_lock::tests::second_acquire_is_held_until_first_drops` 的一次性失败（582 passed / 1 failed）；本地专项 30 次、node library 5 次、PR workflow 重跑及 main CI 均通过，未修改产品代码，保留原始失败与重跑证据。
- PR #58 合入了 TLS client 依赖、`RelayStream` 与证书验证 fixture；本轮分支补齐了 server listener/共享 bridge primitive 和 CLI 证书加载，但没有跨端业务接线、发布资产或线上部署。线上 relay 仍只能置于受信任的加密网络/隧道后。

## 当前队列

1. **P1：relay TLS 迁移验收（代码已合入，部署仍被阻断）。** PR #69 合入后的 main CI `48973280784`、PR #68 合入后的 main CI `48968240898`、PR #67 main CI `48961764410`、PR #66 main CI `48960439034` 与 PR #65 main CI `48948794787` 均七项检查全绿；`relay_tls` 8/8 覆盖证书校验、no-downgrade、双 listener bridge，以及 Control/Screen/Input/File Noise IK。可执行的 systemd staging 双监听、证书权限、health/metrics、旧客户端可信隧道兼容、错误证书、关闭 TLS listener 回滚和重启恢复步骤已写入 [`deploy/relay/README.md`](../deploy/relay/README.md)，但尚未在现场执行。剩余工作是按该 runbook 留存 staging 证据，再做真实桌面 pairing 和 Android relay-only pairing。全部留存连接、回滚和重启恢复证据前，继续保持公网 TLS Release/部署关闭；生产 relay 仍只通过可信加密网络或隧道访问。决策与矩阵见 [ADR-141](adr/141-relay-transport-and-token-evolution.md) 和 [relay TLS 子计划](superpowers/plans/2026-12-11-relay-tls-transport.md)。
2. **P2：Android 真机配对。** 需要有相机和无相机设备，覆盖相机权限拒绝、手动/深链 fallback、relay-only、保存、重启恢复、重扫更新和 token 持久化。Rust parser、JVM tests、Android CI 仅作为代码证据，不能代替设备验收。
3. **P2：Android Pro 输入释放（代码修复已合入，设备验收仍开放）。** PR #66 已落地 `ProSessionCoordinator` 共享释放出口，覆盖 held key、mouse button、multi-touch、远端 Leave、Enter 收口、Binder death、session supersession、虚拟屏销毁前释放和重连清零；PR #66 的 Android CI 与 main CI `48960439034` 已通过。剩余工作只针对实体 Shizuku/Pro 设备：复现 Binder death/session supersession 的真实注入顺序、确认 seat 恢复与重连不继承旧状态，并保留日志或录屏索引；若发现失败，再补红测试和最小修复。
4. **P3：Android updater 取消/断网。** PR #67 已修复并发取消、断网、响应截断、重复触发和 `.part` 清理状态机，并通过 Android CI `48961764410`；合入后的 main CI `48968240898` 记录了本次文档 closeout 的跨平台门禁；剩余是至少一台实体 Android 设备上的取消、断网、重试和安装前状态证据。保持 GitHub host allowlist、重定向限制和校验规则，若真机发现新失败再补红测试和最小修复。
5. **P3：macOS CoreAudio 实时性取证。** 尚无丢帧/underrun 的设备证据。先测 callback 间隔、pending PCM 峰值、drop/underrun 和 CPU；没有可复核异常前不改回调热路径或启动音频重写。
6. **维护性评估：** `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 只做 ownership 和测试边界评估；不以文件长度作为拆分理由。只有存在明确独立责任、回归边界和行为等价证据时，才做单一垂直切片。

长期执行顺序、每阶段的代码入口、失败证据、设备前置条件、停止条件和发布门禁见 [`superpowers/plans/2026-12-11-long-term-review-and-repair.md`](superpowers/plans/2026-12-11-long-term-review-and-repair.md)。Relay 的公网部署边界须先满足传输机密性要求，再评估 token 协议演进。

## 文档权威层级

1. 实现、契约、测试、workflow 与脚本。
2. 本页 `STATUS.md` 与 [`INDEX.md`](INDEX.md) 当前导航。
3. `docs/releases/` 与 GitHub release/CI 作为不可回写的发布证据。
4. ADR 作为设计决策；实现不符合时必须更新决策或代码。
5. `DEVELOPMENT.md`、控制客户端、legacy map 和历史 review 作为背景材料，旧版本措辞不覆盖当前事实。

## 验证入口

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
(cd client && pnpm check && pnpm test)
for f in scripts/*.sh; do bash -n "$f"; done
git diff --check
```

Android Gradle tests are run by GitHub CI on JDK 17. The current local machine has JDK 25 and this checkout does not include an executable `gradlew` wrapper, so local Android Gradle tests are unavailable here. On a configured Android development machine with Gradle 8.9, run:

```bash
cd android
gradle :app:testDebugUnitTest
gradle :app:assembleRelease
```

Windows、Android/iOS 真机、macOS 音频权限和现场部署必须保留对应 CI/设备 health/readiness 证据。部署使用 `scripts/deploy.sh`，只允许从带 `SHA256SUMS` 的 GitHub Release 或已验证 staging 目录取产物；每台 Windows 主机需显式传 `--remote-host` 单独部署。部署前要求 `easytier-core` 与 `komari-agent`，其它受保护进程按主机配置记录；任何部署前已运行实例都必须在部署后保持相同 PID 与启动时间。完整规则见 [`DEVELOPMENT.md`](DEVELOPMENT.md#当前-windows-部署保护契约)。

## 相关入口

- [`INDEX.md`](INDEX.md) 文档地图
- [`DEVELOPMENT.md`](DEVELOPMENT.md) 开发与架构规则
- [`adr/141-relay-transport-and-token-evolution.md`](adr/141-relay-transport-and-token-evolution.md) relay 传输机密性、TLS 迁移和 token 演进决策
- [`releases/v0.6.13.md`](releases/v0.6.13.md) v0.6.13 tag、资产 digest 与四端部署状态
- [`releases/v0.6.12.md`](releases/v0.6.12.md) v0.6.12 历史发布与部署记录
- [`releases/v0.6.11.md`](releases/v0.6.11.md) v0.6.11 release 记录
- [`superpowers/plans/2026-12-11-review-and-deployment-iteration.md`](superpowers/plans/2026-12-11-review-and-deployment-iteration.md) 本轮 review、smoke 和待验收边界
- [`superpowers/plans/2026-12-11-long-term-review-and-repair.md`](superpowers/plans/2026-12-11-long-term-review-and-repair.md) 长期 review、取证、修复、合入和发布执行计划
