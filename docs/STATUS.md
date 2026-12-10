# Tetherly 当前状态

> 这是仓库唯一的当前事实入口。维护于 2026-12-10，基于远端 `main` `65f572ab25ffcd92a7723da787c779a0cf259663`（workspace `0.6.9`）及 `v0.6.9` release。当前修复候选为 `0.6.10`，未通过 CI 与现场部署前不代表已发布或已上线。代码、契约、CI/release workflow、tag 和现场 health/readiness 证据优先于本页摘要。

## 项目目标与边界

Tetherly 是 LAN 优先的个人多设备互联运行时：Rust daemon 负责加密对端会话、本机鉴权控制面和跨平台媒体/输入能力；桌面与移动客户端提供配对、键鼠漫游、远程桌面、文件、剪贴板、通知和移动投屏。迭代顺序固定为：先保证既有能力的正确性、鉴权、资源上界和故障恢复，再做体验或模块化改进；ADR 与长篇历史流水不能替代已实现的代码和测试。

## 当前版本与发布事实

| 项目 | 当前事实 |
|---|---|
| `main` workspace 版本 | `0.6.9`；`Cargo.toml`、`client/package.json`、`client/src-tauri/tauri.conf.json` 一致 |
| `main` HEAD | `65f572ab25ffcd92a7723da787c779a0cf259663`；CI run `48542504207` 的 Ubuntu Rust workspace test 因 `m8_3_relay_blackhole_reconnect` 失败，其余平台与组件 job 通过 |
| 最新正式 release | `v0.6.9`，tag `65f572ab25ffcd92a7723da787c779a0cf259663`，release workflow `48542528372` 成功，含 13 个产物及 `SHA256SUMS` |
| 已知 main CI 回归 | Relay 配置 setter 在写入 disconnected 后又重读并发运行状态，快速重连可令响应违反“更新后立即断开”的契约；在本轮修复并复测 |
| 当前候选版本 | `0.6.10`；未占用 tag 为 `v0.6.10`。版本、CI 与发布证据通过前不得宣称已发布 |
| Android 版本 | 从 workspace 版本注入 `versionName` / `versionCode`；release 构建要求专用签名，不能回退 debug key |

## 运行面与接口

默认端口：Loopback UI/API `45716`、Control `45717`、File `45718`、Input `45719`、Screen `45720`。健康探针是无需 token 的 `GET /api/v1/health`；其余 `/api/v1/*` 按 Read / Write / Admin token tier 鉴权，事件流是 `GET /api/v1/events` SSE。旧 `/api/*` 路由是迁移历史，不能作为新开发入口。

## 代码与平台边界

- Android Standard 依赖 `MediaProjection` / `AccessibilityService`；Android Pro 通过 Shizuku UserService 使用系统输入注入、熄屏和虚拟显示。远端 `Leave` 与 Binder 断开释放 Pro 鼠标、键盘和多点触控状态；输入派发与断连释放串行化，避免共享按键/触控状态并发修改；取消注入失败时也必须消费离场批次，避免把部分执行的整批输入再交给 Accessibility 重放。Accessibility live-drag 离场时丢弃未执行手势，并在当前 continued stroke 完成后发送关闭段，避免指针滞留。本轮为 dispatcher 释放和 live-drag 离场决策增加单测。
- macOS CoreAudio Process Tap / AudioQueue 是实时回调路径；当前实现会在 tap 回调中构造临时 buffer、扩展 pending PCM 并切出音频块。它有实时线程分配风险，后续若出现丢帧或调度抖动，应优先做预分配/环形缓冲的窄改动并用设备证据验证，不在本轮引入大规模音频架构。
- Android updater 通过 GitHub Releases、HTTPS host allowlist、重定向限制和 `SHA256SUMS` 校验下载 APK；检查/下载 job 取消时仍需避免并发写同一 `.part` 文件。当前 UI 只允许单个下载状态，平台测试和断网/取消场景需在 Android CI/真机补证据。
- `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 仍是大模块；没有清晰 ownership 边界时不做机械拆分。

## 本轮深度 review 结论

| 范围 | 结论 | 后续动作 |
|---|---|---|
| Relay 配置更新 | `main` CI 的 `m8_3_relay_blackhole_reconnect` 暴露配置更新响应的并发状态重读竞态；setter 返回提交时快照，过期的注册成功/失败结果不再覆盖新配置状态。 | 多次重跑定向测试及完整 workspace CI |
| Android Pro `Leave` / Binder 断开 | 释放鼠标、held key 和 active touch；触控注入返回值计入释放结果；离场释放失败仍消费当前 batch，避免 Accessibility 整批重放。Accessibility live-drag 的 continued stroke 在 Leave 后明确关闭，不生成未完成点击。 | Android unit test 和 release CI；真机 Shizuku 断连/离场验收 |
| PR #31 macOS 音频、Android updater | macOS tap 回调实时分配是性能风险，目前没有设备丢帧证据；updater 取消/断网并发语义仍缺设备证据。 | 只有设备或可控 transport 证据支持时再改，维持 P3 队列 |
| `v0.6.9` 发布基线 | release workflow 成功；main CI 同时出现 Relay 状态竞态测试失败，说明 release 成功不替代 CI 通过证据。 | 保留不可变发布历史，本轮修复后发新 patch |
| 大模块治理 | 当前没有足够低风险的拆分接缝。 | 绑定具体功能变更逐块提取，并保持协议/UI 生命周期等价 |

## 当前队列

1. **P2：Relay setter 返回状态竞态。** 本轮修复后须确认 `m8_3_relay_blackhole_reconnect` 多次稳定通过和全量 CI 通过。
2. **P2：Android Pro 输入释放回归。** `Leave` 与 Binder 断开测试需 Android unit CI 通过；Shizuku 设备验收仍单独记录。
3. **P3：Android updater 取消/断网并发语义。** 增加可控 transport 或真机断网测试，确认取消不会留下可被误识别的 `.part`。
4. **P3：macOS CoreAudio 回调实时性。** 采样回调减少分配和 `drain().collect()`；只有在测得丢帧/调度抖动后实施。
5. **维护项：大模块渐进拆分。** 仅在明确 ownership、可独立测试且路径稳定时处理。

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

Android Gradle tests are run by GitHub CI on JDK 17. The current local machine has JDK 25 and this checkout does not include `gradlew`, so local Android Gradle tests are unavailable here. On a configured Android development machine, run:

```bash
cd android
./gradlew :app:testDebugUnitTest
./gradlew :app:assembleRelease
```

Windows、Android/iOS 真机、macOS 音频权限和现场部署必须保留对应 CI/设备 health/readiness 证据。部署使用 `scripts/deploy.sh`，只允许从带 `SHA256SUMS` 的 GitHub Release 或已验证 staging 目录取产物；每台 Windows 主机需显式传 `--remote-host` 单独部署。部署前要求 `easytier-core` 与 `komari-agent`，其它受保护进程（SRBMiner、mihomo、运行中的 sshd 服务）允许按主机配置缺省；任何部署前已运行实例都必须在部署后保持相同 PID 与启动时间。完整规则见 [`DEVELOPMENT.md`](DEVELOPMENT.md#当前-windows-部署保护契约)。

## 相关入口

- [`INDEX.md`](INDEX.md) 文档地图
- [`DEVELOPMENT.md`](DEVELOPMENT.md) 开发与架构规则
- [`adr/140-mobile-projection-and-remote-control.md`](adr/140-mobile-projection-and-remote-control.md) 移动端设计与交付边界
- [`releases/v0.6.9.md`](releases/v0.6.9.md) v0.6.9 release 记录
- [`releases/v0.6.10.md`](releases/v0.6.10.md) 本轮候选 release 说明；仅在 tag 发布后成为正式版本记录
- [`superpowers/plans/2026-12-10-code-review-iteration.md`](superpowers/plans/2026-12-10-code-review-iteration.md) 历史 review 证据
