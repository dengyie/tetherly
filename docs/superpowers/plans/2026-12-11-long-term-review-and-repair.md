# Tetherly 长期 Review 与修复执行计划

> 本计划从当前 `main` HEAD `f41383d`（PR #69 文档 closeout；PR #68 基线 `bd0df71`；PR #67 产品基线 `f78e74f`；PR #67 Android updater 并发取消修复合入；PR #66 Android Pro 输入释放为 `22ac151`；PR #65 四通道 TLS Noise 回归为 `371d993`；PR #63 relay TLS wiring merge 为 `2110bba`）和 TLS 功能基线 `49330a3`（PR #61；包含 PR #59、PR #58、PR #56、PR #55、PR #54、PR #53 与 PR #52）以及 workspace `v0.6.13` 继续执行。它是执行顺序和验收门槛，不覆盖当前事实；当前事实只写入 [`docs/STATUS.md`](../../STATUS.md)。

**目标：** 在不扩张产品边界的前提下，按风险优先级持续验证并修复 Tetherly 的协议安全、Android 真机链路、输入释放、更新恢复和音频实时性问题，并让每一轮代码、测试、CI、发布和知识库记录保持一致。

**架构：** `docs/STATUS.md` 是唯一当前事实入口，`docs/DEVELOPMENT.md` 是设计与开发规则，ADR 只记录决策，发布文档只保存不可回写的发布证据。每个工程阶段都先建立可复现证据，再写失败回归测试，再做最小根因修复；没有设备或性能证据时只记录 `Manual-required` 或测量任务，不提前改协议或实时路径。

**技术栈：** Rust workspace（core/net/node/api）、Svelte 5 + Tauri 2、Android Kotlin/Compose + JNI、macOS CoreAudio/CoreGraphics、GitHub Actions、GitHub Release、Obsidian 文档治理脚本。

## 全局约束

- 当前 `origin/main` HEAD 为 `f41383ddad34cfc5c9b93795f7f54afbdeed3861`（PR #69 文档 closeout；PR #68 基线为 `bd0df7111840566f30f8042a975fa334c64b6c3a`；PR #67 产品基线为 `f78e74f30e9c89aa10932989df3c2bb68eb42df0`；PR #67 Android updater 并发取消修复 merge；PR #66 Android Pro 输入释放 merge 为 `22ac1516dfe8dd168003f2970cca17e43cbeb0e9`；PR #65 四通道 TLS Noise 回归 merge 为 `371d993c3f3ada37aa4f8a227b7d06374b097dba`；PR #64 文档同步 merge 为 `67f4325f2249a0b5c86028c181c9228760db133e`；PR #63 产品 merge 为 `2110bbac3f324c4f07da72f034dba63816f013cb`），TLS 功能基线为 `49330a3e225b79b6d7ae90057d41e5d7975d055d`（PR #61），发布 tag 仍为 `v0.6.13`，发布构建 commit 为 `1a2155fac7c16618993fbc8c1fd6eff9652753a1`；PR #64 合入后的 main CI `48943552244`、PR #65 合入后的 main CI `48948794787`、PR #66 合入后的 main CI `48960439034`、PR #67 合入后的 main CI `48961764410`、PR #68 合入后的 main CI `48968240898` 和 PR #69 合入后的 main CI `48973280784` 已记录，尚未生成新 Release 或部署。
- 主工作树 `/Users/mango/project/tetherly` 受保护；功能工作在独立分支或 worktree，合并前必须先 rebase 最新 `main`。
- Obsidian vault `/Users/mango/Library/Mobile Documents/iCloud~md~obsidian/Documents/obsidian-note` 只在 `master` 直接修改。
- 所有文档和代码使用 UTF-8、无 BOM；文档变更必须通过 `python3 .local/bin/doc-check`。
- 生产部署只接受带 `SHA256SUMS` 的 GitHub Release 或已验证 staging 产物；未完成现场证据时不得升级生产版本。
- 不把历史 OTP 测试失败归因为日志泄露或 tracing 竞争，除非重新取得命中日志和可复现证据。
- 不因模块行数或历史 TODO 机械重构；每次重构必须有 ownership、独立测试边界和行为不变证据。

## 阶段 0：事实和文档闭环

**文件：**

- 修改：`docs/STATUS.md`
- 修改：`docs/DEVELOPMENT.md`
- 修改：`docs/INDEX.md`（只有文档地图需要变化时）
- 修改：`Note/Project/tetherly/tetherly 开发文档.md`
- 修改：`00.MOC/AI-DOC-ROUTER.md`
- 修改：`00.MOC/routers/projects.md`
- 修改：`00.MOC/项目索引.md`

- [x] **步骤 1：核对主线事实。** 初始 review 基线为 `9a805c4defd56094523277ba28aeaebdd59c6910` / CI `48812029927`；PR #53 产品切片收口为 `acc5505f87c7751928ca852406a3fdd333f6a59c` / CI `48833305972`；PR #58 TLS client 收口为 `fab71ffbd4b2a68458f6cf6566d3968b22942eec` / PR checks `48883158435` / `48883170057`；PR #59 文档 closeout 合入为 `260bbcca4d8dab4b530713190510bbe6a9b01e2a` / PR checks `48892474002` / `48892541453`；合入后 main CI `48894754115` 的七项检查全部成功。
  - PR #47 的 `6f766a3` / `48723512971` 保留为上一轮文档 closeout 证据，不再作为当前基线。
- [x] **步骤 2：更新当前状态摘要。** 在既有 PR #46–#56 事实基础上加入 PR #58 TLS client merge `fab71ff`、PR #59 文档 closeout merge `260bbcc`、PR #61 TLS server merge `49330a3`、各轮 push/PR checks 与合入后 main CI `48916524708`；发布 tag 仍明确指向 `1a2155f`，PR #58 与 PR #61 均不生成发布资产。
- [x] **步骤 3：把长期队列写成执行表。** 每项包含风险等级、代码入口、前置设备或权限、失败证据、验收命令、停止条件和“允许发布/不允许发布”结论。
- [x] **步骤 4：同步四个 Obsidian canonical 入口。** 速读只保留当前基线、最新 merge、CI、发布状态和队列指针；历史流水保留原文但标记为历史。
- [x] **步骤 5：验证文档闭环。** 在仓库运行 `git diff --check`；在 vault 运行 `python3 .local/bin/doc-check`；确认 vault 分支为 `master` 且工作树干净。
- [x] **步骤 6：合入主线并确认合入后 CI。** PR #50、PR #52、PR #53、PR #54、PR #55、PR #56、PR #58、PR #59、PR #61、PR #62、PR #63、PR #64、PR #65、PR #66、PR #67 与 PR #68 已合入 `main`；当前 main HEAD 为 PR #68 文档/部署门禁 closeout merge `bd0df7111840566f30f8042a975fa334c64b6c3a`；PR #67 Android updater 产品 merge 为 `f78e74f30e9c89aa10932989df3c2bb68eb42df0`；PR #66 Android Pro 输入释放 merge 为 `22ac1516dfe8dd168003f2970cca17e43cbeb0e9`；PR #64 文档同步 merge 为 `67f4325f2249a0b5c86028c181c9228760db133e`；PR #63 relay TLS wiring merge 为 `2110bbac3f324c4f07da72f034dba63816f013cb`，TLS 功能基线仍为 `49330a3e225b79b6d7ae90057d41e5d7975d055d`；PR #63、PR #64、PR #65、PR #66 与 PR #67 的 push/PR checks 全部成功；PR #68 合入后的 main CI `48968240898`、PR #64 合入后的 main CI `48943552244`、PR #65 合入后的 main CI `48948794787`、PR #66 合入后的 main CI `48960439034` 和 PR #67 合入后的 main CI `48961764410` 均已成功。PR #58、PR #61、PR #62、PR #63、PR #64、PR #65、PR #66、PR #67 与 PR #68 均没有生成 TLS Release 资产或线上二进制部署。

## 阶段 1：relay token 风险决策

**代码与文档入口：** `crates/tetherly-net/src/relay.rs`、`crates/tetherly-node/src/uihttp/v1/devices_mesh.rs`、`crates/tetherly-android/src/qr.rs`、Android pairing storage、`deploy/relay/README.md`、`docs/adr/140-mobile-projection-and-remote-control.md`。

- [x] **步骤 1：建立当前协议矩阵。** `crates/tetherly-net/src/relay.rs` 显示 REGISTER/DIAL/ACCEPT 都复用一个可选服务级 token；字段以 ASCII 明文写入 TCP，未配置 token 时校验恒为通过。配对 URI 在 `crates/tetherly-node/src/uihttp/v1/devices_mesh.rs` 生成，Android `SavedHost.relay_token` 持久化；现有 loopback 测试覆盖有 token/错 token/无 token和桥接。
- [x] **步骤 2：确认威胁边界。** 被动链路监听可取得 token 并重放；token 可让攻击者占用任意 device ID 路由、发起 dial/accept，导致连接劫持/拒绝服务/资源消耗。Noise 的身份验证独立阻止伪造受信任设备身份，但 Noise 不覆盖 relay 控制行。强 token 不解决明文传输问题。
- [x] **步骤 3：写传输与凭据兼容性决策。** [ADR-141](../../adr/141-relay-transport-and-token-evolution.md) 已拍板：公网第一阶段采用显式 TLS 入口和双端口迁移，保持 `TRLY1` 语义，不做明文降级；第一阶段不引入设备级/一次性 token。PR #58 已完成 client-side TLS fixture 与证书/主机校验，PR #61 已完成 server fixture、共享 bridge、旧客户端互通和严格 PEM loader；滚动升级、staging 和回滚仍是业务迁移前置条件。
- [x] **步骤 4：验证当前边界。** `cargo test -p tetherly-net --locked relay::tests -- --nocapture`：13/13 通过；PR #61 的初始 `relay_tls` integration tests 7/7 通过，另有 relay CLI 3/3 通过；当前 `relay_tls` 已扩展为 8/8。它们确认 token 验证、共享 listener/bridge、证书校验和 no-downgrade；四通道 Noise IK 的本地互通回归现已补齐，但仍不证明公网部署已完成。

**阶段 1 当前状态：** 决策已完成并随 PR #50 合入 `main`，session I/O 由 PR #52 合入，endpoint parser 由 PR #53 合入，TLS client primitive/fixture/security baseline 由 PR #58 合入 `fab71ff`，TLS server listener/shared bridge、严格 PEM loader 和 relay CLI 配置由 PR #61 合入 `49330a3`。该切片通过 13 个 relay unit、8 个 TLS integration（含四通道 Noise IK 本地回归）、3 个 relay CLI 测试以及 `cargo deny`；PR #63 跨平台检查全部通过；PR #63 合入后的 main CI `48940217229` 已通过（Windows Android E2E 失败 job 重跑后成功）；PR #64 合入后的 main CI `48943552244` 和 PR #65 合入后的 main CI `48948794787` 均已成功。`relay_*` API 接线、Desktop/Android transport wiring 和四通道 Noise IK 本地回归已完成；staging rollback 和现场证据仍未实现。在 staging rollback 和现场证据通过前，不开放公网监听，也不生成新的发布资产。

### 阶段 1.1：TLS relay 传输实现

**子计划：** [`2026-12-11-relay-tls-transport.md`](2026-12-11-relay-tls-transport.md)。代码入口涉及 relay stream 的 I/O 生命周期、session 的 cancellation-safe reader、服务端双监听共享状态、desktop pairing URI、Android SavedHost 和部署配置。

- [x] **步骤 1：确认 stream 边界。** relay server 的控制面和桥接当前仍固定使用 `TcpStream`；client-side `RelayStream` 已能承载 plain/TLS。`session.rs` 的 `SessionIo` 由 direct TCP 和 TLS client 共用，而 direct TCP 的 `ActiveSession` 仍通过 `OwnedReadHalf::try_read` 保留 tagged-frame 的非阻塞合并路径；server 泛化仍可能影响 `select!` 取消与帧合并语义。
- [x] **步骤 2：明确兼容切片。** 子计划保留 `TcpStream::into_split` 作为 direct/plain 的实现，TLS `RelayStream` 走 Tokio generic split；现有 `TaggedReader` partial header/body state 与 `ActiveSession` 继续非泛型，并通过 duplex-stream 测试证明 cancellation/surplus-byte 行为。
- [x] **步骤 3：先完成通用 session I/O 与回归。** `SessionIo` 已承载 plain TCP 和 TLS client stream；`BufferedTcpReader` 对 generic async halves 采用立即 `poll_read`，并以 partial header、partial body、coalesced frame 三项回归锁定 cancellation/排空语义。公开 relay API、Desktop/Android transport wiring 与四通道 Noise IK 本地回归已完成；staging 和实机验收仍未完成，因此本步骤不代表完整 TLS relay 已可用。
- [x] **步骤 4：补齐 TLS server fixture 与共享 relay bridge。** PR #61 让同一 relay state 同时承载 plain 与 TLS listener，并保持控制 parser、限流、超时、shutdown 和 bridge 语义一致；TLS↔TLS、TLS↔legacy rendezvous、TLS listener 明文拒绝和严格 PEM loader 均有回归。PR #61 已 rebase、review、全平台 CI 并合入 `main`；Release、staging 和实机门禁仍未完成。
- [x] **步骤 5：贯通 Android/Desktop transport wiring。** `relay+tls://` 会显式保留在桌面配置、pairing URI、Android `SavedHost` 和重连/子通道路径；公开 API、配置校验、证书错误/no-downgrade 和 transport regression 已通过。四个 relay channel 的真实 Noise session 已有本地回归；保存/重启/重扫实机验收与回滚仍属于后续门禁。
- [ ] **步骤 6：跨平台验收后再进入部署。** Workspace、deny、Android、iOS 和 desktop CI 全绿后，按 [`deploy/relay/README.md`](../../deploy/relay/README.md) 的 systemd runbook 在 staging 执行 TLS 新端口→旧可信入口并行→错误证书/no-downgrade→TLS 回滚→重启恢复顺序；真 Android relay-only 与桌面互通仍需实机证据。文档已经补齐，现场执行和证据归档仍是未完成项。

## 阶段 2：Android 真机配对验收

**代码与证据入口：** `android/app/`、`crates/tetherly-android/src/qr.rs`、`client/` pairing flows、`docs/STATUS.md`。

- [ ] **步骤 1：建立设备矩阵。** 记录设备型号、Android 版本、相机能力、权限状态、LAN/relay-only 网络、APK 版本和测试日期；矩阵文件只记录非敏感设备信息。
- [ ] **步骤 2：执行有相机流程。** 实体相机扫码 → 保存主机 → 连接 → 关闭并重启应用 → 恢复连接；记录 pairing URI 类型、设备 ID 匹配、relay token 是否持久化和错误提示。
- [ ] **步骤 3：执行无相机 fallback。** 在无相机设备上验证手动输入/深链接 fallback，错误 authority、端口、PIN、缺 direct/relay 地址必须被 Rust parser 拒绝。
- [ ] **步骤 4：执行权限与网络边界。** 分别拒绝相机权限、使用 relay-only、断开 LAN，再重复保存、连接和重启恢复；保存可复核日志、截图或录屏索引。
- [ ] **步骤 5：判定。** JVM parser、Android CI 和前端 E2E 只能作为辅助证据；缺实体设备或网络证据时标记 `Manual-required`，不宣称 Android 配对完成，也不触发 release。

## 阶段 3：Android Pro 输入释放

**当前状态（2026-12-12）：** PR #69 已合入 `main`（merge `f41383d`）；PR #68 已合入 `main`（merge `bd0df71`）；PR #67 已合入 `main`（merge `f78e74f`），updater 代码与 CI 回归已完成但真机取消/断网证据仍开放；PR #66 已合入 `main`（merge `22ac151`），共享协调器和 CI 回归已完成；本阶段只剩实体 Shizuku/Pro 设备对 Binder death、session supersession、远端 Leave 和重连状态的验收。

**代码入口：** Shizuku Binder/service manager、`ProInputDispatcher`、Accessibility live-drag、`RemoteInputCmd::Leave` 和 disconnect cleanup。

- [x] **步骤 1：先运行现有回归。** PR #66 的 Android workflow 已运行 `:app:testDebugUnitTest` 与 assemble debug；PR #67 的 Android workflow 已覆盖 updater 单测与 assemble debug；main CI `48961764410` 的 Android job 成功。本机 checkout 没有可用 Gradle wrapper，不重复宣称本地 Gradle 证据。
- [ ] **步骤 2：执行受控断连场景。** 真机或可控 Binder stub 依次覆盖 held key、held mouse button、active multi-touch、远端 Leave、Binder death 和 session supersession；每项验证 key up、button up、touch cancel/stroke close、seat 恢复和重新连接不继承旧状态。
- [ ] **步骤 3：若失败先写红测试。** 测试必须记录注入顺序，例如在 in-flight `ACTION_DOWN` 返回前不得发送 `ACTION_CANCEL`；不得直接在 cleanup 分支加延迟掩盖竞态。
- [x] **步骤 4：最小修复并回归。** PR #66 已把共享释放出口和串行化边界收敛到 `ProSessionCoordinator`，补齐 Enter、Binder death、虚拟屏销毁前释放、重复触摸和中途失败回归；PR #66 workflow 与 main CI `48960439034` 通过。实体设备证据仍缺失，继续保留 `Manual-required`。

## 阶段 4：Android updater 取消与断网

**代码入口：** Android updater transport、`.part` 文件状态机、GitHub Release 下载和 SHA-256 校验。

- [x] **步骤 1：补可控 transport。** PR #67 在 updater 的连接、响应体读取、取消和文件状态边界补齐了可控测试入口，覆盖取消前、下载中、响应截断、校验前和重复触发；测试断言任务状态与 `.part` 清理。
- [x] **步骤 2：先验证失败行为。** PR #67 的 Android 单测覆盖断网、截断响应、取消、重复触发、双击并发和失败后的重试状态；确认失败不会把 `.part` 识别为有效 APK 或显示安装成功。
- [x] **步骤 3：实施最小修复。** PR #67 只收紧 updater 状态机、清理和并发入口，保持 GitHub host allowlist、重定向限制、版本选择和 `SHA256SUMS` 校验规则不变；main CI `48961764410` 的 Android job 通过。
- [ ] **步骤 4：现场验收。** 在至少一台实体 Android 设备重复取消、断网、截断、重试和安装前退出；没有设备证据时结论保持 `Manual-required`，不改变发布门禁措辞。

## 阶段 5：macOS CoreAudio 实时性取证

**代码入口：** macOS tap/AudioQueue callback、pending PCM 缓冲、音频块发送和现有音频 phase 测试。

- [ ] **步骤 1：增加测量而非优化。** 记录 callback 间隔、临时 buffer 分配次数、pending PCM 峰值、underrun/drop 计数、CPU 占用和持续运行时长；测量默认关闭或采样，不能把日志写入实时回调热路径。
- [ ] **步骤 2：取得现场基线。** 在授权的 macOS 音频设备上持续运行，至少保留一段稳定输入和高负载输入的可复核数据；没有设备证据时保持现状。
- [ ] **步骤 3：只在测得问题后修复。** 若出现丢帧、underrun 或调度抖动，先写能复现峰值/丢帧的回归测试，再考虑预分配或环形缓冲；没有测量结果不得进行大规模音频重写。
- [ ] **步骤 4：验证实时路径。** 运行 macOS CI/音频测试、workspace tests、clippy，并复查 callback 中无新增阻塞 I/O、锁等待或无界增长。

## 阶段 6：维护性评估与渐进拆分

**候选模块：** `crates/tetherly-node/src/runtime/screen_stream.rs`、`crates/tetherly-node/src/store.rs`、`client/src/lib/components/RemoteDesktop.svelte`。

- [ ] **步骤 1：为每个候选模块画 ownership 表。** 记录状态拥有者、输入/输出接口、测试边界、跨线程共享字段和变更热点；没有清晰边界的模块暂缓拆分。
- [ ] **步骤 2：选择单一垂直切片。** 只拆出一个可独立测试的 feature 子模块，保持协议、API、日志和 wire 行为不变；禁止为了减少行数移动代码。
- [ ] **步骤 3：建立等价证据。** 拆分前后运行相关单测、契约测试、前端检查、workspace tests 和 diff review；若 review 噪声大于维护收益则回滚该拆分计划。

## 每轮合入与发布门禁

- [ ] 功能分支基于最新 `main`，提交只包含本轮目标和对应文档证据。
- [ ] 代码修复有可复现失败证据；修复后重新运行同一证据链和最小回归集。
- [ ] 本地至少通过：

  ```bash
  cargo test --workspace --locked
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  (cd client && pnpm check && pnpm test)
  for f in scripts/*.sh; do bash -n "$f"; done
  git diff --check
  ```

- [ ] CI、设备、Release digest、health、进程连续性和 smoke 证据齐全后，才允许合入 `main`。
- [ ] 生产发布只从带 `SHA256SUMS` 的 Release 取产物；部署后按主机记录版本、PID/start time、保护进程、health/readiness、smoke 和回滚资产。
- [ ] 代码、仓库文档和四个 Obsidian canonical 入口同步完成后，重新运行仓库检查与 vault `doc-check`，再报告该阶段状态。
