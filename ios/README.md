# Tetherly iOS Native Client (`TetherlyIOS`)

原生 iOS SwiftUI + VideoToolbox + ReplayKit 客户端，通过 C-ABI (`crates/tetherly-android/include/tetherly_mobile.h`) 与 Rust 核心库通信。

Native iOS SwiftUI + VideoToolbox + ReplayKit client powered by the Rust C-ABI (`crates/tetherly-android/include/tetherly_mobile.h`).

---

## 架构概览 / Architecture Overview

1. **C-ABI 桥接 (`TetherlyBridge.swift` + `tetherly_mobile.h`)**
   - 封装所有 `tetherly_*` FFI 函数，自动安全释放 `char *` 与 `TetherlyBytes`。
   - 内置 App Group POSIX Unix Domain Socket 服务端（`group.app.tetherly.shared/mirror.sock`），零拷贝缓冲接收来自 ReplayKit 扩展的 `[u32le len][u8 is_idr][u16le w][u16le h][annex_b]` 视频帧并直接推入 `tetherly_mirror_push_h264`。
2. **硬件 H.264 解码 (`VideoDisplayView.swift`)**
   - 基于 `AVSampleBufferDisplayLayer`，后台线程解析 28 字节小端帧头 + Annex-B NAL 流，提取 SPS/PPS 构建 `CMVideoFormatDescription` 并立即上屏（Apple Silicon 3–8ms 延迟）。
3. **触控板与直触 (`TouchTrackpadView.swift` + `RemoteDesktopView.swift`)**
   - 支持非线性速度加速触控板、直触坐标映射（`0..=10000`）、双指滚动/缩放、自适应 Windows/macOS 快捷键栏、粘滞修饰键与中文 IME 输入条、多显示器切换与画质预设切换。
4. **系统屏幕广播投屏 (`BroadcastExtension/SampleHandler.swift`)**
   - 针对 iOS Broadcast Upload Extension **严格 50 MB 内存上限**设计：单一复用 `CIContext(cacheIntermediates: false)` + `CVPixelBufferPool`（长边限制 `<= 1280`）+ `VTCompressionSession` 实时硬编 H.264 Baseline，AVCC 转 Annex-B 后直接写入 `mirror.sock`，不在扩展内存中做队列缓冲。

---

## 构建与 Xcode 集成步骤 / Build & Xcode Setup

### 1. 构建 Rust XCFramework（在 macOS 上运行）

```bash
./scripts/build-ios-xcframework.sh
```

脚本将编译 `aarch64-apple-ios` 与 `aarch64-apple-ios-sim` 静态库，并生成：
- `target/ios/TetherlyMobile.xcframework`
- `ios/TetherlyIOS/Frameworks/TetherlyMobile.xcframework`

### 2. 创建 Xcode 工程与 Target

在 Xcode 中新建 iOS App 工程（iOS 16.0+），建议配置如下：

1. **主 App Target (`TetherlyIOS`)**
   - Bundle Identifier: `app.tetherly.ios`
   - 添加本地 Swift Package：`ios/TetherlyIOS`（勾选 `TetherlyIOS` 库），并在 App 入口中直接渲染 `TetherlyRootView()`（或在 Swift Active Compilation Conditions 中定义 `TETHERLY_IOS_APP_MAIN` 使用内置 `TetherlyIOSApp`）。
   - 在 **Frameworks, Libraries, and Embedded Content** 中链接 `ios/TetherlyIOS/Frameworks/TetherlyMobile.xcframework`（Do Not Embed，静态库直接链接）。
   - 启用 **Signing & Capabilities -> App Groups**：勾选 `group.app.tetherly.shared`。
   - 在 `Info.plist` 中配置权限与 URL Scheme：
     - `NSLocalNetworkUsageDescription`: `用于发现并连接同一局域网内的 Tetherly 桌面主机`
     - `NSBonjourServices`: `["_tetherly._tcp"]`
     - `CFBundleURLTypes`: 添加 `tetherly` URL Scheme 以支持扫码/点击 `tetherly://pair?...` 链接唤醒。

2. **Broadcast Upload Extension Target (`BroadcastUpload`)**
   - File -> New -> Target -> **Broadcast Upload Extension**（取消勾选 Include UI Extension）。
   - **Bundle Identifier** 必须设为：`app.tetherly.ios.BroadcastUpload`（与 `TetherlyBridge.broadcastExtensionBundleID` 一致）。
   - 替换生成的 `SampleHandler.swift` 为 `ios/TetherlyIOS/BroadcastExtension/SampleHandler.swift`。
   - 启用 **Signing & Capabilities -> App Groups**：勾选同一个 `group.app.tetherly.shared`。
   - 确认扩展 `Info.plist` 中 `NSExtension -> NSExtensionPrincipalClass` 指向 `$(PRODUCT_MODULE_NAME).SampleHandler`，且 `RPBroadcastProcessMode` 为 `RPBroadcastProcessModeSampleBuffer`。

---

## 备注 / Notes

- **iOS 16–26 系统投屏**：通过 ReplayKit Broadcast Upload Extension 经 App Group Unix Socket 传输，扩展进程有 50 MB 内存限制。
- **iOS 27+ `SCStream` 前瞻说明**：若未来 iOS 27+ 开放 App 内 `ScreenCaptureKit` (`SCStream`) 采集能力，可在 `#available(iOS 27.0, *)` 分支中直接调用 `tetherly_mirror_push_h264`，无需跨进程 Broadcast Extension。
- **反向控制说明**：受 iOS 沙盒限制，系统广播投屏为只读画面共享（`allow_control = false`）；如需从桌面端反向操控 iOS，可结合外接 AirPlay 接收器或 BLE HID 外设方案。
