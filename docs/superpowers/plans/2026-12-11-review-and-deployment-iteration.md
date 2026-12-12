# Tetherly 2026-12-11 review、文档与跨平台验收迭代

> 本记录最初以 PR #38 合入后的 `main` `f97124d` / workspace `v0.6.11` 为代码基准，后续闭环已将 PR #39、PR #41、PR #42、PR #44 合入 main，并进入 `v0.6.13` 发布收口。当前状态、Release 与部署证据见 [`STATUS.md`](../../STATUS.md)；本计划记录 review 过程与本轮剩余验收，不覆盖当前事实入口。

## Review 结论

- `v0.6.11` 已是 main 的正式 release：PR #35 的桌面二维码/PIN 配对、Tauri 深链接/托盘入口和 Android CameraX + ZXing 扫码已合入；main CI `48589148982` 与 release workflow `48589181312` 成功。
- 配对 URI 的 direct LAN 路径和 relay-only 路径都由 Rust `parse_pair_uri` 严格校验。Kotlin 扫描器的 `startsWith("tetherly://pair")` 只是分类器，最终解析不会接受 `pairing` 等错误 authority；当前影响是错误二维码较早进入手动 fallback，而非绕过安全校验。
- Relay 是 blind TCP relay，但 token 是可选的服务级共享凭据：未配置 token 时控制命令无鉴权，因此公网部署必须显式配置强 token。桌面在 token 非空且 relay 启用时把 token 放进 QR URI，Android 会按 `device_id` 更新已保存主机并持久化 token，用于 REGISTER/DIAL/ACCEPT。该行为是当前协议的一部分，必须在三个二维码入口、开发手册和运维 SOP 中按敏感凭据披露；轮换 token 会重启 relay、断开现有隧道，并要求更新桌面配置、PIN 和 Android 扫码。一次性/设备级 token 属于后续兼容设计，不在本轮无迁移地改协议。
- Android parser/unit、前端 E2E 和 Rust relay 集成测试不能替代实体相机、权限拒绝、relay-only 网络和重启恢复验收；这些边界已回写 `STATUS.md` 的队列。

## 本轮实现改动

前端三个二维码入口（主配对弹窗、Overview、托盘 quick-pair）在 URI 实际包含 `relay_token` 时显示条件性共享凭据提醒；提醒不渲染 token 值，LAN-only URI 不显示。共用 `pairUriContainsRelayToken` 小 helper，不引入新的组件或协议。

`scripts/verify_cross_platform_smoke.sh` 将远程 PowerShell 调用统一改为 UTF-16LE `EncodedCommand`，避免 SSH 默认 shell 展开 `$variables` 或重写嵌套引号。数据目录自动探测、剪贴板恢复、health、进程审计、端口探测和受保护进程检查复用同一传输路径，脚本通过 `bash -n` 与 `git diff --check`。

## 已取得证据

- `cucloud-win`：自动探测数据目录，保护 `easytier-core,komari-agent`，`19/19`。
- `laptop-win`：`19/19`。
- `home-win`：`19/19`。
- Mac health smoke：通过；生产 smoke 按串行规则运行。
- PR #38 的 CI `48615613152` 七项均成功。**候选阶段快照**：PR #39 HEAD `560f704` 的两套 CI 当时已启动，前端、Android、iOS、deny 和 GitGuardian 已成功，三个原生 check 尚未终结；后续 PR #39/#41 与 main 的完整 CI 结果见下方“后续闭环”。
- **候选阶段现场快照**：Mac `0.6.10` / PID `16886`；home-win `0.6.11` / PID `2956` / SYSTEM；laptop-win `0.6.10` / PID `28844` / SYSTEM；cucloud-win `0.6.10` / PID `11236` / SYSTEM。home-win 的 `0.6.11` 来源未确认，不能归因于本轮部署。部署前更新后的快照见下方“后续闭环”。
- **候选阶段本地验证记录**：`38d95b7` 的 `pnpm build:ci` 通过（19 个测试文件、190 项测试、构建后 `client/dist` 无漂移），Playwright E2E 6/6 通过；`cargo test --workspace --locked`、fmt、clippy、shell syntax 与 `git diff --check` 通过。当时 GitHub 候选 HEAD CI 尚未启动；该门禁随后已由 PR #39/#41 与 main CI 结果闭合。

## 合入与部署门禁

1. **完成**：文档、二维码凭据提示、smoke 脚本兼容性修复与 UTF-8 无 BOM 检查已完成。
2. **完成**：本地前端、Playwright、Rust workspace、fmt、clippy、shell syntax 和 diff 检查通过；跨平台远端结果见 PR 与 main CI 记录。
3. **完成**：PR #39、PR #41 与 PR #42 已合入 main；最近一次代码基线为 merge commit `f708079`，`v0.6.12` tag 仍指向发布 commit `206f1ac`。
4. **完成（v0.6.12 阶段）**：GitHub Release `v0.6.12` 发布 15 项资产并完成该轮部署；逐台历史 evidence 保留在下方 v0.6.12 closeout。
5. **仍未验证**：Android 实体配对、relay-only 网络、Shizuku 断连释放及 macOS 音频实时性等设备验收；发布报告需保留未验证边界。

## v0.6.13 H.264 修复与发布收口

- main CI `48674880272` 的 Windows job 在 `runtime::screen_stream::wave2_track1_tests::wait_screen_h264_chunk_packs_and_triggers_keyframe_request` 失败；562 个 node 测试通过，失败点是 `try_recv()` 未收到预期 `KeyframeRequest`。
- 根因是进程级 `OnceLock<Mutex<HashMap<usize, u64>>>` 用 `Arc<Shared>` 裸地址作 Node 身份；Node 销毁后旧地址记录保留，地址复用时在 500ms debounce 窗口内误抑制新 Node 的 keyframe 请求。
- PR #44 将 timestamp 放入 `Shared::screen_h264_last_keyframe_request_ms`，用原子 CAS 保持每 Node 的 500ms 去重，并新增独立 Node 边界测试。PR 两套 CI `48680591208` / `48680710329` 和 main CI `48683087888` 全绿；本地 node 583/583、phase5 41/41。
- `v0.6.13` 版本同步、tag、15 项资产 digest、Mac/三台 Windows 部署与 smoke 已完成，详细发布证据在 [`../releases/v0.6.13.md`](../../releases/v0.6.13.md)。

## 后续闭环（PR #41/#42 与 v0.6.12）

- PR #41 将普通 UI handler timeout 的测试构建值从 100 ms 提至 1 s；生产仍为 25 s，504 timeout 单测仍保留。`cargo test -p tetherly-node --lib --locked` 582 项通过，fmt 与 `git diff --check` 通过。
- PR #41 merge commit `206f1ac23ea283f6542512f624842ff6d4f32fab` 已进入 main；PR CI `48639571620` / `48639699158` 与 main CI `48642591491` 均成功。
- `v0.6.12` tag object `dcd37909ad79ff8f1807fd60bad14b71e1085f31` 指向该 merge commit。GitHub Release 于 `2026-12-10T21:26:14Z` 发布；workflow `48646378509` 的 build、bundle、publish jobs 全部成功，共发布 15 件资产（含 `SHA256SUMS`，见 [`releases/v0.6.12.md`](../../releases/v0.6.12.md)）。
- 2026-12-11 部署前只读快照显示 Mac `0.6.10`、home-win `0.6.11`、laptop-win 与 cucloud-win `0.6.10`，Windows health 均 healthy。尚无 v0.6.12 线上部署证据；部署后需按主机逐个记录版本、PID/start time、保护进程、health/readiness 与 smoke。
- tag push CI `48646378523` 的 Linux 失败是 `m8_1_relay_full_duplex_mobile_mirror_and_remote_control` 在 `tests/phase5.rs` 将 action 发到尚未 attached 的 input channel。Release workflow `48646378509` 已成功；两条 workflow 的结论彼此独立。
- 该测试通过屏幕流收到 H.264 后就发送 DeviceAction；屏幕与输入是不同 relay stream，屏幕帧不能证明 input 已 attach。接收端 `accept_input` 在创建 input channel、发送初始 Enter 后才进入 `controlling`。测试等待匹配 session 到达 `controlling`，5 秒内未到时输出状态快照；没有改生产代码。
- PR #42 旧 HEAD 的 push CI `48656855577` 又暴露 `m6_5_remote_session_screen_failure_returns_to_idle` 的清理时序：Linux 在 session slot 已清空后立即读取输入座位，观测到 `Remote` 并失败；同一 SHA 的 PR 事件 CI `48656927983` 成功。`receive_remote_session_close` 先清 slot，再由 `exit_session_for_peer` 恢复座位；与此同时 controller 可能已经通过 45719 发送 Enter，屏幕 Start 随后才被拒绝。测试对 session slot 与座位恢复分别等待，并修正了“没有 Enter 落地”的旧注释。本地 `cargo test -p tetherly --test phase5 --locked` 为 41 passed / 0 failed；更新后的 PR push/PR CI 与合入后的 main CI 均通过。
- PR #42 在两套更新后 CI `48662872252` / `48662882479` 全绿后，以 merge commit `f7080791535f321cda5eb7fe8c3ea4309c15ed4f` 合入 main；main CI `48665221310` 七项全绿。PR #42 仅修改 `tests/phase5.rs` 和文档，没有改生产运行时代码。
- **v0.6.12 线上部署完成**：Mac daemon `/Applications/Tetherly.app` 与 Tauri client `/Applications/Tetherly Client.app` 均为 `0.6.12`；daemon PID `9248`（`2026-12-10T22:58:07Z`），health `ok=true`，codesign 与稳定 Designated Requirement 校验通过。home-win daemon PID `18776`（`22:58:53Z`）、laptop-win PID `35944`（`22:35:45Z`）、cucloud-win PID `9992`（`22:35:00Z`）；三台均 SYSTEM、health `0.6.12`，Windows daemon SHA-256 `bc78739b…a28a40` 与 Release asset digest 一致，Windows client 均为 `0.6.12`。
- home-win 部署前后 `easytier-core` PID `5060`、`komari-agent` PID `15100`、`verge-mihomo` PID `35068` 与 `sshd` 服务 PID `4160` 的进程身份保持不变。部署后 home-win、laptop-win、cucloud-win 的 `scripts/verify_cross_platform_smoke.sh` 分别 `19/19`，串行执行；剪贴板内容和 wheel speed 均经脚本恢复。
- 最新四端事实与未覆盖的 Android/音频/更新取消实机项见 [`STATUS.md`](../../STATUS.md)。

## v0.6.13 最终收口

- `main` 发布构建 commit 为 `1a2155fac7c16618993fbc8c1fd6eff9652753a1`；annotated tag object `bba8274360d57cc14eb4172326ec41fbf4373128` 指向该 commit。GitHub Release 于 `2026-12-11T02:29:51Z` 发布 15 项资产。
- 发布 workflow `48695176695`、tag CI `48695176646`、发布 commit main CI `48692672140` 全部通过。`SHA256SUMS` digest 与 GitHub API 一致，14 项 manifest hash 全部逐项匹配 Release API。
- Mac daemon PID `83860`、client `0.6.13`，health 和稳定签名校验通过。Windows `home-win` PID `25836`、`laptop-win` PID `22232`、`cucloud-win` PID `11560` 均为 SYSTEM；health/client `0.6.13`，daemon SHA-256 与 release asset 匹配。每台主机原有受保护进程 PID 与启动时间保持不变。
- Windows smoke 串行运行：`home-win`、`laptop-win`、`cucloud-win` 各 `19/19`。Smoke 恢复本地 wheel speed `1.2x` 与剪贴板状态。
- PR #45 首次 Windows CI 的 OTP 隐私测试失败输出没有保留命中的日志行，历史根因无法确认。原测试在并行 `phase1` integration-test binary 中安装进程级全局 tracing subscriber 并扫描整个捕获缓冲，因而可能接收到同一进程其他用例的日志。跟进将双节点通知 ingest 回归移入独立 `notify_privacy` binary；本地和 Windows 独立用例通过。此修复隔离测试捕获范围，不改变生产日志路径。全工作区 cargo test、fmt、clippy 和 diff check 已通过；新增隐私用例 1/1、调整后的 phase1 9/9。PR #46 push/PR run `48717411565`/`48717417000` 与合入后的 main CI `48719068003` 的全平台检查已通过；merge commit 为 `e5f4be6`。
- 未结项仍是实体 Android 相机/relay-only/Shizuku 断连、Android updater 取消与离线语义，以及 macOS 音频实时性取证；详见 [`STATUS.md`](../../STATUS.md)。

> **后续边界勘误（2026-12-11）：** 本记录早期将“公网 relay 配置强 token”作为部署要求；当前代码核查确认 `TRLY1` 控制行和共享 token 仍走明文 TCP，强 token 不能抵御链路监听。现行部署边界以 [`STATUS.md`](../../STATUS.md) 和 [`deploy/relay/README.md`](../../../deploy/relay/README.md) 为准：在传输加密落地前，relay 只能放在可信加密网络或隧道后。
