# Tetherly 当前状态

> 这是仓库的唯一“当前事实”导航页。维护于 2026-12-10，按远端 `main` 的 workspace `v0.6.6`、commit `27bd59df8ad30f2337bc00680033a279525cbcd3` 建立基线。该提交包含 v0.6.6 之后的 Windows MSI 短路径与 verbatim 路径修复。本轮修复以此为基线；合入 main 后仍没有对应的新发布 tag。代码、契约、CI/release workflow 和 tag 是事实来源；本页负责把它们收敛成可执行的项目入口。

## 项目目标与边界

Tetherly 是一个局域网优先的个人多设备互联运行时：以 Rust daemon 为核心，通过加密的对端会话、受鉴权的本机回环控制面和跨平台客户端，提供设备配对、键鼠漫游、远程桌面、文件传输、剪贴板/通知等能力。项目的优先级是安全的本地控制、可恢复的会话生命周期、低延迟交互和可验证的发布链路。

文档和代码评审都要守住这条边界：先保证现有能力的正确性、资源上界、鉴权和故障恢复，再做模块化或体验增强；不以新增抽象、重复兼容层或固定 sleep 掩盖竞态，也不把设计稿中的能力当成已交付功能。

## 当前版本与发布状态

| 项目 | 当前事实 |
|---|---|
| Workspace / crate 版本（main） | `0.6.6`（`Cargo.toml`、`client/package.json`、`client/src-tauri/tauri.conf.json` 一致） |
| main 审查基线 | `27bd59df8ad30f2337bc00680033a279525cbcd3`（Windows MSI 短路径与 verbatim 路径修复） |
| `v0.6.6` 发布 tag | `e87d4922c13faaf4f51daf9b21a3f9c72c353cf8` |
| 最新发布 tag | `v0.6.7`，`130600d6757b2676fccaf7e7d7b68d03957805a1`；该 tag 位于 main 之外的发布线 |
| 发布记录 | [`releases/v0.6.7.md`](releases/v0.6.7.md)；v0.6.5 / v0.6.6 分别见 [`releases/v0.6.5.md`](releases/v0.6.5.md) 和 [`releases/v0.6.6.md`](releases/v0.6.6.md) |
| 发布判断 | 版本和产物事实以 tag、CI/release workflow、artifact 校验和现场 health/readiness 证据为准；本页不替代这些证据 |
| Android 版本 | 从 workspace 版本注入 `versionName` 和 `versionCode`，发布构建要求 release signing 配置 |

## 运行面与接口

默认端口如下；部署或测试可以覆盖端口，但必须在 health/system 报告和验收记录中写明实际值。

| 面 | 默认端口 | 用途 |
|---|---:|---|
| Loopback UI/API | `45716` | `127.0.0.1` 上的 Web UI、REST 和 SSE |
| Control | `45717` | 配对、Noise 会话和控制面通道 |
| File | `45718` | 文件传输通道 |
| Input | `45719` | 键鼠输入隧道 |
| Screen | `45720` | 屏幕/远程桌面媒体通道 |

当前 HTTP 入口只有版本化的 `/api/v1/*` contract。`GET /api/v1/health` 是唯一无需 token 的健康端点；其余资源按 Read / Write / Admin token tier 授权。实时状态使用 `GET /api/v1/events`（SSE，快照、增量事件和 `Last-Event-ID` 续传）。旧 `/api/*` 和旧 `/api/events` 路由已删除；迁移对照只见 [`LEGACY_API_MAP.md`](LEGACY_API_MAP.md)。

控制客户端使用 `client/src/lib/transport/` 的 transport 抽象：浏览器走 HTTP/SSE，Tauri 走 Rust loopback proxy 和事件转发。普通资源状态由 SSE 驱动；远程桌面帧、会话状态、冻结检测和 telemetry HUD 的短周期读取属于媒体会话生命周期内的刻意运行态轮询，必须在会话销毁时清理。

## 文档权威层级

1. **实现事实**：源代码、共享 API DTO/生成绑定、测试、`.github/workflows/` 和脚本。
2. **当前导航**：本页 [`STATUS.md`](STATUS.md) 与 [`INDEX.md`](INDEX.md)。它们只总结已经能由实现或发布证据核对的事实。
3. **发布证据**：[`releases/`](releases/) 下按版本保存的发布说明；发布文件不回写历史版本的事实。
4. **设计决策**：[`adr/`](adr/)；只有实现仍符合决策时才视为有效约束。
5. **开发与历史材料**：[`DEVELOPMENT.md`](DEVELOPMENT.md)、[`CONTROL_CLIENT_DEVELOPMENT.md`](CONTROL_CLIENT_DEVELOPMENT.md)、[`LEGACY_API_MAP.md`](LEGACY_API_MAP.md)、[`REVIEW_REMEDIATION_PLAN.md`](REVIEW_REMEDIATION_PLAN.md) 中的历史段落。旧版本、旧 release freeze、旧“未发布”措辞不能覆盖当前状态。

## 当前已知限制

- Rust workspace、前端单测和 shell 语法检查可以在本地验证；Windows、Android、iOS 的平台行为及各平台 bundle 仍需对应 CI、真机或现场证据，不能仅由本机测试推断。
- 文件发送有 300 秒服务端总预算，浏览器/Tauri/loopback 客户端预算为 360 秒；`FILE_MAX` 的 64 GiB 是输入大小上限，不代表所有存储设备都能在 deadline 内完成哈希。特别慢的本地卷或网络盘可能收到 HTTP 504。
- `crates/tetherly-node/src/runtime/screen_stream.rs`（7,130 行）、`crates/tetherly-node/src/store.rs`（3,000 行级）和 `client/src/routes/RemoteDesktop.svelte`（2,496 行）仍然较大。前者围绕一个屏幕会话生命周期，后两者分别聚合策略持久化与远程桌面会话 UI；当前没有足够低风险的单一边界支持机械拆分。后续应随具体功能修改提取单一 ownership 域，并沿用 ADR-127/128/130 的路径稳定和等价性验证原则。
- 当前 ADR 中有大量随版本演进的屏幕能力描述。它们是设计/历史依据，不代表每条能力都在所有平台上等价交付；状态以当前代码、契约、测试及平台 CI 为准。
- 本轮 review 记录和修复验证见 [`2026-12-10-code-review-iteration.md`](superpowers/plans/2026-12-10-code-review-iteration.md)。历史审计记录不是持续发布门禁；后续 finding 应追加到新的 review 记录和本页队列。

## 本轮 Review 与迭代结果

本轮 finding 最初在 `v0.6.4`（`9971363`）上识别，随后 rebase 到当前 `main` 的 `27bd59d`（workspace `v0.6.6`，包含 Windows MSI 路径修复）并复核。远端还存在不在 main 历史上的 `v0.6.7` 发布 tag；本轮只以用户指定的 main 分支为合入目标。围绕七项 finding 完成修复，并为快照路径字段补充一致性防护；实际缺陷以回归测试和边界证据验证：

| finding | 修复与证据 |
|---|---|
| TREC record 长度不受帧上限约束，seek 扫描也没有核对文件剩余长度 | 复用 `SCREEN_PAYLOAD_MAX`，顺序读取只增长到实际收到的有界字节；summary/extract 使用文件长度快照校验前缀和 payload。新增超限、截断及上限边界测试。 |
| 已打开的 seekable TREC 在底层文件被截短到容器头以内时，`saturating_sub` 会把损坏容器误判为空容器 | `scan_summary` 与 `extract_frame_with_pts` 在 seek 到文件尾后显式拒绝短于 27 字节的容器，再做普通减法；新增可控 `Read + Seek` reader 回归测试，证明两条路径都返回 `TruncatedFrame`。 |
| 浏览器普通 HTTP 请求可能无限等待 | 加入 30 秒总 deadline，超时归一为 HTTP 408 `ApiError`，覆盖 fetch 与 JSON body 读取并清理 timer；二进制帧及 SSE 生命周期保持现有策略。 |
| Loopback HTTP handler 可能无限占用连接任务；旧的 timeout body 不符合 v1 错误 envelope | 普通 route 执行增加 25 秒预算；超时丢弃 handler future、以标准 JSON `gateway_timeout` 返回 504、关闭 keep-alive，让任务结束后释放连接 permit。新增 504 contract 映射与 handler 回归测试。连接饱和原本就是立即 503，无等待队列。 |
| 文件发送必须先完整哈希，和 25 秒统一 handler deadline / 客户端 30 秒默认值冲突；取消 future 不会停止 `spawn_blocking` 哈希 | 四个文件发送 POST 路由使用 300 秒服务端预算、客户端统一 360 秒；普通 API 预算不变。单发和多发共用最多 4 个哈希 job 的 semaphore，permit 移入阻塞闭包，HTTP 超时不能释放仍在工作的槽位。route budget、并发 permit 生命周期及各 client 预算均有回归测试。 |
| Screen recording/replay/playback 报告把本机绝对路径暴露给 client token；`ScreenSnapshot.path` 也需要遵循相同字段边界 | 在 API DTO 边界按 token tier 脱敏：Admin 保留路径，低权限 token 对非空值收到 `[redacted]`。HTTP 集成测试覆盖 recording/replay/playback；快照映射单测覆盖 `Some(path)` 的 Read/Admin 结果及 `None` 保持不变。当前快照提取器不设置路径，防护覆盖 DTO 将来出现路径值的情况。 |
| Rust action 与 release 安装器版本可漂移 | Rust 固定 `1.100.0`，所有 CI/release `dtolnay/rust-toolchain` action 固定 commit `df2a88e9fe4098bad09cb42c3dec7187f15861fc`，Tauri CLI 固定 `2.13.0`、cargo-ndk 固定 `4.1.2`；Cargo 安装使用精确 `=x.y.z` 约束，release job 输出已安装工具版本。rebase 后发现的 iOS `stable` step 已一并固定。 |

文档审计发现 `docs/releases/` 原先停在 `v0.6.4`，而 `v0.6.5` / `v0.6.6` tag 已存在；现已按 tag 对应 ADR、实现、workflow 和提交记录补齐两份说明，并明确平台验收仍需对应构建/设备证据。

rebase 到 `27bd59d` 后完整验证通过：`cargo test --workspace --locked`（1364 项）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo deny check advisories licenses bans sources`、`pnpm check` 和 `pnpm test`（18 个文件、183 项）。新增 iOS CI job 后，workflow YAML 解析和全 workflow Rust action 固定版本断言也通过；shell 脚本语法及 `git diff --check` 通过。Clippy 仍输出现有 `ts-rs` serde 属性提示，命令退出码为 0；cargo-deny 四类检查均通过。Windows、Android/iOS 真机、跨平台 release bundle 与现场行为没有在本机验证，仍以对应 CI 和设备证据为准。

## 当前未完成队列

目前没有本轮 review 遗留的 P1/P2 修复项。大模块治理属于维护项而非已确认缺陷：后续在 `screen_stream.rs`、`store.rs` 或 `RemoteDesktop.svelte` 的功能变更中，先抽出可独立测试且 ownership 清楚的一块；保持协议/API/UI 生命周期行为与路径稳定，不为降低行数单独启动大规模重写。

## 验证入口

仓库级验证命令：

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
(cd client && pnpm check && pnpm test)
for f in scripts/*.sh; do bash -n "$f"; done
cargo deny check advisories licenses bans sources
```

文档治理至少运行：

```bash
git diff --check
```

仓库 Rust 命令默认读取根目录 `rust-toolchain.toml` 的固定版本。完整复核和逐 finding 证据见本轮 review 记录；平台特定行为仍以各平台 CI 和真机验证为准。

## 相关入口

- 文档地图：[`INDEX.md`](INDEX.md)
- 开发与架构规则：[`DEVELOPMENT.md`](DEVELOPMENT.md)
- 控制客户端设计历史：[`CONTROL_CLIENT_DEVELOPMENT.md`](CONTROL_CLIENT_DEVELOPMENT.md)
- v1 迁移历史：[`LEGACY_API_MAP.md`](LEGACY_API_MAP.md)
- 历史 review 记录：[`REVIEW_REMEDIATION_PLAN.md`](REVIEW_REMEDIATION_PLAN.md)
- 最新发布记录：[`releases/v0.6.7.md`](releases/v0.6.7.md)；该 tag 不在当前 main 历史中，main 源码版本仍是 v0.6.6
- 仍生效的设计决策：[`adr/`](adr/)
