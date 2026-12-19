# Tetherly 文档地图

当前事实统一从 [`STATUS.md`](STATUS.md) 开始。下面按用途说明每份文档的生命周期，避免把历史设计或旧审计当成当前执行指令。

| 入口 | 用途 | 生命周期 |
|---|---|---|
| [`STATUS.md`](STATUS.md) | 当前版本、接口、端口、验证入口、限制和未完成修复队列 | **唯一当前状态入口** |
| [`DEVELOPMENT.md`](DEVELOPMENT.md) | 产品目标、架构约束、威胁模型、开发规则和历史演进 | 活跃规范 + 历史流水；顶部状态以 `STATUS.md` 为准 |
| [`../deploy/relay/README.md`](../deploy/relay/README.md) | self-hosted relay 的二进制、Docker、systemd、TLS 端口、证书和 token 运维说明 | 活跃运维入口；TLS transport wiring 已完成；staging 和设备验收待执行，发布边界以 `STATUS.md` 为准 |
| [`adr/`](adr/) | 具体设计决策、协议和边界 | 决策记录；是否仍生效需与代码核对 |
| [`releases/`](releases/) | 发布 tag、版本变更和发布边界（已发布至 v0.6.19） | 发布记录；tag、GitHub Release、资产 digest 与部署验收分别记录，以 `STATUS.md` 为准 |
| [`CONTROL_CLIENT_DEVELOPMENT.md`](CONTROL_CLIENT_DEVELOPMENT.md) | ADR-139 控制客户端的设计与 M0–M5 交付记录 | 历史设计/实现记录；当前行为以代码和 `STATUS.md` 为准 |
| [`LEGACY_API_MAP.md`](LEGACY_API_MAP.md) | 旧 `/api/*` 到 v1 的迁移对照 | 历史迁移档案；不能用于设计新 API |
| [`REVIEW_REMEDIATION_PLAN.md`](REVIEW_REMEDIATION_PLAN.md) | 旧审计轮次的 finding、修复批次和证据 | **已归档**；当前 finding 只登记在 `STATUS.md` 和新的 review 记录 |
| [`superpowers/plans/2026-12-10-code-review-iteration.md`](superpowers/plans/2026-12-10-code-review-iteration.md) | 第一轮 v0.6.4→main 可靠性、隐私和发布复核证据 | 历史迭代记录；项目状态摘要以 `STATUS.md` 为准 |
| [`superpowers/plans/2026-12-10-main-review-iteration.md`](superpowers/plans/2026-12-10-main-review-iteration.md) | 基于 main `65f572a` / workspace `0.6.9` 的文档复核、Relay 状态竞态修复、Android 输入释放修复和发布部署记录 | 历史迭代记录；当前事实以 `STATUS.md` 为准 |
| [`superpowers/plans/2026-12-11-review-and-deployment-iteration.md`](superpowers/plans/2026-12-11-review-and-deployment-iteration.md) | 配对/中继边界 review、PR #41/#42 时序修复、PR #44 H.264 debounce、v0.6.13 发布与四端部署、OTP 日志测试隔离 | 已完成迭代记录；当前事实和未完成队列见 `STATUS.md` |
| [`superpowers/plans/2026-12-11-long-term-review-and-repair.md`](superpowers/plans/2026-12-11-long-term-review-and-repair.md) | relay TLS 验收、Windows 续传失败调查、Android 真机验收、CoreAudio 取证和维护性评估的长期执行顺序 | 活跃执行计划；事实/风险变化时回写 `STATUS.md`，不为追逐最新 SHA 反复开 PR |
| [`superpowers/specs/2026-12-12-large-module-ownership-audit.md`](superpowers/specs/2026-12-12-large-module-ownership-audit.md) | `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 三大模块的 ownership、锁规则、测试边界评估与 `RdPrefs` 单一垂直切片证据 | 阶段 6 维护性审计结论（`screen_stream.rs` / `store.rs` 保留现状；`RemoteDesktop.svelte` 完成 `prefs.ts` 垂直切片） |
| [`superpowers/plans/2026-12-11-relay-tls-transport.md`](superpowers/plans/2026-12-11-relay-tls-transport.md) | relay TLS 1.3 双监听、session stream 兼容、证书校验、Android/桌面互通与回滚门禁的逐步实现计划 | P1 relay 实现子计划；session I/O、endpoint parser、server listener/shared bridge、`relay_*` API、Desktop/Android transport wiring 与四通道 Noise 本地回归已完成；staging、实机验收和发布门禁仍未完成 |
| [`adr/141-relay-transport-and-token-evolution.md`](adr/141-relay-transport-and-token-evolution.md) | relay 传输机密性、TLS 双端口迁移、token 演进和兼容/回滚验收矩阵 | 当前 P1 协议决策；TLS transport 与四通道 Noise 本地回归已完成，staging、实机互通和公网部署仍受门禁约束 |
| [`adr/142-embedded-easytier-no-tun-ffi.md`](adr/142-embedded-easytier-no-tun-ffi.md) | 移动端内置 EasyTier `no-tun` 用户态模式决策（独立动态 FFI、LGPL-3 合规、回环安全门禁与四级路由） | **提议设计（未实施）**；获批并完成 M0 门禁前，[ADR-006](adr/006-easytier.md) 外部侧车仍是默认契约 |
| [`superpowers/specs/2026-12-19-embedded-easytier-no-tun-design.md`](superpowers/specs/2026-12-19-embedded-easytier-no-tun-design.md) | 移动端内置 EasyTier `no-tun` 开发设计文档（Mermaid 架构、TOML 模板、`tetherly-net::socks5`、`ActiveRoute` 改造点、C-ABI `56→58`、iOS/Android 设计与 M0–M4 验收矩阵） | **提议设计（未实施）**；不修改现行默认构建、`Cargo.toml` 或 `deny.toml` |
| [`HANDOFF_NATIVE_DRAG_v0.3.md`](HANDOFF_NATIVE_DRAG_v0.3.md) | v0.3–v0.4 原生拖拽阶段交接 | 历史交接记录 |
| [`MODULE_FILE_TRANSFER_UI_AND_DRAG_DROP.md`](MODULE_FILE_TRANSFER_UI_AND_DRAG_DROP.md) | 文件传输/拖拽的早期模块设计 | 历史设计；实现以当前代码和 ADR 为准 |

## 阅读顺序

1. 先读 [`STATUS.md`](STATUS.md)，确认版本、接口和当前队列。
2. 要改架构或行为时，读 [`DEVELOPMENT.md`](DEVELOPMENT.md) 和相关 ADR。
3. 要确认发布内容时，只读对应 `releases/vX.Y.Z.md` 和 CI/release 证据。
4. 需要理解迁移原因或旧 finding 时，再读标为 historical/archive 的材料。

## 维护规则

- 新增当前事实先更新 `STATUS.md`，再在详细文档中补证据；不要在多个长文档顶部复制版本号。
- 新 ADR 必须说明状态、实现入口和验证方式；历史设计不能只靠标题猜测生命周期。
- 旧审计中的“冻结”“禁止发布”“待迁移”只在其对应历史轮次内成立。
- 文档改动完成后运行 `git diff --check`，并检查当前版本、链接和 authority banner 没有漂移。
