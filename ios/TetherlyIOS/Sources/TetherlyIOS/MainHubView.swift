// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation
import ReplayKit
import SwiftUI
import TetherlyIOSCore
import UIKit
import UniformTypeIdentifiers

private struct IdentifiableFileURL: Identifiable {
    let id = UUID()
    let url: URL
}

/// Primary iOS SwiftUI control hub for pairing, LAN/Relay connections, remote desktop launch,
/// clipboard sync, received file preview/sharing, and ReplayKit reverse screen broadcasting.
public struct MainHubView: View {
    @ObservedObject public var bridge: TetherlyBridge
    @ObservedObject public var lanBrowser: LanBrowser
    @Binding public var incomingPairUri: String?

    @State private var showRemoteDesktop = false
    @State private var showPairSheet = false
    @State private var showQRScanner = false
    @State private var editingHostId: String?
    @State private var pairUriDraft = ""
    @State private var prefillHostName = ""
    @State private var prefillAddrs = ""
    @State private var prefillPort = "45717"
    @State private var prefillRelayServer = ""
    @State private var prefillRelayToken = ""
    @State private var prefillDeviceId = ""
    @State private var prefillPin = ""
    @State private var prefillAutoConnect = true
    @State private var prefillParseError: String?
    @State private var pinPromptHost: SavedHost?
    @State private var pinPromptInput = ""
    @State private var actionFeedback: String?
    @State private var toastMessage: String?
    @State private var copiedDeviceId = false
    @State private var previewFileURL: IdentifiableFileURL?
    @State private var shareFileURL: IdentifiableFileURL?
    @State private var presentedPullRequest: PullMirrorRequest?
    @State private var pendingScannedPairUri: String?
    @State private var dismissedTransferKeys: Set<String> = []
    @State private var isLaunchingRemoteDesktop = false
    @State private var showFileImporter = false
    @State private var isStagingOutboundFiles = false
    @State private var stagingProgressText: String?
    @State private var fileSendFeedback: String?
    @State private var fileSendFeedbackIsError = false
    @State private var handoffUrlInput = ""
    @State private var handoffFeedback: String?
    @State private var handoffFeedbackIsError = false

    public init(
        bridge: TetherlyBridge,
        lanBrowser: LanBrowser,
        incomingPairUri: Binding<String?> = .constant(nil)
    ) {
        self.bridge = bridge
        self.lanBrowser = lanBrowser
        self._incomingPairUri = incomingPairUri
    }

    public var body: some View {
        NavigationStack {
            List {
                if let locateAlert = bridge.activeLocateAlert {
                    locateAlertSection(locateAlert)
                }
                if let handoffBanner = bridge.activeHandoffBanner {
                    inboundHandoffBannerSection(handoffBanner)
                }
                statusSection
                remoteActionsSection
                screenBroadcastSection
                savedHostsSection
                lanDiscoverySection
            }
            .listStyle(.insetGrouped)
            .navigationTitle("Tetherly")
            .overlay(alignment: .bottom) {
                if let toastMessage {
                    Text(toastMessage)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(Color.black.opacity(0.82), in: Capsule())
                        .padding(.bottom, 18)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                }
            }
            .toolbar {
                ToolbarItemGroup(placement: .navigationBarTrailing) {
                    Button {
                        showQRScanner = true
                    } label: {
                        Label("扫码配对", systemImage: "qrcode.viewfinder")
                    }

                    Button {
                        resetPairDraft()
                        showPairSheet = true
                    } label: {
                        Label("添加主机", systemImage: "plus.circle")
                    }
                }
            }
            .refreshable {
                bridge.reloadHosts()
                bridge.reloadInboxFiles()
                bridge.refreshStatus()
                showToast("已刷新主机与收件箱列表")
            }
            .fullScreenCover(isPresented: $showRemoteDesktop) {
                RemoteDesktopView(bridge: bridge)
            }
            .sheet(isPresented: $showQRScanner, onDismiss: {
                if let scanned = pendingScannedPairUri {
                    pendingScannedPairUri = nil
                    incomingPairUri = scanned
                }
                consumeIncomingPairUriIfPossible()
                presentPullMirrorIfReady()
            }) {
                QRScannerSheet { scannedUri in
                    pendingScannedPairUri = scannedUri
                }
            }
            .sheet(isPresented: $showPairSheet) {
                PairImportSheet(
                    bridge: bridge,
                    editingHostId: $editingHostId,
                    uriDraft: $pairUriDraft,
                    hostName: $prefillHostName,
                    addrsText: $prefillAddrs,
                    portText: $prefillPort,
                    relayServer: $prefillRelayServer,
                    relayToken: $prefillRelayToken,
                    deviceId: $prefillDeviceId,
                    pinText: $prefillPin,
                    autoConnect: $prefillAutoConnect,
                    initialParseError: $prefillParseError
                ) { feedback in
                    actionFeedback = feedback
                    if let feedback, !feedback.isEmpty {
                        showToast(feedback)
                    }
                }
            }
            .sheet(item: $previewFileURL) { item in
                QuickLookPreviewSheet(url: item.url)
            }
            .sheet(item: $shareFileURL) { item in
                ActivityShareSheet(url: item.url)
            }
            .sheet(item: $presentedPullRequest) { req in
                PullMirrorConsentSheet(
                    bridge: bridge,
                    request: req
                )
            }
            .fileImporter(
                isPresented: $showFileImporter,
                allowedContentTypes: [.item],
                allowsMultipleSelection: true
            ) { result in
                handleFileImporterResult(result)
            }
            .alert("输入 8 位配对 PIN", isPresented: Binding(
                get: { pinPromptHost != nil },
                set: { if !$0 { pinPromptHost = nil } }
            )) {
                TextField("8 位数字 PIN（已配对可留空）", text: $pinPromptInput)
                    .keyboardType(.numberPad)
                Button("连接") {
                    if let host = pinPromptHost {
                        let err = bridge.attachHost(host, pin: pinPromptInput)
                        actionFeedback = err.isEmpty ? nil : err
                    }
                    pinPromptHost = nil
                    pinPromptInput = ""
                }
                Button("取消", role: .cancel) {
                    pinPromptHost = nil
                    pinPromptInput = ""
                }
            }
            .onAppear {
                consumeIncomingPairUriIfPossible()
                presentPullMirrorIfReady()
            }
            .onChange(of: bridge.activePullMirrorRequest) { nextReq in
                if nextReq == nil {
                    presentedPullRequest = nil
                } else {
                    presentPullMirrorIfReady()
                }
            }
            .onChange(of: showRemoteDesktop) { isShowing in
                if !isShowing {
                    consumeIncomingPairUriIfPossible()
                    presentPullMirrorIfReady()
                }
            }
            .onChange(of: showPairSheet) { isShowing in
                if !isShowing {
                    consumeIncomingPairUriIfPossible()
                    presentPullMirrorIfReady()
                }
            }
            .onChange(of: presentedPullRequest) { nextPresented in
                if nextPresented == nil {
                    consumeIncomingPairUriIfPossible()
                }
            }
            .onChange(of: bridge.fileTransfers) { nextTransfers in
                let pruned = FileTransferFilterPolicy.pruneDismissedKeys(
                    dismissedTransferKeys,
                    liveTransfers: nextTransfers
                )
                if pruned != dismissedTransferKeys {
                    dismissedTransferKeys = pruned
                }
            }
            .onChange(of: bridge.latestReceivedFileNotice) { newFile in
                if let newFile {
                    showToast("已接收文件: \(newFile.name)")
                }
            }
            .onChange(of: incomingPairUri) { _ in
                consumeIncomingPairUriIfPossible()
            }
            .onChange(of: handoffUrlInput) { _ in
                if handoffFeedback != nil {
                    handoffFeedback = nil
                }
            }
        }
    }

    // MARK: - Status Section

    private var statusSection: some View {
        Section {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    statusPill

                    if bridge.connectionState == .connected,
                       let rttLabel = StreamTelemetryTracker.formatRttLabel(bridge.rttMs) {
                        Text(rttLabel)
                            .font(.caption.monospacedDigit().weight(.semibold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(hubRttColor(bridge.rttMs).opacity(0.15), in: Capsule())
                            .foregroundStyle(hubRttColor(bridge.rttMs))
                    }

                    Spacer()

                    if bridge.connectionState == .connected || bridge.connectionState == .connecting {
                        Button("断开", role: .destructive) {
                            bridge.detach()
                        }
                        .font(.caption.weight(.semibold))
                        .buttonStyle(.bordered)
                    }
                }

                if !bridge.connectedPeer.isEmpty {
                    HStack(spacing: 6) {
                        Image(systemName: platformIcon(bridge.peerPlatform))
                            .foregroundStyle(.secondary)
                        Text(bridge.connectedPeer)
                            .font(.subheadline.weight(.semibold))
                        if !bridge.activeAddr.isEmpty {
                            Text("(\(bridge.activeAddr))")
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            if RelayEndpointClassifier.isTLSEndpoint(bridge.activeAddr) {
                                Label("TLS", systemImage: "lock.shield.fill")
                                    .font(.system(size: 10, weight: .bold))
                                    .padding(.horizontal, 5)
                                    .padding(.vertical, 1)
                                    .background(Color.green.opacity(0.16), in: Capsule())
                                    .foregroundStyle(.green)
                            }
                        }
                    }
                }

                if !bridge.localDeviceId.isEmpty {
                    HStack(spacing: 8) {
                        Text("本机 ID")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Text(bridge.localDeviceId)
                            .font(.caption.monospaced())
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        if copiedDeviceId {
                            Text("已复制")
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(.green)
                        }
                        Button {
                            bridge.copyToPasteboardWithoutSync(bridge.localDeviceId)
                            copiedDeviceId = true
                            showToast("已复制本机设备 ID")
                            Task { @MainActor in
                                try? await Task.sleep(nanoseconds: 2_000_000_000)
                                copiedDeviceId = false
                            }
                        } label: {
                            Image(systemName: copiedDeviceId ? "checkmark.circle.fill" : "doc.on.doc")
                                .font(.caption)
                                .foregroundStyle(copiedDeviceId ? .green : Color.accentColor)
                        }
                        .buttonStyle(.borderless)
                        .accessibilityLabel("复制本机设备 ID")
                    }
                }

                if !bridge.lastError.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(bridge.lastError)
                            .font(.caption)
                            .foregroundStyle(.red)

                        if AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: bridge.lastError),
                           let targetHost = recoveryHostForPinRetry() {
                            Button {
                                pinPromptInput = ""
                                pinPromptHost = targetHost
                            } label: {
                                Label("重新输入 PIN", systemImage: "key.fill")
                                    .font(.caption.weight(.semibold))
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    }
                } else if let actionFeedback, !actionFeedback.isEmpty {
                    Text(actionFeedback)
                        .font(.caption)
                        .foregroundStyle(.orange)
                } else if let initError = bridge.initError {
                    Text("初始化失败: \(initError)")
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            .padding(.vertical, 4)
        } header: {
            Text("连接状态")
        }
    }

    private var statusPill: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(statusColor)
                .frame(width: 9, height: 9)
            Text(localizedRouteLabel)
                .font(.caption.weight(.bold))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(statusColor.opacity(0.15), in: Capsule())
        .foregroundStyle(statusColor)
    }

    private var localizedRouteLabel: String {
        if bridge.connectionState == .connected {
            switch bridge.routeKind.lowercased() {
            case "lan": return "直连 · LAN"
            case "easytier": return "直连 · EasyTier"
            case "relay": return "中继 · Relay"
            default:
                return bridge.routeKind.isEmpty ? bridge.connectionState.label : bridge.routeKind
            }
        }
        return bridge.routeKind.isEmpty ? bridge.connectionState.label : bridge.routeKind
    }

    private var statusColor: Color {
        switch bridge.connectionState {
        case .connected:
            switch bridge.routeKind.lowercased() {
            case "lan": return .green
            case "easytier": return .blue
            case "relay": return .orange
            default: return .green
            }
        case .connecting:
            return .orange
        case .error:
            return .red
        case .idle:
            return .secondary
        }
    }

    // MARK: - Remote Actions Section

    private var remoteActionsSection: some View {
        Section {
            Button {
                launchRemoteDesktop()
            } label: {
                HStack {
                    Image(systemName: "desktopcomputer")
                        .font(.title3)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("控制桌面")
                            .font(.headline)
                        Text("硬件 H.264 解码 + 触控板 / 直触键鼠控制")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if isLaunchingRemoteDesktop {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Image(systemName: "chevron.right")
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.vertical, 4)
            }
            .disabled(bridge.connectionState != .connected || isLaunchingRemoteDesktop)

            Toggle("自动同步剪贴板", isOn: $bridge.clipboardSyncEnabled)

            Button {
                if let text = UIPasteboard.general.string, !text.isEmpty {
                    let ok = bridge.sendClipboardText(text)
                    actionFeedback = ok ? "已发送当前剪贴板到桌面" : "剪贴板发送失败：未连接到桌面"
                } else {
                    actionFeedback = "当前系统剪贴板为空"
                }
            } label: {
                Label("发送当前剪贴板到桌面", systemImage: "doc.on.clipboard")
            }
            .disabled(bridge.connectionState != .connected)

            Button {
                fileSendFeedback = nil
                showFileImporter = true
            } label: {
                Label("发送文件到桌面", systemImage: "arrow.up.doc")
            }
            .disabled(bridge.connectionState != .connected || isStagingOutboundFiles)

            if isStagingOutboundFiles {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                    Text(stagingProgressText ?? "正在准备发送文件...")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            if let fileSendFeedback, !fileSendFeedback.isEmpty {
                Text(fileSendFeedback)
                    .font(.caption)
                    .foregroundStyle(fileSendFeedbackIsError ? .red : .green)
            }

            if !visibleFileTransfers.isEmpty {
                ForEach(visibleFileTransfers) { transfer in
                    fileTransferRow(transfer)
                }
            }

            if let media = bridge.remoteMediaState, bridge.connectionState == .connected {
                nowPlayingCard(media)
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("桌面媒体控制")
                            .font(.subheadline.weight(.medium))
                        Spacer()
                        if bridge.connectionState != .connected {
                            Text("需先连接主机")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                    HStack(spacing: 8) {
                        mediaControlButton(.previous, systemImage: "backward.fill", label: "上一曲")
                        mediaControlButton(.playPause, systemImage: "playpause.fill", label: "播放/暂停")
                        mediaControlButton(.next, systemImage: "forward.fill", label: "下一曲")
                        mediaControlButton(.volumeDown, systemImage: "speaker.wave.1.fill", label: "减小音量")
                        mediaControlButton(.volumeUp, systemImage: "speaker.wave.3.fill", label: "增大音量")
                        mediaControlButton(.mute, systemImage: "speaker.slash.fill", label: "静音切换")
                    }
                }
                .padding(.vertical, 2)
                .disabled(bridge.connectionState != .connected)
            }

            VStack(alignment: .leading, spacing: 6) {
                Text("发送网页到桌面打开")
                    .font(.subheadline.weight(.medium))
                HStack(spacing: 8) {
                    TextField("https://example.com", text: $handoffUrlInput)
                        .textFieldStyle(.roundedBorder)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .submitLabel(.send)
                        .onSubmit {
                            submitHandoffUrl()
                        }

                    Button("发送") {
                        submitHandoffUrl()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(
                        bridge.connectionState != .connected
                            || handoffUrlInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    )
                }
                if let handoffFeedback, !handoffFeedback.isEmpty {
                    Text(handoffFeedback)
                        .font(.caption)
                        .foregroundStyle(handoffFeedbackIsError ? .red : .green)
                }
            }
            .padding(.vertical, 2)

            if !bridge.recentHandoffs.isEmpty {
                ForEach(bridge.recentHandoffs.prefix(5), id: \.dedupKey) { handoff in
                    Button {
                        if !bridge.openReceivedHandoff(handoff) {
                            showToast("无效或不安全的链接，已拦截")
                        }
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "link")
                                .foregroundStyle(Color.accentColor)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(handoff.displayTitle)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.primary)
                                    .lineLimit(1)
                                Text(handoff.url)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer()
                            Image(systemName: "arrow.up.right.square")
                                .font(.caption)
                                .foregroundStyle(Color.accentColor)
                        }
                    }
                    .buttonStyle(.plain)
                }
            }

            if !bridge.receivedFiles.isEmpty {
                ForEach(bridge.receivedFiles) { file in
                    HStack(spacing: 10) {
                        Button {
                            openQuickLook(for: file)
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "doc.text.fill")
                                    .foregroundStyle(Color.accentColor)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(file.name)
                                        .font(.caption.weight(.semibold))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    Text(formattedByteSize(file.size))
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        .buttonStyle(.plain)

                        Spacer()

                        Button {
                            openShareSheet(for: file)
                        } label: {
                            Image(systemName: "square.and.arrow.up")
                                .font(.subheadline)
                        }
                        .buttonStyle(.borderless)
                        .accessibilityLabel("分享或存储到文件")
                    }
                    .swipeActions(edge: .trailing) {
                        Button(role: .destructive) {
                            bridge.deleteReceivedFile(id: file.id, removeFromDisk: true)
                        } label: {
                            Label("删除", systemImage: "trash")
                        }
                    }
                }
            }
        } header: {
            Text("远程控制与协同")
        }
    }

    // MARK: - System Screen Broadcast Section

    private var screenBroadcastSection: some View {
        Section {
            HStack(spacing: 12) {
                BroadcastPickerRepresentable(
                    preferredExtension: TetherlyBridge.broadcastExtensionBundleID
                )
                .frame(width: 44, height: 44)

                VStack(alignment: .leading, spacing: 3) {
                    Text("系统屏幕广播投屏")
                        .font(.subheadline.weight(.semibold))
                    Text(broadcastStatusSubtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                Spacer()

                if bridge.mirrorState == .streaming || bridge.mirrorState == .connecting {
                    Button("停止", role: .destructive) {
                        bridge.stopMirror()
                    }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.bordered)
                }
            }
            .padding(.vertical, 4)

            if !bridge.mirrorLastError.isEmpty {
                Text(bridge.mirrorLastError)
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            if let pendingReq = bridge.activePullMirrorRequest {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("桌面请求查看手机屏幕")
                            .font(.caption.weight(.semibold))
                        Text("请求方: \(pendingReq.clientDeviceId)")
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("处理") {
                        presentedPullRequest = pendingReq
                    }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    Button("拒绝", role: .destructive) {
                        bridge.dismissPullMirrorRequest(id: pendingReq.id)
                    }
                    .font(.caption)
                    .buttonStyle(.borderless)
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                Label("iOS 投屏与控制说明", systemImage: "info.circle")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Text("受 iOS 沙盒限制，系统广播投屏为只读画面共享（50 MB 扩展内存限制，硬件 H.264 编码）。如需在桌面反向控制 iPhone，可搭配外接 AirPlay 接收器或 BLE HID 蓝牙辅助方案。")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .padding(.vertical, 2)
        } header: {
            Text("手机投屏到桌面")
        }
    }

    private var broadcastStatusSubtitle: String {
        switch bridge.mirrorState {
        case .streaming:
            if bridge.mirrorAudioFrameCount > 0 {
                return "正在推流到桌面 · 已发送 \(bridge.mirrorFrameCount) 帧 · 音频 \(bridge.mirrorAudioFrameCount) 包"
            }
            return "正在推流到桌面 · 已发送 \(bridge.mirrorFrameCount) 帧"
        case .connecting:
            return "正在建立投屏通道..."
        case .error:
            return "投屏异常，请重试"
        case .idle:
            return "点击左侧录制按钮开始全系统画面投屏"
        }
    }

    // MARK: - Saved Hosts Section

    private var savedHostsSection: some View {
        Section {
            if bridge.hosts.isEmpty {
                Text("暂无已保存主机，可点击右上角扫码或 + 导入 tetherly://pair 配对链接。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(bridge.hosts) { host in
                    let isActive = bridge.isActiveHost(host)
                    Button {
                        let err = bridge.attachHost(host, pin: "")
                        if !err.isEmpty {
                            if AutoConnectPolicy.requiresAuthPinRecovery(errorMessage: err) {
                                pinPromptInput = ""
                                pinPromptHost = host
                            }
                            actionFeedback = err
                        } else {
                            actionFeedback = nil
                        }
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 3) {
                                HStack(spacing: 6) {
                                    Text(host.name.isEmpty ? host.id : host.name)
                                        .font(.subheadline.weight(.semibold))
                                        .foregroundStyle(.primary)
                                    if host.autoConnect {
                                        Text("自动")
                                            .font(.system(size: 10, weight: .bold))
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(Color.blue.opacity(0.16), in: Capsule())
                                            .foregroundStyle(.blue)
                                    }
                                    if let relay = host.relayServer, !relay.isEmpty {
                                        let isTLS = RelayEndpointClassifier.isTLSEndpoint(relay)
                                        Text(isTLS ? "Relay · TLS" : "Relay")
                                            .font(.system(size: 10, weight: .bold))
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background((isTLS ? Color.green : Color.orange).opacity(0.16), in: Capsule())
                                            .foregroundStyle(isTLS ? .green : .orange)
                                    }
                                    if let lastAddr = host.lastAddr, !lastAddr.isEmpty {
                                        Text(lastAddr)
                                            .font(.system(size: 10, design: .monospaced))
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(Color.secondary.opacity(0.14), in: Capsule())
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                    }
                                }
                                if !host.addrs.isEmpty {
                                    Text("\(host.addrs.joined(separator: ", ")):\(host.port)")
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                } else if let relay = host.relayServer, !relay.isEmpty {
                                    Text(relay)
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                }
                                if let devId = host.deviceId, !devId.isEmpty {
                                    Text("ID: \(devId)")
                                        .font(.caption2.monospaced())
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                }
                            }
                            Spacer()
                            if isActive {
                                Image(systemName: "checkmark.circle.fill")
                                    .foregroundStyle(.green)
                            } else {
                                Image(systemName: "bolt.horizontal.circle")
                                    .foregroundStyle(Color.accentColor)
                            }
                        }
                    }
                    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                        Button(role: .destructive) {
                            let err = bridge.deleteHost(id: host.id)
                            if err.isEmpty {
                                showToast("已移除 \(host.name.isEmpty ? host.id : host.name)")
                            } else {
                                actionFeedback = err
                            }
                        } label: {
                            Label("删除", systemImage: "trash")
                        }

                        Button {
                            beginEditingHost(host)
                        } label: {
                            Label("编辑", systemImage: "pencil")
                        }
                        .tint(.blue)

                        Button {
                            var updated = host
                            updated.autoConnect.toggle()
                            let err = bridge.saveHost(updated)
                            if err.isEmpty {
                                showToast(updated.autoConnect ? "已开启自动连接" : "已关闭自动连接")
                            } else {
                                actionFeedback = err
                            }
                        } label: {
                            Label(host.autoConnect ? "关闭自动" : "自动连接", systemImage: "bolt.badge.a")
                        }
                        .tint(.indigo)

                        Button {
                            pinPromptInput = ""
                            pinPromptHost = host
                        } label: {
                            Label("PIN", systemImage: "key.fill")
                        }
                        .tint(.orange)
                    }
                }
            }
        } header: {
            Text("已保存主机")
        }
    }

    // MARK: - LAN Discovery Section

    private var lanDiscoverySection: some View {
        Section {
            if lanBrowser.discoveredHosts.isEmpty {
                HStack {
                    Text(lanBrowser.isScanning ? "正在扫描局域网 _tetherly._tcp 节点..." : "未开启局域网扫描")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Spacer()
                    if lanBrowser.isScanning {
                        ProgressView()
                            .scaleEffect(0.8)
                    }
                }
            } else {
                ForEach(lanBrowser.discoveredHosts) { item in
                    Button {
                        resetPairDraft()
                        prefillHostName = item.name
                        prefillAddrs = item.host
                        prefillPort = String(item.port)
                        prefillDeviceId = item.deviceId ?? ""
                        showPairSheet = true
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(item.name)
                                    .font(.subheadline.weight(.medium))
                                    .foregroundStyle(.primary)
                                Text("\(item.host):\(item.port)")
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Text("配对")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Color.accentColor)
                        }
                    }
                }
            }

            if let err = lanBrowser.lastError {
                Text(err)
                    .font(.caption)
                    .foregroundStyle(.red)
            }
        } header: {
            HStack {
                Text("局域网发现 (Bonjour)")
                Spacer()
                Button(lanBrowser.isScanning ? "停止" : "扫描") {
                    if lanBrowser.isScanning {
                        lanBrowser.stop()
                    } else {
                        lanBrowser.start()
                    }
                }
                .font(.caption.weight(.semibold))
            }
        }
    }

    // MARK: - Helpers

    private func resetPairDraft() {
        editingHostId = nil
        pairUriDraft = ""
        prefillHostName = ""
        prefillAddrs = ""
        prefillPort = "45717"
        prefillRelayServer = ""
        prefillRelayToken = ""
        prefillDeviceId = ""
        prefillPin = ""
        prefillAutoConnect = true
        prefillParseError = nil
    }

    private func beginEditingHost(_ host: SavedHost) {
        editingHostId = host.id
        pairUriDraft = ""
        prefillHostName = host.name
        prefillAddrs = host.addrs.joined(separator: ",")
        prefillPort = String(host.port)
        prefillRelayServer = host.relayServer ?? ""
        prefillRelayToken = host.relayToken ?? ""
        prefillDeviceId = host.deviceId ?? ""
        prefillPin = ""
        prefillAutoConnect = host.autoConnect
        prefillParseError = nil
        showPairSheet = true
    }

    private func recoveryHostForPinRetry() -> SavedHost? {
        if let activeId = bridge.activeAttachedHostId,
           let matched = bridge.hosts.first(where: { $0.id == activeId }) {
            return matched
        }
        if let active = bridge.hosts.first(where: { bridge.isActiveHost($0) }) {
            return active
        }
        return bridge.hosts.first
    }

    private func showToast(_ message: String) {
        withAnimation(.easeInOut(duration: 0.2)) {
            toastMessage = message
        }
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 2_200_000_000)
            if toastMessage == message {
                withAnimation(.easeInOut(duration: 0.2)) {
                    toastMessage = nil
                }
            }
        }
    }

    private func consumeIncomingPairUriIfPossible() {
        guard !showRemoteDesktop,
              !showQRScanner,
              !showPairSheet,
              presentedPullRequest == nil,
              let uri = incomingPairUri,
              !uri.isEmpty else {
            return
        }
        resetPairDraft()
        pairUriDraft = uri
        if let parsed = bridge.parsePairUri(uri) {
            if parsed.ok {
                prefillHostName = parsed.name
                prefillAddrs = parsed.addrs.joined(separator: ",")
                prefillPort = String(parsed.port)
                prefillRelayServer = parsed.relayServer ?? ""
                prefillRelayToken = parsed.relayToken ?? ""
                prefillDeviceId = parsed.deviceId ?? ""
                prefillPin = parsed.pin
                prefillParseError = nil
            } else {
                prefillParseError = parsed.error.isEmpty ? "配对链接格式无效" : parsed.error
            }
        } else {
            if case .invalid(let msg) = PairUriClassifier.validateUri(uri) {
                prefillParseError = msg
            } else {
                prefillParseError = "解析配对链接失败"
            }
        }
        incomingPairUri = nil
        showPairSheet = true
    }

    private func presentPullMirrorIfReady() {
        guard !showRemoteDesktop,
              !showQRScanner,
              !showPairSheet,
              presentedPullRequest == nil,
              let req = bridge.activePullMirrorRequest else {
            return
        }
        presentedPullRequest = req
    }

    private func launchRemoteDesktop() {
        guard !isLaunchingRemoteDesktop else { return }
        isLaunchingRemoteDesktop = true
        let savedPreset = RemoteDesktopSettingsStore.load().preset

        Task { @MainActor in
            defer { isLaunchingRemoteDesktop = false }

            if bridge.mirrorState == .connecting || bridge.mirrorState == .streaming {
                bridge.stopMirror()
                let deadlineNs = DispatchTime.now().uptimeNanoseconds + 1_500_000_000
                while DispatchTime.now().uptimeNanoseconds < deadlineNs,
                      bridge.mirrorState == .connecting || bridge.mirrorState == .streaming {
                    try? await Task.sleep(nanoseconds: 50_000_000)
                    bridge.refreshStatus()
                }
            }

            var err = bridge.startRemoteDesktop(preset: savedPreset)
            if !err.isEmpty && err.lowercased().contains("busy") {
                bridge.stopMirror()
                try? await Task.sleep(nanoseconds: 250_000_000)
                bridge.refreshStatus()
                err = bridge.startRemoteDesktop(preset: savedPreset)
            }

            if err.isEmpty {
                actionFeedback = nil
                showRemoteDesktop = true
            } else {
                actionFeedback = err
            }
        }
    }

    private func hubRttColor(_ rttMs: Int) -> Color {
        if rttMs < 50 {
            return .green
        } else if rttMs < 150 {
            return .orange
        } else {
            return .red
        }
    }

    private var visibleFileTransfers: [FileTransferStatus] {
        FileTransferFilterPolicy.filterVisible(
            bridge.fileTransfers,
            dismissedKeys: dismissedTransferKeys
        )
    }

    @ViewBuilder
    private func fileTransferRow(_ transfer: FileTransferStatus) -> some View {
        let directionColor: Color = transfer.isOutbound ? .indigo : Color.accentColor
        if transfer.isActive {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 10) {
                    Image(systemName: transfer.isOutbound ? "arrow.up.doc.fill" : "arrow.down.doc.fill")
                        .foregroundStyle(directionColor)
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            transferDirectionBadge(isOutbound: transfer.isOutbound)
                            Text(transfer.fileName)
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                        }
                        Text(activeTransferSummary(transfer))
                            .font(.caption2)
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button(role: .destructive) {
                        _ = bridge.cancelFileTransfer(transfer.transferId)
                    } label: {
                        Label("取消", systemImage: "xmark.circle.fill")
                            .font(.caption.weight(.semibold))
                    }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("取消传输 \(transfer.fileName)")
                }
                ProgressView(value: transfer.progressFraction)
                    .tint(directionColor)
            }
            .padding(.vertical, 2)
        } else if transfer.isFailed {
            terminalFileTransferRow(
                transfer: transfer,
                iconName: "exclamationmark.triangle.fill",
                iconColor: .red,
                subtitle: failedTransferSummary(transfer),
                subtitleColor: .red,
                subtitleLineLimit: 2
            )
        } else if transfer.isCancelled {
            terminalFileTransferRow(
                transfer: transfer,
                iconName: "xmark.circle",
                iconColor: .secondary,
                subtitle: cancelledTransferSummary(transfer),
                subtitleColor: .secondary,
                subtitleLineLimit: 1
            )
        } else if transfer.isCompleted && transfer.isOutbound {
            terminalFileTransferRow(
                transfer: transfer,
                iconName: "checkmark.circle.fill",
                iconColor: .green,
                subtitle: completedOutboundSummary(transfer),
                subtitleColor: .secondary,
                subtitleLineLimit: 1
            )
        }
    }

    private func transferDirectionBadge(isOutbound: Bool) -> some View {
        let color: Color = isOutbound ? .indigo : Color.accentColor
        return Text(isOutbound ? "发送" : "接收")
            .font(.system(size: 10, weight: .bold))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(color.opacity(0.15), in: Capsule())
            .foregroundStyle(color)
            .fixedSize()
    }

    private func terminalFileTransferRow(
        transfer: FileTransferStatus,
        iconName: String,
        iconColor: Color,
        subtitle: String,
        subtitleColor: Color,
        subtitleLineLimit: Int
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: iconName)
                .foregroundStyle(iconColor)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    transferDirectionBadge(isOutbound: transfer.isOutbound)
                    Text(transfer.fileName)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                }
                Text(subtitle)
                    .font(.caption2)
                    .monospacedDigit()
                    .foregroundStyle(subtitleColor)
                    .lineLimit(subtitleLineLimit)
            }
            Spacer()
            Button {
                dismissedTransferKeys.insert(FileTransferFilterPolicy.dismissKey(for: transfer))
            } label: {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("关闭传输提示 \(transfer.fileName)")
        }
        .padding(.vertical, 2)
        .swipeActions(edge: .trailing) {
            Button {
                dismissedTransferKeys.insert(FileTransferFilterPolicy.dismissKey(for: transfer))
            } label: {
                Label("忽略", systemImage: "xmark.circle")
            }
        }
    }

    private func activeTransferSummary(_ transfer: FileTransferStatus) -> String {
        let transferred = formattedByteSize(transfer.effectiveTransferredBytes)
        if transfer.totalBytes > 0 {
            let percent = min(100, max(0, Int((transfer.progressFraction * 100.0).rounded())))
            let total = formattedByteSize(transfer.totalBytes)
            return "\(percent)% · \(transferred) / \(total)"
        }
        return "0% · \(transferred)"
    }

    private func failedTransferSummary(_ transfer: FileTransferStatus) -> String {
        let trimmedError = transfer.error?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let base = trimmedError.isEmpty ? "传输失败" : "传输失败: \(trimmedError)"
        if transfer.totalBytes > 0 {
            return "\(base) · \(formattedByteSize(transfer.effectiveTransferredBytes)) / \(formattedByteSize(transfer.totalBytes))"
        }
        return base
    }

    private func cancelledTransferSummary(_ transfer: FileTransferStatus) -> String {
        if transfer.totalBytes > 0 {
            return "已取消 · \(formattedByteSize(transfer.effectiveTransferredBytes)) / \(formattedByteSize(transfer.totalBytes))"
        }
        return "已取消"
    }

    private func completedOutboundSummary(_ transfer: FileTransferStatus) -> String {
        let bytes = transfer.totalBytes > 0 ? transfer.totalBytes : transfer.effectiveTransferredBytes
        return "已发送 · \(formattedByteSize(bytes))"
    }

    @ViewBuilder
    private func locateAlertSection(_ alert: ActiveLocateAlertState) -> some View {
        Section {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    Image(systemName: "iphone.radiowaves.left.and.right")
                        .font(.title2)
                        .foregroundStyle(.red)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("设备查找响铃")
                            .font(.headline)
                            .foregroundStyle(.red)
                        Text(alert.displayMessage)
                            .font(.subheadline)
                            .foregroundStyle(.primary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer()
                }

                HStack {
                    Label(
                        alert.overrideSilent
                            ? "已强制响铃 · \(alert.durationSecs)s"
                            : "响铃提示 · \(alert.durationSecs)s",
                        systemImage: "bell.badge.fill"
                    )
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    Spacer()
                    Button(role: .destructive) {
                        bridge.stopLocateAlert()
                    } label: {
                        Label("停止响铃", systemImage: "speaker.slash.fill")
                            .font(.subheadline.weight(.semibold))
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.red)
                    .controlSize(.small)
                }
            }
            .padding(.vertical, 4)
            .listRowBackground(Color.red.opacity(0.1))
        }
    }

    @ViewBuilder
    private func inboundHandoffBannerSection(_ handoff: ReceivedHandoff) -> some View {
        Section {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Image(systemName: "safari.fill")
                        .foregroundStyle(Color.accentColor)
                    Text("来自桌面的网页链接")
                        .font(.caption.weight(.bold))
                        .foregroundStyle(Color.accentColor)
                    Spacer()
                    if handoff.autoOpen {
                        Text("自动打开")
                            .font(.system(size: 10, weight: .semibold))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color.accentColor.opacity(0.14), in: Capsule())
                            .foregroundStyle(Color.accentColor)
                    }
                }

                Text(handoff.displayTitle)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)
                    .lineLimit(2)

                Text(handoff.url)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .truncationMode(.middle)

                HStack(spacing: 10) {
                    Button {
                        if !bridge.openReceivedHandoff(handoff) {
                            showToast("无效或不安全的链接，已拦截")
                        }
                    } label: {
                        Label("打开", systemImage: "arrow.up.right.square")
                            .font(.caption.weight(.semibold))
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                    Button("忽略") {
                        bridge.dismissHandoffBanner(id: handoff.dedupKey)
                    }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
            .padding(.vertical, 4)
        }
    }

    @ViewBuilder
    private func nowPlayingCard(_ media: RemoteMediaState) -> some View {
        let stateInfo = playbackBadge(for: media.state)
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Label("桌面媒体正在播放", systemImage: "music.note")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                if !media.playerId.isEmpty {
                    Text(media.playerId)
                        .font(.system(size: 10, design: .monospaced))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.secondary.opacity(0.14), in: Capsule())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Text(stateInfo.label)
                    .font(.system(size: 10, weight: .bold))
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(stateInfo.color.opacity(0.15), in: Capsule())
                    .foregroundStyle(stateInfo.color)
            }

            VStack(alignment: .leading, spacing: 2) {
                Text(media.title.isEmpty ? "未命名媒体" : media.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.primary)
                    .lineLimit(2)

                if !media.subtitleSummary.isEmpty {
                    Text(media.subtitleSummary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            if media.durationMs > 0 {
                VStack(spacing: 4) {
                    ProgressView(value: media.progressFraction)
                        .tint(stateInfo.color)
                    HStack {
                        Text(RemoteMediaState.formatTimestampMs(media.positionMs))
                        Spacer()
                        Text(RemoteMediaState.formatTimestampMs(media.durationMs))
                    }
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.secondary)
                }
            }

            HStack(spacing: 8) {
                mediaControlButton(.previous, systemImage: "backward.fill", label: "上一曲")
                    .disabled(bridge.connectionState != .connected || !media.canPrevious)
                mediaControlButton(
                    .playPause,
                    systemImage: media.state == .playing ? "pause.fill" : "play.fill",
                    label: media.state == .playing ? "暂停" : "播放"
                )
                .disabled(bridge.connectionState != .connected || !media.canPlayPause)
                mediaControlButton(.next, systemImage: "forward.fill", label: "下一曲")
                    .disabled(bridge.connectionState != .connected || !media.canNext)
            }

            HStack(spacing: 8) {
                let muteTint: Color? = media.muted ? .orange : nil
                mediaControlButton(
                    .mute,
                    systemImage: media.muted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                    label: media.muted ? "取消静音" : "静音"
                )
                .tint(muteTint)
                .disabled(bridge.connectionState != .connected)

                mediaControlButton(.volumeDown, systemImage: "speaker.wave.1.fill", label: "减小音量")
                    .disabled(bridge.connectionState != .connected)

                VStack(spacing: 2) {
                    Text(media.muted ? "已静音" : "\(media.volumePercent)%")
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .foregroundStyle(media.muted ? .orange : .secondary)
                    ProgressView(value: Double(media.muted ? 0 : media.volumePercent), total: 100.0)
                        .tint(media.muted ? .orange : Color.accentColor)
                }
                .frame(minWidth: 56)

                mediaControlButton(.volumeUp, systemImage: "speaker.wave.3.fill", label: "增大音量")
                    .disabled(bridge.connectionState != .connected)
            }
        }
        .padding(.vertical, 4)
    }

    private func playbackBadge(for state: RemotePlaybackState) -> (label: String, color: Color) {
        switch state {
        case .playing:
            return ("播放中", .green)
        case .paused:
            return ("已暂停", .orange)
        case .stopped:
            return ("已停止", .secondary)
        }
    }

    private func mediaControlButton(_ command: MediaCommand, systemImage: String, label: String) -> some View {
        Button {
            let ok = bridge.sendMediaCommand(command)
            if ok {
                showToast("已发送媒体指令: \(label)")
            } else {
                actionFeedback = "媒体指令发送失败：未连接到桌面"
            }
        } label: {
            Image(systemName: systemImage)
                .font(.subheadline)
                .frame(maxWidth: .infinity, minHeight: 32)
        }
        .buttonStyle(.bordered)
        .accessibilityLabel(label)
    }

    private func handleFileImporterResult(_ result: Result<[URL], Error>) {
        switch result {
        case .failure(let error):
            fileSendFeedbackIsError = true
            fileSendFeedback = "选择文件失败: \(error.localizedDescription)"
        case .success(let urls):
            guard !urls.isEmpty, !isStagingOutboundFiles else { return }
            isStagingOutboundFiles = true
            fileSendFeedbackIsError = false
            fileSendFeedback = nil
            let totalCount = urls.count
            Task { @MainActor in
                defer {
                    isStagingOutboundFiles = false
                    stagingProgressText = nil
                }
                var sentCount = 0
                var lastSuccessName = ""
                var failures: [(name: String, error: String)] = []
                for (index, url) in urls.enumerated() {
                    if totalCount > 1 {
                        stagingProgressText = "正在准备文件 (\(index + 1)/\(totalCount)): \(url.lastPathComponent)"
                    } else {
                        stagingProgressText = "正在准备文件: \(url.lastPathComponent)"
                    }
                    let res = await bridge.sendFile(url: url)
                    if res.ok {
                        sentCount += 1
                        lastSuccessName = url.lastPathComponent
                    } else {
                        let errText = res.error.trimmingCharacters(in: .whitespacesAndNewlines)
                        failures.append((
                            name: url.lastPathComponent,
                            error: errText.isEmpty ? "未知错误" : errText
                        ))
                    }
                }
                if failures.isEmpty {
                    fileSendFeedbackIsError = false
                    fileSendFeedback = nil
                    if sentCount == 1 {
                        showToast("已开始发送: \(lastSuccessName)")
                    } else {
                        showToast("已开始发送 \(sentCount) 个文件")
                    }
                } else if sentCount == 0 {
                    let first = failures[0]
                    fileSendFeedbackIsError = true
                    if failures.count == 1 {
                        fileSendFeedback = "发送失败 (\(first.name)): \(first.error)"
                    } else {
                        fileSendFeedback = "\(failures.count) 个文件发送失败，首个错误 (\(first.name)): \(first.error)"
                    }
                } else {
                    let first = failures[0]
                    fileSendFeedbackIsError = true
                    fileSendFeedback = "已发送 \(sentCount) 个，\(failures.count) 个失败 (\(first.name)): \(first.error)"
                }
            }
        }
    }

    private func submitHandoffUrl() {
        guard bridge.connectionState == .connected else {
            handoffFeedbackIsError = true
            handoffFeedback = "请先连接到桌面主机"
            return
        }
        switch HandoffUrlValidator.validate(handoffUrlInput) {
        case .failure(let err):
            handoffFeedbackIsError = true
            handoffFeedback = HandoffUrlValidator.errorMessage(for: err)
        case .success(let sanitized):
            if bridge.sendHandoff(url: sanitized.url, title: sanitized.title) {
                handoffUrlInput = ""
                handoffFeedbackIsError = false
                handoffFeedback = nil
                showToast("已发送网页链接到桌面")
            } else {
                handoffFeedbackIsError = true
                handoffFeedback = "发送失败：桌面连接未就绪或链接被拒绝"
            }
        }
    }

    private func formattedByteSize(_ size: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: size), countStyle: .file)
    }

    private func openQuickLook(for file: ReceivedFile) {
        guard FileManager.default.fileExists(atPath: file.path) else {
            actionFeedback = "文件不存在或已被移除: \(file.name)"
            return
        }
        previewFileURL = IdentifiableFileURL(url: URL(fileURLWithPath: file.path))
    }

    private func openShareSheet(for file: ReceivedFile) {
        guard FileManager.default.fileExists(atPath: file.path) else {
            actionFeedback = "文件不存在或已被移除: \(file.name)"
            return
        }
        shareFileURL = IdentifiableFileURL(url: URL(fileURLWithPath: file.path))
    }

    private func platformIcon(_ platform: String) -> String {
        switch platform.lowercased() {
        case "macos": return "laptopcomputer"
        case "windows": return "pc"
        case "linux": return "server.rack"
        default: return "desktopcomputer"
        }
    }
}

// MARK: - ReplayKit RPSystemBroadcastPickerView Wrapper

private struct BroadcastPickerRepresentable: UIViewRepresentable {
    let preferredExtension: String

    func makeUIView(context: Context) -> RPSystemBroadcastPickerView {
        let picker = RPSystemBroadcastPickerView(frame: CGRect(x: 0, y: 0, width: 44, height: 44))
        picker.preferredExtension = preferredExtension
        picker.showsMicrophoneButton = false
        return picker
    }

    func updateUIView(_ uiView: RPSystemBroadcastPickerView, context: Context) {
        uiView.preferredExtension = preferredExtension
        uiView.showsMicrophoneButton = false
    }
}

// MARK: - 2-Step In-Place Pull-Mirror Consent Modal

private struct PullMirrorConsentSheet: View {
    private enum ConsentStep {
        case confirm
        case readyToBroadcast
    }

    @ObservedObject var bridge: TetherlyBridge
    let request: PullMirrorRequest

    @Environment(\.dismiss) private var dismiss
    @State private var step: ConsentStep = .confirm
    @State private var didResolveOutcome = false

    var body: some View {
        NavigationStack {
            VStack(spacing: 18) {
                Image(systemName: step == .confirm
                    ? "rectangle.inset.filled.and.person.filled"
                    : "record.circle.fill")
                    .font(.system(size: 46))
                    .foregroundStyle(step == .confirm ? Color.accentColor : Color.red)
                    .padding(.top, 8)

                Text(step == .confirm ? "桌面请求查看手机屏幕" : "点击下方录制按钮开始投屏")
                    .font(.title3.weight(.semibold))

                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("请求设备")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Spacer()
                        Text(request.clientDeviceId.isEmpty ? "已配对桌面端" : request.clientDeviceId)
                            .font(.caption.monospaced())
                    }
                    Divider()
                    HStack {
                        Text("反控权限")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Spacer()
                        Text(request.allowControl ? "受 iOS 沙盒限制仅只读投屏" : "只读画面共享")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(14)
                .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 12))

                if step == .readyToBroadcast {
                    VStack(spacing: 12) {
                        ZStack {
                            Circle()
                                .fill(Color.accentColor.opacity(0.14))
                                .frame(width: 86, height: 86)
                            BroadcastPickerRepresentable(
                                preferredExtension: TetherlyBridge.broadcastExtensionBundleID
                            )
                            .frame(width: 64, height: 64)
                        }

                        Text(broadcastGuideText)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)

                        if !bridge.mirrorLastError.isEmpty {
                            Text(bridge.mirrorLastError)
                                .font(.caption)
                                .foregroundStyle(.red)
                                .multilineTextAlignment(.center)
                        }
                    }
                    .padding(.vertical, 8)
                }

                Spacer()

                if step == .confirm {
                    VStack(spacing: 10) {
                        Button {
                            bridge.acceptPullMirrorRequest(id: request.id)
                            withAnimation(.easeInOut(duration: 0.2)) {
                                step = .readyToBroadcast
                            }
                        } label: {
                            Text("同意并准备广播")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.large)

                        Button(role: .destructive) {
                            didResolveOutcome = true
                            bridge.dismissPullMirrorRequest(id: request.id, reason: "rejected")
                            dismiss()
                        } label: {
                            Text("拒绝")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.large)
                    }
                } else {
                    Button(role: .destructive) {
                        didResolveOutcome = true
                        bridge.cancelAcceptedPullMirror(id: request.id)
                        dismiss()
                    } label: {
                        Text("取消投屏")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.large)
                }
            }
            .padding()
            .navigationTitle(step == .confirm ? "投屏授权确认" : "启动系统屏幕广播")
            .navigationBarTitleDisplayMode(.inline)
            .onChange(of: bridge.mirrorState) { nextState in
                if step == .readyToBroadcast && nextState == .streaming {
                    didResolveOutcome = true
                    dismiss()
                }
            }
            .onChange(of: bridge.connectionState) { nextConn in
                if nextConn != .connected {
                    didResolveOutcome = true
                    dismiss()
                }
            }
            .onDisappear {
                guard !didResolveOutcome else { return }
                if step == .confirm {
                    bridge.dismissPullMirrorRequest(id: request.id, reason: "rejected")
                } else if bridge.mirrorState != .streaming && bridge.mirrorState != .connecting {
                    bridge.cancelAcceptedPullMirror(id: request.id)
                }
            }
        }
    }

    private var broadcastGuideText: String {
        switch bridge.mirrorState {
        case .connecting:
            return "正在建立投屏通道，完成后窗口将自动关闭..."
        case .streaming:
            return "投屏已启动！"
        default:
            return "请点击上方系统广播按钮，并在弹出框中选择「开始直播」。连接建立后将自动开始推流。"
        }
    }
}

// MARK: - Pair URI & Manual Host Import Sheet

private struct PairImportSheet: View {
    @ObservedObject var bridge: TetherlyBridge
    @Environment(\.dismiss) private var dismiss

    @Binding var editingHostId: String?
    @Binding var uriDraft: String
    @Binding var hostName: String
    @Binding var addrsText: String
    @Binding var portText: String
    @Binding var relayServer: String
    @Binding var relayToken: String
    @Binding var deviceId: String
    @Binding var pinText: String
    @Binding var autoConnect: Bool
    @Binding var initialParseError: String?
    let onDone: (String?) -> Void

    @State private var parseMessage: String?
    @State private var parseIsError = false
    @State private var showQRScanner = false
    @State private var showRelayToken = false

    private var parsedRelayTransport: RelayTransportKind? {
        let clean = relayServer.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return nil }
        if case .success(let parsed) = RelayEndpointClassifier.parse(clean) {
            return parsed.transport
        }
        return nil
    }

    private var hasRelayToken: Bool {
        !relayToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || PairUriClassifier.containsRelayTokenParameter(uriDraft)
    }

    private var isPlaintextRelayWithToken: Bool {
        hasRelayToken && parsedRelayTransport == .plaintext
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if hasRelayToken {
                    relayTokenSecurityBanner
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color(.systemGroupedBackground))
                }

                Form {
                    Section {
                        TextField("tetherly://pair?addrs=...&port=45717&pin=...", text: $uriDraft, axis: .vertical)
                            .lineLimit(2...4)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()

                        HStack(spacing: 12) {
                            Button("从剪贴板粘贴") {
                                if let clip = UIPasteboard.general.string {
                                    uriDraft = clip
                                    parseDraftUri()
                                }
                            }
                            .buttonStyle(.borderless)

                            Button {
                                showQRScanner = true
                            } label: {
                                Label("扫码配对", systemImage: "qrcode.viewfinder")
                            }
                            .buttonStyle(.borderless)

                            Spacer()

                            Button("解析链接") {
                                parseDraftUri()
                            }
                            .buttonStyle(.borderless)
                            .disabled(uriDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }

                        if let activeMsg = initialParseError ?? parseMessage, !activeMsg.isEmpty {
                            Text(activeMsg)
                                .font(.caption)
                                .foregroundStyle((initialParseError != nil || parseIsError) ? .red : .secondary)
                        }
                    } header: {
                        Text("导入配对 URI")
                    }

                    Section {
                        TextField("主机名称（如 home-mac）", text: $hostName)
                        TextField("LAN / EasyTier IP（逗号/分号/空格分隔）", text: $addrsText)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        TextField("端口（默认 45717）", text: $portText)
                            .keyboardType(.numberPad)
                        Toggle("启动时自动连接", isOn: $autoConnect)
                    } header: {
                        Text("直连与内网地址")
                    }

                    Section {
                        TextField("relay.example.com:45721 或 relay+tls://...:45722", text: $relayServer)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()

                        HStack {
                            if let transport = parsedRelayTransport {
                                Label(
                                    transport == .tls ? "TLS 1.3 加密中继" : "明文 TCP 中继",
                                    systemImage: transport == .tls ? "lock.shield.fill" : "network"
                                )
                                .font(.caption)
                                .foregroundStyle(transport == .tls ? .green : .orange)
                            } else if !relayServer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                Text("Relay 地址格式无效（支持 host:port 或 relay+tls://host:45722）")
                                    .font(.caption)
                                    .foregroundStyle(.red)
                            }
                            Spacer()
                            if !relayServer.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix(RelayEndpointClassifier.tlsSchemePrefix) {
                                Button("使用 relay+tls://") {
                                    relayServer = RelayEndpointClassifier.upgradeToTLSEndpoint(relayServer)
                                }
                                .font(.caption)
                                .buttonStyle(.borderless)
                            }
                        }

                        HStack(spacing: 8) {
                            if showRelayToken {
                                TextField("Relay Token（可选）", text: $relayToken)
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                            } else {
                                SecureField("Relay Token（可选）", text: $relayToken)
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                            }
                            Button {
                                showRelayToken.toggle()
                            } label: {
                                Image(systemName: showRelayToken ? "eye.slash" : "eye")
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.borderless)
                            .accessibilityLabel(showRelayToken ? "隐藏 Relay Token" : "显示 Relay Token")
                        }
                        TextField("电脑设备 ID（纯 Relay 必填）", text: $deviceId)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    } header: {
                        Text("公网中继 Relay（可选）")
                    } footer: {
                        Text("支持明文 host:45721 与证书校验 TLS relay+tls://host:45722；无直连 IP 时必须填写电脑设备 ID。")
                    }

                    Section {
                        TextField("8 位数字配对 PIN（已信任主机可留空）", text: $pinText)
                            .keyboardType(.numberPad)
                    } header: {
                        Text("安全配对 PIN")
                    }

                    Section {
                        Button {
                            saveHost(connectAfterSave: false)
                        } label: {
                            Text("仅保存（暂不连接）")
                                .frame(maxWidth: .infinity)
                        }
                        .disabled(addrsText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                  && relayServer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .navigationTitle(editingHostId == nil ? "配对与连接" : "编辑主机")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存并连接") {
                        saveHost(connectAfterSave: true)
                    }
                    .disabled(addrsText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                              && relayServer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
            .sheet(isPresented: $showQRScanner) {
                QRScannerSheet { scannedUri in
                    uriDraft = scannedUri
                    parseDraftUri()
                }
            }
            .onChange(of: uriDraft) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: hostName) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: addrsText) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: portText) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: relayServer) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: relayToken) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: deviceId) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: pinText) { _ in clearInitialParseErrorOnEdit() }
            .onChange(of: autoConnect) { _ in clearInitialParseErrorOnEdit() }
        }
    }

    private var relayTokenSecurityBanner: some View {
        let escalated = isPlaintextRelayWithToken
        let tintColor: Color = escalated ? .red : .orange
        return HStack(alignment: .top, spacing: 10) {
            Image(systemName: escalated ? "exclamationmark.shield.fill" : "exclamationmark.triangle.fill")
                .font(.title3)
                .foregroundStyle(tintColor)
                .padding(.top, 1)

            VStack(alignment: .leading, spacing: 3) {
                Text(escalated
                    ? "高风险警告：明文 Relay 将暴露 relay_token"
                    : "安全提示：此配置包含共享 relay_token")
                    .font(.caption.weight(.bold))
                    .foregroundStyle(tintColor)
                Text(escalated
                    ? "当前使用明文 TCP 中继，relay_token 会在网络中明文传输且为服务端共享凭据。建议点击下方「使用 relay+tls://」升级为 TLS 加密中继，并仅通过受信任渠道分享。"
                    : "relay_token 为中继服务端共享凭据（非单设备/一次性凭据），请仅通过受信任渠道分享；若泄露请轮换服务端与客户端 token、撤销 PIN 并重新配对。")
                    .font(.caption2)
                    .foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tintColor.opacity(0.14), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(tintColor.opacity(0.45), lineWidth: 1)
        )
    }

    private func clearInitialParseErrorOnEdit() {
        if initialParseError != nil {
            initialParseError = nil
        }
        if parseIsError && parseMessage != nil {
            parseMessage = nil
            parseIsError = false
        }
    }

    private func parseDraftUri() {
        let trimmed = uriDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        initialParseError = nil

        guard let parsed = bridge.parsePairUri(trimmed) else {
            parseIsError = true
            if case .invalid(let msg) = PairUriClassifier.validateUri(trimmed) {
                parseMessage = msg
            } else {
                parseMessage = "解析 URI 失败"
            }
            return
        }
        if parsed.ok {
            hostName = parsed.name
            addrsText = parsed.addrs.joined(separator: ",")
            portText = String(parsed.port)
            relayServer = parsed.relayServer ?? ""
            relayToken = parsed.relayToken ?? ""
            deviceId = parsed.deviceId ?? ""
            pinText = parsed.pin
            parseIsError = false
            parseMessage = "解析成功，请确认后保存或连接"
        } else {
            parseIsError = true
            parseMessage = "链接无效: \(parsed.error)"
        }
    }

    private func saveHost(connectAfterSave: Bool) {
        initialParseError = nil
        parseMessage = nil
        parseIsError = false
        let addrs = PairUriClassifier.splitAddresses(addrsText)
        let cleanRelay = relayServer.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanToken = relayToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanDeviceId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)

        let rawPortStr = portText.trimmingCharacters(in: .whitespacesAndNewlines)
        let parsedPort = UInt16(rawPortStr.isEmpty ? "45717" : rawPortStr)
        guard let port = parsedPort, port > 0 else {
            parseIsError = true
            parseMessage = "端口必须在 1 到 65535 之间"
            return
        }

        switch RelayEndpointClassifier.validateHostConfiguration(
            addrs: addrs,
            relayServer: cleanRelay.isEmpty ? nil : cleanRelay,
            deviceId: cleanDeviceId.isEmpty ? nil : cleanDeviceId
        ) {
        case .valid:
            break
        case .missingAddressAndRelay:
            parseIsError = true
            parseMessage = "请输入至少一个直连 IP 或 Relay 服务器地址"
            return
        case .relayOnlyRequiresDeviceId:
            parseIsError = true
            parseMessage = "仅使用 Relay 连接时必须填写电脑设备 ID"
            return
        case .invalidRelay:
            parseIsError = true
            parseMessage = "Relay 地址格式无效，支持 host:port 或 relay+tls://host:45722"
            return
        }

        let cleanName = hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedId: String
        if let existingId = editingHostId, !existingId.isEmpty {
            resolvedId = existingId
        } else if let matchedId = HostMatchPolicy.pickExistingHostId(
            existing: bridge.hosts.map { $0.toMatchEntry() },
            deviceId: cleanDeviceId.isEmpty ? nil : cleanDeviceId,
            addrs: addrs,
            port: port
        ) {
            resolvedId = matchedId
        } else {
            resolvedId = UUID().uuidString
        }

        let existingLastAddr = bridge.hosts.first(where: { $0.id == resolvedId })?.lastAddr
        let preservedLastAddr = HostMatchPolicy.preservedLastAddr(
            existingLastAddr: existingLastAddr,
            newAddrs: addrs,
            newPort: port
        )

        let host = SavedHost(
            id: resolvedId,
            name: cleanName.isEmpty ? (addrs.first ?? cleanRelay) : cleanName,
            addrs: addrs,
            port: port,
            lastAddr: preservedLastAddr,
            deviceId: cleanDeviceId.isEmpty ? nil : cleanDeviceId,
            autoConnect: autoConnect,
            relayServer: cleanRelay.isEmpty ? nil : cleanRelay,
            relayToken: cleanToken.isEmpty ? nil : cleanToken
        )

        let saveErr = bridge.saveHost(host)
        if !saveErr.isEmpty {
            parseIsError = true
            parseMessage = saveErr
            return
        }

        if connectAfterSave {
            let attachErr = bridge.attachHost(host, pin: pinText)
            editingHostId = nil
            onDone(attachErr.isEmpty ? "已保存并连接 \(host.name)" : attachErr)
        } else {
            editingHostId = nil
            onDone("已保存主机 \(host.name)")
        }
        dismiss()
    }
}
