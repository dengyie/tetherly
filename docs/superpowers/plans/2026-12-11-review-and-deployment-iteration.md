# Tetherly 2026-12-11 review、文档与跨平台验收迭代

> 本记录以 `main` `881c1bc` / workspace `v0.6.11` 为基准。它记录本轮文档校准、配对/中继边界复核和 smoke 脚本兼容性修复；旧轮次的实现细节保留在对应历史计划中。

## Review 结论

- `v0.6.11` 已是 main 的正式 release：PR #35 的桌面二维码/PIN 配对、Tauri 深链接/托盘入口和 Android CameraX + ZXing 扫码已合入；main CI `48589148982` 与 release workflow `48589181312` 成功。
- 配对 URI 的 direct LAN 路径和 relay-only 路径都由 Rust `parse_pair_uri` 严格校验。Kotlin 扫描器的 `startsWith("tetherly://pair")` 只是分类器，最终解析不会接受 `pairing` 等错误 authority；当前影响是错误二维码较早进入手动 fallback，而非绕过安全校验。
- Relay 是 blind TCP relay，但 token 是服务级共享凭据。桌面在 relay 启用时把 token 放进 QR URI，Android 会持久化并用于 REGISTER/DIAL/ACCEPT。该行为是当前协议的一部分，必须在 UI、开发手册和运维 SOP 中按敏感凭据披露；一次性/设备级 token 属于后续兼容设计，不在本轮无迁移地改协议。
- Android parser/unit、前端 E2E 和 Rust relay 集成测试不能替代实体相机、权限拒绝、relay-only 网络和重启恢复验收；这些边界已回写 `STATUS.md` 的队列。

## 本轮实现改动

`scripts/verify_cross_platform_smoke.sh` 将远程 PowerShell 调用统一改为 UTF-16LE `EncodedCommand`，避免 SSH 默认 shell 展开 `$variables` 或重写嵌套引号。数据目录自动探测、剪贴板恢复、health、进程审计、端口探测和受保护进程检查复用同一传输路径，脚本通过 `bash -n` 与 `git diff --check`。

## 已取得证据

- `cucloud-win`：自动探测数据目录，保护 `easytier-core,komari-agent`，`19/19`。
- `laptop-win`：`19/19`。
- `home-win`：`19/19`。
- Mac health smoke：通过；生产 smoke 按串行规则运行。
- 现场版本快照：Mac `0.6.10` / PID `16886`；home-win `0.6.11` / PID `2956` / SYSTEM；laptop-win `0.6.10` / PID `28844` / SYSTEM；cucloud-win `0.6.10` / PID `11236` / SYSTEM。home-win 的 `0.6.11` 来源未确认，不能将其归因到本轮部署。

## 合入与部署门禁

1. 在本分支完成文档、脚本 diff 和 UTF-8 无 BOM 检查。
2. 运行 `bash -n scripts/*.sh`、`git diff --check`，并至少执行与脚本相关的 smoke/定向测试；完整 workspace/前端/Android CI 以 GitHub 结果为准。
3. 基于最新 `origin/main` rebase 后提交并创建 PR；CI 全绿后合入 main。
4. 只有带 `SHA256SUMS` 的 release 资产通过校验后，才可逐台部署；每台记录 tag、health version、daemon PID/start time、保护进程和 smoke 输出。
5. Android 实体配对与 macOS/Android 剩余手工验收完成前，发布报告必须保留“未验证”字样。
