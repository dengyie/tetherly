# ADR-140: 移动端双向实时投屏与跨平台远程控制架构设计规范（Android & iOS）

状态: 已定稿（基础双向投屏/远控/中继/iOS/AirPlay 2 落地于 PR #27；主线已合入 Waves 1–5 至 `90cf0ec` / PR #105，当前推进 Wave 6 Desktop→Mobile 反向接收与跨端对齐；`v0.6.17` 尚未打 tag，实机硬件与 staging 验收仍待执行）
基准版本: v0.6.2 (`32b0df8`)  
创建日期: 2026-12-08  
关联 ADR: [ADR-138 远程桌面控制](138-remote-desktop-control.md) · [ADR-139 控制客户端架构](139-control-client-architecture.md) · [ADR-006 EasyTier](006-easytier.md)

---

## 1. 背景、目标与已拍板的 7 项产品决策

Tetherly 在 v0.6.0–v0.6.2 已完成 Windows / macOS / Linux 桌面端的核心闭环（SPAKE2 + Noise IK 前向安全通道、45717–45720 四端口体系、WebCodecs H.264 硬件直通、多屏远控、跨屏漫游与原生文件拖拽）。但移动端当前仅停留在 Phase 1 的 Android 单主机通知转发器（`PHONE_CAPS = ["notify", "clip", "file"]`），尚未实现最初立项的核心愿景：**手机与桌面端（Windows / macOS）双向投屏与远程控制**。

经架构对齐，已确立以下 **7 项核心产品与工程决策**：

| 编号 | 决策维度 | 最终拍板结论 |
|---|---|---|
| **D1** | **移动端平台覆盖与技术栈** | **Android + iOS 双端全覆盖**。共享 Rust 协议/加密/传输核心，UI 与 OS 媒体/系统服务坚持**原生双端（Android Jetpack Compose + iOS SwiftUI）**：控制面走精确 FFI/JNI（长期 UniFFI），**压缩视频码流与像素表面绝不经高级语言序列化拷贝**（Android `MediaCodec ↔ SurfaceView` / `DirectByteBuffer`；iOS `VideoToolbox ↔ AVSampleBufferDisplayLayer` / App Group Unix Socket）。明确排除 Tauri 2 Mobile（WebView 无 OSR/纹理嵌入且插件生命周期脆弱），亦不引入 Flutter Engine 额外维护税。 |
| **D2** | **双向功能范围** | **双向功能全做齐**：<br>① **方向 A（手机 → Win/Mac 实时投影 + 桌面反向控制手机）**：采用 **Standard（零 ADB 纯 App：`MediaProjection` + `AccessibilityService`）+ Pro（可选 Shizuku / 无线 ADB 解锁 `appops` 免弹窗、`InputManager`/UHID、熄屏投屏、独立虚拟副屏）** 双引擎架构，深度借鉴 `scrcpy v3/v4` 体验。<br>② **方向 B（手机 → Win/Mac 远程控制）**：全功能远控 Windows & macOS。 |
| **D3** | **手机控桌面主场景** | **以操作桌面软件 / 办公 / 终端为主，少部分看视频，不玩游戏**。交互优先打磨**加速触控板模式 + 直触模式切换、`TYPE_INPUT_UNICODE` 中文 IME 无损输入、粘滞修饰键与 OS 自适应宏条、多显示器切换与可调画质预设**；桌面硬件 H.264 编码（Windows Media Foundation / macOS VideoToolbox）与双向音频随后作为体验增强落地。 |
| **D4** | **跨网络接入策略** | **默认局域网（mDNS `_tetherly._tcp.` 零配置直连），外部网络多路径自动降级可达**：优先直连 LAN 私网 IP → 其次 EasyTier Mesh（`10.144.144.x`）→ 再次**自建无状态端到端盲中继（`tetherly-relay`，Noise IK 端到端加密，服务器仅转发密文，解决手机开启 Clash/Shadowrocket VPN 时与 EasyTier `VpnService` 互斥的痛点）**，并规划 Stage 2 QUIC Datagram 抗弱网演进。 |
| **D5** | **桌面端手机投屏窗形态** | **独立可调大小的 scrcpy 风格悬浮小窗**：Tauri 2 多窗口（`phone-mirror-<peer_id>`），支持自由拖拽缩放与**纵横比锁定**（横竖屏旋转实时重算画幅）、始终置顶开关、悬停精简控制条（返回/主页/多任务/旋转/熄屏/音量）、鼠标右键=返回/中键=主页映射，以及向窗口直接拖放文件/APK。 |
| **D6** | **iOS 双轨投屏与反控边界** | **两条路线都要**：<br>① **Track 1（自研 iOS App）**：SwiftUI + Rust 核心；支持远控 Win/Mac（`AVSampleBufferDisplayLayer` 硬解）+ 系统级投屏（`RPBroadcastSampleHandler` 50MB 极限内存管控 / iOS 27 `SCStream`），跨网走 EasyTier / `tetherly-relay`。<br>② **Track 2（桌面端免 App AirPlay 2 接收侧车）**：严格以**独立外部 GPL-3.0 进程**形式集成 `UxPlay -vrtp` / `uxplay-mini`，通过本地 loopback RTP 解包接入 Tetherly 36B H.264 悬浮窗（保持 Tetherly 主仓 Apache-2.0/MIT 许可证绝对洁净），并预留可选 ESP32-S3 USB/BLE HID 硬件反控扩展接口（借鉴 `iscrcpy`）。 |
| **D7** | **分支与交付纪律** | **不改动 `main` 与现有桌面工作树**，在独立特性分支 `feat/mobile-projection-and-remote-control` 推进，向 GitHub 提交 PR 并确保全平台 CI 绿灯。 |

---

## 2. GitHub 开源方案深度调研总结（2025–2026）

为避免重复造轮子与踩入移动平台已知深坑，本规范吸收了 GitHub 主流开源项目的一线工程经验：

| 开源项目 | 值得吸收的核心设计 | 必须规避的真实陷阱 |
|---|---|---|
| **[Genymobile/scrcpy](https://github.com/Genymobile/scrcpy)** (`v3.3.4` / `v4.0`) | ① 手机反连主机消除监听竞态；② `KEY_REPEAT_PREVIOUS_FRAME_AFTER` 保证静止页首帧/尾帧必达；③ `--new-display` 虚拟副屏 + `SET_DISPLAY_POWER` 熄屏投屏；④ v4.0 窗口纵横比锁定 + 横竖屏只传编码尺寸不锁死方向；⑤ 右键=返回、中键=主页、`INJECT_TEXT` 中文输入、剪贴板 ACK 防竞态、拖放文件/APK 安装。 | 强依赖 `shell` 权限与 ADB 调试；协议版本强绑定。Tetherly 采用“Standard 零 ADB 兜底 + Pro Shizuku/ADB 增强”，对外统一走版本兼容的 Tetherly 加密线协议。 |
| **[rustdesk/rustdesk](https://github.com/rustdesk/rustdesk)** (Android & `hwcodec`) | ① **Android 14+**：必须在 `mediaProjection` 前台服务内复用单一 `MediaProjection` + `VirtualDisplay`，绝不每连一次重建；② `AccessibilityService` + API 33 `getInputMethod()` 注入文本；③ 办公向直触/鼠标双模式与工具栏。 | ① **三星 Exynos OMX 编码器在 CBR 模式下会初始化后停帧** → 强制默认 `BITRATE_MODE_VBR`；② 软键盘模拟按键易导致中文重删吞字 → Tetherly 直接用 `TYPE_INPUT_UNICODE (0x0409)`；③ Flutter 二进制信使传位图耗时 70–90ms → Tetherly 像素全程留原生 Surface。 |
| **[bk138/droidVNC-NG](https://github.com/bk138/droidVNC-NG)** | ① 严格先 `startForeground(mediaProjection)` 再 `getMediaProjection()`；② 识别到 **Android 15 锁屏会强行终止非 `appops` 授权的 `MediaProjection`**；③ 给出 `adb shell cmd appops set ... PROJECT_MEDIA allow` 持久化授权方案。 | VNC 像素帧带宽大、无硬件 H.264 管线；Android 16 起部分敏感 View 可屏蔽无障碍。 |
| **[Miuzarte/ScrcpyForAndroid](https://github.com/Miuzarte/ScrcpyForAndroid)** / **[MuntashirAkon/libadb-android](https://github.com/MuntashirAkon/libadb-android)** / **[RikkaApps/Shizuku](https://github.com/RikkaApps/Shizuku)** | App 内自举提权路径：通过 Shizuku Binder 或内置无线 ADB 客户端（SPAKE2+TLS 配对）免 PC 数据线自动授 `PROJECT_MEDIA` 与获取 `shell` 能力。 | `LADB` 与 `Shizuku` 不可同时占本地 `adbd`；需明确区分 Standard 模式（零前提）与 Pro 模式（依赖 Shizuku 或无线调试）。 |
| **[moonlight-stream/moonlight-android](https://github.com/moonlight-stream/moonlight-android)** & **[ClassicOldSong/Apollo](https://github.com/ClassicOldSong/Apollo)** | ① Android `MediaCodec(KEY_LOW_LATENCY=1, KEY_OPERATING_RATE=MAX, KEY_PRIORITY=0)` 直接输出 `SurfaceView` 压低解码延迟到 3–8ms；② 分离网络 RTT 与解码耗时统计；③ 触控板相对手势体系。 | **联发科 `c2.mtk.*` Codec2** 常忽略标准 `KEY_LOW_LATENCY`，需提供 SoC vendor flag 实验开关与回退；Apollo SudoVDA 仅限 Windows 且与其他虚拟屏驱动冲突，仅作可选增强。 |
| **[livekit/client-sdk-swift](https://github.com/livekit/client-sdk-swift)** | iOS 系统录屏 `RPBroadcastSampleHandler` **50 MB 内核硬上限**生存法则：单例复用 `CIContext(cacheIntermediates: false)`、`CVPixelBufferPool` 即刻降采样、VideoToolbox 硬编 H.264、通过 App Group Unix Domain Socket 小块推送至主 App 联网；iOS 27+ 支持 App 内 `SCStream`。 | 在 Extension 内直接跑完整网络/WebRTC 栈必触发 `EXC_RESOURCE ActiveHard 50 MB` 闪退。 |
| **[FDH2/UxPlay](https://github.com/FDH2/UxPlay)** (`1.73.7`) / **[xiaozhuai/uxplay-mini](https://github.com/xiaozhuai/uxplay-mini)** / **[xiaozhuai/iscrcpy](https://github.com/xiaozhuai/iscrcpy)** | ① `uxplay -vrtp` / `uxplay-mini` 将 AirPlay 2 镜像解密后的 H.264/H.265 转成 loopback RTP 流给自有播放器；② `iscrcpy` 证明了“AirPlay 视觉 + ESP32-S3 USB/BLE HID + 辅助触控”是免越狱反控 iPhone 的唯一通用工程解。 | **UxPlay 全系均为 GPL-3.0**！Tetherly 为 `Apache-2.0 OR MIT`，**严禁静态链接**，只允许作为用户按需下载/外置的独立进程 sidecar 运行并通过本地 loopback RTP 通信。 |
| **[n0-computer/iroh](https://github.com/n0-computer/iroh)** vs 自建 Relay | 零知识盲中继（Relay 只见密文路由公钥）+ P2P 优先自动升级/降级思想；QUIC Connection ID 支持 Wi-Fi↔5G 无感迁移且消除队头阻塞。 | 直接把 `tetherly-net` 替换为 `iroh` 会破坏现网桌面端四端口协议与静态依赖政策；**最优演进是在保留 Noise IK 协议栈上加装轻量盲中继 `tetherly-relay`，Stage 2 再增设 QUIC Datagram 视频面**。 |

---

## 3. 总体架构与核心约束解决（Reverse-Role Attach）

### 3.1 为什么原有桌面架构无法直接接收手机投屏？
代码审计（v0.6.2）实锤：
1. 桌面端 `open_screen` (`runtime/screen_stream.rs`) 和 `open_remote_session_input` (`runtime/input/session.rs`) 均要求**对端开放入站 TCP 监听端口**并在 `CapsUpdate` 宣告 `screenport` / `inputport`；
2. 桌面端 `accept_screen` (`45720`) 无条件调用 `attach_screen_server`（桌面当发送方），`accept_input` (`45719`) 无条件调用 `attach_input_client`（桌面当受控方）；
3. 手机在 NAT、移动热点、企业 Wi-Fi 或 iOS 后台环境中**无法可靠接收外部入站 TCP 拨号**。

### 3.2 Reverse-Role Attach 全出站双向拓扑
解决原则：**所有媒体与输入连接均支持由手机纯出站拨号桌面端（`45717 / 45719 / 45720`），通过 `45717` 显式授权 + `Hello.caps` 角色声明实现安全反转**：

```mermaid
flowchart LR
    subgraph Mobile["手机端 (Android Compose / iOS SwiftUI)"]
        MUI["原生 UI / SurfaceView / AVSampleBufferDisplayLayer"]
        MCap["捕获与反控服务\nAndroid: MediaProjection / Shizuku + AccessibilityService\niOS: ReplayKit Extension (App Group) / SCStream"]
        MCore["Rust 核心 (tetherly-android / tetherly-mobile)\nMulti-Host Hub + tokio::select! + 分片重组 + Noise IK"]
        MUI <--> MCore
        MCap <-->|"DirectByteBuffer / 零拷贝 Ring"| MCore
    end

    subgraph Net["加密多路径传输"]
        L["LAN 直连 (mDNS) -> EasyTier (10.144.144.x) -> tetherly-relay 盲中继"]
    end

    subgraph Desktop["Windows / macOS (tetherly-node + Tauri 2 Client)"]
        D45717["45717 Control: RemoteSessionRequest/Resp (Standard | PushMirror | PullMirror)"]
        D45720["45720 Screen: 默认 Server | 若 caps含 screenrole=source+session -> 反转 Viewer"]
        D45719["45719 Input: 默认 Target | 若 caps含 inputrole=target+session -> 反转 Controller"]
        DWin["Tauri 2: RemoteDesktop.svelte & 独立可调小窗 (WebCodecs 硬解)"]
        D45717 --> D45720 --> DWin
        D45717 --> D45719 <--> DWin
    end

    MCore <--> L <--> D45717
    MCore <--> L <--> D45720
    MCore <--> L <--> D45719
```

#### 三种会话方向完整流转：
1. **方向 B — 手机远程控制 Win/Mac（`direction = standard`，默认）**：
   - 手机 `45717` 发 `RemoteSessionRequestFrame(Standard)` → 桌面校验 `InputTunnelPolicy` 后回 `Resp(accepted=true, screen_width, screen_height, keymap_profile)` 并自动允许屏幕流；
   - 手机直拨桌面 `45720`（发 `SetStreamEncoder` + `Start`，收 H.264 Annex-B 喂给硬解 `SurfaceView`/`AVSampleBufferDisplayLayer`）和 `45719`（发 `Enter` + `Move`/`Button`/`Wheel`/`Key`/`Unicode`）。**手机全程零监听端口**。
2. **方向 A1 — 手机主动投屏到 Win/Mac（`direction = push_mirror`）**：
   - 手机 `45717` 发 `RemoteSessionRequestFrame(PushMirror, allow_control, screen_width, screen_height, keymap_profile="identity")`；
   - 桌面登记 `PendingReverseMirror { peer_id, session_id, allow_control, expires_at = now + 30s }` 并注册 `SessionController`（`embedded = true`），回 `Resp(accepted=true)`；
   - 手机立即拨号桌面 `45720`（`Hello.caps` 携带 `screenrole=source` + `session=<id>`）推 H.264 Annex-B；若 `allow_control == true`，再拨号桌面 `45719`（`Hello.caps` 携带 `inputrole=target` + `session=<id>`）接收桌面下发的鼠标/触控/按键/系统动作。
3. **方向 A2 — 桌面主动拉起手机投屏（`direction = pull_mirror`）**：
   - 桌面在 `RemoteDesktop` / 手机小窗点击「连接手机」，检测到对端支持 `reverse_mirror=1` 且为移动端；
   - 桌面预登记 `PendingReverseMirror(30s)` 后经 `45717` 下发 `RemoteSessionRequestFrame(PullMirror)`；
   - 手机弹窗（或已持有授权/Pro 模式免弹窗）确认后回 `Resp(accepted=true)`，随即反连桌面 `45720(screenrole=source)` 与 `45719(inputrole=target)`。

---

## 4. 线协议增量规范（`tetherly-core`，100% 向后兼容 v0.6.2）

### 4.1 二进制输入帧扩展（`crates/tetherly-core/src/input.rs`，`TIN1` 协议）
所有新增帧复用 13 字节 `TIN1` 头（`magic="TIN1" | proto=1 | seq: u64be`），且 **`flags = 0`**（不置 `FLAG_MUST_UNDERSTAND`，保证老节点安全忽略或按能力位协商）：

| 帧常量 | Hex | 载荷布局（在 13B `TIN1` 头之后） | 能力令牌 | 语义说明 |
|---|---|---|---|---|
| `TYPE_INPUT_TOUCH` | `0x040A` | `pointer_id(u8) \| action(u8) \| x(i32be) \| y(i32be) \| pressure(u16be)` (12B) | `inputtouch=1` | 多点触控事件：`action` 为 `0=Down, 1=Move, 2=Up, 3=Cancel`；`x,y` 严格校验 `0..=10_000`；`pressure` 归一化 `0..=65535`。支持桌面触屏透传及 `Ctrl+滚轮` 双指捏合缩放。 |
| `TYPE_INPUT_DEVICE_ACTION` | `0x040B` | `action(u8)` (1B) | `mobileactions=1` | 手机专属系统与导航动作：`1=Back`, `2=Home`, `3=Recents`, `4=Notifications`, `5=QuickSettings`, `6=Power/ScreenOff`, `7=VolumeUp`, `8=VolumeDown`, `9=Rotate`, `10=LockScreen`, `11=AppSwitch`。 |

### 4.2 会话信令与能力令牌扩展（`crates/tetherly-core/src/remote_session.rs`）
- `RemoteSessionDirection`：`standard`（默认）| `push_mirror` | `pull_mirror`。
- `RemoteSessionRequestFrame (0x0229)` 增补向后兼容 JSON 可选字段（`#[serde(default, skip_serializing_if = "Option::is_none")]`）：
  - `direction: Option<RemoteSessionDirection>`
  - `allow_control: Option<bool>`
  - `screen_width: Option<u32>`
  - `screen_height: Option<u32>`
  - `keymap_profile: Option<String>`
- 新增能力令牌常量：
  - `REVERSE_MIRROR_CAP = "reverse_mirror=1"`（在 `45717` 宣告支持接收 `PullMirror` 并反连）
  - `SCREEN_ROLE_SOURCE_CAP = "screenrole=source"`（仅在 `45720` `Hello.caps` 携带）
  - `INPUT_ROLE_TARGET_CAP = "inputrole=target"`（仅在 `45719` `Hello.caps` 携带）
  - `session_cap(id)` → `"session=<id>"`（通过 `InputTunnelValidator::validate_session_id` 严格校验）
- **Fail-Closed 安全门禁**：
  - 桌面 `accept_screen` / `accept_input` 收到角色反转请求时，**必须**同时校验：① `admit_channel` 已配对且未拉黑；② `pending_reverse_mirror` 存在且 `peer_id == sess.peer_id && session_id == sid && now_ms <= expires_at_ms`；③ 对 `inputrole=target` 还必须校验 `allow_control == true`。任意一项不满足立即拒绝并记 `AuditCategory::Security`！
  - 同时修复 `store.rs::platform_family`：把 `"android"`（3）与 `"ios"`（4）从通用 bucket 分离，在 `keymap = "auto"` 下对移动端目标保持 `KeyMapProfile::identity()`，根治 Windows 控手机时误把 `Ctrl` 映射为 `Win` 的隐蔽缺陷。

---

## 5. Android 双引擎详细设计（Standard + Pro）

### 5.1 共享 Rust 核心（`crates/tetherly-android` → 长期统一为 `tetherly-mobile`）
- **全事件驱动多主机 Hub**：废弃 150ms `RECV_TICK` 轮询，全部通道（`45717`/`45719`/`45720`）运行在单任务 `tokio::select!` 上（严格恪守 `ActiveSession` `&mut self` 单拥有者与自动 `TAG_REKEY` 契约）；保存 `hosts.json`，支持 `tetherly://pair?addrs=...&port=45717&pin=...` 扫码配对与 LAN → EasyTier → Relay 优先级自动拨号切换。
- **零积压媒体队列**：
  - 收流（`rd_viewer.rs`）：`ScreenAssembler` 重组 `TMV1`/`TMF1` H.264 Annex-B；有界 FIFO（深 30）满时清非 IDR 并自动发 `ControlMsg::KeyframeRequest`。
  - 推流（`mirror_host.rs`）：有界缓冲（深 2），写阻塞时丢旧 P 帧并向 Android `MediaCodec` 发 `request_idr`，保障交互实时性；并行监听桌面发回的 `KeyframeRequest` / `SetStreamEncoder` / `Stop`。

### 5.2 Standard 引擎（零门槛开箱即用）
1. **Android 14/15 `MediaProjection` 合规采集**：
   - 独立 `ProjectionService`（`foregroundServiceType="mediaProjection"`），严格先 `startForeground()` 再 `getMediaProjection()`；
   - **注册 `MediaProjection.Callback` 先于 `createVirtualDisplay()`**（否则 Android 14 必抛 `IllegalStateException`）；
   - 整次投屏复用同一 `MediaProjection` + `VirtualDisplay`，横竖屏旋转调用 `VirtualDisplay.resize()` 并重置编码器发新 SPS/PPS/IDR；监听 `onStop()` 处理 Android 15 锁屏中断。
2. **零拷贝硬件编码（`Surface → MediaCodec`）**：
   - `COLOR_FormatSurface`、`KEY_MAX_B_FRAMES = 0`、`KEY_I_FRAME_INTERVAL = 2`、`KEY_REPEAT_PREVIOUS_FRAME_AFTER = 100_000` us、`BITRATE_MODE_VBR`；
   - 缓存 `BUFFER_FLAG_CODEC_CONFIG`（SPS/PPS），在每个 IDR 前自动拼接为规范 Annex-B 推入 `NativeBridge.mirrorPushH264`，桌面 WebCodecs 随时秒解；动态响应桌面码率与 IDR 请求。
3. **无障碍反向控制（`TetherlyInputService : AccessibilityService`）**：
   - **增量连续拖拽**：API 26+ `StrokeDescription(..., willContinue = true)` 实时分段派发，彻底解决传统无障碍“松手才出轨迹”的延迟；
   - **中文文本直输**：API 33+ 优先走 `AccessibilityService.getInputMethod().currentInputConnection.commitText()`（不污染剪贴板），API 26–32 回退焦点 `ACTION_SET_TEXT`；
   - **导航与系统键**：`GLOBAL_ACTION_BACK / HOME / RECENTS / NOTIFICATIONS / QUICK_SETTINGS / LOCK_SCREEN`。

### 5.3 Pro 引擎（可选 Shizuku / 无线 ADB 增强，M3 落地）
对齐 `scrcpy v3` 体验，App 内提供「Pro 增强模式」开关：
- **免系统确认弹窗**：借助 Shizuku 或本地无线 ADB 一键执行 `cmd appops set app.tetherly PROJECT_MEDIA allow`（Android 15 锁屏重连后亦可无感续投）；
- **熄屏投屏与独立虚拟副屏**：通过 Shizuku shell 权限启动轻量 `app_process` 侧车（复用 `scrcpy` 经验证的 `SurfaceControl` / `DisplayManager.createVirtualDisplay` / `InputManager.injectInputEvent` / UHID 路径），实现手机熄屏挂机投屏、独立虚拟副屏在 PC 开独立 App 窗口、密码框与系统级物理键完整穿透注入。

### 5.4 方向 B：手机远程控制 Win/Mac 客户端体验
- **零拷贝硬解**：`MediaCodec`（API 30+ `KEY_LOW_LATENCY=1`、`KEY_OPERATING_RATE=MAX`、`KEY_PRIORITY=0`）直接输出到 `SurfaceView`；针对联发科设备提供低延迟 vendor key 实验开关。
- **双模式指针与本地软光标**：
  - **触控板模式（默认，办公最优）**：非线性指针加速（微调精准 + 快速一挥跨 2.5K 屏）、本地绘制 0ms 软光标消除感知滞后、轻点左键、双击按住拖拽、长按/双指轻点右键、双指平滑滚轮（带小数余数）、三指呼出键盘；
  - **直触模式**：精确映射视频区 `0..=10000`、双指捏合 1.0×–4.0× 局部放大。
- **中文 IME + 专业工具条**：透明 `InputConnection` 捕获完整中文上屏文本走 `TYPE_INPUT_UNICODE`；可滑动粘滞修饰键条（`Ctrl/Alt/Win-Cmd/Shift/Esc/Tab/方向键`）+ 按宿主 OS 自动切换的热键宏（Win `Alt+Tab`/`Win+D`/`Ctrl+Alt+Del`，Mac `Cmd+Tab`/`Cmd+Space`）；完整透传外接蓝牙键鼠。

---

## 6. iOS 双轨架构设计（M4–M5 落地）

### 6.1 Track 1：自研 iOS App（SwiftUI + `tetherly-mobile` UniFFI）
1. **iPhone 远控 Win/Mac**：
   - 将桌面端推来的 H.264 Annex-B 转换为 `CMBlockBuffer` / `CMSampleBuffer`（提取 SPS/PPS 构造 `CMVideoFormatDescription`）直接喂入 **`AVSampleBufferDisplayLayer`**，Apple Silicon 硬件直出，延迟 3–8ms；
   - 复用与 Android 相同的触控板/直触手势、中文 IME `TYPE_INPUT_UNICODE` 与 `Cmd/Ctrl` 粘滞键条。
2. **iPhone 投影到 Win/Mac（跨网 & LAN 加密）**：
   - **iOS < 27 通用路径（ReplayKit `RPBroadcastSampleHandler`）**：严格遵守 **50 MB 内核硬上限**——单一复用 `CIContext(.cacheIntermediates: false)` + `CVPixelBufferPool` 即刻缩放（如 720p/1080p）→ `VTCompressionSession` 硬件 H.264（`RealTime=true, AllowFrameReordering=false`）→ 通过 **App Group Unix Domain Socket** 分块（~10 KB）流式交给主 App 的 Rust Noise IK 会话发送；
   - **iOS 27+ 现代路径**：检测 `ScreenCaptureKit`（`SCStream`）可用时优先在主 App 内直接采集推流，彻底摆脱 50MB Extension 限制；
   - **防后台断连**：利用广播活跃期 / VoIP/Network 保活策略及自动重连恢复提示。

### 6.2 Track 2：桌面端可选 AirPlay 2 接收侧车（免 App 投屏）+ 硬件反控扩展
- **严格许可证隔离（核心法律红线）**：`FDH2/UxPlay` 及 `uxplay-mini` 为 **GPL-3.0**。Tetherly 主程序及桌面壳（`Apache-2.0 OR MIT`）**绝不静态或动态链接其源码/库**。
- **外部 Sidecar 架构**：桌面用户可在设置中一键安装/启用外部 `uxplay-mini`（或 `uxplay`）二进制作为可选插件，Tetherly 以子进程拉起并传入 `-vrtp "config-interval=1 ! udpsink host=127.0.0.1 port=<ephemeral>"`（+ `-artp` 音频）；桌面 `tetherly-node` 监听本地 UDP RTP（RFC 6184 H.264 解包为 Annex-B）后直接灌入现有 36B H.264 悬浮小窗管线。
- **可选 iOS 反控扩展（BLE/USB HID）**：由于 iOS 沙盒严禁任何 App Store/侧载 App 注入跨应用触摸，后续可参考 `iscrcpy` 为需要反控 iPhone 的用户提供独立 **ESP32-S3 USB/BLE HID** 桥接插件（桌面鼠标键盘经串口/WebSocket 发 HID 报告给 ESP32，iPhone 开启“辅助触控”即出现系统光标）。

---

## 7. 跨网络接入、桌面悬浮窗与双向音频规划

### 7.1 跨网络多路径连接与 `tetherly-relay`
移动端保存每台主机的多候选端点，按健康度与优先级顺序探测/建连：
1. **Priority 1 — LAN 直连**：`NsdManager` 发现或保存的 RFC1918 IP，延迟 1–5ms，带宽跑满；
2. **Priority 2 — EasyTier Mesh (`10.144.144.x`)**：手机开启 EasyTier 无状态节点时的 P2P 虚网直连；
3. **Priority 3 — 自建盲中继 `tetherly-relay`（解决手机代理 VPN 与 EasyTier 冲突）**：
   - 当手机同时开着 Clash/Shadowrocket 等 `VpnService` 导致无法挂载 EasyTier VPN 时，桌面端与手机端可同时出站连接到用户自建云主机上的轻量 Rust 服务 `tetherly-relay`。早期 `TRLY1` 仅使用普通 TCP 并在控制行明文发送共享 token；现主线已按 [ADR-141](141-relay-transport-and-token-evolution.md) 落地显式 `relay+tls://` TLS 1.3 传输、双监听、跨端安全告警及分面指标，但在 staging 现场演练与实机互通完成前，legacy 明文入口仍只应经受信任的加密网络/隧道访问；
   - **会话数据端到端加密**：Relay 解析有界的 `TRLY1` 控制行并按目标 `DeviceId` 建立 rendezvous，之后转发 Noise 密文；它不终止 Noise 会话、不持有设备私钥，因而不能解密屏幕/输入/剪贴板内容。控制行仍暴露路由元数据并携带共享 token，不能据此把整个 relay 传输称为零知识或具备传输机密性；
4. **Stage 2 弱网传输演进**：为跨城 4G/5G 场景在 `tetherly-net` 增设可选 **QUIC (`quinn`) Datagram** 通道承担视频帧传输，激活 `tetherly-core` 已有的 **FEC + 选择性 NACK + TWCC + Trendline 拥塞控制**，消除 TCP 队头阻塞。

### 7.2 桌面端 scrcpy 风格独立悬浮小窗（Wave 2）
- 新增 Tauri 2 独立窗口标签 `phone-mirror-<peer_id>`（可同时悬浮多个手机），特征：
  - **可调大小 + 比例锁定**：监听手机实时帧尺寸 `width × height` 自动锁定窗口纵横比缩放（横竖屏旋转自动调整窗体宽高并保持居中锚点）；
  - **置顶 & 无边框精简态**：支持 Always-on-Top 与悬停才显露的顶/底极简控制栏（返回 / 主页 / 多任务 / 旋转 / 熄屏 / 静音 / 截屏）；
  - **scrcpy 鼠标快捷键**：可选“鼠标右键 = Android 返回，中键 = 主页，Ctrl+滚轮 = 双指捏合缩放”；
  - **窗内拖放**：把电脑文件拖入悬浮小窗即经 `45718` 发送到手机，`.apk` 自动触发安装提示。

---

## 8. 分阶段实施路线图（Milestones）

| 阶段 | 核心交付内容 | 进度状态 |
|---|---|---|
| **M0 + M1 + M2（PR #1 Wave 1）** | ① **ADR-140 架构定稿**；② **`tetherly-core` 协议扩展**（`TYPE_INPUT_TOUCH 0x040A`、`TYPE_INPUT_DEVICE_ACTION 0x040B`、`RemoteSessionDirection`、反向角色 capability）；③ **`tetherly-node` Reverse-Role Attach & Android keymap 修复 + `phase5` 集成测试**；④ **`crates/tetherly-android` 全重构**（多主机 `hosts.json`、扫码解析、`tokio::select!` 事件驱动、`rd_viewer`、`mirror_host`、完整 JNI）；⑤ **Android Compose 完整客户端**（多设备管理、`NsdManager` 发现、`MediaProjection` + `MediaCodec Surface` 投屏、`AccessibilityService` 反向控制、`MediaCodec` 低延迟硬解 `SurfaceView` 远控 Win/Mac、加速触控板/直触/中文 IME/热键条）。 | **✅ 已交付** |
| **M2.5（PR #1 Wave 2）** | ① **`tetherly-api` + `tetherly-node` 桌面端桥接扩展**（`RemoteInputItem::{Touch, DeviceAction}`、`RemoteSessionStatus::{direction, allow_control, peer_platform}`、`PinGrant.pair_uri/addrs/port`、SSE `remote_mirror_requested`、`phase5 m7_5` HTTP E2E）；② **`tetherly-shell` (`mirrorwin.rs`)** 独立无边框置顶/比例锁定悬浮小窗生命周期；③ **桌面 SPA (`client/`)**：零依赖 ISO/IEC 18004 二维码扫码配对（概览页）、**scrcpy 风格独立可调纵横比悬浮手机小窗 `PhoneMirror.svelte`**（右键返回/中键主页/`Ctrl+滚轮`双指捏合/物理导航栏/窗口拖放直传文件与 APK）、`RemoteDesktop.svelte` `touch-none` & 移动端快捷操作条。 | **✅ 已交付** |
| **M3（Wave 3 + Wave 6）** | ① **桌面端原生硬件 H.264 编码**：Windows Media Foundation H.264 硬件 MFT（事件驱动 + 同步回退、`ICodecAPI` 低延迟零 B 帧）与 macOS VideoToolbox C FFI，初始化/编码失败透明回退 `OpenH264`；② **Android Pro 增强引导（`AndroidProHelper`）**：`PROJECT_MEDIA` `AppOpsManager` 授权检测、`AndroidManifest.xml` Shizuku `<queries>` 可见性、一键复制 ADB 命令与双向剪贴板自动同步；③ **后续演进**：双向音频路由、Android Shell 侧车熄屏/`--new-display` 虚拟屏。 | **✅ PR #27 已落地（WMF/VT 硬编与 Android Pro）**；双音频/熄屏待后续 |
| **M4（Wave 4 + Wave 6）** | ① **自建 E2E 盲中继 `tetherly-relay` 与全链路加固**：`TRLY1` 协议、NAT 黑洞读超时重连、IPv6/DNS 单地址超时预算、服务配额与优雅排空、`--metrics-listen` `/health`/`/metrics`、`deploy/relay` Docker/systemd 部署模板与 `release.yml` 分发；② **跨网多路径与文件接收闭环**：Android 45718 文件/APK 接收与一键安装、Relay→LAN 20 秒探测自动升维、二维码内嵌中继参数；③ **后续演进**：QUIC Datagram 视频通道、经 Relay 转发 45718 文件通道。 | **✅ PR #27 已落地（`tetherly-relay` 生产加固与 45718 文件接收）**；QUIC/中继传文件待后续 |
| **M5（Wave 5 + Wave 6）** | ① **Track 1：iOS SwiftUI 原生客户端 + Rust C-FFI `staticlib`**：`tetherly_mobile.h` 42 个 `extern "C"` 符号、`AVSampleBufferDisplayLayer` 硬解远控、ReplayKit 50MB 防爆丢帧与串行编码扩展、`PairUri.device_id` 中继配对、及 GitHub Actions `macos-latest` `ios` CI（`xcodebuild` + `aarch64-apple-ios-sim` `staticlib`）核验；② **Track 2：桌面端 GPL 隔离 AirPlay 2 端到端闭环**：`uxplay-mini`/`uxplay` 外置进程校验与 `stderr` 诊断、RFC 6184 H.264 解包修复、冷启动首帧 IDR 缓存、托盘态 Rust 侧自动拉起小窗与 SPA 实时轮询/启停控制；③ **后续演进**：macOS Xcode 真机签名分发与可选 ESP32-S3 HID 硬件反控扩展。 | **✅ PR #27 已落地（iOS/CI 核验 & AirPlay 2 E2E 闭环）**；真机签名与硬件 HID 待后续 |
| **M6（Wave 7：Android-First 真机闭环与双向音频/中继传文件）** | ① **双向音频流闭环（`TYPE_SCREEN_AUDIO = 0x050C` / `TMA1`）**：桌面端 Windows WASAPI 环回采集 + 渲染播放（非 Windows 提供无害桩实现）、`GET/PATCH /api/v1/remote/session/audio` 静音控制与 SPA `PhoneMirror` / `RemoteDesktop` 开关、`tetherly_mobile.h` 增补 `tetherly_rd_poll_audio` / `tetherly_mirror_push_audio`（共 44 个 C-ABI 符号）、Android `AudioPlaybackCapture`（API 29+）与 `AudioTrack` 低延迟播控；② **盲中继反向拉取传文件（`TFLR` / `FileDecision.reverse_pull`）**：桌面端 `RelayChannel::File` / 45718 校验恒定时间 `file_token` 后直出 `TFL2` 分块（不暴露未认证下载），Android 在中继或无直连 `fileport` 时自动反向拉取并校验 SHA-256 落盘；③ **真机云手机（`SM-F900F` / Android 13）实测与关键缺陷修复**：修复 `rd_viewer.rs` `TYPE_SCREEN_FEC` 丢帧导致的 `>2s without ack` 停顿与首帧竞态、修复 Windows Debug 模式主线程 1 MiB 栈溢出（8 MiB `tetherly-entry` 线程）、`RemoteDesktopActivity` 迁移 `TextureView` 并消除“控制中”与悬浮胶囊重叠、`VideoDecoder` 去除双重 `flush`/放宽 Surface 渲染条件/排除虚拟 `c2.va.*` 优先器并实机验证 `c2.va.avc.decoder` 正常输出桌面画面、`NodeSession` 启动即显示本机 `tdev_*`、汇报真实的 `Build.MODEL` 设备名与 `AddPairHostDialog` 单行标签对齐。 | **✅ PR #27 已落地（Android 真机全链路实测通过 + WASAPI/TFLR 闭环）** |
| **M7（Wave 8：iOS 原生端深度开发、双向音频与 XcodeGen 工程化）** | ① **纯 Swift 共享核心与单元测试（`ios/TetherlyIOSCore`）**：沉淀 `VideoPacketCodec`、`AudioPacketCodec`、`AnnexBParser`、`PCMConverter`、`MirrorSocketCodec` 与 `TrackpadMath`，支持 `swift test --package-path ios/TetherlyIOSCore` 跨平台验证；② **iOS 双向音频闭环**：`RemoteAudioPlayer`（`AVAudioEngine` + `AVAudioPlayerNode` 动态采样率/声道重配、静音与音频会话中断恢复）+ ReplayKit `SampleHandler` 捕获 `.audioApp` PCM 经 App Group `mirror.sock` 回传桌面，并扩展双向编码器指令回传（IDR/码率/FPS/缩放/停止）；③ **远控交互与画质/解码加固**：修复 `VideoDisplayView` 缩放/平移叠加下 `TouchTrackpadView` 手势与直触坐标偏移、直触双指/长按右键先行定位、`RemoteDesktopView` 顶栏胶囊收敛菜单（显示器信息/画质预设/灵敏度/剪贴板直发/关键帧/音频静音）、`Home/End/PgUp/PgDn/F5/Cmd+Tab/Win+L` 扩展快捷键与 iOS 16 `pressesBegan`/`pressesEnded` 外接物理键盘透传；④ **设备协同与工程化打包**：原生 `AVFoundation` 二维码扫码配对 (`QRScannerSheet`)、主机编辑防重名与 PIN 重配、本机 `tdev_*` ID 一键复制、`QuickLookPreviewSheet` + `ActivityShareSheet` 文件预览/保存与磁盘清理、PullMirror 授权弹窗、XcodeGen 模板（`ios/App/project.yml`）与一键未签名 IPA 打包脚本（`scripts/build-ios-ipa.sh`）。注：真机 Xcode 签名、ReplayKit 系统广播及 AltStore/SideStore 侧载实测需在 macOS / Xcode 环境下完成。 | **✅ 代码与工程模板已落地（待 macOS CI 与真机签名实测）** |
| **M8（macOS 双向音频、Android Pro Shizuku 引擎与 Android 应用内更新）** | ① **macOS 桌面端双向音频（Zero Extra Crates）**：`crates/tetherly-node/src/screen/audio.rs` 新增 `DesktopAudioCapture`（macOS 14.2+ CoreAudio Process Tap 动态符号 + `CATapDescription` 聚合采集并排除自身回声）与 `DesktopAudioPlayer`（`AudioToolbox` `AudioQueue` 48kHz 立体声 S16LE 渲染，兼容旧版 macOS），并统一桌面端 `screen_stream.rs` / `runtime.rs` 平台接口；② **Android Pro Shizuku 系统级引擎**：接入 `dev.rikka.shizuku` (`api`/`provider` 13.1.5) 与 `ITetherlyProService.aidl` 特权 `UserService`（`TetherlyProService` / `ProEngineManager`），打通硬件级熄屏挂机（`DisplayPowerBridge`，兼容 Android 8–15 `SurfaceControl`/`DisplayControl`）、免主屏干扰的信任独立虚拟副屏（`VirtualDisplayBridge` + `ProjectionService.startVirtualDisplay`）、系统级 `InputManager` 密码框与多点触控穿透注入及一键 `PROJECT_MEDIA` 持久化授权；③ **Android 应用内 GitHub Releases 自更新**：新增 `AndroidUpdater` / `AndroidUpdateLogic`，支持 ETag 条件轮询、版本防降级比较、可信 GitHub HTTPS 域名白名单、流式下载 `SHA256SUMS` 严格校验与 `FileProvider` 系统安装包调起。 | **✅ 已合入 `main`（CoreAudio 实机采样与实体 Android/Shizuku 验收仍 OPEN）** |
| **M9（Waves 4–6：跨端分享 / URL Handoff / 远程媒体与查找手机双向闭环）** | ① **Wave 4（PR #98 / PR #99，`1baf9e3` / `320f4de`，已合入）**：打通 Mobile→Desktop 出站文件发送与系统分享/`fileImporter`、URL Handoff 发送、媒体快捷指令发送、`rdAudioEnabled` 远控音频能力开关与双向 `FileTransferStatus`；② **Wave 5（PR #100–#103, #105 @ `90cf0ec`，已合入）**：桌面端 `MediaExecutor`/idle-kill/cancel-resume-bundle TOCTOU/AirPlay 退出清理/Relay 指标与 CLI（PR #105）、Tauri 最小权限 capabilities 与 offers/handoffs/QR/media/mirror 加固（PR #103）、Mobile Rust 扩展至 **56 项 C-ABI/JNI 符号**新增 `tetherly_take_handoffs_json`/`tetherly_media_state_json`/`tetherly_take_locate_events_json` 与对应 JNI（PR #102）、Android（PR #101）及 iOS（PR #100）纯可靠性与安全提示加固；③ **Wave 6（Desktop→Mobile 反向接收闭环，分支推进中）**：Wave 6A（iOS [PR #106](https://github.com/dengyie/tetherly/pull/106)，`fb48496`，已合入 `main`）与 Wave 6B（Android `iter/w6-android-parity-docs`：`NativeBridge` 消费 3 项入站 JNI、`DesktopParityPolicy` 严格 `http/https` URL 校验与 JSON 解析、`NodeSession` `StateFlow` 与 `auto_open` 按 ID 去重、`MainActivity` 置顶查找手机横幅/入站 URL 卡片/「桌面正在播放」控板、`ForegroundKeep` 后台 Handoff 通知与 `USAGE_ALARM` 响铃振动生命周期清理）。 | **🚧 代码推进中（`v0.6.17` 尚未打 tag，实体 Android/iOS 硬件与 staging TLS E2E 仍 OPEN）** |
