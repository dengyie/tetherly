# Tetherly 当前状态

> 这是仓库的唯一“当前事实”导航页。维护于 2026-12-10，基于 workspace `v0.6.4`、commit `99713634a60ea78da21e2088f988d7867ef9a044`。代码、契约、CI/release workflow 和最新发布说明是事实来源；本页负责把它们收敛成可执行的项目入口。

## 项目目标与边界

Tetherly 是一个局域网优先的个人多设备互联运行时：以 Rust daemon 为核心，通过加密的对端会话、受鉴权的本机回环控制面和跨平台客户端，提供设备配对、键鼠漫游、远程桌面、文件传输、剪贴板/通知等能力。项目的优先级是安全的本地控制、可恢复的会话生命周期、低延迟交互和可验证的发布链路。

文档和代码评审都要守住这条边界：先保证现有能力的正确性、资源上界、鉴权和故障恢复，再做模块化或体验增强；不以新增抽象、重复兼容层或固定 sleep 掩盖竞态，也不把设计稿中的能力当成已交付功能。

## 当前版本与发布状态

| 项目 | 当前事实 |
|---|---|
| Workspace / crate 版本 | `0.6.4`（`Cargo.toml`、`client/package.json`、`client/src-tauri/tauri.conf.json` 一致） |
| Git 基线 | `v0.6.4`，`99713634a60ea78da21e2088f988d7867ef9a044` |
| 最新发布说明 | [`releases/v0.6.4.md`](releases/v0.6.4.md) |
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

- Rust workspace、前端单测和 shell 语法检查可以在本地验证；Windows/macOS/Android 的平台行为仍需对应 CI、真机或现场证据，不能仅由本机测试推断。
- `client/src/routes/RemoteDesktop.svelte`、`crates/tetherly-node/src/runtime/screen_stream.rs`、`runtime/store.rs` 和 `crates/tetherly-core/src/screen.rs` 仍然较大。拆分应按 ownership boundary 渐进完成，不能为了“变小”进行高风险大重写。
- 当前 docs 中的历史审计记录十分详尽，但它们不是持续的发布门禁；新的 finding 必须在新的 review 记录和本页队列中登记。

## 当前未完成修复队列

以下项目来自对当前 `v0.6.4` 代码的深度 review，按风险和依赖排序。每项完成时都要补 RED → GREEN 证据和对应平台验证。

| 顺序 | finding / 证据 | 最小修复与验收 |
|---:|---|---|
| 1 | TREC 录制解析在 `crates/tetherly-core/src/screen/recording.rs:172-185` 读取文件声明的 `u32 len` 后直接分配；`SCREEN_PAYLOAD_MAX` 未约束 record，`extract_frame_with_pts()` 也按文件长度分配 | 增加 record 长度上限、剩余文件长度检查和损坏容器测试；拒绝超限/截断输入且不产生无界分配 |
| 2 | 浏览器普通 HTTP `fetch` 在 `client/src/lib/transport/http.ts:17-36` 没有总 deadline；二进制帧已有显式 AbortSignal | 为普通 request 增加可取消的默认 deadline，区分调用方 signal 与内部 timer；补挂起请求、取消和错误归一测试 |
| 3 | `crates/tetherly-node/src/uihttp.rs:566` 调用 `route(...).await` 没有统一 handler 总预算；请求读取有 deadline 但 handler/semaphore 等待可能无界 | 给 handler/资源等待加统一预算，超时返回明确的 408/504 语义并回收任务；补慢 handler 和取消测试 |
| 4 | `crates/tetherly-node/src/runtime/screen_media.rs:32,186,258` 及对应 DTO 原样返回 canonical absolute path | 对低权限 tier 返回稳定的相对/占位路径，Admin 仅在确有运维需要时保留真实路径；补各 tier 回归断言 |
| 5 | `.github/workflows/release.yml:133,194,321,324,421,426` 使用 `rust-toolchain@stable`、`tauri-cli ^2` 和未固定版本的 `cargo-ndk` | 固定 Rust、Tauri CLI、cargo-ndk 版本并在 release 中打印/校验工具链；补可复现构建门禁 |
| 6 | 大模块维护性风险：screen stream、store、core screen、RemoteDesktop 页面仍跨越数千行 | 只在相关功能修改时按 ownership boundary 渐进拆分；每次拆分保持公共路径、行为和测试证据不变 |

修复顺序保持为：**TREC 解析上界 → browser request timeout → UI handler deadline → path redaction → release toolchain pinning → 渐进拆分大模块**。代码修复开始前，先为每项建立可稳定失败的证据；不要把旧 [`REVIEW_REMEDIATION_PLAN.md`](REVIEW_REMEDIATION_PLAN.md) 的历史 finding 整批搬回当前队列。

## 验证入口

仓库级验证命令：

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cd client && pnpm check && pnpm test
for f in scripts/*.sh; do bash -n "$f"; done
cargo deny check advisories licenses bans sources
```

文档治理至少运行：

```bash
git diff --check
rg -n "v0\\.6\\.4|99713634a60ea78da21e2088f988d7867ef9a044" docs README.md README.zh-CN.md
```

完整代码基线在本次文档治理前已验证：workspace Rust 测试、fmt、clippy、client `pnpm check`、client 159 项测试、全部 `scripts/*.sh` 的 `bash -n` 均通过；`cargo deny` 退出码为 0。文档改动后仍需重新运行文档相关检查，不能用旧结果替代当前 diff 检查。

## 相关入口

- 文档地图：[`INDEX.md`](INDEX.md)
- 开发与架构规则：[`DEVELOPMENT.md`](DEVELOPMENT.md)
- 控制客户端设计历史：[`CONTROL_CLIENT_DEVELOPMENT.md`](CONTROL_CLIENT_DEVELOPMENT.md)
- v1 迁移历史：[`LEGACY_API_MAP.md`](LEGACY_API_MAP.md)
- 历史 review 记录：[`REVIEW_REMEDIATION_PLAN.md`](REVIEW_REMEDIATION_PLAN.md)
- 当前发布：[`releases/v0.6.4.md`](releases/v0.6.4.md)
- 仍生效的设计决策：[`adr/`](adr/)
