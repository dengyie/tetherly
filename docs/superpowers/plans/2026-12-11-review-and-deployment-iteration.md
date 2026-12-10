# Tetherly 2026-12-11 review、文档与跨平台验收迭代

> 本记录以 PR #38 合入后的 `main` `f97124d` / workspace `v0.6.11` 为代码基准；当前分支已准备 workspace `v0.6.12` 候选，正式 release tag 仍为 `v0.6.11`（`881c1bc`）。它记录本轮文档校准、配对/中继边界复核、二维码凭据提示和 smoke 脚本兼容性修复；旧轮次的实现细节保留在对应历史计划中。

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
- PR #38 CI `48615613152` 的 Linux/macOS/Windows/frontend/Android/iOS/deny 七项均成功；PR #39 新 HEAD `560f704` 的两套 CI 已启动，前端、Android、iOS、deny 和 GitGuardian 已成功，三个原生 check 仍以 GitHub 状态为准。
- 现场版本快照：Mac `0.6.10` / PID `16886`；home-win `0.6.11` / PID `2956` / SYSTEM；laptop-win `0.6.10` / PID `28844` / SYSTEM；cucloud-win `0.6.10` / PID `11236` / SYSTEM。home-win 的 `0.6.11` 来源未确认，不能将其归因到本轮部署。
- v0.6.12 候选版本 `38d95b7`：`pnpm build:ci` 通过（19 个测试文件、190 项测试、构建后 `client/dist` 无漂移），Playwright E2E 6/6 通过；`cargo test --workspace --locked`、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 均通过；所有 shell 脚本 `bash -n` 和 `git diff --check` 通过。GitHub 候选 HEAD CI 尚未启动，候选仍需推送后以远端矩阵作最终门禁。

## 合入与部署门禁

1. 在本分支完成文档、前端提示、脚本 diff 和 UTF-8 无 BOM 检查。
2. 本地候选已通过前端、Playwright、Rust workspace、fmt、clippy、shell syntax 和 diff 检查；完整跨平台 Android/iOS/Windows/macOS CI 仍以 GitHub 候选 HEAD 结果为准。
3. 基于最新 `origin/main` rebase 后提交并创建 PR；CI 全绿后合入 main。
4. 只有带 `SHA256SUMS` 的 release 资产通过校验后，才可逐台部署；每台记录 tag、health version、daemon PID/start time、保护进程和 smoke 输出。
5. Android 实体配对与 macOS/Android 剩余手工验收完成前，发布报告必须保留“未验证”字样。
