# Tetherly main 深度 Review 与发布迭代

> 初始基线：`111ad62` / workspace `0.6.7`。执行期间 main 前进到 `65f572a` / workspace `0.6.9`，已按仓库规则 rebase 后继续审查。候选版本 `0.6.10`，是否可发布以最新 CI 和部署证据为准。

## 评审结论

- PR #31 的 macOS 音频、Android Pro Shizuku 和 Android updater 已在 main CI 验证构建；`v0.6.8` 发布线 workflow `48531475476` 也已成功，但 tag 位于 `dev-win-review`，不能代表 main 已发布。
- Android Pro 的 `RemoteInputCmd.Leave` 原来只取消鼠标左键；键盘按键和多点触控状态会留在 dispatcher 中。Shizuku Binder 断开时原有 `reset()` 也只清本地状态。另一个 AccessibilityService 边界是 live-drag 的 continued stroke：清除排队状态时如果丢掉关闭 continuation，系统可能保持指针按下。
- `ScreenEncoder` 在编码线程派发 Pro 输入，Shizuku Binder death 与 service disconnect 在系统回调线程发生；直接加入释放会让这两个调用并发读写 dispatcher 的按键与触控集合，因此输入派发和断连清理必须串行化。
- 最新 main CI run `48542504207` 的 Ubuntu job 失败于 `m8_3_relay_blackhole_reconnect`：setter 写入 `connected=false` 后调用 `relay_status_v1()` 重读共享状态，relay task 可在此间完成重连并令 setter 响应返回 `connected=true`。
- macOS CoreAudio tap 回调每次回调构造临时 buffer，使用 `pending_pcm.drain(..).collect()` 切出 chunk；这是实时线程分配风险，当前没有设备丢帧证据，因此记录为 P3 性能队列，不扩展为大型音频重构。
- Android updater 的检查/下载使用单一 UI job 和 `.part` 路径；当前没有并发 UI 入口证据，仍需 Android 断网/取消真机证据确认取消与残留文件语义。
- `scripts/deploy.sh` 原先强制要求 `SRBMiner-MULTI`、`verge-mihomo`、`komari-agent` 三者同时存在，而现场主机配置并不一致；原后检只按进程名检查，无法发现 PID 已变化。部署 gate 已调整为要求所有目标机共有的 `easytier-core`、`komari-agent`，对其它受保护进程按部署前实际存活情况记录 PID 与启动时间并逐项核对。`sshd` 仅快照服务主进程，避免把每个 SSH 会话子进程误当作稳定实例。

## 修复

- `ProInputDispatcher` 在 `Leave` 时注入鼠标 `ACTION_CANCEL`、为所有 held key 注入 `ACTION_UP`、为 active touch 注入 `ACTION_CANCEL`，随后清理所有本地状态。
- Shizuku Binder/Pro service 断开前复用同一释放出口；AccessibilityService 的 `Leave` 清理排队的手势、wheel 和 touch tracking，避免离开后继续回放旧轨迹。若 live-drag stroke 正在执行，则延后发送 `willContinue=false` 的最后一段；没有活动 live drag 时不会把未完成的远端按压转成点击或 swipe。
- `ProEngineManager` 在取 Binder/派发输入与断连/解绑状态清理之间使用同一 monitor；`ProInputDispatcher` 同步整批输入与 release/reset，新增并发回归保证 held mouse 的 `ACTION_CANCEL` 发生在在途 `ACTION_DOWN` 注入完成之后。
- 新增 `ProInputDispatcherTest.leaveReleasesHeldMouseKeysAndTouches`，用 AIDL proxy 记录注入序列，覆盖鼠标、键盘、多点触控的同一离开场景。
- 新增 `LiveDragLeavePlanTest`，覆盖无 live stroke、空闲 live stroke 和当前 gesture 在途三种离场决策。
- `Leave` 的释放失败不会让 `ScreenEncoder` 把已部分注入的整批命令回退给 Accessibility；触控取消注入的 AIDL Boolean 结果现在计入释放结果。
- Relay setter 返回持久化配置和 disconnected 状态的提交时快照，避免快速重连改变本次 setter 响应的语义。

## 验证

- Relay：最新 main CI 的 `m8_3_relay_blackhole_reconnect` 在 Ubuntu 复现失败；修复后本机定向测试通过。发布前继续重复执行该竞态测试并跑完整 workspace。
- Android：当前机器只有 JDK 25 且仓库未提交 Gradle wrapper；本机无法运行 Android Gradle test。新增测试必须由 GitHub Android CI 在 JDK 17 上验证。
- Android 并发边界增加 `releaseWaitsForInFlightDispatch`：受控 Binder stub 暂停 `ACTION_DOWN`，验证 disconnect release 不会越过在途注入并先发送 `ACTION_CANCEL`；本机没有 Gradle 可执行文件，需由 GitHub Android CI 执行。
- 发布前必须在最新候选 commit 上运行 Rust workspace、frontend、Android unit test、workflow CI、release 产物 digest 和部署 health/readiness 检查。

## 发布与部署门禁

1. 确认修复分支基于最新 `origin/main`，workspace、client、Tauri 与 Android 版本契约一致。
2. 运行本页和 [`STATUS.md`](../../STATUS.md) 列出的验证命令；任何平台失败都保留失败证据，不用文档措辞掩盖。
3. 推送 main 后创建未占用的 `v0.6.10` patch tag，等待 release workflow 全部成功并核对 `SHA256SUMS`。
4. 先在 macOS 运行 `scripts/deploy.sh --target mac --tag <tag>`，通过 `/api/v1/health` 后再逐台 Windows 部署；`home-win` 只是默认目标，`laptop-win`、`cucloud-win` 必须显式传入。Windows 前置要求 `easytier-core` 与 `komari-agent`，所有部署前存活的受保护进程需在部署后保持原 PID 与启动时间。
5. 记录每台的 release tag、health version、daemon PID/start time、rollback 资产、客户端安装结果和 smoke 输出，再把实际证据回写 `STATUS.md` 与 canonical Obsidian 项目入口。
