# ADR-141: Relay 传输机密性与凭据演进边界

| 项 | 值 |
|---|---|
| 状态 | **已拍板；TLS client/server transport、Desktop/Android/iOS wiring、指标与 CLI（PR #105）及四通道 Noise 本地回归已完成；staging 和实机验收未完成** |
| 日期 | 2026-12-11（状态同步至 2026-12-18） |
| 实现里程碑 | TLS client PR #58（`fab71ff`）、server PR #61（`49330a3`）、Desktop/Android 接线 PR #63（`2110bba`）、四通道 Noise 回归 PR #65（`371d993`）、staging 回滚/脱敏测试 PR #73（`28ed5bb`）、Wave 2 加固 PR #78（`cb2bb22`）、Wave 5 跨端安全提示/指标与 CLI（PR #100 `7559fb8`、PR #101 `58a7303`、PR #103 `4552dde`、PR #105 `90cf0ec`）；发布/验收状态统一见 `STATUS.md` |
| 关联 | [`STATUS.md`](../STATUS.md)、[`DEVELOPMENT.md`](../DEVELOPMENT.md)、[ADR-140](140-mobile-projection-and-remote-control.md) |

## 1. 背景与证据

`crates/tetherly-net/src/relay.rs` 的 legacy/default listener（也是 `v0.6.13` 发布行为）通过普通 TCP 承载 `TRLY1` 控制面：

- `REGISTER`、`DIAL`、`ACCEPT` 会把服务级共享 token 直接写入 ASCII 控制行；
- token 可选，未配置时控制命令不做身份校验；
- relay 只转发后续 Noise 密文，不能看到会话内容，但 Noise 不覆盖控制行；
- 能监听 relay 链路的攻击者可以窃取 token，之后占用任意 `device_id`、替换路由、制造拒绝服务或消耗连接资源；
- 盗取 token 不能伪造 Noise 设备身份，因此当前风险是 relay 控制面劫持和可用性风险，不是直接伪造对端会话身份。

现有 `main` relay server 仍以普通 TCP 提供默认 `TRLY1` 控制面；PR #61 已加入 `run_relay_server_with_tls`，让独立 TLS listener 与 legacy listener 共享 host/pending/semaphore/metrics/shutdown 和 bridge，并由 `load_tls_server_config` 使用 `rustls-pki-types::pem::PemObject` 加载 TLS 1.3 PEM 证书链/私钥。PR #58 已加入 client-side TLS 1.3 primitive 和证书 fixture；当前 `relay_register` / `relay_dial` / `relay_accept` 已接入 endpoint-selected `RelayStream`，Desktop/Android transport wiring 与 `relay+tls://` pairing/storage 也已完成。PR #65 的本地集成回归已覆盖 Control、Screen、Input、File 四通道 Noise IK；生产 relay 仍按受信任加密网络或隧道边界运行，直到 staging rollback 和设备验收完成。

## 2. 威胁模型与非目标

### 2.1 本 ADR 防护的攻击者

攻击者可以观察、记录、重放或主动篡改客户端到 relay 的网络流量，但不能读取端点本地安全存储，也不能直接突破 Noise 设备私钥保护。需要防止：

1. 被动监听得到长期共享 token；
2. 复制控制行后重放 `REGISTER`、`DIAL` 或 `ACCEPT`；
3. 通过伪造 `device_id` 抢占注册槽位或替换在线路由；
4. 通过大量连接、pending rendezvous 或错误 token 消耗 relay 资源。

### 2.2 本轮明确不解决的事

- 不在 relay 中终止或解密 Noise 会话数据；
- 不把共享 token 改造成设备身份，设备身份仍由 Noise 端到端校验；
- 不在没有现场失败证据时重写音频、屏幕或输入路径；
- 不引入 QUIC、mTLS、设备目录或自定义加密封装来扩大本轮范围。

## 3. 拍板结论

### D1：当前发行线保持 `TRLY1`，不宣称公网明文 relay 安全

`TRLY1` 的线格式和当前客户端行为冻结在 v1。配置强 token 仍是必要的访问门槛，但不能被文档描述为传输加密。没有完成 server-side TLS transport 和互通测试前，relay 只能绑定在受信任的加密网络或已有加密隧道后；裸公网 TCP 不属于支持的安全部署。

### D2：公网 relay 的第一阶段采用外层 TLS 1.3，不修改 Noise 数据语义

如果产品目标确认需要不依赖外部隧道的公网 relay，首个实现阶段采用成熟 TLS 1.3 库承载 relay TCP（优先评估 Rust 客户端/服务端可共用的 `rustls`），而不是自定义 token 加密协议。TLS 只保护 relay 控制面和桥接字节的传输，Noise 仍负责端到端设备身份与会话数据保护。

客户端配置必须显式区分 TLS relay 与现有明文 `TRLY1`，建议使用 `relay+tls://host:port`（或等价的结构化字段），不通过“先尝试 TLS、失败再降级明文”的隐式回退绕过安全边界。TLS 模式必须做服务器名称校验；按 IP 配置时必须提供明确的证书校验策略，不能静默跳过验证。

### D3：采用可回滚的双端口/双模式迁移，不做同端口协议猜测

服务端在迁移期同时提供：

| 入口 | 用途 | 安全边界 | 兼容性 |
|---|---|---|---|
| 现有 `45721` | 旧 `TRLY1` | 仅受信任加密网络/隧道；可继续配置强 token | 旧桌面、旧 Android、旧 relay CLI |
| 新 TLS 入口（端口由部署配置确定，默认不复用 `45721`） | TLS 内的同一 relay 语义（初始仍为 `TRLY1` 控制字段） | 服务器名称/证书校验；token 不再明文暴露 | 新桌面、新 Android、新 relay |

迁移顺序为“先服务端双监听 → 新客户端灰度 → 互通和回滚验证 → 再决定是否下线旧入口”。旧客户端不能被强迫连接 TLS 入口；TLS 客户端不能把证书错误降级到明文。除非后续证据证明双端口在目标网络上不可部署，否则不采用同端口首字节猜测或隐式升级。

### D4：第一阶段不引入设备级/一次性 token

设备级或一次性 token 可以降低共享凭据的爆炸半径，但不能解决当前最主要的链路监听问题，且会同时改变二维码、Android `SavedHost` 迁移、撤销、轮换和旧客户端兼容。它作为 TLS 迁移后的独立决策保留，不阻塞第一阶段传输机密性实现。第一阶段继续使用高熵服务级 token，并保留现有轮换 SOP。

## 4. 兼容性与验收矩阵

| 场景 | 旧客户端 + 旧入口 | 新客户端 + 旧入口 | 新客户端 + TLS 入口 | 验收要求 |
|---|---:|---:|---:|---|
| 注册/心跳 | 支持 | 支持 | 支持 | `REGISTERED`、`PING/PONG`、超时与重连 |
| `DIAL`/`ACCEPT` | 支持 | 支持 | 支持 | 每个 `RelayChannel` 都能建立并桥接 |
| token 正确/错误/缺失 | 保持现状 | 保持现状 | 保持拒绝语义 | token 不进入日志、metrics、错误正文 |
| 旧客户端访问 TLS 入口 | 不支持 | 不支持 | — | 明确失败，不回落明文 |
| TLS 证书错误/主机名不匹配 | — | — | 拒绝连接 | 不能通过配置默认跳过校验 |
| TLS 入口不可用时回滚 | 回到旧入口 | 回到旧入口 | 显式切换 | 不自动降级；已有会话关闭可观测 |
| Android 保存/重启/重扫 | — | — | 必须支持 | `relay+tls` 配置、token 持久化和 `device_id` 更新一致 |

代码阶段必须先提供可控的本地 TLS relay fixture，再运行 Rust、桌面和 Android 互通测试；仅有编译通过或明文 relay 测试不能进入发布。实体 Android 相机扫码和 relay-only 仍属于独立的 `Manual-required` 验收。

## 5. 实施边界与停止条件

### 决策、实现与上线前置条件

- [ ] 上线前确认实际需要开放公网 relay 的部署范围、staging 主机与证书；现有 TLS 实现不构成开放公网的授权或验收证据；
- [x] 已为 client-side transport 选定 `rustls`/`tokio-rustls`、Mozilla roots 和标准 DNS/IP 校验；server certificate loading 已使用 `rustls-pki-types::pem::PemObject`；Android 复用 Rust client 的标准验证配置，实体设备验收仍待完成；
- [x] 第 4 节与 TLS 子计划记录 legacy/TLS URI、跨端保存、重连和回滚矩阵；代码兼容回归已合入，设备行仍待执行；
- [x] client-side 证书错误 fixture 已由 PR #58 准备；server 双监听 fixture 已覆盖 TLS↔TLS bridge、TLS host↔legacy dialer 共享 rendezvous、TLS listener 明文拒绝和 no-downgrade；PEM loader 已覆盖空文件、错误 key、重复 key 和不匹配证书。
- [x] 四通道 Noise IK 的 Control/Screen/Input/File 本地回归已补齐；仍待 Desktop/Android 实机验收和 staging rollback；`relay_register` / `relay_dial` / `relay_accept` 的 TLS API 接线已完成。

### 代码阶段最小切片

1. 抽象 relay transport，使明文和 TLS 共用 `TRLY1` parser、限流、超时和桥接逻辑；
2. 增加显式 TLS relay 地址解析和服务器校验；
3. 仅加入必要的迁移遥测（模式、连接失败类别、活动 tunnel 计数），不得记录 token、证书私密材料或控制载荷；
4. 补齐桌面/Android 保存、重连、重扫和回滚测试；
5. 在旧入口和新入口都完成互通后，才评估旧入口的下线时间。

任一阶段出现证书校验绕过、隐式明文降级、旧客户端无法通过旧入口、token 进入日志、或 Noise 会话身份回归，立即停止迁移并回退到当前 `TRLY1` 实现。没有这些证据之前，不增加设备 token、QUIC 或 relay 端业务状态。

## 6. 当前结论

本 ADR 的决策和边界已落地到 client/server transport 与业务接线：`RelayStream`、TLS 1.3 client/server config、标准 DNS/IP 校验、证书失败、no-downgrade、双监听 bridge fixture、relay API 的 TLS register→dial→accept implementation path 回归、Desktop/Android/iOS relay wiring、明文/`relay_token` 配对安全确认与告警（PR #100/#101/#103），以及 PR #105（`90cf0ec`）新增的 `tetherly_relay` plain/TLS 分面 Prometheus 计数器（含握手失败/超时与限连丢弃、32 并发 metrics 连接上限）与无凭据回显的 `tetherly relay status/config` CLI；这不等于 TLS relay 已完整可用。`v0.6.17` 尚未打 tag 发布，当前线上 relay 继续按 `deploy/relay/README.md` 的受信任加密网络/隧道要求运行；没有 staging rollback 和现场设备证据前，不新增 Release 资产或生产部署。下一轮是 staging 和实体 Android/iOS 设备验收，并保持旧 listener 可回滚。
