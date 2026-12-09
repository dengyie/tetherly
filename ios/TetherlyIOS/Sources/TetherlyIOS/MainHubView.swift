// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation
import ReplayKit
import SwiftUI
import UIKit

/// Primary iOS SwiftUI control hub for pairing, LAN/Relay connections, remote desktop launch,
/// clipboard sync, and ReplayKit reverse screen broadcasting.
public struct MainHubView: View {
    @ObservedObject public var bridge: TetherlyBridge
    @ObservedObject public var lanBrowser: LanBrowser
    @Binding public var incomingPairUri: String?

    @State private var showRemoteDesktop = false
    @State private var showPairSheet = false
    @State private var pairUriDraft = ""
    @State private var prefillHostName = ""
    @State private var prefillAddrs = ""
    @State private var prefillPort = "45717"
    @State private var prefillRelayServer = ""
    @State private var prefillRelayToken = ""
    @State private var prefillDeviceId = ""
    @State private var prefillPin = ""
    @State private var pinPromptHost: SavedHost?
    @State private var pinPromptInput = ""
    @State private var actionFeedback: String?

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
                statusSection
                remoteActionsSection
                screenBroadcastSection
                savedHostsSection
                lanDiscoverySection
            }
            .listStyle(.insetGrouped)
            .navigationTitle("Tetherly")
            .toolbar {
                ToolbarItem(placement: .navigationBarTrailing) {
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
                bridge.refreshStatus()
            }
            .fullScreenCover(isPresented: $showRemoteDesktop) {
                RemoteDesktopView(bridge: bridge)
            }
            .sheet(isPresented: $showPairSheet) {
                PairImportSheet(
                    bridge: bridge,
                    uriDraft: $pairUriDraft,
                    hostName: $prefillHostName,
                    addrsText: $prefillAddrs,
                    portText: $prefillPort,
                    relayServer: $prefillRelayServer,
                    relayToken: $prefillRelayToken,
                    deviceId: $prefillDeviceId,
                    pinText: $prefillPin
                ) { feedback in
                    actionFeedback = feedback
                }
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
            .onChange(of: incomingPairUri) { newValue in
                guard let uri = newValue, !uri.isEmpty else { return }
                resetPairDraft()
                pairUriDraft = uri
                if let parsed = bridge.parsePairUri(uri), parsed.ok {
                    prefillHostName = parsed.name
                    prefillAddrs = parsed.addrs.joined(separator: ",")
                    prefillPort = String(parsed.port)
                    prefillRelayServer = parsed.relayServer ?? ""
                    prefillRelayToken = parsed.relayToken ?? ""
                    prefillDeviceId = parsed.deviceId ?? ""
                    prefillPin = parsed.pin
                }
                showPairSheet = true
                incomingPairUri = nil
            }
        }
    }

    // MARK: - Status Section

    private var statusSection: some View {
        Section {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    statusPill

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
                        }
                    }
                }

                if !bridge.lastError.isEmpty {
                    Text(bridge.lastError)
                        .font(.caption)
                        .foregroundStyle(.red)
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
        let routeLabel = bridge.routeKind.isEmpty ? bridge.connectionState.label : bridge.routeKind
        return HStack(spacing: 6) {
            Circle()
                .fill(statusColor)
                .frame(width: 9, height: 9)
            Text(routeLabel)
                .font(.caption.weight(.bold))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(statusColor.opacity(0.15), in: Capsule())
        .foregroundStyle(statusColor)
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
                let err = bridge.startRemoteDesktop(preset: "auto")
                if err.isEmpty {
                    showRemoteDesktop = true
                } else {
                    actionFeedback = err
                }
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
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.bold))
                        .foregroundStyle(.secondary)
                }
                .padding(.vertical, 4)
            }
            .disabled(bridge.connectionState != .connected)

            Toggle("自动同步剪贴板", isOn: $bridge.clipboardSyncEnabled)

            Button {
                if let text = UIPasteboard.general.string, !text.isEmpty {
                    let ok = bridge.sendClipboardText(text)
                    actionFeedback = ok ? nil : "剪贴板发送失败：未连接到桌面"
                } else {
                    actionFeedback = "当前系统剪贴板为空"
                }
            } label: {
                Label("发送当前剪贴板到桌面", systemImage: "doc.on.clipboard")
            }
            .disabled(bridge.connectionState != .connected)

            if !bridge.receivedFiles.isEmpty {
                ForEach(bridge.receivedFiles) { file in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("已接收: \(file.name)")
                                .font(.caption.weight(.semibold))
                            Text("\(file.size) 字节")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("清除") {
                            bridge.dismissReceivedFile(id: file.id)
                        }
                        .font(.caption)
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

            if !bridge.pendingPullMirrorRequests.isEmpty {
                ForEach(bridge.pendingPullMirrorRequests) { req in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("桌面请求查看手机屏幕")
                                .font(.caption.weight(.semibold))
                            Text("请点击上方广播图标开始投屏")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("同意") {
                            bridge.acceptPullMirrorRequest(id: req.id)
                            actionFeedback = "已就绪，请点击左侧屏幕广播按钮开始投屏"
                        }
                        .font(.caption.weight(.semibold))
                        Button("拒绝", role: .destructive) {
                            bridge.dismissPullMirrorRequest(id: req.id)
                        }
                        .font(.caption)
                    }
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
                Text("暂无已保存主机，可点击右上角 + 导入 tetherly://pair 配对链接。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(bridge.hosts) { host in
                    Button {
                        let err = bridge.attachHost(host, pin: "")
                        if !err.isEmpty {
                            pinPromptHost = host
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
                                    if let relay = host.relayServer, !relay.isEmpty {
                                        Text("Relay")
                                            .font(.system(size: 10, weight: .bold))
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(Color.orange.opacity(0.16), in: Capsule())
                                            .foregroundStyle(.orange)
                                    }
                                }
                                Text("\(host.addrs.joined(separator: ", ")):\(host.port)")
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Spacer()
                            Image(systemName: "bolt.horizontal.circle")
                                .foregroundStyle(Color.accentColor)
                        }
                    }
                    .swipeActions(edge: .trailing) {
                        Button(role: .destructive) {
                            _ = bridge.deleteHost(id: host.id)
                        } label: {
                            Label("删除", systemImage: "trash")
                        }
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
        pairUriDraft = ""
        prefillHostName = ""
        prefillAddrs = ""
        prefillPort = "45717"
        prefillRelayServer = ""
        prefillRelayToken = ""
        prefillDeviceId = ""
        prefillPin = ""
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

// MARK: - Pair URI & Manual Host Import Sheet

private struct PairImportSheet: View {
    @ObservedObject var bridge: TetherlyBridge
    @Environment(\.dismiss) private var dismiss

    @Binding var uriDraft: String
    @Binding var hostName: String
    @Binding var addrsText: String
    @Binding var portText: String
    @Binding var relayServer: String
    @Binding var relayToken: String
    @Binding var deviceId: String
    @Binding var pinText: String
    let onDone: (String?) -> Void

    @State private var parseMessage: String?

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("tetherly://pair?addrs=...&port=45717&pin=...", text: $uriDraft, axis: .vertical)
                        .lineLimit(2...4)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()

                    HStack {
                        Button("从剪贴板粘贴") {
                            if let clip = UIPasteboard.general.string {
                                uriDraft = clip
                                parseDraftUri()
                            }
                        }
                        Spacer()
                        Button("解析链接") {
                            parseDraftUri()
                        }
                        .disabled(uriDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }

                    if let parseMessage {
                        Text(parseMessage)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                } header: {
                    Text("导入配对 URI")
                }

                Section {
                    TextField("主机名称（如 home-mac）", text: $hostName)
                    TextField("LAN / EasyTier IP（逗号分隔）", text: $addrsText)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("端口（默认 45717）", text: $portText)
                        .keyboardType(.numberPad)
                } header: {
                    Text("直连与内网地址")
                }

                Section {
                    TextField("Relay 服务器（可选，如 relay.example.com:45721）", text: $relayServer)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("Relay Token（可选）", text: $relayToken)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("电脑设备 ID（Relay 必填）", text: $deviceId)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } header: {
                    Text("公网中继 Relay（可选）")
                }

                Section {
                    TextField("8 位数字配对 PIN（已信任主机可留空）", text: $pinText)
                        .keyboardType(.numberPad)
                } header: {
                    Text("安全配对 PIN")
                }
            }
            .navigationTitle("配对与连接")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存并连接") {
                        saveAndConnect()
                    }
                    .disabled(addrsText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                              && relayServer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    private func parseDraftUri() {
        let trimmed = uriDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        guard let parsed = bridge.parsePairUri(trimmed) else {
            parseMessage = "解析 URI 失败"
            return
        }
        if parsed.ok {
            if !parsed.name.isEmpty { hostName = parsed.name }
            if !parsed.addrs.isEmpty { addrsText = parsed.addrs.joined(separator: ",") }
            portText = String(parsed.port)
            if let rs = parsed.relayServer, !rs.isEmpty { relayServer = rs }
            if let rt = parsed.relayToken, !rt.isEmpty { relayToken = rt }
            if let did = parsed.deviceId, !did.isEmpty { deviceId = did }
            if !parsed.pin.isEmpty { pinText = parsed.pin }
            parseMessage = "解析成功，请确认后点击「保存并连接」"
        } else {
            parseMessage = "链接无效: \(parsed.error)"
        }
    }

    private func saveAndConnect() {
        let addrs = addrsText
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let port = UInt16(portText.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 45717
        let cleanName = hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanRelay = relayServer.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanToken = relayToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanDeviceId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)

        let host = SavedHost(
            id: cleanName.isEmpty ? (addrs.first ?? UUID().uuidString) : cleanName,
            name: cleanName.isEmpty ? (addrs.first ?? "Desktop") : cleanName,
            addrs: addrs,
            port: port == 0 ? 45717 : port,
            deviceId: cleanDeviceId.isEmpty ? nil : cleanDeviceId,
            autoConnect: true,
            relayServer: cleanRelay.isEmpty ? nil : cleanRelay,
            relayToken: cleanToken.isEmpty ? nil : cleanToken
        )

        let saveErr = bridge.saveHost(host)
        let attachErr = bridge.attachHost(host, pin: pinText)
        let combined = [saveErr, attachErr].filter { !$0.isEmpty }.joined(separator: "；")
        onDone(combined.isEmpty ? nil : combined)
        dismiss()
    }
}
