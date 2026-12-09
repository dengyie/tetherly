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

/// Full-screen remote desktop viewer & controller with top floating pill, multi-monitor picker,
/// quality presets, OS-adaptive shortcut bar, sticky modifiers, and CJK IME text bar.
public struct RemoteDesktopView: View {
    @ObservedObject public var bridge: TetherlyBridge
    @Environment(\.dismiss) private var dismiss

    @StateObject private var trackpad = TrackpadController()
    @State private var selectedPreset: RemoteQualityPreset = .auto
    @State private var videoWidth: UInt32 = 0
    @State private var videoHeight: UInt32 = 0
    @State private var showBottomToolbar = true
    @State private var showTextBar = false
    @State private var imeText = ""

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

            // Video + Touch Trackpad Surface
            ZStack {
                VideoDisplayView(isActive: bridge.rdState != .idle) { w, h in
                    videoWidth = w
                    videoHeight = h
                }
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
            .scaleEffect(trackpad.zoomScale)
            .offset(trackpad.panOffset)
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

            // Floating HUD (Top Pill + Bottom Shortcut & CJK Input Bar)
            VStack {
                topFloatingPill
                    .padding(.top, 8)
                    .padding(.horizontal, 12)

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
        .onAppear {
            UIApplication.shared.isIdleTimerDisabled = true
            if bridge.rdState == .idle {
                _ = bridge.startRemoteDesktop(preset: selectedPreset.rawValue)
            }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            releaseStickyModifiers()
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
                            .background(Color.white.opacity(0.16), in: Capsule())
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

            // Multi-monitor picker
            if let snapshot = bridge.displaysSnapshot, snapshot.displays.count > 1 {
                Menu {
                    ForEach(snapshot.displays) { display in
                        Button {
                            bridge.switchDisplay(display.id)
                        } label: {
                            let active = display.id == snapshot.activeDisplayId
                            Label(
                                "\(display.name) (\(display.width)×\(display.height))",
                                systemImage: active ? "checkmark.circle.fill" : "display"
                            )
                        }
                    }
                } label: {
                    Image(systemName: "display.2")
                        .font(.subheadline)
                }
                .accessibilityLabel("切换显示器")
            }

            // Quality preset switcher
            Menu {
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
            } label: {
                Image(systemName: "sparkles.tv")
                    .font(.subheadline)
            }
            .accessibilityLabel("画质预设")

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

            // Request IDR keyframe
            Button {
                TetherlyBridge.requestKeyframe()
            } label: {
                Image(systemName: "arrow.clockwise")
                    .font(.subheadline)
            }
            .accessibilityLabel("刷新关键帧")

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

    // MARK: - CJK / Unicode Text Input Bar

    private var cjkInputBar: some View {
        HStack(spacing: 8) {
            TextField("输入中文 / 文本发送到桌面...", text: $imeText)
                .textFieldStyle(.plain)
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
                }

                Button("Enter") { sendKeyTap(vk: 0x0D) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Back") { sendKeyTap(vk: 0x08) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Del") { sendKeyTap(vk: 0x2E) }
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
