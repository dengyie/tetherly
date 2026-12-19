# 移动端内置 EasyTier `no-tun` 用户态模式开发设计文档

Date: 2026-12-19 · Branch: `docs/embedded-easytier-no-tun-design` · Status: **提议 / 未实施（Proposed）** · Related: [ADR-006](../../adr/006-easytier.md) / [ADR-141](../../adr/141-relay-transport-and-token-evolution.md) / [ADR-142](../../adr/142-embedded-easytier-no-tun-ffi.md) · Baseline: `v0.6.19` (`fc6dca9`)

> 本文档定义 Tetherly 移动端（iOS / Android）**可选内置 EasyTier `no-tun` 用户态模式**（方案 1）的完整开发设计、接口契约、安全门禁与分阶段验收路线。当前为**设计提案（未实施）**：`Cargo.toml`、`deny.toml`、`tetherly_mobile.h` 及客户端代码均未修改，现行默认架构仍以 [ADR-006](../../adr/006-easytier.md) 的外部侧车模式为准。
>
> 本文示例全部使用占位符（`example-net`、`tcp://relay.example.com:11010`、`10.144.144.x`），不包含任何真实网络凭据或个人部署地址。

---

## 1. 背景、目标、非目标与方案对比

### 1.1 背景与目标

- **目标**：让 iOS / Android 端的 Tetherly App 在外网（4G/5G、公司/校园 Wi-Fi）下，无需单独安装 EasyTier App、无需申请系统 VPN 槽位、也不与代理客户端（Clash / Shadowrocket / Verge 等）或 SideStore 本地回环 VPN 冲突，即可按需加入用户的 EasyTier 虚拟网格并通过 UDP P2P 打洞（或网格枢纽转发）直连桌面端 `45717..=45720`。
- **关键前提**：桌面端 `tetherly-node` 已具备 [`runtime/overlay.rs`](../../../crates/tetherly-node/src/runtime/overlay.rs) 自动绑定虚网 IP 监听的能力，并继续沿用 Noise IK / SPAKE2 端到端认证与加密，本方案对桌面端实现与线协议保持**零改动**。

### 1.2 非目标（显式边界）

> **重要提醒**：本方案**不能**让 iPhone 像 Android (`adb connect`) 那样通过 EasyTier 实现跨网无线调试或无线装包。iOS 的安装/调试服务（`remoted`、`lockdownd`）归操作系统托管，不经过 App 内的用户态网络栈；跨网装包/调试仍须使用同局域网配对调试或本地回环自签工具。

同时明确排除以下范围：
- 不引入系统级 TUN/VPN（不新增 iOS `NEPacketTunnelProvider`，不新增 Android `VpnService`）。
- 不解除 [`deny.toml`](../../../deny.toml) 对 `easytier` / `easytier-core` / `easytier-ffi` 的禁用，不将其写入 Rust `Cargo.toml`。
- 不修改现有外部 EasyTier 侧车或 `relay+tls://`（[ADR-141](../../adr/141-relay-transport-and-token-evolution.md)）的默认行为与优先级契约。

### 1.3 四种跨网方案对比

| 维度 | 外部 EasyTier App 侧车（现行默认） | 内置 `no-tun` 动态 FFI（本方案） | 内置系统级 TUN / VPN | `relay+tls://` 盲中继（[ADR-141](../../adr/141-relay-transport-and-token-evolution.md)） |
|---|---|---|---|---|
| UDP P2P 打洞直连 | 支持 | **支持**（低延迟、高带宽） | 支持 | 不支持（全走中继） |
| 系统 VPN 槽位冲突 | **冲突**（顶掉代理 / SideStore） | **不冲突**（纯用户态 `no-tun`） | **冲突** | 不冲突 |
| iOS 免费 Apple ID / 侧载 | 可装外部 App（仍占 VPN） | **支持**（无 `NetworkExtension`） | 不支持（需 $99/年） | 支持 |
| LGPL-3 许可证影响 | 无（独立进程） | 需动态库 + 声明 UI + 替换说明 | 极高（Extension + LGPL） | 无 |
| 包体增量估算 | 0 MB | **+10–25 MB**（可选集成） | +15–30 MB | 0 MB |
| 开启态内存增量估算 | 独立进程 20–40 MB | **+20–40 MB** | 独立扩展 15–50 MB（受限） | ~0 MB |
| iOS 后台保活 | 系统 VPN 常驻 | 仅前台 / 投屏保活期活跃，回前台自动恢复 | 系统 VPN 常驻 | 同 App 生命周期 |

---

## 2. 分层架构与数据流

核心隔离原则：**动态库归平台层（Swift / Kotlin），Rust `tetherly-android` 对 `easytier-ffi` 保持零编译期与零链接期依赖**。两层仅通过 `127.0.0.1` 回环端口与极简 C-ABI/JNI 桥接配置通信。

```mermaid
flowchart LR
    subgraph MobileApp["Mobile App Process (iOS / Android)"]
        UI["UI Layer (MainHubView / MainActivity)"]
        Mgr["EmbeddedEasyTierManager (Swift / Kotlin)"]
        Vault["Secure Storage (Keychain / Keystore)"]
        ET["Dynamic EasyTierFFI (no_tun=true, listeners=[])"]
        Loopback["Loopback 127.0.0.1:port (Auth SOCKS5 or Scoped PortMap)"]
        Bridge["tetherly-android (Client + ActiveRoute::EmbeddedEasyTier)"]
        Socks["tetherly-net::socks5 (Loopback-only RFC1928/1929)"]
    end

    Mesh["EasyTier P2P / Hub Mesh (UDP/TCP 11010)"]
    Desktop["Desktop tetherly-node (runtime/overlay.rs 45717-45720)"]

    UI -->|"Enable / Config / Status"| Mgr
    Mgr -->|"Read/Write network_secret"| Vault
    Mgr -->|"dlopen / loadLibrary + in-memory TOML"| ET
    Mgr -->|"tetherly_set_embedded_mesh_proxy(json)"| Bridge
    ET --- Loopback
    Bridge -->|"Noise IK / SPAKE2 over Control/Screen/Input/File"| Socks
    Socks --> Loopback
    ET -->|"Encrypted Overlay Tunnel"| Mesh
    Mesh --> Desktop
```

说明：
- 上图 `127.0.0.1:port` 在下述协议模板与细节中统一写作 `127.0.0.1:<ephemeral>`。
- 所有业务数据流（Control `45717`、File `45718`、Input `45719`、Screen `45720`）在进入 EasyTier 虚拟网之前已完成 Tetherly 自身的 Noise IK / SPAKE2 端到端加密；即使经过第三方或自建 EasyTier 枢纽节点，枢纽也无法解密载荷或伪造设备身份。

---

## 3. EasyTier FFI 接口契约与 `no-tun` 配置规范

### 3.1 上游 `easytier-ffi` C-ABI 表面（M0 核验项）

据公开上游 `easytier-contrib/easytier-ffi` 接口约定，预期的核心 C 函数如下（**M0 阶段必须对照选定固定版本的官方 `easytier_ffi.h` 逐项核对签名、返回值约定与内存释放归属**）：

| 函数签名（待 M0 核验） | 用途 | 生命周期/备注 |
|---|---|---|
| `int32_t parse_config(const char *cfg_str);` | 校验内存 TOML 配置语法 | 启动前预检 |
| `int32_t run_network_instance(const char *cfg_str);` | 启动单实例 `no-tun` 节点 | 需在后台线程/隔离队列执行，确认是否阻塞或异步返回 |
| `int32_t retain_network_instance(const char **inst_names, uintptr_t length);` | 保留白名单实例，停止其余实例 | 传空集合 `length=0` 即全部停止并释放 |
| `int32_t collect_network_infos(KeyValuePair *infos, uintptr_t max_length);` | 查询运行状态、虚拟 IP、Peer 连接类型（p2p/relay） | M0 核验结构体字段布局及内存释放契约 |
| `void get_error_msg(const char **out);` | 取最近一次错误文本 | 平台层须脱敏，不得原样记录可能回显的凭据 |
| `void free_string(char *s);` | 释放 FFI 返回的堆字符串 | 严格配对调用 |

### 3.2 `no-tun` TOML 模板（占位符示例）

#### 模式 A（优先）：带 RFC 1929 认证的回环 SOCKS5

> **前置条件（M0 强制核验）**：仅当固定版本 `easytier-ffi` 实测支持 `socks5_proxy` 用户名/密码鉴权并拒绝未认证请求时，才允许启用模式 A。注意：上游不同版本对 TOML 字段名（`socks5_proxy` vs `socks5`）和 URL 格式支持存在差异，M0 必须以该固定版本的 `parse_config` + 真实连接测试为准。

```toml
# 仅在内存中组装并传给 run_network_instance，严禁明文落盘
instance_name = "tetherly-mobile"
hostname = "tetherly-mobile-client"
dhcp = true
listeners = []

[network_identity]
network_name = "example-net"
network_secret = "REPLACE_FROM_SECURE_STORAGE"

[[peer]]
uri = "tcp://relay.example.com:11010"

[flags]
no_tun = true
# 必须绑定 127.0.0.1 随机空闲端口，并携带每次启动 CSPRNG 生成的 128-bit 随机用户名/密码
socks5_proxy = "socks5://<ephemeral_user>:<ephemeral_pass>@127.0.0.1:<ephemeral_port>"
```

#### 模式 B（强制回退）：限定 `[[port_forward]]` / 出站白名单

若 M0 确认固定版本 EasyTier 的 SOCKS5 不支持鉴权，**禁止暴露无鉴权全网 SOCKS5 代理**，强制改用一对一端口映射（仅将本地回环随机端口映射至已配对桌面端受 Noise 保护的 `45717..=45720` 或协商的 `peer_ports`）：

```toml
# 仅在内存中组装并传给 run_network_instance，严禁明文落盘
instance_name = "tetherly-mobile"
hostname = "tetherly-mobile-client"
dhcp = true
listeners = []

[network_identity]
network_name = "example-net"
network_secret = "REPLACE_FROM_SECURE_STORAGE"

[[peer]]
uri = "tcp://relay.example.com:11010"

[flags]
no_tun = true

# 仅映射已配对目标桌面虚拟 IP 的 Tetherly 业务端口；严禁绑定 0.0.0.0
[[port_forward]]
bind_addr = "127.0.0.1:<local_control_port>"
dst_addr = "10.144.144.10:45717"
proto = "tcp"

[[port_forward]]
bind_addr = "127.0.0.1:<local_file_port>"
dst_addr = "10.144.144.10:45718"
proto = "tcp"

[[port_forward]]
bind_addr = "127.0.0.1:<local_input_port>"
dst_addr = "10.144.144.10:45719"
proto = "tcp"

[[port_forward]]
bind_addr = "127.0.0.1:<local_screen_port>"
dst_addr = "10.144.144.10:45720"
proto = "tcp"
```

*(补充边界：若启用模式 B 且远端桌面 `peer_ports` 非默认端口，须在连接建立读取 `Hello` caps 后按需重建映射或通过模式 A 替代；因此模式 B 的首要目标是确保无鉴权漏洞的前提下打通固定 `45717..=45720` 核心链路。)*

### 3.3 输入校验与防 TOML 注入规则

平台层 `EmbeddedMeshTomlBuilder` 在拼接 TOML 字符串前必须强制校验：
- `network_name` / `network_secret`：拒绝控制字符（`\0`、`\r`、`\n` 等），按 TOML 基本字符串规范转义 `\` 与 `"`，并限制长度上界（例如 `<= 128` UTF-8 字节）。
- `peer` URI：仅允许显式白名单 scheme（`tcp://`、`udp://`、`wg://`、`ws://`、`wss://`），拒绝空白、控制字符、路径查询参数或空主机。
- `bind_addr` / `socks5_proxy` 主机部分：硬编码限定为 `127.0.0.1`，拒绝任何外部或通配地址。
- 目标 `dst_addr`（模式 B）：仅允许已配对主机记录中的虚拟网 IPv4（`10.144.144.0/24`、`10.126.0.0/16`、`100.64.0.0/10`）或显式用户确认的叠加网段。

---

## 4. Rust 传输层与移动 C-ABI / JNI 改造详细设计

### 4.1 新增纯 Rust 客户端：`crates/tetherly-net/src/socks5.rs`

- **定位**：轻量级异步 RFC 1928（`CONNECT`，支持 `ATYP=IPv4` / `IPv6`）+ RFC 1929（`NO_AUTH` / `USERNAME_PASSWORD`）客户端，预计 **80–120 行**，**零新增第三方 crate 依赖**（直接基于 `tokio::net::TcpStream` + `tokio::io`）。
- **硬不变量**：
  1. **仅限回环代理地址**：函数入口检查 `if !proxy_addr.ip().is_loopback() { return Err(...); }`，从结构上阻止将 Tetherly 会话误指向外部不可信代理。
  2. **强制超时与低延迟**：握手全程包裹 `tokio::time::timeout`，完成后调用 `stream.set_nodelay(true)`。
  3. **凭据脱敏**：`Debug` 实现屏蔽 `password`，任何错误消息不得回显用户名/密码明文。
  4. **长度校验**：RFC 1929 用户名与密码各限制 `1..=255` 字节；拒绝非法 `VER`/`REP` 字节与截断响应。
- **单元测试**：基于本地 `tokio::net::TcpListener` 编写回环 mock 测试，覆盖：无认证握手、RFC 1929 成功/拒绝、非 loopback 拒绝、IPv4/IPv6 目标地址编码、服务端提前断连与超时。

### 4.2 `crates/tetherly-android/src/client.rs` 改造清单

1. **新增桥接数据结构**：
   ```rust
   pub enum EmbeddedMeshBridge {
       Socks5 {
           proxy_addr: SocketAddr, // 必须满足 is_loopback()
           auth: Option<(String, String)>, // 运行时 CSPRNG 生成，Debug 脱敏
       },
       PortMap {
           control: u16,
           file: u16,
           input: u16,
           screen: u16,
       },
   }
   ```
   在 `Client` 内持有 `embedded_bridge: Arc<Mutex<Option<EmbeddedMeshBridge>>>`，由平台层通过 C-ABI / JNI 注入或清空。

2. **扩展 `ActiveRoute` 枚举**（当前位于 [`client.rs`](../../../crates/tetherly-android/src/client.rs#L329-L336)）：
   ```rust
   pub enum ActiveRoute {
       Direct(SocketAddr),
       EmbeddedEasyTier {
           target: SocketAddr,
           bridge: EmbeddedMeshBridge,
       },
       Relayed {
           relay_addr: String,
           target_device_id: String,
           relay_token: Option<String>,
       },
   }
   ```

3. **逐点更新现有 `ActiveRoute` 匹配位置**（基于 `fc6dca9` 核验的行号）：

   | 位置（`crates/tetherly-android/src/client.rs`） | 当前职责 | 改造策略 |
   |---|---|---|
   | `classify_route_kind`（~L338） | 返回 UI 路由标签 | `EmbeddedEasyTier` 继续返回 `"EasyTier"`，兼容现有 iOS/Android `routeKind` 匹配逻辑；新增独立状态字段或日志区分是否内置 |
   | `active_endpoint`（~L1066） | 返回活跃连接端点文本 | 返回 `target.to_string()`（不暴露本地回环随机端口/凭据） |
   | `open_subchannel_stream`（~L1085） | 为 Screen/Input/File 打开子通道 | `EmbeddedEasyTier` 按 `bridge` 走 `socks5_connect` 或对应本地 `PortMap` 端口；`rd_viewer.rs:549` 与 `mirror_host.rs:443` **自动复用，无需改动** |
   | `persist_host_connection`（~L1649） | 持久化 `last_addr` | `EmbeddedEasyTier` 记录 `Some(target)`（保持虚网目标地址用于下次排序） |
   | 连接建立日志与 `active_addr`（~L1885–1898） | 计算 `is_relayed`、记录 `active_addr` | `is_relayed` 保持仅匹配 `Relayed`（但 LAN 升迁探测改为对 `Relayed` 与 `EmbeddedEasyTier` 均开启）；`active_addr` 写入 `Some(target)` |
   | `dial_any`（~L2045） | 多路径顺序拨号 | 按四级阶梯拨号（见 4.3） |
   | 出站文件拨号（~L3307） | 打开 `RelayChannel::File` | 提取或复用 `open_subchannel_stream` 等价分支支持 `EmbeddedEasyTier` |
   | 入站反向拉取文件拨号（~L3489） | 打开 `FILE_REVERSE_PULL_MAGIC` 流 | 同上，支持 `EmbeddedEasyTier` |

   *(附注：M1 实施时可将 L3307/L3489 处的重复 `match route` 拨号逻辑收敛至共享 helper，避免漏改分支。)*

4. **四级路由阶梯与 LAN 自动升迁**：
   - **Tier 0**：RFC1918 LAN 直连（不含 `10.144.144.*`）；
   - **Tier 1**：OS 侧车 Overlay 直连（对 `10.144.144.*` / `10.126.*` / `100.64.0.0/10` 直接 `TcpStream::connect`）；
   - **Tier 2**：内置 EasyTier `no-tun`（仅当 `embedded_bridge` 已设置且候选地址为虚网 IP 时触发）；
   - **Tier 3**：`relay+tls://` / `TRLY1` 盲中继。
   - **LAN 自动升迁**：复用现有 `LAN_PROMOTE_INTERVAL`（`20s`，`client.rs:79`）与 `LAN_PROMOTE_CONNECT_TIMEOUT`（`800ms`，`client.rs:80`）。会话处于 `EmbeddedEasyTier` 时继续后台探测 RFC1918 LAN 地址；升迁回 `Direct(LAN)` 后，平台层可在冷却期（建议 `60s`）内确认稳定，再调用 `retain_network_instance(empty)` 停止内置 EasyTier 实例并清空桥接配置。

5. **向后兼容说明**：
   - `tetherly_route_kind()` 对 `ActiveRoute::EmbeddedEasyTier` 继续返回 `"EasyTier"`，避免破坏 [`MainHubView.swift`](../../../ios/TetherlyIOS/Sources/TetherlyIOS/MainHubView.swift) 和 [`RemoteDesktopView.swift`](../../../ios/TetherlyIOS/Sources/TetherlyIOS/RemoteDesktopView.swift) 既有的 `switch bridge.routeKind.lowercased()` 逻辑。若 UI 需区分“外部侧车”与“内置 no-tun”，由平台层自己的 `EmbeddedEasyTierManager.isRunning` 状态徽标展示。

### 4.3 新增最小 C-ABI / JNI 符号（`56 -> 58`）

在 [`crates/tetherly-android/include/tetherly_mobile.h`](../../../crates/tetherly-android/include/tetherly_mobile.h)、`c_ffi.rs`、`jni.rs` 中仅增加 **2** 个符号（Rust 侧绝不直接调用 `easytier-ffi`）：

```c
/**
 * Configure the loopback bridge used for ActiveRoute::EmbeddedEasyTier.
 * config_json schema:
 *   {"mode":"socks5","port":12345,"username":"...","password":"..."}
 *   or {"mode":"port_map","control":12345,"file":12346,"input":12347,"screen":12348}
 * Returns "" on success, or a redacted error string. Caller must free with tetherly_string_free().
 */
char *tetherly_set_embedded_mesh_proxy(const char *config_json);

/** Clear any configured embedded mesh loopback bridge and zeroize in-memory auth credentials. */
void tetherly_clear_embedded_mesh_proxy(void);
```

对应 JNI（`NativeBridge.kt`）：
- `external fun nativeSetEmbeddedMeshProxy(configJson: String): String`
- `external fun nativeClearEmbeddedMeshProxy()`

M1 落地时须同步将以下三处 [`verify-mobile-cabi.sh`](../../../scripts/verify-mobile-cabi.sh) 期望导出符号数由 `56` 更新为 `58`：
- [`.github/workflows/ci.yml`](../../../.github/workflows/ci.yml#L128)
- [`.github/workflows/release.yml`](../../../.github/workflows/release.yml#L581)
- [`scripts/build-ios-xcframework.sh`](../../../scripts/build-ios-xcframework.sh#L61-L64)

---

## 5. iOS 客户端设计

### 5.1 纯 Swift 可测核心（`ios/TetherlyIOSCore`）

在 `ios/TetherlyIOSCore/Sources/TetherlyIOSCore/` 新增跨平台纯 `Foundation` 模块（可在 macOS / Linux 用 `swift test` 验证，无需真机）：
- `EmbeddedMeshConfig`：数据结构、`Codable` 与字段校验（`networkName`、`peers`、`enabled`、`mode`；**不含 `networkSecret` 的磁盘序列化**，密钥单独走 Keychain）。
- `EmbeddedMeshTomlBuilder`：安全转义并生成内存 TOML（实现 3.3 节防注入规则，硬编码 `no_tun = true`、`listeners = []`、`127.0.0.1`）。
- `EmbeddedMeshStatusParser`：解析 `collect_network_infos` 返回的结构化状态（自身虚网 IP、对端连接模式 `p2p` / `relay`、延迟、错误分类）。
- `EmbeddedMeshLifecyclePolicy`：定义按需启动条件、LAN 升迁后 `60s` 冷却停机决策与前后台重连退避状态机。

在 `ios/TetherlyIOSCore/Tests/TetherlyIOSCoreTests/` 补充对应单元测试（覆盖 TOML 注入字符拒绝、非法 scheme 拒绝、`0.0.0.0` 禁止、CSPRNG 凭据格式、冷却状态机转换）。

### 5.2 平台管理层（`ios/TetherlyIOS/Sources/TetherlyIOS/EmbeddedEasyTierManager.swift`）

- **动态加载与可降级**：通过 `dlopen`（或可选动态 `EasyTierFFI.framework`）解析 `easytier-ffi` 符号；当安装包未携带动态库时，`isLibraryAvailable == false`，所有启动请求安全返回可读提示且不影响 App 其余功能。
- **随机空闲回环端口分配**：在 `127.0.0.1:0` 临时 `bind` 探测可用端口并立即关闭（或由 FFI 若支持端口 `0` 则回读），遇端口竞争最多重试 3 次；每次启动用 `SecRandomCopyBytes` 生成 128-bit 用户名/密码（模式 A）。
- **安全存储**：`network_secret` 仅存 iOS Keychain，`kSecAttrAccessible = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`，不进入 `UserDefaults` 或 `hosts.json`。
- **生命周期协作**：
  - 与 [`TetherlyBridge.swift`](../../../ios/TetherlyIOS/Sources/TetherlyIOS/TetherlyBridge.swift) 协作：启动成功并确认回环端口监听后，调用 `tetherly_set_embedded_mesh_proxy(...)`；停止或 `detach` 时先调用 `tetherly_clear_embedded_mesh_proxy()` 再调 `retain_network_instance(nil, 0)`。
  - 状态轮询仅在前台或投屏保活期间运行（例如 `3s` 间隔），退后台立即暂停轮询。
  - 结合 `NWPathMonitor`、`scenePhase` 及既有 `MirrorBackgroundKeepalive`（[`TetherlyBridge.swift`](../../../ios/TetherlyIOS/Sources/TetherlyIOS/TetherlyBridge.swift#L1888)）：网络切换或回前台时检测实例存活，必要时重启并触发 `tetherly_on_network_changed()`。

### 5.3 工程配置与打包（`ios/App/project.yml` & `scripts/build-ios-ipa.sh`）

- 在 [`ios/App/project.yml`](../../../ios/App/project.yml) 中支持可选嵌入动态 `EasyTierFFI.xcframework`（`embed: true`、`codeSign: true`），**绝不修改 `TetherlyApp.entitlements` 添加 `NetworkExtension`**，确保免费 Apple ID / AltStore / SideStore / Sideloadly 侧载兼容。
- 在 [`scripts/build-ios-ipa.sh`](../../../scripts/build-ios-ipa.sh) 增加可选参数 `--with-easytier-ffi <path>`（默认关闭）：仅在显式传入且通过固定版本 SHA-256 校验后才嵌入动态库；默认构建路径与 CI 保持零依赖。

### 5.4 设置界面（`ios/TetherlyIOS/Sources/TetherlyIOS/MainHubView.swift`）

新增“内置网格（EasyTier no-tun · 实验性）”设置 Sheet：
- 显示当前安装包状态（“已集成动态库” / “当前未包含 EasyTierFFI 动态库”）；
- 启用开关、`network_name`、`network_secret`（掩码输入，仅写入 Keychain）、枢纽 `[[peer]]` 列表（支持新增/校验/删除）；
- 实时状态面板：自身虚网 IP、已连接枢纽/对端列表及 `P2P` vs `Relay` 标识、延迟；
- 内置 **LGPL-3 许可证与开源声明** 入口（列出固定上游版本、源码链接与替换说明）。

---

## 6. Android 客户端设计

- **动态库放置与校验**：`android/app/src/main/jniLibs/arm64-v8a/libeasytier_ffi.so`（**不提交进 Git**，通过独立获取脚本按固定版本与 SHA-256 校验后下载；未放置时 Gradle 默认构建仍可正常通过）。
- **纯 JVM 策略与单测**：新增 `EmbeddedMeshPolicy.kt` 与 `EmbeddedMeshPolicyTest.kt`（镜像 iOS `EmbeddedMeshConfig` / `EmbeddedMeshTomlBuilder` / `EmbeddedMeshLifecyclePolicy` 校验与冷却逻辑，纳入 `:app:testDebugUnitTest`）。
- **动态加载与管理**：新增 `EmbeddedEasyTierManager.kt`：
  - 通过 JNA 或独立薄 JNI 封装动态加载 `easytier_ffi`；捕获 `UnsatisfiedLinkError` 优雅降级为 `isLibraryAvailable = false`。
  - 使用 Android Keystore 保护的 `EncryptedSharedPreferences` 存储 `network_secret`。
  - 不申请 `VpnService` 权限、不改 `AndroidManifest.xml` VPN 声明，与系统代理 VPN 共存。
  - 与 `NodeSession.kt`、`ForegroundKeep.kt`、`NetworkTransitionMonitor.kt` 协同：在 `ForegroundKeep` 存活期保持用户态网格连接，LAN 升迁冷却后回收实例，`NodeSession.stop()` 时先清 Rust 桥接再停实例。
- **UI 与合规**：在 `MainActivity.kt` 设置区域新增同款配置卡片、状态指示及 LGPL-3 许可证声明弹窗。

---

## 7. 安全威胁模型、隐私与 LGPL-3 合规清单

| 威胁 / 合规项 | 风险描述 | 缓解措施 / 门禁 |
|---|---|---|
| **同机其他 App 滥用回环代理** | iOS/Android 上 `127.0.0.1` 端口对同机其他 App 可见，无鉴权 SOCKS5 可能被用于访问整个 EasyTier 虚网 | **M0 P0 强制门禁**：优先模式 A（CSPRNG 128-bit RFC 1929 认证）；不支持认证则强制模式 B（仅一对一映射 `45717..=45720` 至受 Noise 认证的桌面节点），严禁裸 SOCKS5 |
| **凭据泄露（落盘 / 日志 / QR）** | `network_secret` 或回环密码落明文文件、进日志/SSE/崩溃上报或默认配对二维码 | 密钥仅存 Keychain / Keystore；TOML 仅内存组装；`Debug`/错误文本脱敏；不默认编入 `tetherly://pair` |
| **TOML 配置注入** | 恶意网络名或 peer URI 含换行/引号注入 `[flags]`、`listeners` 或 `port_forward` | 严格校验允许字符与 URI scheme，拒绝控制字符与非 loopback `bind_addr` |
| **枢纽节点窃听或劫持** | 公网/自建 EasyTier 枢纽可见转发密文 | Tetherly 全通道强制 Noise IK / SPAKE2 端到端加密与设备身份钉扎，枢纽无法解密或冒充 |
| **第三方动态库被篡改** | 构建脚本拉取被污染的 `EasyTierFFI` 二进制 | 固定上游版本/commit 与 SHA-256 校验，校验失败直接中止构建 |
| **LGPL-3 许可证违约** | 静态链入或未履行可重链接与告知义务 | 严格采用独立动态库（iOS `.xcframework` 动态库 / Android `.so`）；Rust workspace 零依赖；App 内附 LGPL-3 声明、源码地址与动态库替换说明 |

---

## 8. 分阶段实施路线（M0–M4）与验收矩阵

### 8.1 实施里程碑

| 阶段 | 核心交付 | 自动化 / 门禁验证 | 停止条件 |
|---|---|---|---|
| **M0：前置核验门禁** | 固定 EasyTier 上游版本/SHA；拉取并核验 `easytier_ffi.h` 签名与线程/阻塞模型；实测 `no_tun = true` + `socks5_proxy` 是否支持 RFC 1929 鉴权（及模式 B `port_forward` 可用性）；实测双端动态库体积与 iOS 签名兼容 | 最小 POC 证明同机未认证请求被拒（模式 A）或非授权端口不可达（模式 B）；记录精确 SHA-256 与体积 | 若模式 A 与模式 B 均无法满足 P0 隔离门禁，立即终止或转为仅评估 `relay+tls://` |
| **M1：Rust 传输层 + C-ABI/JNI** | 新增 `crates/tetherly-net/src/socks5.rs` 与单测；改造 `crates/tetherly-android/src/client.rs` 支持 `ActiveRoute::EmbeddedEasyTier` 与 4 级路由阶梯；新增 2 个 C-ABI/JNI 符号并同步 `verify-mobile-cabi.sh`（`56 -> 58`） | `cargo test -p tetherly-net -p tetherly-android`、`cargo clippy`、`verify-mobile-cabi.sh ... 58`、无动态库默认 CI 全绿 | 出现非 loopback 放行、密码泄露日志、或破坏现有 `ActiveRoute::Direct/Relayed` 测试 |
| **M2：iOS 客户端实现** | `TetherlyIOSCore` 纯 Swift 配置/TOML/状态/冷却模块与单测；`EmbeddedEasyTierManager.swift` 动态加载与 Keychain；`project.yml` & `build-ios-ipa.sh --with-easytier-ffi`；`MainHubView` 设置与 LGPL-3 声明 | `swift test --package-path ios/TetherlyIOSCore`、默认无库 `xcodebuild` 编译通过、带库真机 IPA 签名通过且无 `NetworkExtension` | 出现 `NetworkExtension` entitlement、无库无法编译或明文落盘 |
| **M3：Android 客户端实现** | `EmbeddedMeshPolicy.kt` 与单测；`EmbeddedEasyTierManager.kt` 动态加载与 Keystore；`NodeSession`/`ForegroundKeep` 协同；设置卡片与 LGPL-3 声明 | `gradle -p android :app:testDebugUnitTest :app:assembleDebug`（无 `.so` 与有 `.so` 双矩阵） | 引入 `VpnService` 权限或影响既有代理 VPN 共存 |
| **M4：文档、可选 CI 与真机验收** | 动态库 SHA-256 获取脚本、可选 CI/手工打包工作流说明、LGPL-3 替换说明文档；完成下表实体设备验收并回写 `STATUS.md` | 全部真机项留下非敏感版本、路线（P2P/Relay）、延迟与日志索引 | 未经真机验证前不得宣称“已支持生产” |

### 8.2 实体设备验收矩阵（`Manual-required`）

| 场景 | 验证要点 | 平台 |
|---|---|---|
| **无动态库降级** | 未集成动态库安装包正常启动，UI 明确提示未集成，LAN 与 `relay+tls://` 功能无回归 | iOS / Android |
| **4G/5G + 系统代理 VPN 共存** | 开启 Clash / Shadowrocket（Android 开启任意 VPN 代理）同时启用内置 `no-tun`，代理不断连且 Tetherly 可连通家里 `10.144.144.x` 桌面 | iOS / Android |
| **P2P vs 枢纽中继观测** | 在 NAT 环境观察对端是 UDP P2P 直连还是经枢纽转发；对比与 `relay+tls://` 的 RTT、远控帧率与文件吞吐 | iOS / Android |
| **四通道全链路业务** | Control（配对/重连/剪贴板/Handoff/媒体/查找）、Screen（H.264 + 音频 + 投屏）、Input（触控/键盘/IME）、File（双向传输/取消）全通过 | iOS / Android |
| **安全隔离验证（P0）** | 从同机另一工具/测试 App 无凭据访问本机 `127.0.0.1:<ephemeral>` 被拒绝（模式 A）或仅能触达受 Noise 保护的 `45717..=45720`（模式 B） | iOS / Android |
| **LAN 自动升迁与停机回收** | 从 4G 切回家庭 Wi-Fi，约 `20s` 内自动升迁回 `LAN` 直连，冷却 `60s` 后内置 EasyTier 实例自动停止并释放内存 | iOS / Android |
| **前后台切换与网络抖动** | Wi-Fi ↔ 蜂窝切换、锁屏退后台 30s 再回前台（iOS 预期回前台自动恢复，投屏保活期保持；Android `ForegroundKeep` 期保持） | iOS / Android |
| **动态库可替换性（LGPL-3）** | 验证使用文档说明替换动态库后重新打包/重签可正常加载运行 | iOS / Android |
