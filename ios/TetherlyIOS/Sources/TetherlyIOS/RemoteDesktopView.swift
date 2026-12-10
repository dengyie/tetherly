// SPDX-License-Identifier: Apache-2.0 OR MIT

import CTetherlyMobile
import Foundation
import SwiftUI
import UIKit

private enum RemoteQualityPreset: String, CaseIterable, Identifiable {
    case auto = "auto"
    case ultraSmooth = "ultra_smooth"
    case smooth = "smooth"
    case balanced = "balanced"
    case sharp = "sharp"
    case lossless = "lossless"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .auto: return "自动 (60fps)"
        case .ultraSmooth: return "极速省流"
        case .smooth: return "流畅"
        case .balanced: return "均衡"
        case .sharp: return "高清"
        case .lossless: return "无损"
        }
    }
}

private let trackpadSensitivityPresets: [(label: String, value: Double)] = [
    ("0.5x", 0.5),
    ("1.0x", 1.0),
    ("1.5x", 1.5),
    ("2.0x", 2.0)
]

/// Full-screen remote desktop viewer & controller with top floating pill, multi-monitor picker,
/// quality presets, audio mute/unmute, OS-adaptive shortcut bar, hardware keyboard forwarding,
/// sticky modifiers, and CJK IME text bar.
public struct RemoteDesktopView: View {
    @ObservedObject public var bridge: TetherlyBridge
    @Environment(\.dismiss) private var dismiss

    @StateObject private var trackpad = TrackpadController()
    @StateObject private var audioPlayer = RemoteAudioPlayer()
    @State private var selectedPreset: RemoteQualityPreset = .auto
    @State private var videoWidth: UInt32 = 0
    @State private var videoHeight: UInt32 = 0
    @State private var showBottomToolbar = true
    @State private var showTextBar = false
    @State private var imeText = ""
    @FocusState private var imeFocused: Bool
    @State private var hudBanner: String?

    @State private var stickyCtrl = false
    @State private var stickyAlt = false
    @State private var stickyShift = false
    @State private var stickyWinCmd = false

    public init(bridge: TetherlyBridge) {
        self.bridge = bridge
    }

    private var isMacPeer: Bool {
        bridge.peerPlatform.lowercased() == "macos"
    }

    private var activeVideoWidth: UInt32 {
        videoWidth > 0 ? videoWidth : bridge.rdScreenWidth
    }

    private var activeVideoHeight: UInt32 {
        videoHeight > 0 ? videoHeight : bridge.rdScreenHeight
    }

    public var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if !showTextBar {
                HardwareKeyboardCaptureView()
                    .frame(width: 0, height: 0)
                    .allowsHitTesting(false)
            }

            // Video (zoomed/panned) + Unscaled Touch Trackpad Surface
            ZStack {
                VideoDisplayView(isActive: bridge.rdState != .idle) { w, h in
                    videoWidth = w
                    videoHeight = h
                }
                .scaleEffect(trackpad.zoomScale)
                .offset(trackpad.panOffset)

                TouchTrackpadView(
                    controller: trackpad,
                    videoWidth: activeVideoWidth,
                    videoHeight: activeVideoHeight,
                    onThreeFingerTap: {
                        withAnimation(.easeInOut(duration: 0.2)) {
                            showTextBar.toggle()
                            showBottomToolbar = true
                        }
                    }
                )
            }
            .ignoresSafeArea()

            // Error / Connecting Overlay
            if bridge.rdState == .connecting {
                ProgressView("正在建立桌面画面流...")
                    .padding(16)
                    .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
                    .foregroundStyle(.white)
            } else if bridge.rdState == .error && !bridge.rdLastError.isEmpty {
                VStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.title2)
                        .foregroundStyle(.yellow)
                    Text(bridge.rdLastError)
                        .font(.footnote)
                        .foregroundStyle(.white)
                        .multilineTextAlignment(.center)
                    Button("重连画面") {
                        _ = bridge.startRemoteDesktop(preset: selectedPreset.rawValue)
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding(18)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16))
                .padding()
            }

            // Floating HUD (Top Pill + Banner + Bottom Shortcut & CJK Input Bar)
            VStack(spacing: 8) {
                topFloatingPill
                    .padding(.top, 8)
                    .padding(.horizontal, 12)

                if let hudBanner {
                    Text(hudBanner)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(.ultraThinMaterial, in: Capsule())
                        .transition(.opacity.combined(with: .move(edge: .top)))
                }

                Spacer()

                if showBottomToolbar {
                    VStack(spacing: 8) {
                        if showTextBar {
                            cjkInputBar
                        }
                        shortcutBar
                    }
                    .padding(.horizontal, 10)
                    .padding(.bottom, 10)
                }
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onChange(of: showTextBar) { isShown in
            imeFocused = isShown
        }
        .onAppear {
            UIApplication.shared.isIdleTimerDisabled = true
            if bridge.rdState == .idle {
                _ = bridge.startRemoteDesktop(preset: selectedPreset.rawValue)
            }
            audioPlayer.start()
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            releaseStickyModifiers()
            audioPlayer.stop()
            bridge.stopRemoteDesktop()
        }
    }

    // MARK: - Top Floating Pill

    private var topFloatingPill: some View {
        HStack(spacing: 10) {
            Circle()
                .fill(rdStatusColor)
                .frame(width: 8, height: 8)

            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    Text(bridge.connectedPeer.isEmpty ? "远程桌面" : bridge.connectedPeer)
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)
                    if !bridge.routeKind.isEmpty {
                        Text(bridge.routeKind)
                            .font(.system(size: 9, weight: .bold))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(routeBadgeColor.opacity(0.24), in: Capsule())
                            .foregroundStyle(routeBadgeColor)
                    }
                }
                if activeVideoWidth > 0 && activeVideoHeight > 0 {
                    Text("\(activeVideoWidth)×\(activeVideoHeight)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }

            Spacer(minLength: 4)

            // Mode toggle (Trackpad / Direct Touch)
            Button {
                trackpad.mode = (trackpad.mode == .trackpad) ? .directTouch : .trackpad
            } label: {
                Image(systemName: trackpad.mode == .trackpad ? "hand.draw" : "hand.point.up.left")
                    .font(.subheadline)
            }
            .accessibilityLabel("切换触控模式")

            // Audio mute/unmute
            Button {
                audioPlayer.toggleMute()
            } label: {
                Image(systemName: audioPlayer.isMuted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                    .font(.subheadline)
            }
            .accessibilityLabel(audioPlayer.isMuted ? "取消静音" : "静音桌面音频")

            // Reset zoom if zoomed
            if trackpad.zoomScale > 1.05 {
                Button {
                    trackpad.resetZoom()
                } label: {
                    Text("\(String(format: "%.1fx", trackpad.zoomScale))")
                        .font(.caption2.monospacedDigit())
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.accentColor.opacity(0.35), in: Capsule())
                }
            }

            // Compact "..." menu for displays, quality, sensitivity, clipboard, keyframe
            Menu {
                if let snapshot = bridge.displaysSnapshot, !snapshot.displays.isEmpty {
                    Menu("显示器 (\(snapshot.displays.count))") {
                        ForEach(snapshot.displays) { display in
                            Button {
                                if snapshot.displays.count > 1 {
                                    bridge.switchDisplay(display.id)
                                }
                            } label: {
                                let active = display.id == snapshot.activeDisplayId
                                Label(
                                    "\(display.name) (\(display.width)×\(display.height) @\(display.scalePct)%)",
                                    systemImage: active ? "checkmark.circle.fill" : "display"
                                )
                            }
                        }
                    }
                }

                Menu("画质预设: \(selectedPreset.label)") {
                    ForEach(RemoteQualityPreset.allCases) { preset in
                        Button {
                            selectedPreset = preset
                            bridge.setPreset(preset.rawValue)
                        } label: {
                            Label(
                                preset.label,
                                systemImage: selectedPreset == preset ? "checkmark" : "slider.horizontal.3"
                            )
                        }
                    }
                }

                Menu("触控板灵敏度: \(String(format: "%.1fx", trackpad.sensitivity))") {
                    ForEach(trackpadSensitivityPresets, id: \.value) { item in
                        Button {
                            trackpad.sensitivity = item.value
                        } label: {
                            Label(
                                item.label,
                                systemImage: abs(trackpad.sensitivity - item.value) < 0.05 ? "checkmark" : "dial.medium"
                            )
                        }
                    }
                }

                Divider()

                Button {
                    if let text = UIPasteboard.general.string, !text.isEmpty {
                        let ok = bridge.sendClipboardText(text)
                        showHudBanner(ok ? "已发送剪贴板到桌面" : "发送剪贴板失败")
                    } else {
                        showHudBanner("系统剪贴板为空")
                    }
                } label: {
                    Label("发送剪贴板到桌面", systemImage: "doc.on.clipboard")
                }

                Button {
                    TetherlyBridge.requestKeyframe()
                    showHudBanner("已请求刷新关键帧")
                } label: {
                    Label("刷新关键帧", systemImage: "arrow.clockwise")
                }
            } label: {
                Image(systemName: "ellipsis.circle")
                    .font(.subheadline)
            }
            .accessibilityLabel("更多控制选项")

            // Toggle bottom toolbar
            Button {
                withAnimation(.easeInOut(duration: 0.2)) {
                    showBottomToolbar.toggle()
                }
            } label: {
                Image(systemName: showBottomToolbar ? "keyboard.chevron.compact.down" : "keyboard")
                    .font(.subheadline)
            }
            .accessibilityLabel("切换快捷键栏")

            // Exit Remote Desktop
            Button {
                audioPlayer.stop()
                bridge.stopRemoteDesktop()
                dismiss()
            } label: {
                Image(systemName: "xmark.circle.fill")
                    .font(.title3)
                    .foregroundStyle(.red.opacity(0.9))
            }
            .accessibilityLabel("关闭远程桌面")
        }
        .foregroundStyle(.white)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.ultraThinMaterial, in: Capsule())
    }

    private var rdStatusColor: Color {
        switch bridge.rdState {
        case .streaming, .controlling: return .green
        case .connecting: return .orange
        case .error: return .red
        case .idle: return .gray
        }
    }

    private var routeBadgeColor: Color {
        switch bridge.routeKind.lowercased() {
        case "lan": return .green
        case "easytier": return .blue
        case "relay": return .orange
        default: return .gray
        }
    }

    private func showHudBanner(_ message: String) {
        withAnimation(.easeInOut(duration: 0.2)) {
            hudBanner = message
        }
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            if hudBanner == message {
                withAnimation(.easeInOut(duration: 0.2)) {
                    hudBanner = nil
                }
            }
        }
    }

    // MARK: - CJK / Unicode Text Input Bar

    private var cjkInputBar: some View {
        HStack(spacing: 8) {
            TextField("输入中文 / 文本发送到桌面...", text: $imeText)
                .textFieldStyle(.plain)
                .focused($imeFocused)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10))
                .foregroundStyle(.white)
                .submitLabel(.send)
                .onSubmit {
                    submitImeText()
                }

            Button("发送") {
                submitImeText()
            }
            .font(.subheadline.weight(.semibold))
            .padding(.horizontal, 12)
            .padding(.vertical, 7)
            .background(Color.accentColor, in: RoundedRectangle(cornerRadius: 10))
            .foregroundStyle(.white)
            .disabled(imeText.isEmpty)
        }
        .padding(8)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
    }

    private func submitImeText() {
        guard !imeText.isEmpty else { return }
        TetherlyBridge.sendText(imeText)
        imeText = ""
    }

    // MARK: - OS-Adaptive Shortcut & Sticky Modifier Bar

    private var shortcutBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                Button {
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showTextBar.toggle()
                    }
                } label: {
                    Label("文本", systemImage: "character.bubble")
                        .font(.caption.weight(.medium))
                }
                .modifier(ShortcutChipStyle(active: showTextBar))

                Divider().frame(height: 18).overlay(.white.opacity(0.25))

                // Sticky modifiers
                Button("Ctrl") { stickyCtrl.toggle() }
                    .modifier(ShortcutChipStyle(active: stickyCtrl))
                Button(isMacPeer ? "Opt" : "Alt") { stickyAlt.toggle() }
                    .modifier(ShortcutChipStyle(active: stickyAlt))
                Button("Shift") { stickyShift.toggle() }
                    .modifier(ShortcutChipStyle(active: stickyShift))
                Button(isMacPeer ? "Cmd" : "Win") { stickyWinCmd.toggle() }
                    .modifier(ShortcutChipStyle(active: stickyWinCmd))

                Divider().frame(height: 18).overlay(.white.opacity(0.25))

                // Common shortcuts
                Button("Esc") { sendKeyTap(vk: 0x1B) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Tab") { sendKeyTap(vk: 0x09) }
                    .modifier(ShortcutChipStyle(active: false))

                if isMacPeer {
                    Button("Cmd+C") {
                        sendCombo(vk: 0x43, extraMods: UInt8(TETHERLY_MOD_WIN))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Cmd+V") {
                        sendCombo(vk: 0x56, extraMods: UInt8(TETHERLY_MOD_WIN))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Cmd+Tab") {
                        sendCombo(vk: 0x09, extraMods: UInt8(TETHERLY_MOD_WIN))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Cmd+Space") {
                        sendCombo(vk: 0x20, extraMods: UInt8(TETHERLY_MOD_WIN))
                    }
                    .modifier(ShortcutChipStyle(active: false))
                } else {
                    Button("Ctrl+C") {
                        sendCombo(vk: 0x43, extraMods: UInt8(TETHERLY_MOD_CTRL))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Ctrl+V") {
                        sendCombo(vk: 0x56, extraMods: UInt8(TETHERLY_MOD_CTRL))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Alt+Tab") {
                        sendCombo(vk: 0x09, extraMods: UInt8(TETHERLY_MOD_ALT))
                    }
                    .modifier(ShortcutChipStyle(active: false))

                    Button("Win+L") {
                        sendCombo(vk: 0x4C, extraMods: UInt8(TETHERLY_MOD_WIN))
                    }
                    .modifier(ShortcutChipStyle(active: false))
                }

                Button("Enter") { sendKeyTap(vk: 0x0D) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Back") { sendKeyTap(vk: 0x08) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Del") { sendKeyTap(vk: 0x2E) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Home") { sendKeyTap(vk: 0x24) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("End") { sendKeyTap(vk: 0x23) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("PgUp") { sendKeyTap(vk: 0x21) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("PgDn") { sendKeyTap(vk: 0x22) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("F5") { sendKeyTap(vk: 0x74) }
                    .modifier(ShortcutChipStyle(active: false))

                Button { sendKeyTap(vk: 0x25) } label: { Image(systemName: "arrow.left") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: 0x26) } label: { Image(systemName: "arrow.up") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: 0x28) } label: { Image(systemName: "arrow.down") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: 0x27) } label: { Image(systemName: "arrow.right") }
                    .modifier(ShortcutChipStyle(active: false))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
        }
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
    }

    private func currentStickyModsMask() -> UInt8 {
        var mask: UInt8 = 0
        if stickyShift { mask |= UInt8(TETHERLY_MOD_SHIFT) }
        if stickyCtrl { mask |= UInt8(TETHERLY_MOD_CTRL) }
        if stickyAlt { mask |= UInt8(TETHERLY_MOD_ALT) }
        if stickyWinCmd { mask |= UInt8(TETHERLY_MOD_WIN) }
        return mask
    }

    private func sendKeyTap(vk: UInt16) {
        sendCombo(vk: vk, extraMods: 0)
    }

    private func sendCombo(vk: UInt16, extraMods: UInt8) {
        let combined = currentStickyModsMask() | extraMods
        pressModifiers(combined, down: true)
        TetherlyBridge.sendKey(vkCode: vk, down: true, mods: combined)
        TetherlyBridge.sendKey(vkCode: vk, down: false, mods: combined)
        pressModifiers(combined, down: false)
        releaseStickyModifiers()
    }

    private func pressModifiers(_ mask: UInt8, down: Bool) {
        if (mask & UInt8(TETHERLY_MOD_CTRL)) != 0 {
            TetherlyBridge.sendKey(vkCode: 0x11, down: down, mods: down ? mask : 0)
        }
        if (mask & UInt8(TETHERLY_MOD_ALT)) != 0 {
            TetherlyBridge.sendKey(vkCode: 0x12, down: down, mods: down ? mask : 0)
        }
        if (mask & UInt8(TETHERLY_MOD_SHIFT)) != 0 {
            TetherlyBridge.sendKey(vkCode: 0x10, down: down, mods: down ? mask : 0)
        }
        if (mask & UInt8(TETHERLY_MOD_WIN)) != 0 {
            TetherlyBridge.sendKey(vkCode: 0x5B, down: down, mods: down ? mask : 0)
        }
    }

    private func releaseStickyModifiers() {
        stickyCtrl = false
        stickyAlt = false
        stickyShift = false
        stickyWinCmd = false
    }
}

private struct ShortcutChipStyle: ViewModifier {
    let active: Bool

    func body(content: Content) -> some View {
        content
            .font(.caption.weight(.medium))
            .foregroundStyle(.white)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(
                active ? Color.accentColor : Color.white.opacity(0.14),
                in: RoundedRectangle(cornerRadius: 8)
            )
    }
}

// MARK: - iOS 16 Hardware Keyboard Capture (UIKit pressesBegan / pressesEnded)

private struct HardwareKeyboardCaptureView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> HardwareKeyboardCaptureController {
        HardwareKeyboardCaptureController()
    }

    func updateUIViewController(_ uiViewController: HardwareKeyboardCaptureController, context: Context) {
        if uiViewController.view.window != nil && !uiViewController.isFirstResponder {
            uiViewController.becomeFirstResponder()
        }
    }
}

private final class HardwareKeyboardCaptureController: UIViewController {
    override var canBecomeFirstResponder: Bool { true }

    override func loadView() {
        let empty = UIView(frame: .zero)
        empty.backgroundColor = .clear
        empty.isUserInteractionEnabled = false
        view = empty
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        becomeFirstResponder()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        resignFirstResponder()
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var unhandled: Set<UIPress> = []
        for press in presses {
            if let key = press.key, let vk = Self.windowsVKCode(for: key.keyCode) {
                let mods = Self.tetherlyModifiers(for: key.modifierFlags)
                TetherlyBridge.sendKey(vkCode: vk, down: true, mods: mods)
            } else {
                unhandled.insert(press)
            }
        }
        if !unhandled.isEmpty {
            super.pressesBegan(unhandled, with: event)
        }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var unhandled: Set<UIPress> = []
        for press in presses {
            if let key = press.key, let vk = Self.windowsVKCode(for: key.keyCode) {
                let mods = Self.tetherlyModifiers(for: key.modifierFlags)
                TetherlyBridge.sendKey(vkCode: vk, down: false, mods: mods)
            } else {
                unhandled.insert(press)
            }
        }
        if !unhandled.isEmpty {
            super.pressesEnded(unhandled, with: event)
        }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var unhandled: Set<UIPress> = []
        for press in presses {
            if let key = press.key, let vk = Self.windowsVKCode(for: key.keyCode) {
                let mods = Self.tetherlyModifiers(for: key.modifierFlags)
                TetherlyBridge.sendKey(vkCode: vk, down: false, mods: mods)
            } else {
                unhandled.insert(press)
            }
        }
        if !unhandled.isEmpty {
            super.pressesCancelled(unhandled, with: event)
        }
    }

    private static func tetherlyModifiers(for flags: UIKeyModifierFlags) -> UInt8 {
        var mods: UInt8 = 0
        if flags.contains(.shift) { mods |= UInt8(TETHERLY_MOD_SHIFT) }
        if flags.contains(.control) { mods |= UInt8(TETHERLY_MOD_CTRL) }
        if flags.contains(.alternate) { mods |= UInt8(TETHERLY_MOD_ALT) }
        if flags.contains(.command) { mods |= UInt8(TETHERLY_MOD_WIN) }
        return mods
    }

    private static func windowsVKCode(for usage: UIKeyboardHIDUsage) -> UInt16? {
        let raw = usage.rawValue
        // HID A..Z (0x04..0x1D) -> VK 'A'..'Z' (0x41..0x5A)
        if raw >= UIKeyboardHIDUsage.keyboardA.rawValue && raw <= UIKeyboardHIDUsage.keyboardZ.rawValue {
            return UInt16(0x41 + (raw - UIKeyboardHIDUsage.keyboardA.rawValue))
        }
        // HID 1..9 (0x1E..0x26) -> VK '1'..'9' (0x31..0x39)
        if raw >= UIKeyboardHIDUsage.keyboard1.rawValue && raw <= UIKeyboardHIDUsage.keyboard9.rawValue {
            return UInt16(0x31 + (raw - UIKeyboardHIDUsage.keyboard1.rawValue))
        }
        // HID F1..F12 (0x3A..0x45) -> VK_F1..VK_F12 (0x70..0x7B)
        if raw >= UIKeyboardHIDUsage.keyboardF1.rawValue && raw <= UIKeyboardHIDUsage.keyboardF12.rawValue {
            return UInt16(0x70 + (raw - UIKeyboardHIDUsage.keyboardF1.rawValue))
        }

        switch usage {
        case .keyboard0: return 0x30
        case .keyboardReturnOrEnter, .keypadEnter: return 0x0D
        case .keyboardEscape: return 0x1B
        case .keyboardDeleteOrBackspace: return 0x08
        case .keyboardTab: return 0x09
        case .keyboardSpacebar: return 0x20
        case .keyboardCapsLock: return 0x14
        case .keyboardHyphen: return 0xBD
        case .keyboardEqualSign: return 0xBB
        case .keyboardOpenBracket: return 0xDB
        case .keyboardCloseBracket: return 0xDD
        case .keyboardBackslash: return 0xDC
        case .keyboardSemicolon: return 0xBA
        case .keyboardQuote: return 0xDE
        case .keyboardGraveAccentAndTilde: return 0xC0
        case .keyboardComma: return 0xBC
        case .keyboardPeriod: return 0xBE
        case .keyboardSlash: return 0xBF
        case .keyboardPrintScreen: return 0x2C
        case .keyboardScrollLock: return 0x91
        case .keyboardPause: return 0x13
        case .keyboardInsert: return 0x2D
        case .keyboardHome: return 0x24
        case .keyboardPageUp: return 0x21
        case .keyboardDeleteForward: return 0x2E
        case .keyboardEnd: return 0x23
        case .keyboardPageDown: return 0x22
        case .keyboardRightArrow: return 0x27
        case .keyboardLeftArrow: return 0x25
        case .keyboardDownArrow: return 0x28
        case .keyboardUpArrow: return 0x26
        case .keypadNumLock: return 0x90
        case .keypadSlash: return 0x6F
        case .keypadAsterisk: return 0x6A
        case .keypadHyphen: return 0x6D
        case .keypadPlus: return 0x6B
        case .keypad1: return 0x61
        case .keypad2: return 0x62
        case .keypad3: return 0x63
        case .keypad4: return 0x64
        case .keypad5: return 0x65
        case .keypad6: return 0x66
        case .keypad7: return 0x67
        case .keypad8: return 0x68
        case .keypad9: return 0x69
        case .keypad0: return 0x60
        case .keypadPeriod: return 0x6E
        case .keyboardLeftShift, .keyboardRightShift: return 0x10
        case .keyboardLeftControl, .keyboardRightControl: return 0x11
        case .keyboardLeftAlt, .keyboardRightAlt: return 0x12
        case .keyboardLeftGUI: return 0x5B
        case .keyboardRightGUI: return 0x5C
        default: return nil
        }
    }
}
