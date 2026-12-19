# ADR-142: 移动端内置 EasyTier `no-tun` 用户态模式（动态 FFI 边界）

| 项 | 值 |
|---|---|
| 状态 | **提议（Proposed · 未实施）** |
| 日期 | 2026-12-19 |
| 关联 | [ADR-006](006-easytier.md)、[ADR-140](140-mobile-projection-and-remote-control.md)、[ADR-141](141-relay-transport-and-token-evolution.md)、[`STATUS.md`](../STATUS.md)、[详细设计文档](../superpowers/specs/2026-12-19-embedded-easytier-no-tun-design.md) |

## 1. 背景与问题

在跨公网（4G/5G 蜂窝网络、异地 Wi-Fi、校园网/公司网）场景下，现有移动客户端（iOS / Android）访问桌面节点有两条路径，各有结构性限制：

1. **自建盲中继 `relay+tls://`（[ADR-141](141-relay-transport-and-token-evolution.md)）**：零第三方许可证负担、零系统 VPN 冲突，但流量全量经中继服务器转发，缺少 UDP P2P 打洞直连，高帧率远程桌面和大文件传输的延迟与带宽受限于中继节点。
2. **外部 EasyTier App 侧车（[ADR-006](006-easytier.md)）**：支持 P2P 打洞与多枢纽网格，但在 iOS/Android 上必须创建系统级 TUN/VPN 接口，会占据移动操作系统的**唯一 VPN 槽位**（与代理客户端、iOS SideStore 本地回环 VPN 互斥）；且若将系统级 `NEPacketTunnelProvider` 内置进 iOS App，则强依赖付费 Apple Developer 账号与 `NetworkExtension` entitlement，无法使用免费个人 Apple ID 或侧载安装。

同时，在用户明确要求评估“是否可在 Tetherly App 内置 EasyTier”时，需要书面固化两项硬约束：EasyTier 主仓为 **LGPL-3** 许可证，且 `deny.toml` 当前显式禁止将 `easytier` / `easytier-core` / `easytier-ffi` 引入 Rust `Cargo.toml`。

## 2. 非目标（显式边界）

1. **不用于 iOS 跨网无线调试或无线装包**：iOS 的安装/调试服务（`remoted`、`lockdownd`）由操作系统托管，不经过 App 进程内的用户态网络栈；内置 EasyTier 不能替代同局域网配对调试。
2. **不引入系统级 TUN / VPN**：不新增 iOS `NEPacketTunnelProvider` 扩展，不新增 Android `VpnService`，不接管整机流量或修改系统路由表。
3. **不解除 Rust workspace 对 `easytier*` crate 的禁用**：`deny.toml` 中对 `easytier`、`easytier-core`、`easytier-ffi` 的禁用规则继续生效，上述 crate 不得进入 `Cargo.toml` 或 `Cargo.lock`。
4. **不改变外部 EasyTier 侧车作为默认模式的定位**：保留 [ADR-006](006-easytier.md) 的默认契约（桌面端及独立 App 侧车不变）；内置 `no-tun` 模式严格作为移动端的 **opt-in 可选增强**。
5. **不修改桌面端线协议与会话安全模型**：桌面端 `tetherly-node` 继续复用现有 `runtime/overlay.rs` 与 `45717..=45720` Noise IK / SPAKE2 监听，不新增桌面端 EasyTier 集成。

## 3. 核心决策（D1–D6）

### D1：动态 FFI 边界与 LGPL-3 合规

- 仅通过**独立动态库**集成 `easytier-ffi`：
  - iOS：动态 `EasyTierFFI.xcframework`（`embed: true`、`codeSign: true`），严禁静态链接 `.a`。
  - Android：独立动态库 `libeasytier_ffi.so`（随 ABI 放入 `jniLibs/arm64-v8a/`，不提交进 Git 仓库）。
- **Rust `tetherly-android` 不链接、不依赖 `easytier-ffi`**：动态库完全由平台层（Swift `EmbeddedEasyTierManager` / Kotlin `EmbeddedEasyTierManager`）按需加载并管理生命周期；Rust 侧仅通过 C-ABI / JNI 接收本地回环桥接配置（`127.0.0.1` 代理地址或本地端口映射）。
- LGPL-3 合规配套要求：在 App 设置页提供开源许可证与 LGPL-3 声明、固定上游 EasyTier 版本/提交与构建源码链接，并在发布说明或文档中保留用户替换动态库的说明（Android 可重打包替换 `.so`，iOS 工程允许替换 `EasyTierFFI.xcframework` 重签）。

### D2：`no-tun` 回环桥接与 P0 安全门禁

- 内置实例必须强制配置 `no_tun = true` 与 `listeners = []`（纯叶子客户端，不在移动端开放入站 EasyTier 监听），且本地桥接端口**只允许绑定 `127.0.0.1:<随机空闲端口>`（严禁 `0.0.0.0` 或局域网地址）**。
- 因 iOS/Android 上 `127.0.0.1` 的监听端口对同机其他 App 可见，设立 **M0 强制安全门禁**：
  1. **优先模式 A（带认证回环 SOCKS5）**：若选定的固定版本 `easytier-ffi` 支持 `socks5_proxy` 的 RFC 1929 用户名/密码认证（如 `socks5://<user>:<pass>@127.0.0.1:<ephemeral>`），则每次启动实例时由平台层使用 CSPRNG 生成至少 128-bit 随机凭据并强制校验；Rust 拨号端同步携带该凭据。
  2. **强制回退模式 B（限定端口转发 / ACL）**：若固定版本不支持 SOCKS5 认证，**严禁暴露无鉴权全网 SOCKS5 代理**；必须改用限定 `[[port_forward]]`（仅将 `127.0.0.1:<ephemeral>` 一对一映射至已配对桌面节点受 Noise 认证保护的 `45717..=45720` / `peer_ports`），或启用经过验证的 EasyTier 出站 ACL 严格白名单（仅放行已配对桌面虚网 IP 与目标端口）。

### D3：四级路由阶梯与零桌面端协议改动

- 在 `crates/tetherly-net` 新增零第三方依赖、纯异步的最小 RFC 1928/1929 客户端 `crates/tetherly-net/src/socks5.rs`（强制拒绝非 loopback `proxy_addr`）。
- 在 `crates/tetherly-android/src/client.rs` 新增 `ActiveRoute::EmbeddedEasyTier`，形成四级路由优先级：
  1. **Tier 0**：RFC1918 LAN 直连（不含 `10.144.144.*`）；
  2. **Tier 1**：OS 侧车 Overlay 直连（如 `10.144.144.*` / `10.126.*` / `100.64.0.0/10` 经系统网卡可达）；
  3. **Tier 2**：内置 EasyTier `no-tun`（仅在平台层已注入桥接参数且目标为虚网地址时启用）；
  4. **Tier 3**：`relay+tls://` / `TRLY1` 盲中继（[ADR-141](141-relay-transport-and-token-evolution.md)）。
- 保持 `LAN_PROMOTE_INTERVAL` 周期探测机制：当会话运行在 Tier 2（内置 EasyTier）或 Tier 3（Relay）时，后台继续探测 RFC1918 LAN 地址；一旦升迁回 Tier 0，通知平台层在冷却期后停用内置 EasyTier 实例以节省电量与内存。
- 桌面端 `tetherly-node` 已有 `runtime/overlay.rs` 动态绑定虚网监听，无需任何协议或代码变更。

### D4：凭据存储与脱敏

- EasyTier `network_secret`（及可选自定义枢纽节点配置）仅存放在平台安全存储：
  - iOS：Keychain（`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`，不随未加密备份外泄）；
  - Android：Android Keystore 保护的 `EncryptedSharedPreferences`。
- 运行时 TOML 配置仅在**内存**中组装后直接传入 `run_network_instance`，**严禁将含 `network_secret` 的配置文件明文落盘**。
- `network_secret` 与回环 SOCKS5 临时密码严禁写入日志、SSE、`tetherly_last_error()`、崩溃报告或默认 `tetherly://pair` 二维码。

### D5：移动端生命周期与资源上界

- **按需单实例**：仅当用户启用内置网格且存在待连接的目标主机（或手动测试连接）时启动；调用 `retain_network_instance` 强制维持最多 1 个活跃实例。
- **及时释放**：`detach`、手动关闭开关、或升迁至 LAN 直连且度过冷却窗口后停止实例并清空桥接凭据。
- **iOS 后台挂起边界**：纯用户态连接不注册 `NetworkExtension`，iOS 退到普通后台时系统会挂起进程与 UDP/TCP 套接字；前台使用及 ReplayKit 投屏 `MirrorBackgroundKeepalive` 期间保持活跃；回到前台后由 `NWPathMonitor` / `scenePhase` 触发实例健康检查与 `tetherly_on_network_changed()` 快速恢复。
- **Android 后台边界**：在 `ForegroundKeep` 前台服务存活期间可保持连接；不申请 `VpnService` 权限，与系统 VPN 代理共存。

### D6：默认构建零依赖与可降级

- 默认 GitHub CI、PR 检查以及未放置 `EasyTierFFI` 动态库的开发者本地环境，必须保持**零依赖可编译、可运行、可出包**，此时运行时上报 `embedded_easytier_available = false` 并在 UI 提示未集成动态库。
- 动态库获取走独立可选脚本（固定上游 Release 版本/commit + 强校验 SHA-256）；未通过校验立即中止构建。

## 4. 验收门禁与停止条件

分阶段（M0–M4）详细交付与测试矩阵见 [`2026-12-19-embedded-easytier-no-tun-design.md`](../superpowers/specs/2026-12-19-embedded-easytier-no-tun-design.md)。出现以下任一情形立即阻断推进：

1. M0 实测确认选定 EasyTier 版本既不支持 `socks5_proxy` 鉴权，也无法以限定 `[[port_forward]]` / 出站 ACL 消除同机其他 App 的无鉴权代理滥用风险；
2. 引入任何 `easytier*` crate 到 Rust `Cargo.toml` 或采用静态链接破坏 LGPL-3 合规边界；
3. 将 `network_secret` 或 SOCKS5 临时密码落盘明文、写入日志或默认塞入配对二维码；
4. 破坏默认 CI、`scripts/verify-mobile-cabi.sh` 或导致无动态库构建失败；
5. iOS 工程引入 `NetworkExtension` entitlement，破坏免费 Apple ID / 侧载工具兼容性；
6. 未经实体设备验证（4G/5G + 代理 VPN 共存、LAN 升迁、前后台恢复）即宣称生产可用。

## 5. 当前结论

本 ADR 仅固化设计方案与合规/安全门禁，**尚未实施**。在 M0（固定上游版本核验 FFI 头文件、SOCKS5 鉴权支持、包体实测）完成并获批准前，不修改 `Cargo.toml`、`deny.toml`、`tetherly_mobile.h` 或移动客户端代码；[ADR-006](006-easytier.md) 的外部侧车模式仍是现行默认架构。
