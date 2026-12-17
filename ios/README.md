# Tetherly iOS Native Client (`TetherlyIOS`)

原生 iOS SwiftUI + VideoToolbox + ReplayKit + AVAudioEngine 客户端，通过 C-ABI (`crates/tetherly-android/include/tetherly_mobile.h`) 与 Rust 核心库通信。

Native iOS SwiftUI + VideoToolbox + ReplayKit + AVAudioEngine client powered by the Rust C-ABI (`crates/tetherly-android/include/tetherly_mobile.h`).

---

## 架构概览 / Architecture Overview

1. **C-ABI 桥接与共享编解码核心 (`TetherlyBridge.swift` + `TetherlyIOSCore` + `tetherly_mobile.h`)**
   - `TetherlyIOSCore` 提供纯 `Foundation` 跨平台可单测的编解码与策略模块：包括 `VideoPacketCodec`、`AudioPacketCodec`、`AnnexBParser`、`PCMConverter`、`MirrorSocketCodec`、`TrackpadMath`、`RemoteKeyboardMapper`、`StreamTelemetryTracker`、`FileTransferStatus`/`OutboundFileValidator`、`HandoffUrlValidator`/`MediaCommand`、桌面端下发模型与策略（`ReceivedHandoff`/`validatedWebURL`/`HandoffInboxPolicy`、`RemoteMediaState`/`RemotePlaybackState`、`LocateEvent`/`LocateAlertPolicy`），以及连接/安全策略（`RelayEndpointClassifier`、`HostMatchPolicy`、`AutoConnectPolicy`、`PullMirrorConsentPolicy`、`PairUriClassifier`、`AudioBufferGate`、`RdReconnectPolicy`、`ClipboardSyncGate`、`RemoteDesktopSettingsStore`、`NetworkPathTransitionPolicy`）。
   - `TetherlyBridge` 封装所有 56 个 `tetherly_*` FFI 函数，自动安全释放 `char *` 与 `TetherlyBytes`，并提供本机 `localDeviceId` (`tdev_*`)、冷启动自动连接、`NWPathMonitor` 网络切换通知、前台剪贴板自动同步、异步文件暂存发送（含 2 GiB / 剩余容量预检与传输生命周期临时文件自动清理）、双向网页 Handoff（含桌面下发 `http://`/`https://` 校验、前台单次自动打开与断开清理）、桌面媒体状态镜像与遥控（`tetherly_media_state_json` + `tetherly_send_media_command`）、设备查找响铃（`tetherly_take_locate_events_json` + `LocateAlertController`）、PullMirror 双步授权、以及接收文件磁盘清理 (`deleteReceivedFile`)。
   - 内置 App Group POSIX Unix Domain Socket 服务端（`group.app.tetherly.shared/mirror.sock`）与静默 `AVAudioEngine` 后台保活（`MirrorBackgroundKeepalive`），零拷贝复用接收来自 ReplayKit 扩展的视频帧 (`0/1`)、音频 PCM 块 (`2`)，并向扩展回推编码器指令（IDR 请求、码率/帧率/缩放调整、停止指令）。
2. **硬件 H.264 解码与双向音频 (`VideoDisplayView.swift` + `RemoteAudioPlayer.swift` + `LocateAlertController.swift`)**
   - 视频基于 `AVSampleBufferDisplayLayer`，后台线程解析 28 字节小端帧头 + Annex-B NAL 流，提取 SPS/PPS 构建 `CMVideoFormatDescription` 并立即上屏（Apple Silicon 3–8ms 延迟；分辨率变化时自动刷新显示层并等待 IDR，并内建丢帧/卡顿重拉关键帧与指数退避自动重连）。
   - 音频通过 `RemoteAudioPlayer` (`AVAudioEngine` + `AVAudioPlayerNode`) 实时播放来自桌面端的 S16LE PCM 流（由 `TetherlyAudioSessionCoordinator` 协调共享 `AVAudioSession`，支持本地即时静音、音量调节、动态采样率/声道切换、中断与路由切换恢复，并与持久化远程桌面音频能力开关解耦）。
   - 查找设备响铃通过 `LocateAlertController` 合成 `AVAudioEngine` 双音脉冲提示音并配合 `UIKit`/`AudioToolbox` 触觉震动，由 `TetherlyAudioSessionCoordinator` 按 `override_silent` 选择 `.playback`/`.ambient` 音频会话，支持 1–60 秒限幅自动停止、远端 `stop` 事件与用户手动 `"停止响铃"` 即时中断。
   - 投屏端 `SampleHandler` 在独立进程中捕获 `.audioApp` 系统内声音，通过内联 Int16/Float32 到 S16LE PCM 转换（不依赖 `TetherlyIOSCore` 的 `PCMConverter`）后经 `mirror.sock` 上传桌面端。
3. **触控板、直触、硬件键盘与便捷协同 (`TouchTrackpadView.swift` + `RemoteDesktopView.swift`)**
   - 支持非线性速度加速触控板、缩放/平移补偿后的直触坐标映射（`0..=10000`）、直触双指/长按右键点击、双指滚动/捏合缩放、外接物理键盘透传（`pressesBegan`/`pressesEnded`，含 ISO 键与 `F13–F24`）、5 行可折叠模拟 PC 键盘、自适应 Windows/macOS 快捷键栏、粘滞修饰键、中文 IME 输入条（`markedTextRange` 组字保护）、多显示器切换与画质预设切换。
4. **扫码配对、TLS 中继与协同文件/网页能力 (`QRScannerView.swift` + `FilePreviewSheets.swift` + `MainHubView.swift`)**
   - 内置 `AVFoundation` 原生二维码扫描器 (`QRScannerSheet`) 与 `tetherly://pair?...` Deep Link 路由，支持手电筒、无摄像头回退提示、`relay+tls://` TLS 1.3 加密中继与一键升级、`relay_token` 遮罩输入及明文风险警示。
   - 支持双向文件传输进度展示与取消（离线/后台安全暂存）、接收文件 `QuickLookPreviewSheet` 原生预览、`ActivityShareSheet` 保存到“文件”/隔空投送、左滑彻底删除，以及双向网页链接协同 (`Handoff` 发送与桌面下发横幅 `"打开"`/`"忽略"` + 最近链接)、桌面 **Now Playing** 媒体状态镜像卡片（曲目/艺术家/专辑/进度/权限门控的播放暂停、上下曲与音量静音控制）与 **设备查找响铃** 顶部告警横幅（`"停止响铃"`）。
5. **系统屏幕广播投屏 (`BroadcastExtension/SampleHandler.swift`)**
   - 针对 iOS Broadcast Upload Extension **严格 50 MB 内存上限**设计：优先采用硬件 `VTPixelTransferSession` + `VTPixelRotationSession` + `CVPixelBufferPool`（NV12，长边限制 `<= 1280`）进行缩放与旋转，仅在镜像 EXIF 方向或硬件传输回退时使用懒加载 `32BGRA` 缓冲与 `CIContext(cacheIntermediates: false)` 渲染后再硬件转为 NV12；经 `VTCompressionSession` 实时硬编 H.264 Baseline，使用有界（`<= 512 KB` 自动回收）scratch 缓冲将 AVCC 转为 Annex-B 并直接写入 `mirror.sock`，结束广播时先关闭套接字唤醒发送阻塞再安全排空队列。

---

## 快速构建与工程化 / Build, XcodeGen & Sideloading

### 1. 运行纯 Swift 编解码与触控数学单元测试（macOS / Linux）

```bash
swift test --package-path ios/TetherlyIOSCore
```

### 2. 构建 Rust XCFramework（在 macOS 上运行）

```bash
./scripts/build-ios-xcframework.sh
```

脚本将编译 `aarch64-apple-ios` 与 `aarch64-apple-ios-sim` 静态库，并生成：
- `target/ios/TetherlyMobile.xcframework`
- `ios/TetherlyIOS/Frameworks/TetherlyMobile.xcframework`

### 3. XcodeGen 一键生成 Xcode 工程

`ios/App/project.yml` 定义了主 App (`TetherlyApp`) 与系统屏幕广播扩展 (`BroadcastUpload`) 两个 Target，并预配置了 `Info.plist` 权限（本地网络、Bonjour `_tetherly._tcp`、相机扫码、`tetherly://` URL Scheme 与后台音频；`UIFileSharingEnabled` 与 `LSSupportsOpeningDocumentsInPlace` 设为 `false`，接收文件保存在受保护的 `Application Support/tetherly/inbox` 并按需通过 `QLPreviewController` / `UIActivityViewController` 预览分享）及 App Group Entitlements。

```bash
brew install xcodegen
cd ios/App && xcodegen generate
open TetherlyIOSApp.xcodeproj
```

### 4. 一键打包未签名 IPA 与 AltStore / SideStore 侧载

```bash
# 全量编译 Rust XCFramework + 生成工程 + 打包未签名 IPA
./scripts/build-ios-ipa.sh

# 若已构建 XCFramework，可跳过 Rust 编译直接出包
./scripts/build-ios-ipa.sh --skip-rust
```

产物输出路径：`target/ios/TetherlyIOS-unsigned.ipa`。

#### AltStore / SideStore / 自定义签名 Bundle ID 说明
若使用个人免费 Apple ID 或 AltStore / SideStore 侧载，需将默认 Bundle ID 与 App Group 替换为不冲突的个人前缀（例如 `com.yourname.tetherly`）：

```bash
TETHERLY_APP_BUNDLE_ID=com.yourname.tetherly \
TETHERLY_APP_GROUP_ID=group.com.yourname.tetherly.shared \
./scripts/build-ios-ipa.sh --skip-rust
```

> 注意：主 App (`TetherlyApp`) 与广播扩展 (`BroadcastUpload`) 必须共享同一个 `TETHERLY_APP_GROUP_ID`，且扩展的 Bundle Identifier 必须保持为 `$(TETHERLY_APP_BUNDLE_ID).BroadcastUpload`，与 `TetherlyBridge.broadcastExtensionBundleID` / `Info.plist` 中的 `TetherlyBroadcastExtensionBundleID` 一致（AltStore/SideStore 在重签名时会自动重写扩展和 App Group 映射；若在 Xcode 手动签名，请同步检查 `TetherlyBridge.appGroupID` 与 `SampleHandler.appGroupID`）。

---

## 备注 / Notes

- **iOS 16–26 系统投屏**：通过 ReplayKit Broadcast Upload Extension 经 App Group Unix Socket 传输，扩展进程有 50 MB 内存限制。
- **iOS 27+ `SCStream` 前瞻说明**：若未来 iOS 27+ 开放 App 内 `ScreenCaptureKit` (`SCStream`) 采集能力，可在 `#available(iOS 27.0, *)` 分支中直接调用 `tetherly_mirror_push_h264`，无需跨进程 Broadcast Extension。
- **反向控制说明**：受 iOS 沙盒限制，系统广播投屏为只读画面共享（`allow_control = false`）；如需从桌面端反向操控 iOS，可结合外接 AirPlay 接收器或 BLE HID 外设方案。
