# Tetherly 当前状态

> 这是仓库唯一的当前事实入口。维护于 2026-12-11；`main` 代码基线是 PR #38 合入后的 `f97124d2587840c87343b3041e475758d84f9145`，正式发布仍为 tag `v0.6.11`（版本提交 `881c1bc31639a03aea22a50c6c6b1a6577d5b9d3`）。当前分支包含 PR #39 的 v0.6.12 候选版本与配对提示修复，尚未合入或发布。PR #38 合入后 CI `48615613152` 与 v0.6.11 CI/release `48589148982` / `48589181312` 均成功。实现、契约、测试、workflow、tag、health/readiness 和 smoke 证据优先于本页摘要；未确认的现场版本来源不会被写成已验证部署。

## 项目目标与边界

Tetherly 是 LAN 优先的个人多设备互联运行时：Rust daemon 负责加密对端会话、本机鉴权控制面和跨平台媒体/输入能力；桌面与移动客户端提供配对、键鼠漫游、远程桌面、文件、剪贴板、通知和移动投屏。迭代顺序固定为：先保证既有能力的正确性、鉴权、资源上界和故障恢复，再做体验或模块化改进；ADR 与长篇历史流水不能替代已实现的代码和测试。

## 当前版本与发布事实

| 项目 | 当前事实 |
|---|---|
| `main` workspace 版本 | `0.6.11`；`Cargo.toml`、`client/package.json`、`client/src-tauri/tauri.conf.json` 与 Android 版本注入一致 |
| 当前分支候选版本 | `0.6.12`；三个版本入口与 Cargo workspace lock 一致，待 PR #39 CI、合入和 release workflow 证明 |
| 本轮代码基线 | PR #38 合入后的 `main` `f97124d2587840c87343b3041e475758d84f9145`；合入后 CI `48615613152` 成功；v0.6.11 发布版本仍来自 `881c1bc31639a03aea22a50c6c6b1a6577d5b9d3` |
| 最新正式 release | `v0.6.11`；release workflow `48589181312` 成功；发布说明见 [`releases/v0.6.11.md`](releases/v0.6.11.md) |
| 本轮配对功能 | PR #35 / `2a1e85c` 已合入：桌面二维码/PIN 配对、Tauri 深链接与托盘入口、Android CameraX + ZXing 离线扫码和一步自动配对 |
| 本轮脚本改动 | `scripts/verify_cross_platform_smoke.sh` 的 PowerShell `EncodedCommand` 兼容性修复；已在三个 Windows 节点 smoke 验证 |

## 运行面与接口

默认端口：Loopback UI/API `45716`、Control `45717`、File `45718`、Input `45719`、Screen `45720`，自建 blind relay `45721`。健康探针是无需 token 的 `GET /api/v1/health`；其余 `/api/v1/*` 按 Read / Write / Admin token tier 鉴权，事件流是 `GET /api/v1/events` SSE。旧 `/api/*` 路由是迁移历史，不能作为新开发入口。

## 配对、PIN 与中继安全边界

- 初次配对使用活节点的短期 8 位 PIN；PIN 只在 SPAKE2/Argon2id 流程中使用，不进入 SSE 事件。PIN 有效期为 180 秒，可通过 v1 pairing API 轮换或撤销。
- 桌面生成的 `tetherly://pair?...` URI 包含地址、控制端口、PIN、设备名和可选 `device_id`。启用 self-hosted blind relay 时，URI 会附带 `relay` 与 `device_id`；只有桌面配置了非空 token 时才会附带 `relay_token`，即使同时有 LAN 地址也一样。Android 解析后把 token 保存到匹配的主机配置，重新扫码会按 `device_id` 更新已有主机。
- Relay 是盲转发：服务端只解析有界的 `TRLY1 REGISTER` / `DIAL` / `ACCEPT` / `PING` 控制行，Control、File、Input、Screen 数据仍在 Noise 会话内端到端加密。当前 relay token 是服务级共享凭据，不是每台设备或每次配对的独立凭据；持 token 者可注册任意 device ID，重复 ID 会替换 relay 当前路由，使后续拨号指向新连接，并可请求拨号或接受其已知 rendezvous ID。Noise 身份验证仍要求设备私钥，因此 token 本身不能伪造受信任身份，但可造成路由劫持、拒绝服务和资源消耗。token 配置是可选的；服务端未配置 token 时，relay 控制命令不做身份校验，公网监听必须配置强 token。含 token 的二维码/链接按敏感凭据传递；泄露后协调轮换服务端与所有客户端 token、撤销 PIN、重生成 QR 并重新配对。
- `relay_token` 目前不会从 `GET /api/v1/relay` 返回，UI 只显示是否已配置；日志、SSE 和错误响应不得包含 token 或 PIN。Relay metrics 也只报告计数，不报告凭据或载荷。
- Android 扫码器先做轻量前缀分类，最终由 Rust `parse_pair_uri` 严格校验 authority、端口、PIN、地址和 relay 字段；不支持的二维码会回退到手动输入。当前没有实体相机/真实配对设备证据，发布验收不能把 JVM parser/前端 E2E 当作实机证明。

## 代码与平台边界

- Android Standard 依赖 `MediaProjection` / `AccessibilityService`；Android Pro 通过 Shizuku UserService 使用系统输入注入、熄屏和虚拟显示。远端 `Leave` 与 Binder 断开释放 Pro 鼠标、键盘和多点触控状态；输入派发与断连释放串行化，避免共享按键/触控状态并发修改。Accessibility live-drag 离场时丢弃未执行手势，并在当前 continued stroke 完成后发送关闭段，避免指针滞留。
- macOS CoreAudio Process Tap / AudioQueue 是实时回调路径；当前实现会在 tap 回调中构造临时 buffer、扩展 pending PCM 并切出音频块。它有实时线程分配风险，当前没有设备丢帧证据，仍是 P3 取证队列。
- Android updater 通过 GitHub Releases、HTTPS host allowlist、重定向限制和 `SHA256SUMS` 校验下载 APK；检查/下载取消和断网语义仍需 Android CI/真机证据。
- `screen_stream.rs`、`store.rs`、`RemoteDesktop.svelte` 仍是大模块；没有清晰 ownership 边界时不做机械拆分。

## 本轮验证与现场证据

- 修复后的 `scripts/verify_cross_platform_smoke.sh` 已在 `cucloud-win`（自动探测数据目录并保护 `easytier-core,komari-agent` 时 `19/19`）、`laptop-win`（`19/19`）和 `home-win`（`19/19`）通过；脚本的 macOS health smoke 也通过，生产 smoke 会触碰剪贴板和输入策略，已按要求串行运行。
- 现场版本快照：Mac `0.6.10`（daemon PID `16886`）；home-win `0.6.11`（PID `2956`，SYSTEM）；laptop-win `0.6.10`（PID `28844`，SYSTEM）；cucloud-win `0.6.10`（PID `11236`，SYSTEM）。home-win 变为 `0.6.11` 的时间和来源未确认，不能将其写成由本轮部署升级。
- 当前生产 smoke 已证明 health、受保护进程和跨端剪贴板/输入/屏幕端口边界；它没有证明 Android 实体相机扫码、Shizuku 断连释放、macOS 音频实时性或 updater 取消语义。

## 当前队列

1. **P1：配对协议共享 token 的影响范围。** 配对 UI 已在 QR/链接确实携带 token 时显示提醒；`deploy/relay/README.md` 已补公网 relay 鉴权说明和轮换步骤。当前 token 仍是服务级共享凭据；后续评估设备级/一次性 token 时，必须覆盖设备绑定、过期与撤销、Android 已保存主机更新、旧客户端兼容及迁移回滚，在方案和互通测试完成前保持现有协议。
2. **P2：Android 实机配对验收。** 在实体相机、无相机设备和 relay-only 网络各跑一次扫码→保存→连接→重启恢复，记录解析失败、相机权限和 token 持久化结果。
3. **P2：Android Pro 输入释放回归。** Android unit CI 已覆盖 dispatcher/livedrag 逻辑；仍需 Shizuku 设备断连、held key/touch 和离场回归证据。
4. **P3：Android updater 取消/断网并发语义。** 增加可控 transport 或真机断网测试，确认取消不会留下可被误识别的 `.part`。
5. **P3：macOS CoreAudio 回调实时性。** 只有测得丢帧或调度抖动后，才做预分配/环形缓冲的窄改动。
6. **维护项：大模块渐进拆分。** 仅在明确 ownership、可独立测试且路径稳定时处理。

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
- [`releases/v0.6.12.md`](releases/v0.6.12.md) v0.6.12 候选 release 记录（未发布前不代表正式最新版本）
- [`releases/v0.6.11.md`](releases/v0.6.11.md) v0.6.11 release 记录
- [`superpowers/plans/2026-12-11-review-and-deployment-iteration.md`](superpowers/plans/2026-12-11-review-and-deployment-iteration.md) 本轮 review、smoke 和待验收边界
