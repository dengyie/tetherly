// SPDX-License-Identifier: Apache-2.0 OR MIT

import CTetherlyMobile
import Foundation
import SwiftUI
import TetherlyIOSCore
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
        case .lossless: return "原画无损"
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
/// live stream telemetry HUD, H.264 quality presets, audio mute/unmute, iOS 16 orientation control,
/// collapsible 5-row virtual PC keyboard, hardware keyboard forwarding, sticky modifiers, and CJK IME bar.
public struct RemoteDesktopView: View {
    @ObservedObject public var bridge: TetherlyBridge
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase

    @ObservedObject private var orientationController = OrientationController.shared
    @StateObject private var trackpad = TrackpadController()
    @StateObject private var audioPlayer = RemoteAudioPlayer()
    @StateObject private var imeController = RemoteImeFieldController()

    @State private var selectedPreset: RemoteQualityPreset
    @State private var audioVolume: Float
    @State private var sessionAudioEnabledAtStart = true
    @State private var showVolumeControls = false
    @State private var hasLoadedSettings = false
    @State private var rdSessionNonce: UInt64 = 1
    @State private var telemetry = StreamTelemetrySnapshot()
    @State private var videoWidth: UInt32 = 0
    @State private var videoHeight: UInt32 = 0
    @State private var showBottomToolbar = true
    @State private var showTextBar = false
    @State private var showVirtualKeyboard = false
    @State private var capsOn = false
    @State private var imeText = ""
    @State private var imeFocused = false
    @State private var hudBanner: String?

    @State private var reconnectPolicy = RdReconnectPolicy()
    @State private var reconnectTask: Task<Void, Never>?
    @State private var isAutoReconnectPending = false
    @State private var autoReconnectAttempt = 0
    @State private var didTeardownSession = false

    @State private var stickyCtrl = false
    @State private var stickyAlt = false
    @State private var stickyShift = false
    @State private var stickyWinCmd = false
    @State private var heldStickyModsMask: UInt8 = 0

    public init(bridge: TetherlyBridge) {
        self.bridge = bridge
        let saved = RemoteDesktopSettingsStore.load()
        _selectedPreset = State(initialValue: RemoteQualityPreset(rawValue: saved.preset) ?? .auto)
        _audioVolume = State(initialValue: saved.audioVolume)
    }

    private var isMacPeer: Bool {
        bridge.peerPlatform.lowercased().contains("mac")
            || bridge.peerPlatform.lowercased().contains("darwin")
    }

    private var activeVideoWidth: UInt32 {
        videoWidth > 0 ? videoWidth : bridge.rdScreenWidth
    }

    private var activeVideoHeight: UInt32 {
        videoHeight > 0 ? videoHeight : bridge.rdScreenHeight
    }

    private var isStreamSessionActive: Bool {
        bridge.rdState == .connecting
            || bridge.rdState == .streaming
            || bridge.rdState == .controlling
    }

    public var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if !imeFocused {
                HardwareKeyboardCaptureView(
                    getStickyModsMask: { currentStickyModsMask() },
                    onConsumeStickyModifiers: { releaseStickyModifiers() }
                )
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
            }

            // Video (zoomed/panned) + Unscaled Touch Trackpad Surface
            ZStack {
                VideoDisplayView(
                    isActive: isStreamSessionActive && scenePhase == .active,
                    sessionNonce: rdSessionNonce,
                    onVideoSizeChanged: { w, h in
                        videoWidth = w
                        videoHeight = h
                    },
                    onTelemetryUpdate: { snap in
                        telemetry = snap
                    }
                )
                .scaleEffect(trackpad.zoomScale)
                .offset(trackpad.panOffset)

                TouchTrackpadView(
                    controller: trackpad,
                    videoWidth: activeVideoWidth,
                    videoHeight: activeVideoHeight,
                    onThreeFingerTap: {
                        withAnimation(.easeInOut(duration: 0.2)) {
                            let next = !showTextBar
                            showTextBar = next
                            if next {
                                showVirtualKeyboard = false
                            }
                            showBottomToolbar = true
                        }
                    }
                )
            }
            .ignoresSafeArea()

            // Connection / First-Frame / Stall / Error Overlays
            if bridge.rdState == .connecting {
                ProgressView("正在建立桌面画面流...")
                    .padding(16)
                    .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
                    .foregroundStyle(.white)
            } else if bridge.rdState == .error {
                let trimmedErr = bridge.rdLastError.trimmingCharacters(in: .whitespacesAndNewlines)
                let displayErr = trimmedErr.isEmpty ? "远程桌面连接已中断" : trimmedErr
                VStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.title2)
                        .foregroundStyle(.yellow)
                    Text(displayErr)
                        .font(.footnote)
                        .foregroundStyle(.white)
                        .multilineTextAlignment(.center)
                    if isAutoReconnectPending {
                        HStack(spacing: 6) {
                            ProgressView()
                                .tint(.white)
                            Text("正在自动重连 (\(autoReconnectAttempt)/\(reconnectPolicy.maxAutoAttempts))...")
                                .font(.caption.weight(.medium))
                                .foregroundStyle(.white.opacity(0.9))
                        }
                    } else if bridge.connectionState != .connected && RdReconnectPolicy.isRetryableError(displayErr) {
                        Text("控制通道未连接，恢复在线后将自动重连")
                            .font(.caption2)
                            .foregroundStyle(.white.opacity(0.8))
                    }
                    Button("重连画面") {
                        restartRemoteDesktopSession()
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding(18)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16))
                .padding()
            } else if (bridge.rdState == .streaming || bridge.rdState == .controlling) && !telemetry.hasFirstFrame {
                ProgressView("等待首帧...")
                    .padding(16)
                    .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
                    .foregroundStyle(.white)
            }

            // Floating HUD (Top Pill + Volume/Retry/Banner + Bottom Keyboard / Shortcut Bar)
            VStack(spacing: 8) {
                topFloatingPill
                    .padding(.top, 8)
                    .padding(.horizontal, 12)

                if showVolumeControls {
                    volumeSliderBar
                        .padding(.horizontal, 16)
                        .transition(.opacity.combined(with: .move(edge: .top)))
                }

                if isAutoReconnectPending {
                    HStack(spacing: 6) {
                        ProgressView()
                            .controlSize(.mini)
                            .tint(.white)
                        Text("自动重连中 · 第 \(autoReconnectAttempt)/\(reconnectPolicy.maxAutoAttempts) 次尝试")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .background(.ultraThinMaterial, in: Capsule())
                }

                if let hudBanner {
                    Text(hudBanner)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .background(.ultraThinMaterial, in: Capsule())
                        .transition(.opacity.combined(with: .move(edge: .top)))
                } else if (bridge.rdState == .streaming || bridge.rdState == .controlling) && telemetry.isStalled {
                    HStack(spacing: 6) {
                        Image(systemName: "exclamationmark.circle.fill")
                            .foregroundStyle(.orange)
                        Text("画面超过 4 秒未更新 · 正在请求关键帧")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .background(.ultraThinMaterial, in: Capsule())
                }

                Spacer()

                if showVirtualKeyboard {
                    SimulatedPcKeyboardView(
                        stickyModsMask: currentStickyModsMask(),
                        isMacPeer: isMacPeer,
                        capsOn: $capsOn,
                        onToggleModifier: { mod in toggleStickyModifier(mod) },
                        onTapKey: { vk, extraMods in sendCombo(vk: vk, extraMods: extraMods) },
                        onSendMacro: { vks in sendMacro(vks) },
                        onSwitchToIme: {
                            withAnimation(.easeInOut(duration: 0.18)) {
                                showVirtualKeyboard = false
                                showTextBar = true
                                showBottomToolbar = true
                            }
                        },
                        onClose: {
                            withAnimation(.easeInOut(duration: 0.18)) {
                                showVirtualKeyboard = false
                            }
                        }
                    )
                    .padding(.horizontal, 6)
                    .padding(.bottom, 6)
                } else if showBottomToolbar {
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
            if !isShown {
                imeController.hasMarkedText = false
            }
        }
        .onChange(of: bridge.rdState) { _ in
            syncAudioPlaybackState()
            evaluateAutoReconnect()
        }
        .onChange(of: bridge.connectionState) { _ in
            evaluateAutoReconnect()
        }
        .onChange(of: bridge.rdLastError) { _ in
            evaluateAutoReconnect()
        }
        .onChange(of: rdSessionNonce) { _ in
            syncAudioPlaybackState()
        }
        .onChange(of: selectedPreset) { _ in
            persistSettings()
        }
        .onChange(of: trackpad.sensitivity) { _ in
            persistSettings()
        }
        .onChange(of: trackpad.naturalScroll) { _ in
            persistSettings()
        }
        .onChange(of: audioVolume) { newVolume in
            let clamped = RemoteDesktopSettingsNormalizer.clampVolume(newVolume)
            audioPlayer.volume = clamped
            if clamped > 0 && audioPlayer.isMuted && sessionAudioEnabledAtStart {
                audioPlayer.isMuted = false
            }
            persistSettings()
        }
        .onChange(of: orientationController.autoLandscapeOnRemoteDesktop) { _ in
            persistSettings()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willResignActiveNotification)) { _ in
            releaseAllHeldInputs()
        }
        .onAppear {
            didTeardownSession = false
            applySavedSettings()
            UIApplication.shared.isIdleTimerDisabled = true
            trackpad.onPointerClickCommitted = {
                releaseStickyModifiers()
            }
            orientationController.enterRemoteDesktop()
            if bridge.rdState == .idle {
                sessionAudioEnabledAtStart = bridge.rdAudioEnabled
                rdSessionNonce &+= 1
                _ = bridge.startRemoteDesktop(preset: selectedPreset.rawValue)
            } else {
                sessionAudioEnabledAtStart = bridge.rdAudioEnabled
            }
            syncAudioPlaybackState()
            evaluateAutoReconnect()
        }
        .onDisappear {
            teardownRemoteDesktopSession()
        }
    }

    // MARK: - Top Floating Pill

    private var topFloatingPill: some View {
        HStack(spacing: 8) {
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
                            .fixedSize()
                    }
                    if let rttLabel = StreamTelemetryTracker.formatRttLabel(bridge.rttMs) {
                        Text(rttLabel)
                            .font(.system(size: 9, weight: .semibold, design: .monospaced))
                            .monospacedDigit()
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(rttBadgeColor(bridge.rttMs).opacity(0.24), in: Capsule())
                            .foregroundStyle(rttBadgeColor(bridge.rttMs))
                            .fixedSize()
                    }
                }
                HStack(spacing: 5) {
                    if activeVideoWidth > 0 && activeVideoHeight > 0 {
                        Text("\(activeVideoWidth)×\(activeVideoHeight)")
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(.secondary)
                    }
                    if telemetry.hasFirstFrame {
                        Text("H.264 · \(telemetry.fps)fps · \(formattedBitrate(telemetry.kbps))")
                            .font(.system(size: 10, design: .monospaced))
                            .monospacedDigit()
                            .foregroundStyle(telemetry.isStalled ? .orange : .secondary)
                            .lineLimit(1)
                    }
                }
            }

            Spacer(minLength: 4)

            // Quick multi-monitor pill badge when >1 display is available
            if let snapshot = bridge.displaysSnapshot, snapshot.displays.count > 1 {
                Menu {
                    ForEach(snapshot.displays) { display in
                        Button {
                            switchDisplay(display)
                        } label: {
                            let active = display.id == snapshot.activeDisplayId
                            Label(
                                "\(display.name) (\(display.width)×\(display.height))",
                                systemImage: active ? "checkmark.circle.fill" : "display"
                            )
                        }
                    }
                } label: {
                    HStack(spacing: 3) {
                        Image(systemName: "display.2")
                        Text(activeDisplayBadgeText(snapshot))
                            .font(.caption2.weight(.semibold))
                    }
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(Color.white.opacity(0.16), in: Capsule())
                }
                .accessibilityLabel("切换显示器")
            }

            // Manual Portrait / Landscape orientation toggle
            Button {
                orientationController.toggleOrientation()
                showHudBanner(orientationController.isLandscape ? "已切换至横屏" : "已切换至竖屏")
            } label: {
                Image(systemName: orientationController.isLandscape ? "rectangle.portrait.rotate" : "rectangle.landscape.rotate")
                    .font(.subheadline)
            }
            .accessibilityLabel("切换横竖屏")

            // Mode toggle (Trackpad / Direct Touch)
            Button {
                trackpad.mode = (trackpad.mode == .trackpad) ? .directTouch : .trackpad
                showHudBanner(trackpad.mode == .trackpad ? "已切换至触控板模式" : "已切换至直触模式")
            } label: {
                Image(systemName: trackpad.mode == .trackpad ? "hand.draw" : "hand.point.up.left")
                    .font(.subheadline)
            }
            .accessibilityLabel("切换触控模式")

            // Instant local audio mute/unmute (never mutates persistent rdAudioEnabled capability)
            Button {
                toggleLocalAudioMute()
            } label: {
                let localMuted = audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)
                Image(systemName: localMuted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                    .font(.subheadline)
            }
            .accessibilityLabel((audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)) ? "取消本地静音" : "静音本地桌面音频")

            // Zoom pan/scroll lock chip + zoom reset when zoomed in
            if trackpad.zoomScale > 1.02 {
                Button {
                    trackpad.scrollWhileZoomed.toggle()
                    showHudBanner(trackpad.scrollWhileZoomed ? "双指滑动：远程滚轮" : "双指滑动：平移画面")
                } label: {
                    Text(trackpad.scrollWhileZoomed ? "滚轮" : "平移")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(
                            trackpad.scrollWhileZoomed ? Color.orange.opacity(0.45) : Color.white.opacity(0.18),
                            in: Capsule()
                        )
                }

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

            // Compact "..." menu for displays, quality, sensitivity, scroll, orientation, clipboard, keyframe
            Menu {
                if let snapshot = bridge.displaysSnapshot, !snapshot.displays.isEmpty {
                    Menu("显示器 (\(snapshot.displays.count))") {
                        ForEach(snapshot.displays) { display in
                            Button {
                                switchDisplay(display)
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
                            showHudBanner("画质: \(preset.label)")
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

                Button {
                    trackpad.naturalScroll.toggle()
                    showHudBanner(trackpad.naturalScroll ? "已启用自然滚动" : "已切换为传统反向滚动")
                } label: {
                    Label(
                        "自然滚动（双指）",
                        systemImage: trackpad.naturalScroll ? "checkmark.circle.fill" : "arrow.up.arrow.down"
                    )
                }

                Button {
                    orientationController.autoLandscapeOnRemoteDesktop.toggle()
                } label: {
                    Label(
                        "进入桌面自动横屏",
                        systemImage: orientationController.autoLandscapeOnRemoteDesktop ? "checkmark.circle.fill" : "rotate.right"
                    )
                }

                Button {
                    toggleLocalAudioMute()
                } label: {
                    let localMuted = audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)
                    Label(
                        localMuted ? "本地静音: 已静音（点击恢复）" : "本地静音: 播放中（点击静音）",
                        systemImage: localMuted ? "speaker.slash.fill" : "speaker.wave.2.fill"
                    )
                }

                Button {
                    setRemoteAudioEnabled(!bridge.rdAudioEnabled)
                } label: {
                    let pendingReconnect = isStreamSessionActive && bridge.rdAudioEnabled != sessionAudioEnabledAtStart
                    Label(
                        pendingReconnect
                            ? "远程桌面音频流 (重连生效): \(bridge.rdAudioEnabled ? "开" : "关") · 待重连"
                            : "远程桌面音频流 (重连生效): \(bridge.rdAudioEnabled ? "开" : "关")",
                        systemImage: bridge.rdAudioEnabled ? "checkmark.circle.fill" : "waveform.slash"
                    )
                }

                Button {
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showVolumeControls.toggle()
                    }
                } label: {
                    let localMuted = audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)
                    Label(
                        "桌面音量: \(Int((audioVolume * 100).rounded()))%",
                        systemImage: localMuted ? "speaker.slash" : "speaker.wave.2"
                    )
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

            // Toggle bottom toolbar / virtual keyboard
            Button {
                withAnimation(.easeInOut(duration: 0.2)) {
                    if showVirtualKeyboard {
                        showVirtualKeyboard = false
                    } else {
                        showBottomToolbar.toggle()
                    }
                }
            } label: {
                Image(systemName: (showBottomToolbar || showVirtualKeyboard) ? "keyboard.chevron.compact.down" : "keyboard")
                    .font(.subheadline)
            }
            .accessibilityLabel("切换快捷键栏")

            // Exit Remote Desktop
            Button {
                teardownRemoteDesktopSession()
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
        case .streaming, .controlling:
            return telemetry.isStalled ? .orange : .green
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

    private func rttBadgeColor(_ rttMs: Int) -> Color {
        if rttMs < 50 {
            return .green
        } else if rttMs < 150 {
            return .orange
        } else {
            return .red
        }
    }

    private func formattedBitrate(_ kbps: Int) -> String {
        if kbps >= 1_000 {
            return String(format: "%.1fMbps", Double(kbps) / 1_000.0)
        }
        return "\(kbps)kbps"
    }

    private func activeDisplayBadgeText(_ snapshot: DisplaysSnapshot) -> String {
        if let idx = snapshot.displays.firstIndex(where: { $0.id == snapshot.activeDisplayId }) {
            return "\(idx + 1)/\(snapshot.displays.count)"
        }
        return "\(snapshot.displays.count)屏"
    }

    private func switchDisplay(_ display: RemoteDisplay) {
        bridge.switchDisplay(display.id)
        trackpad.resetZoom()
        showHudBanner("已切换至 \(display.name)")
    }

    private var volumeSliderBar: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Button {
                    toggleLocalAudioMute()
                } label: {
                    let isMutedOrNoStream = audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)
                    Image(systemName: isMutedOrNoStream ? "speaker.slash.fill" : "speaker.wave.2.fill")
                        .font(.subheadline)
                        .foregroundStyle(isMutedOrNoStream ? .orange : .white)
                }
                .accessibilityLabel((audioPlayer.isMuted || (isStreamSessionActive && !sessionAudioEnabledAtStart)) ? "取消本地静音" : "静音本地桌面音频")

                Slider(
                    value: Binding(
                        get: { Double(audioVolume) },
                        set: { audioVolume = RemoteDesktopSettingsNormalizer.clampVolume(Float($0)) }
                    ),
                    in: 0.0...1.0,
                    step: 0.05
                )
                .tint(.accentColor)

                Text("\(Int((audioVolume * 100).rounded()))%")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.white.opacity(0.9))
                    .frame(width: 40, alignment: .trailing)

                Button {
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showVolumeControls = false
                    }
                } label: {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.subheadline)
                        .foregroundStyle(.white.opacity(0.85))
                }
            }

            HStack(spacing: 8) {
                Toggle(isOn: Binding(
                    get: { bridge.rdAudioEnabled },
                    set: { setRemoteAudioEnabled($0) }
                )) {
                    Text("远程桌面音频流 (重连生效)")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.white)
                }
                .tint(.accentColor)
            }

            if isStreamSessionActive && bridge.rdAudioEnabled != sessionAudioEnabledAtStart {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.2.circlepath")
                        .font(.caption2)
                        .foregroundStyle(.orange)
                    Text("音频能力变更将在重连/重启会话后生效")
                        .font(.caption2)
                        .foregroundStyle(.orange)
                    Spacer()
                    Button("重连生效") {
                        restartRemoteDesktopSession()
                    }
                    .font(.caption2.weight(.semibold))
                    .buttonStyle(.borderedProminent)
                    .controlSize(.mini)
                }
            } else if isStreamSessionActive && !bridge.rdAudioEnabled {
                Text("当前会话未开启桌面音频流（开启后需重连生效）")
                    .font(.caption2)
                    .foregroundStyle(.white.opacity(0.75))
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16))
    }

    private func toggleLocalAudioMute() {
        if isStreamSessionActive && !sessionAudioEnabledAtStart {
            showHudBanner("当前会话未开启桌面音频流，请在菜单开启并重连")
            return
        }
        audioPlayer.toggleMute()
        showHudBanner(audioPlayer.isMuted ? "已本地静音桌面音频" : "已恢复桌面音频播放")
    }

    private func setRemoteAudioEnabled(_ enabled: Bool) {
        bridge.setRdAudioEnabled(enabled)
        if isStreamSessionActive {
            if enabled != sessionAudioEnabledAtStart {
                showHudBanner(
                    enabled
                        ? "已开启远程桌面音频流（重连后生效）"
                        : "已关闭远程桌面音频流（重连后生效）"
                )
            } else {
                showHudBanner(enabled ? "已开启远程桌面音频流" : "已关闭远程桌面音频流")
            }
        } else {
            showHudBanner(enabled ? "已开启远程桌面音频流" : "已关闭远程桌面音频流")
        }
    }

    private func applySavedSettings() {
        let saved = RemoteDesktopSettingsStore.load()
        selectedPreset = RemoteQualityPreset(rawValue: saved.preset) ?? .auto
        trackpad.sensitivity = saved.sensitivity
        trackpad.naturalScroll = saved.naturalScroll
        audioVolume = saved.audioVolume
        audioPlayer.volume = saved.audioVolume
        audioPlayer.isMuted = false
        orientationController.autoLandscapeOnRemoteDesktop = saved.autoLandscape
        hasLoadedSettings = true
    }

    private func persistSettings() {
        guard hasLoadedSettings else { return }
        RemoteDesktopSettingsStore.save(
            RemoteDesktopSettings(
                preset: selectedPreset.rawValue,
                sensitivity: trackpad.sensitivity,
                naturalScroll: trackpad.naturalScroll,
                audioVolume: audioVolume,
                autoLandscape: orientationController.autoLandscapeOnRemoteDesktop
            )
        )
    }

    private func restartRemoteDesktopSession() {
        reconnectTask?.cancel()
        reconnectTask = nil
        isAutoReconnectPending = false
        autoReconnectAttempt = 0
        reconnectPolicy.resetForManualRetry()
        restartRemoteDesktopSessionInternal()
    }

    private func restartRemoteDesktopSessionInternal() {
        guard !didTeardownSession else { return }
        releaseAllHeldInputs()
        telemetry = StreamTelemetrySnapshot()
        videoWidth = 0
        videoHeight = 0
        sessionAudioEnabledAtStart = bridge.rdAudioEnabled
        rdSessionNonce &+= 1
        _ = bridge.startRemoteDesktop(preset: selectedPreset.rawValue)
        syncAudioPlaybackState()
    }

    private func evaluateAutoReconnect() {
        guard !didTeardownSession else { return }
        let nowMs = DispatchTime.now().uptimeNanoseconds / 1_000_000
        let fireNow = reconnectPolicy.evaluate(
            rdState: bridge.rdState.rawValue,
            controlSessionState: bridge.connectionState.rawValue,
            rdError: bridge.rdLastError,
            nowMs: nowMs
        )

        if fireNow {
            reconnectTask?.cancel()
            reconnectTask = nil
            isAutoReconnectPending = false
            autoReconnectAttempt = reconnectPolicy.attempts
            restartRemoteDesktopSessionInternal()
            return
        }

        if reconnectPolicy.isPendingRetry, let delayMs = reconnectPolicy.pendingDelayMs(nowMs: nowMs) {
            autoReconnectAttempt = min(reconnectPolicy.attempts + 1, reconnectPolicy.maxAutoAttempts)
            isAutoReconnectPending = true
            if reconnectTask == nil {
                reconnectTask = Task { @MainActor in
                    if delayMs > 0 {
                        try? await Task.sleep(nanoseconds: delayMs * 1_000_000)
                    }
                    guard !Task.isCancelled else { return }
                    reconnectTask = nil
                    evaluateAutoReconnect()
                }
            }
        } else {
            reconnectTask?.cancel()
            reconnectTask = nil
            isAutoReconnectPending = false
            if bridge.rdState == .streaming || bridge.rdState == .controlling {
                autoReconnectAttempt = 0
            }
        }
    }

    private func teardownRemoteDesktopSession() {
        guard !didTeardownSession else { return }
        didTeardownSession = true
        reconnectTask?.cancel()
        reconnectTask = nil
        isAutoReconnectPending = false
        UIApplication.shared.isIdleTimerDisabled = false
        releaseAllHeldInputs()
        audioPlayer.stop()
        bridge.stopRemoteDesktop()
        orientationController.exitRemoteDesktop()
    }

    private func syncAudioPlaybackState() {
        let shouldPlay = (bridge.rdState == .streaming || bridge.rdState == .controlling)
            && sessionAudioEnabledAtStart
        if shouldPlay {
            audioPlayer.volume = audioVolume
            audioPlayer.ensureStarted(sessionNonce: rdSessionNonce)
        } else {
            audioPlayer.stop()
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
            RemoteImeTextField(
                placeholder: "输入中文 / 文本发送到桌面...",
                controller: imeController,
                text: $imeText,
                isFocused: $imeFocused,
                onSubmitText: {
                    submitImeText()
                },
                onEmptyReturn: {
                    sendKeyTap(vk: RemoteKeyboardMapper.vkReturn)
                },
                onEmptyBackspace: {
                    sendKeyTap(vk: RemoteKeyboardMapper.vkBack)
                }
            )
            .frame(height: 36)
            .padding(.horizontal, 10)
            .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10))

            Button("发送") {
                submitImeText()
            }
            .font(.subheadline.weight(.semibold))
            .padding(.horizontal, 12)
            .padding(.vertical, 7)
            .background(Color.accentColor, in: RoundedRectangle(cornerRadius: 10))
            .foregroundStyle(.white)
            .disabled(imeText.isEmpty || imeController.hasMarkedText)
        }
        .padding(8)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
    }

    private func submitImeText() {
        guard !imeController.isComposingMarkedText, !imeText.isEmpty else {
            imeFocused = true
            return
        }
        let steps = RemoteKeyboardMapper.commitTextDispatchSequence(
            text: imeText,
            stickyMods: heldStickyModsMask,
            modifiersAlreadyHeld: true
        )
        for step in steps {
            switch step {
            case .key(let keyStep):
                TetherlyBridge.sendKey(vkCode: keyStep.vk, down: keyStep.down, mods: keyStep.mods)
            case .unicodeText(let chunk):
                TetherlyBridge.sendText(chunk)
            }
        }
        clearStickyModifierFlags()
        imeController.clearFieldAfterSubmit()
        imeText = ""
        imeFocused = true
    }

    // MARK: - OS-Adaptive Shortcut & Sticky Modifier Bar

    private var shortcutBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                Button {
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showTextBar.toggle()
                        if showTextBar {
                            showVirtualKeyboard = false
                        }
                    }
                } label: {
                    Label("文本", systemImage: "character.bubble")
                        .font(.caption.weight(.medium))
                }
                .modifier(ShortcutChipStyle(active: showTextBar))

                Button {
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showVirtualKeyboard = true
                        showTextBar = false
                        imeFocused = false
                    }
                } label: {
                    Label("PC键盘", systemImage: "keyboard")
                        .font(.caption.weight(.medium))
                }
                .modifier(ShortcutChipStyle(active: showVirtualKeyboard))

                Divider().frame(height: 18).overlay(.white.opacity(0.25))

                // Sticky modifiers
                Button("Ctrl") { toggleStickyModifier(.ctrl) }
                    .modifier(ShortcutChipStyle(active: stickyCtrl))
                Button(isMacPeer ? "Opt" : "Alt") { toggleStickyModifier(.alt) }
                    .modifier(ShortcutChipStyle(active: stickyAlt))
                Button("Shift") { toggleStickyModifier(.shift) }
                    .modifier(ShortcutChipStyle(active: stickyShift))
                Button(isMacPeer ? "Cmd" : "Win") { toggleStickyModifier(.win) }
                    .modifier(ShortcutChipStyle(active: stickyWinCmd))

                Divider().frame(height: 18).overlay(.white.opacity(0.25))

                Button("中键") { trackpad.onMiddleClick() }
                    .modifier(ShortcutChipStyle(active: false))

                Button("Esc") { sendKeyTap(vk: RemoteKeyboardMapper.vkEscape) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Tab") { sendKeyTap(vk: RemoteKeyboardMapper.vkTab) }
                    .modifier(ShortcutChipStyle(active: false))

                if isMacPeer {
                    Button("Cmd+C") { sendCombo(vk: 0x43, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+V") { sendCombo(vk: 0x56, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+X") { sendCombo(vk: 0x58, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+A") { sendCombo(vk: 0x41, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+Z") { sendCombo(vk: 0x5A, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+Tab") { sendCombo(vk: RemoteKeyboardMapper.vkTab, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Cmd+Space") { sendCombo(vk: RemoteKeyboardMapper.vkSpace, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                } else {
                    Button("Ctrl+C") { sendCombo(vk: 0x43, extraMods: RemoteKeyboardMapper.modCtrl) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Ctrl+V") { sendCombo(vk: 0x56, extraMods: RemoteKeyboardMapper.modCtrl) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Ctrl+X") { sendCombo(vk: 0x58, extraMods: RemoteKeyboardMapper.modCtrl) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Ctrl+A") { sendCombo(vk: 0x41, extraMods: RemoteKeyboardMapper.modCtrl) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Ctrl+Z") { sendCombo(vk: 0x5A, extraMods: RemoteKeyboardMapper.modCtrl) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Alt+Tab") { sendCombo(vk: RemoteKeyboardMapper.vkTab, extraMods: RemoteKeyboardMapper.modAlt) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Win+D") { sendCombo(vk: 0x44, extraMods: RemoteKeyboardMapper.modWin) }
                        .modifier(ShortcutChipStyle(active: false))
                    Button("Ctrl+Alt+Del") {
                        sendMacro([RemoteKeyboardMapper.vkControl, RemoteKeyboardMapper.vkMenu, RemoteKeyboardMapper.vkDelete])
                    }
                    .modifier(ShortcutChipStyle(active: false))
                }

                Button("Enter") { sendKeyTap(vk: RemoteKeyboardMapper.vkReturn) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Back") { sendKeyTap(vk: RemoteKeyboardMapper.vkBack) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Del") { sendKeyTap(vk: RemoteKeyboardMapper.vkDelete) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("Home") { sendKeyTap(vk: RemoteKeyboardMapper.vkHome) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("End") { sendKeyTap(vk: RemoteKeyboardMapper.vkEnd) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("PgUp") { sendKeyTap(vk: RemoteKeyboardMapper.vkPrior) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("PgDn") { sendKeyTap(vk: RemoteKeyboardMapper.vkNext) }
                    .modifier(ShortcutChipStyle(active: false))
                Button("F5") { sendKeyTap(vk: RemoteKeyboardMapper.vkF1 + 4) }
                    .modifier(ShortcutChipStyle(active: false))

                Button { sendKeyTap(vk: RemoteKeyboardMapper.vkLeft) } label: { Image(systemName: "arrow.left") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: RemoteKeyboardMapper.vkUp) } label: { Image(systemName: "arrow.up") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: RemoteKeyboardMapper.vkDown) } label: { Image(systemName: "arrow.down") }
                    .modifier(ShortcutChipStyle(active: false))
                Button { sendKeyTap(vk: RemoteKeyboardMapper.vkRight) } label: { Image(systemName: "arrow.right") }
                    .modifier(ShortcutChipStyle(active: false))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
        }
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
    }

    private func currentStickyModsMask() -> UInt8 {
        var mask: UInt8 = 0
        if stickyShift { mask |= RemoteKeyboardMapper.modShift }
        if stickyCtrl { mask |= RemoteKeyboardMapper.modCtrl }
        if stickyAlt { mask |= RemoteKeyboardMapper.modAlt }
        if stickyWinCmd { mask |= RemoteKeyboardMapper.modWin }
        return mask
    }

    private func toggleStickyModifier(_ mod: RemoteKeyModifier) {
        let turningOn: Bool
        switch mod {
        case .ctrl:
            stickyCtrl.toggle()
            turningOn = stickyCtrl
        case .alt:
            stickyAlt.toggle()
            turningOn = stickyAlt
        case .shift:
            stickyShift.toggle()
            turningOn = stickyShift
        case .win:
            stickyWinCmd.toggle()
            turningOn = stickyWinCmd
        }
        let nextMask = currentStickyModsMask()
        heldStickyModsMask = nextMask
        TetherlyBridge.sendKey(vkCode: mod.winVK, down: turningOn, mods: nextMask)
    }

    private func sendKeyTap(vk: UInt16) {
        sendCombo(vk: vk, extraMods: 0)
    }

    private func sendCombo(vk: UInt16, extraMods: UInt8) {
        let steps = RemoteKeyboardMapper.keyTapSequence(
            vk: vk,
            stickyMods: heldStickyModsMask,
            extraMods: extraMods,
            modifiersAlreadyHeld: true
        )
        for step in steps {
            TetherlyBridge.sendKey(vkCode: step.vk, down: step.down, mods: step.mods)
        }
        clearStickyModifierFlags()
    }

    private func sendMacro(_ vks: [UInt16]) {
        let steps = RemoteKeyboardMapper.macroSequence(
            vks: vks,
            stickyMods: heldStickyModsMask,
            modifiersAlreadyHeld: true
        )
        for step in steps {
            TetherlyBridge.sendKey(vkCode: step.vk, down: step.down, mods: step.mods)
        }
        clearStickyModifierFlags()
    }

    private func releaseStickyModifiers() {
        if heldStickyModsMask != 0 {
            let steps = RemoteKeyboardMapper.modifierReleaseSequence(mask: heldStickyModsMask)
            for step in steps {
                TetherlyBridge.sendKey(vkCode: step.vk, down: step.down, mods: step.mods)
            }
        }
        clearStickyModifierFlags()
    }

    private func clearStickyModifierFlags() {
        heldStickyModsMask = 0
        stickyCtrl = false
        stickyAlt = false
        stickyShift = false
        stickyWinCmd = false
    }

    private func releaseAllHeldInputs() {
        releaseStickyModifiers()
        trackpad.cancelDirectTouch()
        trackpad.setDragActive(false)
    }
}

@MainActor
private final class RemoteImeFieldController: ObservableObject {
    weak var textField: BackspaceAwareImeTextField?
    @Published var hasMarkedText = false

    var isComposingMarkedText: Bool {
        textField?.markedTextRange != nil || hasMarkedText
    }

    func clearFieldAfterSubmit() {
        if let field = textField {
            if field.markedTextRange != nil {
                field.unmarkText()
            }
            field.text = ""
        }
        hasMarkedText = false
    }
}

private final class BackspaceAwareImeTextField: UITextField {
    var onEmptyBackspace: (() -> Void)?

    override func deleteBackward() {
        let hasMarkedText = (markedTextRange != nil)
        let currentText = text ?? ""
        super.deleteBackward()
        if !hasMarkedText && currentText.isEmpty {
            onEmptyBackspace?()
        }
    }
}

private struct RemoteImeTextField: UIViewRepresentable {
    let placeholder: String
    @ObservedObject var controller: RemoteImeFieldController
    @Binding var text: String
    @Binding var isFocused: Bool
    let onSubmitText: () -> Void
    let onEmptyReturn: () -> Void
    let onEmptyBackspace: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(self, controller: controller)
    }

    func makeUIView(context: Context) -> BackspaceAwareImeTextField {
        let field = BackspaceAwareImeTextField()
        field.delegate = context.coordinator
        field.textColor = .white
        field.tintColor = .white
        field.font = UIFont.preferredFont(forTextStyle: .body)
        field.backgroundColor = .clear
        field.borderStyle = .none
        field.returnKeyType = .send
        field.autocorrectionType = .default
        field.autocapitalizationType = .none
        field.attributedPlaceholder = NSAttributedString(
            string: placeholder,
            attributes: [.foregroundColor: UIColor.white.withAlphaComponent(0.55)]
        )
        field.onEmptyBackspace = { [weak coordinator = context.coordinator] in
            coordinator?.parent.onEmptyBackspace()
        }
        field.addTarget(
            context.coordinator,
            action: #selector(Coordinator.editingChanged(_:)),
            for: .editingChanged
        )
        field.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        controller.textField = field
        return field
    }

    func updateUIView(_ uiView: BackspaceAwareImeTextField, context: Context) {
        context.coordinator.parent = self
        context.coordinator.controller = controller
        controller.textField = uiView
        if uiView.markedTextRange == nil && uiView.text != text {
            uiView.text = text
        }
        let targetFocused = isFocused
        if uiView.window != nil {
            if targetFocused && !uiView.isFirstResponder {
                DispatchQueue.main.async {
                    if !uiView.isFirstResponder && context.coordinator.parent.isFocused {
                        uiView.becomeFirstResponder()
                    }
                }
            } else if !targetFocused && uiView.isFirstResponder {
                DispatchQueue.main.async {
                    if uiView.isFirstResponder && !context.coordinator.parent.isFocused {
                        uiView.resignFirstResponder()
                    }
                }
            }
        }
    }

    @MainActor
    final class Coordinator: NSObject, UITextFieldDelegate {
        var parent: RemoteImeTextField
        var controller: RemoteImeFieldController

        init(_ parent: RemoteImeTextField, controller: RemoteImeFieldController) {
            self.parent = parent
            self.controller = controller
        }

        private func syncMarkedTextState(for textField: UITextField) {
            let isMarked = (textField.markedTextRange != nil)
            if controller.hasMarkedText != isMarked {
                Task { @MainActor [weak controller] in
                    controller?.hasMarkedText = isMarked
                }
            }
        }

        @objc func editingChanged(_ sender: UITextField) {
            syncMarkedTextState(for: sender)
            guard sender.markedTextRange == nil else { return }
            let latest = sender.text ?? ""
            if parent.text != latest {
                parent.text = latest
            }
        }

        func textFieldDidChangeSelection(_ textField: UITextField) {
            syncMarkedTextState(for: textField)
        }

        func textFieldDidBeginEditing(_ textField: UITextField) {
            syncMarkedTextState(for: textField)
            if !parent.isFocused {
                DispatchQueue.main.async {
                    self.parent.isFocused = true
                }
            }
        }

        func textFieldDidEndEditing(_ textField: UITextField) {
            syncMarkedTextState(for: textField)
            if parent.isFocused {
                DispatchQueue.main.async {
                    self.parent.isFocused = false
                }
            }
        }

        func textFieldShouldReturn(_ textField: UITextField) -> Bool {
            syncMarkedTextState(for: textField)
            if textField.markedTextRange != nil {
                return true
            }
            let current = textField.text ?? ""
            if current.isEmpty {
                parent.onEmptyReturn()
            } else {
                parent.text = current
                parent.onSubmitText()
            }
            return false
        }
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

// MARK: - Collapsible Simulated 5-Row PC Virtual Keyboard

private struct VirtualPcKeySpec: Identifiable {
    let id: String
    let label: String
    let shiftLabel: String?
    let vk: UInt16
    let weight: CGFloat
    let modifier: RemoteKeyModifier?
    let isAccent: Bool

    init(
        _ id: String,
        label: String,
        shiftLabel: String? = nil,
        vk: UInt16,
        weight: CGFloat = 1.0,
        modifier: RemoteKeyModifier? = nil,
        isAccent: Bool = false
    ) {
        self.id = id
        self.label = label
        self.shiftLabel = shiftLabel
        self.vk = vk
        self.weight = weight
        self.modifier = modifier
        self.isAccent = isAccent
    }
}

private struct SimulatedPcKeyboardView: View {
    let stickyModsMask: UInt8
    let isMacPeer: Bool
    @Binding var capsOn: Bool
    let onToggleModifier: (RemoteKeyModifier) -> Void
    let onTapKey: (UInt16, UInt8) -> Void
    let onSendMacro: ([UInt16]) -> Void
    let onSwitchToIme: () -> Void
    let onClose: () -> Void

    private var shiftOn: Bool {
        (stickyModsMask & RemoteKeyboardMapper.modShift) != 0
    }

    private let row1: [VirtualPcKeySpec] = [
        VirtualPcKeySpec("grave", label: "`", shiftLabel: "~", vk: 0xC0, weight: 0.9),
        VirtualPcKeySpec("1", label: "1", shiftLabel: "!", vk: 0x31),
        VirtualPcKeySpec("2", label: "2", shiftLabel: "@", vk: 0x32),
        VirtualPcKeySpec("3", label: "3", shiftLabel: "#", vk: 0x33),
        VirtualPcKeySpec("4", label: "4", shiftLabel: "$", vk: 0x34),
        VirtualPcKeySpec("5", label: "5", shiftLabel: "%", vk: 0x35),
        VirtualPcKeySpec("6", label: "6", shiftLabel: "^", vk: 0x36),
        VirtualPcKeySpec("7", label: "7", shiftLabel: "&", vk: 0x37),
        VirtualPcKeySpec("8", label: "8", shiftLabel: "*", vk: 0x38),
        VirtualPcKeySpec("9", label: "9", shiftLabel: "(", vk: 0x39),
        VirtualPcKeySpec("0", label: "0", shiftLabel: ")", vk: 0x30),
        VirtualPcKeySpec("minus", label: "-", shiftLabel: "_", vk: 0xBD),
        VirtualPcKeySpec("equal", label: "=", shiftLabel: "+", vk: 0xBB),
        VirtualPcKeySpec("back", label: "⌫", vk: RemoteKeyboardMapper.vkBack, weight: 1.5)
    ]

    private let row2: [VirtualPcKeySpec] = [
        VirtualPcKeySpec("tab", label: "Tab", vk: RemoteKeyboardMapper.vkTab, weight: 1.35),
        VirtualPcKeySpec("q", label: "q", shiftLabel: "Q", vk: 0x51),
        VirtualPcKeySpec("w", label: "w", shiftLabel: "W", vk: 0x57),
        VirtualPcKeySpec("e", label: "e", shiftLabel: "E", vk: 0x45),
        VirtualPcKeySpec("r", label: "r", shiftLabel: "R", vk: 0x52),
        VirtualPcKeySpec("t", label: "t", shiftLabel: "T", vk: 0x54),
        VirtualPcKeySpec("y", label: "y", shiftLabel: "Y", vk: 0x59),
        VirtualPcKeySpec("u", label: "u", shiftLabel: "U", vk: 0x55),
        VirtualPcKeySpec("i", label: "i", shiftLabel: "I", vk: 0x49),
        VirtualPcKeySpec("o", label: "o", shiftLabel: "O", vk: 0x4F),
        VirtualPcKeySpec("p", label: "p", shiftLabel: "P", vk: 0x50),
        VirtualPcKeySpec("lbr", label: "[", shiftLabel: "{", vk: 0xDB),
        VirtualPcKeySpec("rbr", label: "]", shiftLabel: "}", vk: 0xDD),
        VirtualPcKeySpec("bslash", label: "\\", shiftLabel: "|", vk: 0xDC, weight: 1.15)
    ]

    private let row3: [VirtualPcKeySpec] = [
        VirtualPcKeySpec("caps", label: "Caps", vk: RemoteKeyboardMapper.vkCapital, weight: 1.5),
        VirtualPcKeySpec("a", label: "a", shiftLabel: "A", vk: 0x41),
        VirtualPcKeySpec("s", label: "s", shiftLabel: "S", vk: 0x53),
        VirtualPcKeySpec("d", label: "d", shiftLabel: "D", vk: 0x44),
        VirtualPcKeySpec("f", label: "f", shiftLabel: "F", vk: 0x46),
        VirtualPcKeySpec("g", label: "g", shiftLabel: "G", vk: 0x47),
        VirtualPcKeySpec("h", label: "h", shiftLabel: "H", vk: 0x48),
        VirtualPcKeySpec("j", label: "j", shiftLabel: "J", vk: 0x4A),
        VirtualPcKeySpec("k", label: "k", shiftLabel: "K", vk: 0x4B),
        VirtualPcKeySpec("l", label: "l", shiftLabel: "L", vk: 0x4C),
        VirtualPcKeySpec("semi", label: ";", shiftLabel: ":", vk: 0xBA),
        VirtualPcKeySpec("quote", label: "'", shiftLabel: "\"", vk: 0xDE),
        VirtualPcKeySpec("enter", label: "Enter", vk: RemoteKeyboardMapper.vkReturn, weight: 1.8, isAccent: true)
    ]

    private let row4: [VirtualPcKeySpec] = [
        VirtualPcKeySpec("shift", label: "Shift", vk: RemoteKeyboardMapper.vkShift, weight: 1.9, modifier: .shift),
        VirtualPcKeySpec("z", label: "z", shiftLabel: "Z", vk: 0x5A),
        VirtualPcKeySpec("x", label: "x", shiftLabel: "X", vk: 0x58),
        VirtualPcKeySpec("c", label: "c", shiftLabel: "C", vk: 0x43),
        VirtualPcKeySpec("v", label: "v", shiftLabel: "V", vk: 0x56),
        VirtualPcKeySpec("b", label: "b", shiftLabel: "B", vk: 0x42),
        VirtualPcKeySpec("n", label: "n", shiftLabel: "N", vk: 0x4E),
        VirtualPcKeySpec("m", label: "m", shiftLabel: "M", vk: 0x4D),
        VirtualPcKeySpec("comma", label: ",", shiftLabel: "<", vk: 0xBC),
        VirtualPcKeySpec("dot", label: ".", shiftLabel: ">", vk: 0xBE),
        VirtualPcKeySpec("slash", label: "/", shiftLabel: "?", vk: 0xBF),
        VirtualPcKeySpec("up", label: "↑", vk: RemoteKeyboardMapper.vkUp, weight: 1.1),
        VirtualPcKeySpec("del", label: "Del", vk: RemoteKeyboardMapper.vkDelete, weight: 1.3)
    ]

    private var row5: [VirtualPcKeySpec] {
        [
            VirtualPcKeySpec("ctrl", label: "Ctrl", vk: RemoteKeyboardMapper.vkControl, weight: 1.3, modifier: .ctrl),
            VirtualPcKeySpec("win", label: isMacPeer ? "Cmd" : "Win", vk: RemoteKeyboardMapper.vkLWin, weight: 1.15, modifier: .win),
            VirtualPcKeySpec("alt", label: isMacPeer ? "Opt" : "Alt", vk: RemoteKeyboardMapper.vkMenu, weight: 1.15, modifier: .alt),
            VirtualPcKeySpec("space", label: "Space", vk: RemoteKeyboardMapper.vkSpace, weight: 4.4),
            VirtualPcKeySpec("left", label: "←", vk: RemoteKeyboardMapper.vkLeft, weight: 1.0),
            VirtualPcKeySpec("down", label: "↓", vk: RemoteKeyboardMapper.vkDown, weight: 1.0),
            VirtualPcKeySpec("right", label: "→", vk: RemoteKeyboardMapper.vkRight, weight: 1.0)
        ]
    }

    var body: some View {
        VStack(spacing: 4) {
            // F1-F12 + OS macros + IME/Close strip
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 5) {
                    macroChip("Esc") { onTapKey(RemoteKeyboardMapper.vkEscape, 0) }
                    ForEach(0..<12, id: \.self) { idx in
                        macroChip("F\(idx + 1)") {
                            onTapKey(RemoteKeyboardMapper.vkF1 + UInt16(idx), 0)
                        }
                    }
                    macroChip("Ins") { onTapKey(RemoteKeyboardMapper.vkInsert, 0) }
                    macroChip("Home") { onTapKey(RemoteKeyboardMapper.vkHome, 0) }
                    macroChip("End") { onTapKey(RemoteKeyboardMapper.vkEnd, 0) }
                    macroChip("PgUp") { onTapKey(RemoteKeyboardMapper.vkPrior, 0) }
                    macroChip("PgDn") { onTapKey(RemoteKeyboardMapper.vkNext, 0) }

                    if isMacPeer {
                        macroChip("Cmd+C", highlighted: true) { onTapKey(0x43, RemoteKeyboardMapper.modWin) }
                        macroChip("Cmd+V", highlighted: true) { onTapKey(0x56, RemoteKeyboardMapper.modWin) }
                        macroChip("Cmd+X", highlighted: true) { onTapKey(0x58, RemoteKeyboardMapper.modWin) }
                        macroChip("Cmd+A", highlighted: true) { onTapKey(0x41, RemoteKeyboardMapper.modWin) }
                        macroChip("Cmd+Z", highlighted: true) { onTapKey(0x5A, RemoteKeyboardMapper.modWin) }
                        macroChip("Cmd+Space", highlighted: true) {
                            onTapKey(RemoteKeyboardMapper.vkSpace, RemoteKeyboardMapper.modWin)
                        }
                    } else {
                        macroChip("Ctrl+C", highlighted: true) { onTapKey(0x43, RemoteKeyboardMapper.modCtrl) }
                        macroChip("Ctrl+V", highlighted: true) { onTapKey(0x56, RemoteKeyboardMapper.modCtrl) }
                        macroChip("Ctrl+X", highlighted: true) { onTapKey(0x58, RemoteKeyboardMapper.modCtrl) }
                        macroChip("Ctrl+A", highlighted: true) { onTapKey(0x41, RemoteKeyboardMapper.modCtrl) }
                        macroChip("Ctrl+Z", highlighted: true) { onTapKey(0x5A, RemoteKeyboardMapper.modCtrl) }
                        macroChip("Win+D", highlighted: true) { onTapKey(0x44, RemoteKeyboardMapper.modWin) }
                        macroChip("Alt+Tab", highlighted: true) {
                            onTapKey(RemoteKeyboardMapper.vkTab, RemoteKeyboardMapper.modAlt)
                        }
                        macroChip("Ctrl+Alt+Del", highlighted: true) {
                            onSendMacro([
                                RemoteKeyboardMapper.vkControl,
                                RemoteKeyboardMapper.vkMenu,
                                RemoteKeyboardMapper.vkDelete
                            ])
                        }
                    }

                    macroChip("输入法") { onSwitchToIme() }
                    macroChip("收起") { onClose() }
                }
                .padding(.horizontal, 4)
                .padding(.vertical, 2)
            }

            keyRowView(row1)
            keyRowView(row2)
            keyRowView(row3)
            keyRowView(row4)
            keyRowView(row5)
        }
        .padding(6)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(Color.white.opacity(0.18), lineWidth: 1)
        )
    }

    private func keyRowView(_ keys: [VirtualPcKeySpec]) -> some View {
        let totalWeight = keys.reduce(CGFloat(0)) { $0 + $1.weight }
        return GeometryReader { geo in
            let spacing: CGFloat = 3
            let availableWidth = max(1, geo.size.width - spacing * CGFloat(max(0, keys.count - 1)))
            HStack(spacing: spacing) {
                ForEach(keys) { key in
                    let width = availableWidth * (key.weight / max(1, totalWeight))
                    keyButton(key)
                        .frame(width: width, height: 32)
                }
            }
        }
        .frame(height: 32)
    }

    private func keyButton(_ key: VirtualPcKeySpec) -> some View {
        let isModActive = key.modifier.map { (stickyModsMask & $0.rawValue) != 0 } ?? false
        let isCapsKey = (key.vk == RemoteKeyboardMapper.vkCapital)
        let highlighted = isModActive || (isCapsKey && capsOn)
        let isLetter = key.label.count == 1 && (key.label.first.map { $0 >= "a" && $0 <= "z" } ?? false)
        let useShift = isLetter ? (shiftOn != capsOn) : shiftOn
        let displayLabel = (useShift && key.shiftLabel != nil) ? key.shiftLabel! : key.label

        let bgColor: Color
        if highlighted {
            bgColor = Color.accentColor
        } else if key.isAccent {
            bgColor = Color.accentColor.opacity(0.45)
        } else {
            bgColor = Color.white.opacity(0.14)
        }

        return Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            if let modifier = key.modifier {
                onToggleModifier(modifier)
            } else if isCapsKey {
                capsOn.toggle()
                onTapKey(key.vk, 0)
            } else {
                onTapKey(key.vk, 0)
            }
        } label: {
            Text(displayLabel)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.white)
                .lineLimit(1)
                .minimumScaleFactor(0.7)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(bgColor, in: RoundedRectangle(cornerRadius: 6))
                .overlay(
                    RoundedRectangle(cornerRadius: 6)
                        .stroke(highlighted ? Color.white.opacity(0.65) : Color.white.opacity(0.15), lineWidth: 1)
                )
        }
        .buttonStyle(.plain)
    }

    private func macroChip(_ title: String, highlighted: Bool = false, action: @escaping () -> Void) -> some View {
        Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            action()
        } label: {
            Text(title)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.white)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(
                    highlighted ? Color.accentColor.opacity(0.32) : Color.white.opacity(0.12),
                    in: RoundedRectangle(cornerRadius: 7)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7)
                        .stroke(highlighted ? Color.accentColor.opacity(0.6) : Color.white.opacity(0.15), lineWidth: 1)
                )
        }
        .buttonStyle(.plain)
    }
}

// MARK: - iOS 16 Hardware Keyboard Capture (UIKit pressesBegan / pressesEnded)

private struct HardwareKeyboardCaptureView: UIViewControllerRepresentable {
    let getStickyModsMask: () -> UInt8
    let onConsumeStickyModifiers: () -> Void

    func makeUIViewController(context: Context) -> HardwareKeyboardCaptureController {
        let vc = HardwareKeyboardCaptureController()
        vc.getStickyModsMask = getStickyModsMask
        vc.onConsumeStickyModifiers = onConsumeStickyModifiers
        return vc
    }

    func updateUIViewController(_ uiViewController: HardwareKeyboardCaptureController, context: Context) {
        uiViewController.getStickyModsMask = getStickyModsMask
        uiViewController.onConsumeStickyModifiers = onConsumeStickyModifiers
        uiViewController.claimFirstResponderAsync()
    }
}

private final class HardwareKeyboardCaptureController: UIViewController {
    var getStickyModsMask: (() -> UInt8)?
    var onConsumeStickyModifiers: (() -> Void)?

    private final class StateBox: @unchecked Sendable {
        private let lock = NSLock()
        private var heldVKs = Set<UInt16>()
        private var resignObserver: NSObjectProtocol?
        private var activeObserver: NSObjectProtocol?

        func recordKeyDown(_ vk: UInt16) {
            lock.lock()
            heldVKs.insert(vk)
            lock.unlock()
        }

        func recordKeyUp(_ vk: UInt16) {
            lock.lock()
            heldVKs.remove(vk)
            lock.unlock()
        }

        func releaseAllHeldKeys() {
            lock.lock()
            let pending = heldVKs
            heldVKs.removeAll()
            lock.unlock()
            guard !pending.isEmpty else { return }
            let steps = RemoteKeyboardMapper.releaseHeldKeysSequence(heldVKs: pending)
            for step in steps {
                TetherlyBridge.sendKey(vkCode: step.vk, down: step.down, mods: step.mods)
            }
        }

        func installObserversIfNeeded(
            onResign: @escaping @Sendable () -> Void,
            onBecomeActive: @escaping @Sendable () -> Void
        ) {
            lock.lock()
            let needResign = (resignObserver == nil)
            let needActive = (activeObserver == nil)
            lock.unlock()

            if needResign {
                let obs = NotificationCenter.default.addObserver(
                    forName: UIApplication.willResignActiveNotification,
                    object: nil,
                    queue: .main
                ) { _ in
                    onResign()
                }
                lock.lock()
                if resignObserver == nil {
                    resignObserver = obs
                    lock.unlock()
                } else {
                    lock.unlock()
                    NotificationCenter.default.removeObserver(obs)
                }
            }

            if needActive {
                let obs = NotificationCenter.default.addObserver(
                    forName: UIApplication.didBecomeActiveNotification,
                    object: nil,
                    queue: .main
                ) { _ in
                    onBecomeActive()
                }
                lock.lock()
                if activeObserver == nil {
                    activeObserver = obs
                    lock.unlock()
                } else {
                    lock.unlock()
                    NotificationCenter.default.removeObserver(obs)
                }
            }
        }

        func removeObservers() {
            lock.lock()
            let rObs = resignObserver
            let aObs = activeObserver
            resignObserver = nil
            activeObserver = nil
            lock.unlock()
            if let rObs {
                NotificationCenter.default.removeObserver(rObs)
            }
            if let aObs {
                NotificationCenter.default.removeObserver(aObs)
            }
        }
    }

    private let stateBox = StateBox()
    private var isViewAppeared = false

    override var canBecomeFirstResponder: Bool { true }

    deinit {
        stateBox.removeObservers()
        stateBox.releaseAllHeldKeys()
    }

    override func loadView() {
        let empty = UIView(frame: .zero)
        empty.backgroundColor = .clear
        empty.isUserInteractionEnabled = false
        view = empty
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        isViewAppeared = true
        let box = stateBox
        box.installObserversIfNeeded(
            onResign: {
                box.releaseAllHeldKeys()
            },
            onBecomeActive: { [weak vc = self] in
                Task { @MainActor in
                    vc?.claimFirstResponderIfReady()
                }
            }
        )
        claimFirstResponderAsync()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        isViewAppeared = false
        stateBox.removeObservers()
        stateBox.releaseAllHeldKeys()
        if isFirstResponder {
            resignFirstResponder()
        }
    }

    func claimFirstResponderAsync() {
        Task { @MainActor [weak self] in
            self?.claimFirstResponderIfReady()
        }
    }

    private func claimFirstResponderIfReady() {
        guard isViewAppeared, view.window != nil, !isFirstResponder else { return }
        becomeFirstResponder()
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var unhandled: Set<UIPress> = []
        let sticky = getStickyModsMask?() ?? 0
        for press in presses {
            if let key = press.key,
               let vk = RemoteKeyboardMapper.winVK(forHIDUsage: UInt32(key.keyCode.rawValue)) {
                stateBox.recordKeyDown(vk)
                let mods = Self.tetherlyModifiers(for: key.modifierFlags) | sticky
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
        let sticky = getStickyModsMask?() ?? 0
        var consumedSticky = false
        for press in presses {
            if let key = press.key,
               let vk = RemoteKeyboardMapper.winVK(forHIDUsage: UInt32(key.keyCode.rawValue)) {
                stateBox.recordKeyUp(vk)
                let mods = Self.tetherlyModifiers(for: key.modifierFlags) | sticky
                TetherlyBridge.sendKey(vkCode: vk, down: false, mods: mods)
                if sticky != 0 && !RemoteKeyboardMapper.isModifierVK(vk) {
                    consumedSticky = true
                }
            } else {
                unhandled.insert(press)
            }
        }
        if consumedSticky {
            onConsumeStickyModifiers?()
        }
        if !unhandled.isEmpty {
            super.pressesEnded(unhandled, with: event)
        }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var unhandled: Set<UIPress> = []
        for press in presses {
            if let key = press.key,
               let vk = RemoteKeyboardMapper.winVK(forHIDUsage: UInt32(key.keyCode.rawValue)) {
                stateBox.recordKeyUp(vk)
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
        if flags.contains(.shift) { mods |= RemoteKeyboardMapper.modShift }
        if flags.contains(.control) { mods |= RemoteKeyboardMapper.modCtrl }
        if flags.contains(.alternate) { mods |= RemoteKeyboardMapper.modAlt }
        if flags.contains(.command) { mods |= RemoteKeyboardMapper.modWin }
        return mods
    }
}
