// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import CTetherlyMobile
import Darwin
import Foundation
import Network
import os.log
@_exported import TetherlyIOSCore
import UIKit

private let tetherlyStorageLogger = Logger(subsystem: "app.tetherly.ios", category: "Storage")

public enum TetherlyConnectionState: Int32, Sendable {
    case idle = 0
    case connecting = 1
    case connected = 2
    case error = 3

    public var label: String {
        switch self {
        case .idle: return "未连接"
        case .connecting: return "连接中"
        case .connected: return "已连接"
        case .error: return "错误"
        }
    }
}

public enum TetherlyRDState: Int32, Sendable {
    case idle = 0
    case connecting = 1
    case streaming = 2
    case controlling = 3
    case error = 4
}

public enum TetherlyMirrorState: Int32, Sendable {
    case idle = 0
    case connecting = 1
    case streaming = 2
    case error = 3
}

public struct SavedHost: Codable, Identifiable, Hashable, Sendable {
    public var id: String
    public var name: String
    public var addrs: [String]
    public var port: UInt16
    public var lastAddr: String?
    public var deviceId: String?
    public var autoConnect: Bool
    public var relayServer: String?
    public var relayToken: String?

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case addrs
        case port
        case lastAddr = "last_addr"
        case deviceId = "device_id"
        case autoConnect = "auto_connect"
        case relayServer = "relay_server"
        case relayToken = "relay_token"
    }

    public init(
        id: String = UUID().uuidString,
        name: String,
        addrs: [String],
        port: UInt16 = 45717,
        lastAddr: String? = nil,
        deviceId: String? = nil,
        autoConnect: Bool = false,
        relayServer: String? = nil,
        relayToken: String? = nil
    ) {
        self.id = id
        self.name = name
        self.addrs = addrs
        self.port = port
        self.lastAddr = lastAddr
        self.deviceId = deviceId
        self.autoConnect = autoConnect
        self.relayServer = relayServer
        self.relayToken = relayToken
    }

    public func toMatchEntry() -> HostMatchEntry {
        HostMatchEntry(
            id: id,
            name: name,
            addrs: addrs,
            port: port,
            lastAddr: lastAddr,
            deviceId: deviceId,
            autoConnect: autoConnect,
            relayServer: relayServer
        )
    }
}

public struct PairUri: Codable, Sendable {
    public let ok: Bool
    public let addrs: [String]
    public let port: UInt16
    public let pin: String
    public let name: String
    public let relayServer: String?
    public let relayToken: String?
    public let deviceId: String?
    public let error: String

    enum CodingKeys: String, CodingKey {
        case ok
        case addrs
        case port
        case pin
        case name
        case relayServer = "relay_server"
        case relayToken = "relay_token"
        case deviceId = "device_id"
        case error
    }
}

public struct ReceivedFile: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let name: String
    public let path: String
    public let size: UInt64
    public let isApk: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case path
        case size
        case isApk = "is_apk"
    }
}

public struct RemoteDisplay: Codable, Identifiable, Hashable, Sendable {
    public let id: UInt8
    public let name: String
    public let width: UInt32
    public let height: UInt32
    public let scalePct: UInt32
    public let isPrimary: Bool
    public let isVirtual: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case width
        case height
        case scalePct = "scale_pct"
        case isPrimary = "is_primary"
        case isVirtual = "is_virtual"
    }
}

public struct DisplaysSnapshot: Codable, Equatable, Sendable {
    public let activeDisplayId: UInt8
    public let displays: [RemoteDisplay]

    enum CodingKeys: String, CodingKey {
        case activeDisplayId = "active_display_id"
        case displays
    }
}

public struct PullMirrorRequest: Codable, Identifiable, Equatable, Sendable {
    public let sessionId: String
    public let clientDeviceId: String
    public let allowControl: Bool
    public let timestampMs: UInt64

    public var id: String { sessionId }

    enum CodingKeys: String, CodingKey {
        case sessionId = "session_id"
        case clientDeviceId = "client_device_id"
        case allowControl = "allow_control"
        case timestampMs = "timestamp_ms"
    }

    func toCandidate() -> PullMirrorCandidate {
        PullMirrorCandidate(
            sessionId: sessionId,
            clientDeviceId: clientDeviceId,
            allowControl: allowControl,
            timestampMs: timestampMs
        )
    }

    init(candidate: PullMirrorCandidate) {
        self.sessionId = candidate.sessionId
        self.clientDeviceId = candidate.clientDeviceId
        self.allowControl = candidate.allowControl
        self.timestampMs = candidate.timestampMs
    }
}

public struct EncoderDirective: Codable, Equatable, Sendable {
    public let requestIdr: Bool
    public let bitrateKbps: UInt32?
    public let fps: UInt8?
    public let scalePct: UInt8?
    public let stop: Bool

    enum CodingKeys: String, CodingKey {
        case requestIdr = "request_idr"
        case bitrateKbps = "bitrate_kbps"
        case fps
        case scalePct = "scale_pct"
        case stop
    }
}

private enum MirrorServerEvent: Sendable {
    case connected
    case streamingStarted
    case error(String)
    case disconnected
}

/// Thread-safe bridge between SwiftUI / VideoToolbox / ReplayKit and the Rust C-ABI (`tetherly_mobile.h`).
@MainActor
public final class TetherlyBridge: ObservableObject {
    public static var appGroupID: String {
        if let raw = Bundle.main.object(forInfoDictionaryKey: "TetherlyAppGroupID") as? String {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                return trimmed
            }
        }
        return "group.app.tetherly.shared"
    }

    public static var broadcastExtensionBundleID: String {
        if let raw = Bundle.main.object(forInfoDictionaryKey: "TetherlyBroadcastExtensionBundleID") as? String {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                return trimmed
            }
        }
        return "app.tetherly.ios.BroadcastUpload"
    }

    public static let mirrorSocketFileName = "mirror.sock"

    @Published public private(set) var initialized = false
    @Published public private(set) var initError: String?
    @Published public private(set) var localDeviceId: String = ""
    @Published public private(set) var connectionState: TetherlyConnectionState = .idle
    @Published public private(set) var connectedPeer: String = ""
    @Published public private(set) var lastError: String = ""
    @Published public private(set) var activeAddr: String = ""
    @Published public private(set) var routeKind: String = ""
    @Published public private(set) var peerPlatform: String = ""
    @Published public private(set) var rttMs: Int = -1
    @Published public private(set) var hosts: [SavedHost] = []
    @Published public private(set) var activeAttachedHostId: String?

    @Published public private(set) var rdState: TetherlyRDState = .idle
    @Published public private(set) var rdLastError: String = ""
    @Published public private(set) var rdScreenWidth: UInt32 = 0
    @Published public private(set) var rdScreenHeight: UInt32 = 0
    @Published public private(set) var displaysSnapshot: DisplaysSnapshot?

    @Published public private(set) var mirrorState: TetherlyMirrorState = .idle
    @Published public private(set) var mirrorLastError: String = ""
    @Published public private(set) var mirrorFrameCount: UInt64 = 0
    @Published public private(set) var mirrorAudioFrameCount: UInt64 = 0
    @Published public private(set) var pendingPullMirrorRequests: [PullMirrorRequest] = []
    @Published public private(set) var activePullMirrorRequest: PullMirrorRequest?
    @Published public private(set) var acceptedPullMirrorSessionId: String?
    @Published public private(set) var receivedFiles: [ReceivedFile] = []
    @Published public private(set) var latestReceivedFileNotice: ReceivedFile?
    @Published public private(set) var fileTransfers: [FileTransferStatus] = []
    @Published public private(set) var recentHandoffs: [ReceivedHandoff] = []
    @Published public private(set) var activeHandoffBanner: ReceivedHandoff?
    @Published public private(set) var remoteMediaState: RemoteMediaState?
    @Published public private(set) var activeLocateAlert: ActiveLocateAlertState?

    public var isLocating: Bool {
        activeLocateAlert != nil
    }

    @Published public var clipboardSyncEnabled = true
    @Published public var rdAudioEnabled: Bool {
        didSet {
            guard rdAudioEnabled != oldValue else { return }
            RemoteDesktopSettingsStore.saveAudioEnabled(rdAudioEnabled)
            tetherly_rd_set_audio_enabled(rdAudioEnabled)
        }
    }

    private static let sensitiveStateFiles = ["identity.bin", "trusted.json", "hosts.json"]
    private static let outboundStagingDirName = "tetherly_outbound"
    private static let outboundStagingMaxAgeSeconds: TimeInterval = 24 * 60 * 60

    private var clipboardGate = ClipboardSyncGate()
    private var handoffPolicy = HandoffInboxPolicy()
    private var locatePolicy = LocateAlertPolicy()
    private var isAppActive = true
    private var lastDisplaysJson: String = ""
    private var lastMediaStateJson: String = ""
    private var socketServerError: String = ""
    private var rustMirrorError: String = ""
    private var didAttemptColdStartAutoConnect = false
    private var dataDirectoryURL: URL?
    private var inboxDirectoryURL: URL?
    private var outboundStagedFiles: [String: URL] = [:]
    private let locateController = LocateAlertController()
    private let cleanup = BridgeCleanup()

    private final class BridgeCleanup: @unchecked Sendable {
        private let lock = NSLock()
        private var pollTimer: Timer?
        private var mirrorServer: MirrorSocketServer?
        private var pasteboardObserver: NSObjectProtocol?
        private let pathMonitorQueue = DispatchQueue(label: "app.tetherly.ios.network-path", qos: .utility)
        private var pathMonitor: NWPathMonitor?
        private var pathMonitorToken: UInt64 = 0
        private var pathTransitionPolicy = NetworkPathTransitionPolicy()
        private var pullPolicy = PullMirrorConsentPolicy()
        private var isConnectedSnapshot = false
        private var currentOriginKey: String?

        func setPollTimer(_ timer: Timer?) {
            lock.lock()
            let old = pollTimer
            pollTimer = timer
            lock.unlock()
            if let old {
                if Thread.isMainThread {
                    old.invalidate()
                } else {
                    DispatchQueue.main.async { old.invalidate() }
                }
            }
        }

        func getMirrorServer() -> MirrorSocketServer? {
            lock.lock()
            defer { lock.unlock() }
            return mirrorServer
        }

        func setMirrorServer(_ server: MirrorSocketServer?) {
            lock.lock()
            let old = mirrorServer
            mirrorServer = server
            lock.unlock()
            old?.stop()
        }

        func setPasteboardObserver(_ obs: NSObjectProtocol?) {
            lock.lock()
            let old = pasteboardObserver
            pasteboardObserver = obs
            lock.unlock()
            if let old {
                NotificationCenter.default.removeObserver(old)
            }
        }

        func startPathMonitor() {
            let monitor = NWPathMonitor()
            lock.lock()
            let oldMonitor = pathMonitor
            pathMonitorToken &+= 1
            let token = pathMonitorToken
            pathMonitor = monitor
            pathTransitionPolicy.reset()
            lock.unlock()

            oldMonitor?.cancel()

            monitor.pathUpdateHandler = { [weak self] path in
                guard let self else { return }
                let summary = path.availableInterfaces
                    .map { "\(Self.interfaceTypeLabel($0.type)):\($0.name)" }
                    .joined(separator: ",")
                let signature = NetworkPathSignature(
                    isSatisfied: path.status == .satisfied,
                    interfaceSummary: summary,
                    isExpensive: path.isExpensive,
                    isConstrained: path.isConstrained
                )
                if self.shouldNotifyNetworkChange(signature, token: token) {
                    tetherly_on_network_changed()
                }
            }
            monitor.start(queue: pathMonitorQueue)
        }

        func stopPathMonitor() {
            lock.lock()
            let oldMonitor = pathMonitor
            pathMonitor = nil
            pathMonitorToken &+= 1
            pathTransitionPolicy.reset()
            lock.unlock()
            oldMonitor?.cancel()
        }

        private func shouldNotifyNetworkChange(_ signature: NetworkPathSignature, token: UInt64) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            guard pathMonitor != nil, pathMonitorToken == token else {
                return false
            }
            return pathTransitionPolicy.recordTransition(signature)
        }

        private static func interfaceTypeLabel(_ type: NWInterface.InterfaceType) -> String {
            switch type {
            case .wifi: return "wifi"
            case .cellular: return "cellular"
            case .wiredEthernet: return "ethernet"
            case .loopback: return "loopback"
            case .other: return "other"
            @unknown default: return "unknown"
            }
        }

        func updateConnectionSnapshot(isConnected: Bool, originKey: String?) -> (
            invalidations: [PullMirrorRejection],
            presented: PullMirrorRequest?,
            acceptedSid: String?
        ) {
            lock.lock()
            isConnectedSnapshot = isConnected
            currentOriginKey = originKey
            let invalidations = pullPolicy.invalidateOnConnectionChange(
                isConnected: isConnected,
                activeOriginKey: originKey
            )
            let presented = pullPolicy.presentedRequest.map(PullMirrorRequest.init(candidate:))
            let acceptedSid = pullPolicy.acceptedPendingSessionId
            lock.unlock()
            return (invalidations, presented, acceptedSid)
        }

        func evaluatePullMirrorBatch(
            _ requests: [PullMirrorRequest],
            isConnected: Bool,
            isMirrorBusy: Bool,
            originKey: String?
        ) -> (
            rejections: [PullMirrorRejection],
            presented: PullMirrorRequest?,
            acceptedSid: String?
        ) {
            lock.lock()
            isConnectedSnapshot = isConnected
            currentOriginKey = originKey
            let decision = pullPolicy.evaluateIncomingBatch(
                requests.map { $0.toCandidate() },
                isConnected: isConnected,
                isMirrorBusy: isMirrorBusy,
                activeOriginKey: originKey
            )
            let presented = pullPolicy.presentedRequest.map(PullMirrorRequest.init(candidate:))
            let acceptedSid = pullPolicy.acceptedPendingSessionId
            lock.unlock()
            return (decision.rejections, presented, acceptedSid)
        }

        func acceptPullMirror(id: String) -> (presented: PullMirrorRequest?, acceptedSid: String?) {
            lock.lock()
            _ = pullPolicy.acceptPresented(id: id)
            let presented = pullPolicy.presentedRequest.map(PullMirrorRequest.init(candidate:))
            let acceptedSid = pullPolicy.acceptedPendingSessionId
            lock.unlock()
            return (presented, acceptedSid)
        }

        func rejectOrCancelPullMirror(id: String, reason: String) -> (
            rejection: PullMirrorRejection?,
            presented: PullMirrorRequest?,
            acceptedSid: String?
        ) {
            lock.lock()
            let rejection = pullPolicy.rejectOrCancel(sessionId: id, reason: reason)
            let presented = pullPolicy.presentedRequest.map(PullMirrorRequest.init(candidate:))
            let acceptedSid = pullPolicy.acceptedPendingSessionId
            lock.unlock()
            return (rejection, presented, acceptedSid)
        }

        func takePendingPullSessionId() -> String? {
            lock.lock()
            let sid = pullPolicy.takeAcceptedSessionForBroadcast(
                isConnected: isConnectedSnapshot,
                currentOriginKey: currentOriginKey
            )
            lock.unlock()
            return sid
        }

        func clearAcceptedPullIfBroadcastStarted() -> (presented: PullMirrorRequest?, acceptedSid: String?) {
            lock.lock()
            if let presented = pullPolicy.presentedRequest {
                _ = pullPolicy.rejectOrCancel(sessionId: presented.sessionId, reason: "busy")
            }
            let presented = pullPolicy.presentedRequest.map(PullMirrorRequest.init(candidate:))
            let acceptedSid = pullPolicy.acceptedPendingSessionId
            lock.unlock()
            return (presented, acceptedSid)
        }

        func teardown() {
            lock.lock()
            let timer = pollTimer
            pollTimer = nil
            let server = mirrorServer
            mirrorServer = nil
            let obs = pasteboardObserver
            pasteboardObserver = nil
            let monitor = pathMonitor
            pathMonitor = nil
            pathMonitorToken &+= 1
            pathTransitionPolicy.reset()
            isConnectedSnapshot = false
            currentOriginKey = nil
            _ = pullPolicy.invalidateOnConnectionChange(isConnected: false, activeOriginKey: nil)
            lock.unlock()

            if let timer {
                if Thread.isMainThread {
                    timer.invalidate()
                } else {
                    DispatchQueue.main.async { timer.invalidate() }
                }
            }
            server?.stop()
            if let obs {
                NotificationCenter.default.removeObserver(obs)
            }
            monitor?.cancel()
        }
    }

    public init() {
        self.rdAudioEnabled = RemoteDesktopSettingsStore.loadAudioEnabled()
    }

    deinit {
        locateController.teardown()
        cleanup.teardown()
    }

    // MARK: - Lifecycle & Persistence

    public func initialize() {
        guard !initialized else { return }

        let fm = FileManager.default
        let appSupportURL = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fm.temporaryDirectory
        let dataDir = appSupportURL.appendingPathComponent("tetherly", isDirectory: true)
        let inboxDir = dataDir.appendingPathComponent("inbox", isDirectory: true)
        let dirAttrs: [FileAttributeKey: Any] = [
            .protectionKey: FileProtectionType.completeUntilFirstUserAuthentication,
            .posixPermissions: NSNumber(value: Int16(0o700))
        ]
        do {
            try fm.createDirectory(at: dataDir, withIntermediateDirectories: true, attributes: dirAttrs)
        } catch {
            tetherlyStorageLogger.error("Failed to create data directory: \(error.localizedDescription, privacy: .public)")
        }
        do {
            try fm.createDirectory(at: inboxDir, withIntermediateDirectories: true, attributes: dirAttrs)
        } catch {
            tetherlyStorageLogger.error("Failed to create inbox directory: \(error.localizedDescription, privacy: .public)")
        }
        Self.applyStorageProtection(to: dataDir, isDirectory: true)
        Self.applyStorageProtection(to: inboxDir, isDirectory: true)
        Self.migrateLegacyDataIfNeeded(to: dataDir, inboxDir: inboxDir)
        Self.purgeAllOutboundTempFiles()

        let identityPath = dataDir.appendingPathComponent("identity.bin", isDirectory: false)
        let hadPersistedIdentity = fm.fileExists(atPath: identityPath.path)

        let deviceName = UIDevice.current.name.isEmpty ? "iPhone" : UIDevice.current.name
        let err = dataDir.path.withCString { dirPtr in
            deviceName.withCString { namePtr in
                "ios".withCString { platPtr in
                    Self.consumeCString(tetherly_init(dirPtr, namePtr, platPtr))
                }
            }
        }

        if err.isEmpty {
            dataDirectoryURL = dataDir
            inboxDirectoryURL = inboxDir
            Self.protectSensitiveStateFiles(in: dataDir)
            initialized = true
            initError = nil
            tetherly_rd_set_audio_enabled(rdAudioEnabled)
            localDeviceId = Self.consumeCString(tetherly_local_device_id())
            reloadHosts()
            reloadInboxFiles()
            clipboardGate.primeBaseline(changeCount: UIPasteboard.general.changeCount)
            startClipboardObserver()
            if isAppActive {
                startPolling(interval: 0.25, tolerance: 0.05)
            }
            startMirrorSocketServer()
            attemptColdStartAutoConnectIfNeeded(identityPersisted: hadPersistedIdentity || !hosts.isEmpty)
        } else {
            initError = err
        }
    }

    private func attemptColdStartAutoConnectIfNeeded(identityPersisted: Bool) {
        guard !didAttemptColdStartAutoConnect else { return }
        didAttemptColdStartAutoConnect = true
        guard connectionState == .idle else { return }
        let entries = hosts.map { $0.toMatchEntry() }
        guard let targetEntry = AutoConnectPolicy.selectAutoConnectHost(
            hosts: entries,
            identityPersisted: identityPersisted
        ), let host = hosts.first(where: { $0.id == targetEntry.id }) else {
            return
        }
        _ = attachHost(host, pin: "")
    }

    private nonisolated static func applyStorageProtection(to url: URL, isDirectory: Bool) {
        var targetURL = url
        let attrs: [FileAttributeKey: Any] = [
            .protectionKey: FileProtectionType.completeUntilFirstUserAuthentication,
            .posixPermissions: NSNumber(value: Int16(isDirectory ? 0o700 : 0o600))
        ]
        do {
            try FileManager.default.setAttributes(attrs, ofItemAtPath: targetURL.path)
        } catch {
            tetherlyStorageLogger.error(
                "Failed to apply file protection attributes to \(targetURL.lastPathComponent, privacy: .public): \(error.localizedDescription, privacy: .public)"
            )
        }

        var resourceValues = URLResourceValues()
        resourceValues.isExcludedFromBackup = true
        do {
            try targetURL.setResourceValues(resourceValues)
        } catch {
            tetherlyStorageLogger.error(
                "Failed to exclude \(targetURL.lastPathComponent, privacy: .public) from backup: \(error.localizedDescription, privacy: .public)"
            )
        }
    }

    private nonisolated static func protectSensitiveStateFiles(in dataDir: URL) {
        let fm = FileManager.default
        applyStorageProtection(to: dataDir, isDirectory: true)
        for name in sensitiveStateFiles {
            let fileURL = dataDir.appendingPathComponent(name, isDirectory: false)
            if fm.fileExists(atPath: fileURL.path) {
                applyStorageProtection(to: fileURL, isDirectory: false)
            }
        }
    }

    private nonisolated static func migrateLegacyDataIfNeeded(to dataDir: URL, inboxDir: URL) {
        let fm = FileManager.default
        guard let docsURL = fm.urls(for: .documentDirectory, in: .userDomainMask).first else {
            return
        }
        let legacyDataDir = docsURL.appendingPathComponent("tetherly", isDirectory: true)
        guard fm.fileExists(atPath: legacyDataDir.path) else {
            return
        }

        for name in sensitiveStateFiles {
            let src = legacyDataDir.appendingPathComponent(name, isDirectory: false)
            let dst = dataDir.appendingPathComponent(name, isDirectory: false)
            guard fm.fileExists(atPath: src.path) else { continue }

            if !fm.fileExists(atPath: dst.path) {
                do {
                    try fm.moveItem(at: src, to: dst)
                } catch {
                    try? fm.copyItem(at: src, to: dst)
                }
            }
            if fm.fileExists(atPath: dst.path) {
                applyStorageProtection(to: dst, isDirectory: false)
                if fm.fileExists(atPath: src.path) {
                    try? fm.removeItem(at: src)
                }
            }
        }

        if let legacyEntries = try? fm.contentsOfDirectory(
            at: legacyDataDir,
            includingPropertiesForKeys: nil,
            options: []
        ) {
            for entry in legacyEntries {
                let name = entry.lastPathComponent
                if sensitiveStateFiles.contains(where: { name.hasPrefix("\($0).tmp.") }) {
                    try? fm.removeItem(at: entry)
                }
            }
        }

        let legacyInboxDir = legacyDataDir.appendingPathComponent("inbox", isDirectory: true)
        if fm.fileExists(atPath: legacyInboxDir.path),
           let legacyFiles = try? fm.contentsOfDirectory(
               at: legacyInboxDir,
               includingPropertiesForKeys: [.isRegularFileKey],
               options: []
           ) {
            for srcFile in legacyFiles {
                let fileName = srcFile.lastPathComponent
                if fileName.hasSuffix(".part") {
                    try? fm.removeItem(at: srcFile)
                    continue
                }
                let values = try? srcFile.resourceValues(forKeys: [.isRegularFileKey])
                guard values?.isRegularFile == true else { continue }
                let dstFile = inboxDir.appendingPathComponent(fileName, isDirectory: false)
                if !fm.fileExists(atPath: dstFile.path) {
                    try? fm.moveItem(at: srcFile, to: dstFile)
                    if fm.fileExists(atPath: dstFile.path) {
                        applyStorageProtection(to: dstFile, isDirectory: false)
                    }
                }
            }
            if let remainingInbox = try? fm.contentsOfDirectory(atPath: legacyInboxDir.path),
               remainingInbox.isEmpty {
                try? fm.removeItem(at: legacyInboxDir)
            }
        }

        if let remainingRoot = try? fm.contentsOfDirectory(atPath: legacyDataDir.path),
           remainingRoot.isEmpty {
            try? fm.removeItem(at: legacyDataDir)
        }
    }

    public func reloadHosts() {
        let json = Self.consumeCString(tetherly_list_hosts())
        guard let data = json.data(using: .utf8), !json.isEmpty else {
            if !hosts.isEmpty { hosts = [] }
            return
        }
        do {
            let decoded = try JSONDecoder().decode([SavedHost].self, from: data)
            if hosts != decoded {
                hosts = decoded
            }
        } catch {
            let nextErr = "解析主机列表失败: \(error.localizedDescription)"
            if lastError != nextErr {
                lastError = nextErr
            }
        }
    }

    public func parsePairUri(_ uri: String) -> PairUri? {
        let json = uri.withCString { ptr in
            Self.consumeCString(tetherly_parse_pair_uri(ptr))
        }
        guard let data = json.data(using: .utf8), !json.isEmpty else { return nil }
        return try? JSONDecoder().decode(PairUri.self, from: data)
    }

    public func isActiveHost(_ host: SavedHost) -> Bool {
        guard connectionState == .connected else { return false }
        return HostMatchPolicy.hostMatchesActive(
            host: host.toMatchEntry(),
            activeAddr: activeAddr,
            activeHostId: activeAttachedHostId,
            allHosts: hosts.map { $0.toMatchEntry() }
        )
    }

    @discardableResult
    public func saveHost(_ host: SavedHost) -> String {
        guard let data = try? JSONEncoder().encode(host),
              let json = String(data: data, encoding: .utf8) else {
            return "编码主机配置失败"
        }
        let err = json.withCString { ptr in
            Self.consumeCString(tetherly_save_host(ptr))
        }
        if err.isEmpty {
            if let dataDir = dataDirectoryURL {
                Self.protectSensitiveStateFiles(in: dataDir)
            }
            reloadHosts()
        }
        return err
    }

    @discardableResult
    public func deleteHost(id: String) -> String {
        let targetHost = hosts.first(where: { $0.id == id })
        let shouldDetach = (activeAttachedHostId == id)
            || (targetHost.map { isActiveHost($0) } ?? false)
        if shouldDetach {
            detach()
        }

        let err = id.withCString { ptr in
            Self.consumeCString(tetherly_delete_host(ptr))
        }
        if err.isEmpty {
            if activeAttachedHostId == id {
                activeAttachedHostId = nil
            }
            if let dataDir = dataDirectoryURL {
                Self.protectSensitiveStateFiles(in: dataDir)
            }
            reloadHosts()
        }
        return err
    }

    // MARK: - Session Attach / Detach

    @discardableResult
    public func attachHost(_ host: SavedHost, pin: String = "") -> String {
        guard let data = try? JSONEncoder().encode(host),
              let json = String(data: data, encoding: .utf8) else {
            return "编码主机配置失败"
        }
        let cleanPin = pin.trimmingCharacters(in: .whitespacesAndNewlines)

        let inv = cleanup.updateConnectionSnapshot(isConnected: false, originKey: nil)
        if connectionState == .connected {
            for rej in inv.invalidations {
                sendPullMirrorReject(sessionId: rej.sessionId, reason: rej.reason)
            }
        }
        syncPullMirrorPublishedState(presented: inv.presented, acceptedSid: inv.acceptedSid)

        activeAttachedHostId = host.id
        let err = json.withCString { hostPtr in
            cleanPin.withCString { pinPtr in
                Self.consumeCString(tetherly_attach_host(hostPtr, pinPtr))
            }
        }
        if err.isEmpty {
            cleanupAllOutboundStagedFiles()
            clearDesktopParityState()
            if rttMs != -1 { rttMs = -1 }
            if !fileTransfers.isEmpty { fileTransfers = [] }
            if let dataDir = dataDirectoryURL {
                Self.protectSensitiveStateFiles(in: dataDir)
            }
            cleanup.startPathMonitor()
        }
        refreshStatus()
        return err
    }

    public func detach() {
        activeAttachedHostId = nil
        cleanup.stopPathMonitor()
        clearDesktopParityState()
        if rttMs != -1 { rttMs = -1 }
        if !fileTransfers.isEmpty { fileTransfers = [] }
        let inv = cleanup.updateConnectionSnapshot(isConnected: false, originKey: nil)
        syncPullMirrorPublishedState(presented: inv.presented, acceptedSid: inv.acceptedSid)
        tetherly_detach()
        cleanupAllOutboundStagedFiles()
        refreshStatus()
    }

    // MARK: - Clipboard & PullMirror

    @discardableResult
    public func sendClipboardText(_ text: String) -> Bool {
        guard !text.isEmpty else { return false }
        let ok = text.withCString { ptr in
            tetherly_send_clip(ptr)
        }
        if ok {
            clipboardGate.recordAppWrite(text: text, newChangeCount: UIPasteboard.general.changeCount)
        }
        return ok
    }

    /// Copies sensitive local metadata (such as `localDeviceId`) to `UIPasteboard` without echoing it back to the desktop.
    public func copyToPasteboardWithoutSync(_ text: String) {
        guard !text.isEmpty else { return }
        UIPasteboard.general.string = text
        clipboardGate.recordSuppressedCopy(text: text, newChangeCount: UIPasteboard.general.changeCount)
    }

    public func acceptPullMirrorRequest(id: String) {
        let res = cleanup.acceptPullMirror(id: id)
        syncPullMirrorPublishedState(presented: res.presented, acceptedSid: res.acceptedSid)
    }

    public func dismissPullMirrorRequest(id: String, reason: String = "rejected") {
        let res = cleanup.rejectOrCancelPullMirror(id: id, reason: reason)
        syncPullMirrorPublishedState(presented: res.presented, acceptedSid: res.acceptedSid)
        if let rejection = res.rejection, connectionState == .connected {
            sendPullMirrorReject(sessionId: rejection.sessionId, reason: rejection.reason)
        }
    }

    public func cancelAcceptedPullMirror(id: String) {
        dismissPullMirrorRequest(id: id, reason: "cancelled")
    }

    private func sendPullMirrorReject(sessionId: String, reason: String) {
        _ = sessionId.withCString { sidPtr in
            reason.withCString { reasonPtr in
                tetherly_reject_pull_mirror(sidPtr, reasonPtr)
            }
        }
    }

    private func syncPullMirrorPublishedState(presented: PullMirrorRequest?, acceptedSid: String?) {
        if activePullMirrorRequest != presented {
            activePullMirrorRequest = presented
        }
        let nextList = presented.map { [$0] } ?? []
        if pendingPullMirrorRequests != nextList {
            pendingPullMirrorRequests = nextList
        }
        if acceptedPullMirrorSessionId != acceptedSid {
            acceptedPullMirrorSessionId = acceptedSid
        }
    }

    private enum OutboundStageResult: Sendable {
        case staged(URL)
        case failed(String)
    }

    @discardableResult
    public func sendFile(url: URL, displayName: String? = nil) async -> SendFileResult {
        let liveConnState = TetherlyConnectionState(rawValue: tetherly_state()) ?? connectionState
        guard liveConnState == .connected else {
            return SendFileResult(ok: false, transferId: "", error: "未连接到桌面主机")
        }

        let rawName = (displayName?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? displayName!
            : url.lastPathComponent
        let cleanDisplayName = OutboundFileNameSanitizer.sanitizeDisplayName(rawName)
        let stagingFileName = OutboundFileNameSanitizer.makeStagingFileName(
            uuidPrefix: UUID().uuidString,
            displayName: cleanDisplayName
        )
        let protectedURLs = Set(outboundStagedFiles.values.map { $0.standardizedFileURL })

        let stageResult = await Task.detached(priority: .userInitiated) {
            Self.stageOutboundFileOffMainActor(
                sourceURL: url,
                stagingFileName: stagingFileName,
                protectedStagingURLs: protectedURLs
            )
        }.value

        let stagingURL: URL
        switch stageResult {
        case .failed(let message):
            return SendFileResult(ok: false, transferId: "", error: message)
        case .staged(let stagedURL):
            stagingURL = stagedURL
        }

        let postStageState = TetherlyConnectionState(rawValue: tetherly_state()) ?? connectionState
        guard postStageState == .connected else {
            try? FileManager.default.removeItem(at: stagingURL)
            return SendFileResult(ok: false, transferId: "", error: "桌面连接已断开，取消发送")
        }

        let json = stagingURL.path.withCString { pathPtr in
            cleanDisplayName.withCString { namePtr in
                Self.consumeCString(tetherly_send_file(pathPtr, namePtr))
            }
        }
        let result = SendFileResultParser.parse(json)
        if result.ok && !result.transferId.isEmpty {
            outboundStagedFiles[result.transferId] = stagingURL
        } else {
            try? FileManager.default.removeItem(at: stagingURL)
        }
        let refreshedState = TetherlyConnectionState(rawValue: tetherly_state()) ?? connectionState
        refreshFileTransfers(forState: refreshedState)
        return result
    }

    private nonisolated static func outboundStagingDirectoryURL() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent(
            outboundStagingDirName,
            isDirectory: true
        )
    }

    private nonisolated static func purgeAllOutboundTempFiles() {
        let fm = FileManager.default
        let dir = outboundStagingDirectoryURL()
        guard let entries = try? fm.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: nil,
            options: []
        ) else {
            return
        }
        for entry in entries {
            try? fm.removeItem(at: entry)
        }
    }

    private nonisolated static func stageOutboundFileOffMainActor(
        sourceURL: URL,
        stagingFileName: String,
        protectedStagingURLs: Set<URL>
    ) -> OutboundStageResult {
        let fm = FileManager.default
        let outboundDir = outboundStagingDirectoryURL()
        let dirAttrs: [FileAttributeKey: Any] = [
            .protectionKey: FileProtectionType.completeUntilFirstUserAuthentication,
            .posixPermissions: NSNumber(value: Int16(0o700))
        ]
        do {
            try fm.createDirectory(at: outboundDir, withIntermediateDirectories: true, attributes: dirAttrs)
            applyStorageProtection(to: outboundDir, isDirectory: true)
        } catch {
            return .failed("创建临时发送目录失败: \(error.localizedDescription)")
        }

        pruneStaleOutboundTempFiles(in: outboundDir, excluding: protectedStagingURLs)
        let availableCapacity = availableVolumeCapacityBytes(at: outboundDir)
        let stagingURL = outboundDir.appendingPathComponent(stagingFileName, isDirectory: false)

        let didStartAccess = sourceURL.startAccessingSecurityScopedResource()
        defer {
            if didStartAccess {
                sourceURL.stopAccessingSecurityScopedResource()
            }
        }

        // Reject obviously invalid or oversized local files before NSFileCoordinator triggers reads/downloads.
        if let earlyValues = try? sourceURL.resourceValues(
            forKeys: [.isDirectoryKey, .isUbiquitousItemKey, .fileSizeKey]
        ) {
            if earlyValues.isDirectory == true {
                return .failed("不支持直接发送文件夹，请选择单个文件")
            }
            let isUbiquitous = earlyValues.isUbiquitousItem == true
            if let earlySize = earlyValues.fileSize, earlySize >= 0 {
                let bytes = UInt64(earlySize)
                if bytes > OutboundFileValidator.maxFileBytes
                    || (!isUbiquitous && bytes == 0)
                    || (availableCapacity.map { bytes > $0 } ?? false) {
                    if let err = OutboundFileValidator.validateFileSize(
                        fileSizeBytes: bytes,
                        availableCapacityBytes: availableCapacity
                    ) {
                        return .failed(OutboundFileValidator.errorMessage(for: err))
                    }
                }
            }
        }

        var coordError: NSError?
        var validationError: String?
        var copyError: Error?
        var didCopy = false
        let coordinator = NSFileCoordinator()
        coordinator.coordinate(readingItemAt: sourceURL, options: [], error: &coordError) { coordinatedURL in
            let resourceValues = try? coordinatedURL.resourceValues(
                forKeys: [.isDirectoryKey, .isRegularFileKey, .fileSizeKey]
            )
            if resourceValues?.isDirectory == true {
                validationError = "不支持直接发送文件夹，请选择单个文件"
                return
            }
            if resourceValues?.isRegularFile == false {
                validationError = "仅支持发送常规文件"
                return
            }

            let resolvedSize = resolvedFileSizeBytes(at: coordinatedURL, resourceValues: resourceValues)
            if let resolvedSize,
               let sizeErr = OutboundFileValidator.validateFileSize(
                   fileSizeBytes: resolvedSize,
                   availableCapacityBytes: availableCapacity
               ) {
                validationError = OutboundFileValidator.errorMessage(for: sizeErr)
                return
            }

            do {
                if fm.fileExists(atPath: stagingURL.path) {
                    try? fm.removeItem(at: stagingURL)
                }
                try fm.copyItem(at: coordinatedURL, to: stagingURL)
                applyStorageProtection(to: stagingURL, isDirectory: false)

                if resolvedSize == nil {
                    let copiedValues = try? stagingURL.resourceValues(forKeys: [.fileSizeKey])
                    if let copiedSize = resolvedFileSizeBytes(at: stagingURL, resourceValues: copiedValues),
                       let sizeErr = OutboundFileValidator.validateFileSize(
                           fileSizeBytes: copiedSize,
                           availableCapacityBytes: nil
                       ) {
                        try? fm.removeItem(at: stagingURL)
                        validationError = OutboundFileValidator.errorMessage(for: sizeErr)
                        return
                    }
                }
                didCopy = true
            } catch {
                copyError = error
            }
        }

        if let validationError {
            return .failed(validationError)
        }
        if let err = copyError ?? coordError {
            try? fm.removeItem(at: stagingURL)
            return .failed("读取或复制文件失败: \(err.localizedDescription)")
        }
        guard didCopy, fm.fileExists(atPath: stagingURL.path) else {
            try? fm.removeItem(at: stagingURL)
            return .failed("无法访问选中的文件")
        }
        return .staged(stagingURL)
    }

    private nonisolated static func resolvedFileSizeBytes(
        at url: URL,
        resourceValues: URLResourceValues?
    ) -> UInt64? {
        if let size = resourceValues?.fileSize, size >= 0 {
            return UInt64(size)
        }
        if let fallback = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, fallback >= 0 {
            return UInt64(fallback)
        }
        if let attr = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value,
           attr >= 0 {
            return UInt64(attr)
        }
        return nil
    }

    private nonisolated static func availableVolumeCapacityBytes(at directoryURL: URL) -> UInt64? {
        let keys: Set<URLResourceKey> = [
            .volumeAvailableCapacityForImportantUsageKey,
            .volumeAvailableCapacityKey
        ]
        guard let values = try? directoryURL.resourceValues(forKeys: keys) else {
            return nil
        }
        if let important = values.volumeAvailableCapacityForImportantUsage {
            return UInt64(max(Int64(0), important))
        }
        if let legacy = values.volumeAvailableCapacity {
            return UInt64(max(0, legacy))
        }
        return nil
    }

    private nonisolated static func pruneStaleOutboundTempFiles(
        in dir: URL,
        excluding protectedURLs: Set<URL> = [],
        now: Date = Date()
    ) {
        let fm = FileManager.default
        let keys: [URLResourceKey] = [.contentModificationDateKey, .creationDateKey]
        guard let entries = try? fm.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: keys,
            options: []
        ) else {
            return
        }
        for entry in entries {
            if protectedURLs.contains(entry.standardizedFileURL) {
                continue
            }
            let values = try? entry.resourceValues(forKeys: Set(keys))
            let timestamp = values?.contentModificationDate ?? values?.creationDate ?? Date.distantPast
            if now.timeIntervalSince(timestamp) > outboundStagingMaxAgeSeconds {
                try? fm.removeItem(at: entry)
            }
        }
    }

    @discardableResult
    public func sendHandoff(url: String, title: String? = nil) -> Bool {
        guard case .success(let sanitized) = HandoffUrlValidator.validate(url, title: title) else {
            return false
        }
        return sanitized.url.withCString { urlPtr in
            if let cleanTitle = sanitized.title, !cleanTitle.isEmpty {
                return cleanTitle.withCString { titlePtr in
                    tetherly_send_handoff(urlPtr, titlePtr)
                }
            } else {
                return tetherly_send_handoff(urlPtr, nil)
            }
        }
    }

    @discardableResult
    public func sendMediaCommand(_ command: MediaCommand) -> Bool {
        command.wireValue.withCString { cmdPtr in
            tetherly_send_media_command(cmdPtr)
        }
    }

    @discardableResult
    public func openReceivedHandoff(_ handoff: ReceivedHandoff, dismissBanner: Bool = true) -> Bool {
        guard let url = validatedWebURL(handoff.url) else {
            return false
        }
        handoffPolicy.markOpened(id: handoff.dedupKey)
        if dismissBanner {
            handoffPolicy.dismissBanner(id: handoff.dedupKey)
        }
        syncHandoffPublishedState()
        UIApplication.shared.open(url, options: [:], completionHandler: nil)
        return true
    }

    public func dismissHandoffBanner(id: String? = nil) {
        handoffPolicy.dismissBanner(id: id)
        syncHandoffPublishedState()
    }

    public func stopLocateAlert() {
        _ = locatePolicy.stop()
        locateController.stop()
        if activeLocateAlert != nil {
            activeLocateAlert = nil
        }
    }

    @discardableResult
    public func cancelFileTransfer(_ transferId: String) -> Bool {
        let cleanId = transferId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return false }
        let cancelled = cleanId.withCString { ptr in
            tetherly_cancel_file_transfer(ptr)
        }
        if cancelled {
            unlinkOutboundStagedFile(forTransferId: cleanId)
        }
        let refreshedState = TetherlyConnectionState(rawValue: tetherly_state()) ?? connectionState
        refreshFileTransfers(forState: refreshedState)
        return cancelled
    }

    public func dismissReceivedFile(id: String) {
        deleteReceivedFile(id: id, removeFromDisk: false)
    }

    public func deleteReceivedFile(id: String, removeFromDisk: Bool) {
        if removeFromDisk,
           let file = receivedFiles.first(where: { $0.id == id }),
           let inboxDir = inboxDirectoryURL {
            let inboxPath = inboxDir.standardizedFileURL.path
            let targetURL = URL(fileURLWithPath: file.path).standardizedFileURL
            let targetPath = targetURL.path
            let prefix = inboxPath.hasSuffix("/") ? inboxPath : inboxPath + "/"
            if targetPath.hasPrefix(prefix) {
                try? FileManager.default.removeItem(at: targetURL)
            }
        }
        receivedFiles.removeAll { $0.id == id }
    }

    public func reloadInboxFiles() {
        guard let inboxDir = inboxDirectoryURL else { return }
        let keys: [URLResourceKey] = [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
        guard let urls = try? FileManager.default.contentsOfDirectory(
            at: inboxDir,
            includingPropertiesForKeys: keys,
            options: [.skipsHiddenFiles]
        ) else {
            return
        }

        var existingIdByPath: [String: String] = [:]
        for existing in receivedFiles {
            let stdPath = URL(fileURLWithPath: existing.path).standardizedFileURL.path
            existingIdByPath[stdPath] = existing.id
        }

        var scanned: [(date: Date, file: ReceivedFile)] = []
        for url in urls {
            let name = url.lastPathComponent
            if name.hasSuffix(".part") { continue }
            guard let values = try? url.resourceValues(forKeys: Set(keys)),
                  values.isRegularFile == true else {
                continue
            }
            let stdPath = url.standardizedFileURL.path
            let size = UInt64(max(0, values.fileSize ?? 0))
            let modDate = values.contentModificationDate ?? Date.distantPast
            let file = ReceivedFile(
                id: existingIdByPath[stdPath] ?? "disk:\(name)",
                name: name,
                path: stdPath,
                size: size,
                isApk: url.pathExtension.lowercased() == "apk"
            )
            scanned.append((modDate, file))
        }
        scanned.sort { $0.date > $1.date }

        let reconciled = scanned.map(\.file)
        if receivedFiles != reconciled {
            receivedFiles = reconciled
        }
    }

    public func syncLocalClipboardIfNeeded() {
        handleLocalPasteboardChanged()
    }

    public func setAppActive(_ active: Bool) {
        guard isAppActive != active else { return }
        isAppActive = active
        guard initialized else { return }
        if active {
            startPolling(interval: 0.25, tolerance: 0.05)
            refreshStatus()
            if connectionState == .connected,
               let pendingAutoOpen = handoffPolicy.takePendingAutoOpenIfActive(true) {
                _ = openReceivedHandoff(pendingAutoOpen, dismissBanner: false)
            }
        } else if mirrorState == .connecting || mirrorState == .streaming || rdState != .idle || activeLocateAlert != nil {
            startPolling(interval: 1.5, tolerance: 0.5)
        } else {
            cleanup.setPollTimer(nil)
        }
    }

    // MARK: - Remote Desktop (Phone -> Desktop)

    public func setRdAudioEnabled(_ enabled: Bool) {
        if rdAudioEnabled != enabled {
            rdAudioEnabled = enabled
        } else {
            RemoteDesktopSettingsStore.saveAudioEnabled(enabled)
            tetherly_rd_set_audio_enabled(enabled)
        }
    }

    @discardableResult
    public func startRemoteDesktop(preset: String = "auto") -> String {
        lastDisplaysJson = ""
        tetherly_rd_set_audio_enabled(rdAudioEnabled)
        let err = preset.withCString { ptr in
            Self.consumeCString(tetherly_rd_start(ptr))
        }
        refreshStatus()
        return err
    }

    public func stopRemoteDesktop() {
        tetherly_rd_stop()
        lastDisplaysJson = ""
        refreshStatus()
    }

    public func switchDisplay(_ displayId: UInt8) {
        tetherly_rd_switch_display(displayId)
    }

    public func setPreset(_ preset: String) {
        preset.withCString { ptr in
            tetherly_rd_set_preset(ptr)
        }
    }

    public nonisolated static func requestKeyframe() {
        tetherly_rd_request_keyframe()
    }

    public nonisolated static func sendMove(x: Int32, y: Int32) {
        tetherly_rd_send_move(x, y)
    }

    public nonisolated static func sendButton(mask: UInt8, down: Bool) {
        tetherly_rd_send_button(mask, down)
    }

    public nonisolated static func sendWheel(dx: Int16, dy: Int16) {
        tetherly_rd_send_wheel(dx, dy)
    }

    public nonisolated static func sendKey(vkCode: UInt16, down: Bool, mods: UInt8) {
        tetherly_rd_send_key(vkCode, down, mods)
    }

    public nonisolated static func sendText(_ text: String) {
        guard !text.isEmpty else { return }
        text.withCString { ptr in
            tetherly_rd_send_text(ptr)
        }
    }

    /// Blocking background poll for the next H.264 Annex-B frame from Rust.
    /// Parses the 28-byte LE header `[gen:u64][seq:u64][w:u32][h:u32][flags:u32]` and frees C buffer.
    public nonisolated static func pollH264Frame(afterGen: UInt64, timeoutMs: UInt32) -> H264PackedFrame? {
        let bytes = tetherly_rd_poll_h264(afterGen, timeoutMs)
        defer { tetherly_bytes_free(bytes) }

        guard let ptr = bytes.ptr, bytes.len > VideoPacketCodec.headerSize else {
            return nil
        }
        return VideoPacketCodec.parseH264PackedFrame(Data(bytes: ptr, count: bytes.len))
    }

    /// Blocking background poll for the next PCM S16LE audio chunk from Rust.
    public nonisolated static func pollAudioPacket(afterGen: UInt64, timeoutMs: UInt64) -> AudioPackedPacket? {
        let bytes = tetherly_rd_poll_audio(afterGen, timeoutMs)
        defer { tetherly_bytes_free(bytes) }

        guard let ptr = bytes.ptr, bytes.len > AudioPacketCodec.headerSize else {
            return nil
        }
        return AudioPacketCodec.parseAudioPackedPacket(Data(bytes: ptr, count: bytes.len))
    }

    @discardableResult
    public nonisolated static func pushMirrorH264(
        width: UInt32,
        height: UInt32,
        isIDR: Bool,
        annexB: Data
    ) -> Bool {
        guard !annexB.isEmpty else { return false }
        return annexB.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return false }
            return tetherly_mirror_push_h264(width, height, isIDR, base, annexB.count)
        }
    }

    @discardableResult
    public nonisolated static func pushMirrorAudio(
        ptsUs: UInt64,
        sampleRate: UInt32,
        channels: UInt8,
        pcm: Data
    ) -> Bool {
        guard !pcm.isEmpty else { return false }
        return pcm.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return false }
            return tetherly_mirror_push_audio(ptsUs, sampleRate, channels, base, pcm.count)
        }
    }

    public nonisolated static func takeMirrorInputsJson() -> String {
        Self.consumeCString(tetherly_mirror_take_inputs_json())
    }

    // MARK: - Reverse Screen Mirror (Phone -> Desktop)

    public func stopMirror() {
        socketServerError = ""
        rustMirrorError = ""
        cleanup.getMirrorServer()?.requestStopActiveBroadcast()
        tetherly_mirror_stop()
        refreshStatus()
    }

    // MARK: - App Group Unix Domain Socket Server

    public func startMirrorSocketServer() {
        guard cleanup.getMirrorServer() == nil else { return }
        guard let containerURL = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: Self.appGroupID
        ) else {
            socketServerError = "未配置 App Group (\(Self.appGroupID))"
            mirrorLastError = socketServerError
            return
        }

        socketServerError = ""
        let sockPath = containerURL.appendingPathComponent(Self.mirrorSocketFileName).path
        let server = MirrorSocketServer(
            socketPath: sockPath,
            takePullSessionId: { [cleanup] in
                cleanup.takePendingPullSessionId()
            },
            onFrameCount: { [weak self] frameCount in
                Task { @MainActor [weak self] in
                    guard let self, self.mirrorFrameCount != frameCount else { return }
                    self.mirrorFrameCount = frameCount
                }
            },
            onAudioFrameCount: { [weak self] audioCount in
                Task { @MainActor [weak self] in
                    guard let self, self.mirrorAudioFrameCount != audioCount else { return }
                    self.mirrorAudioFrameCount = audioCount
                }
            },
            onEvent: { [weak self] event in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    switch event {
                    case .connected:
                        self.socketServerError = ""
                    case .streamingStarted:
                        self.socketServerError = ""
                        let res = self.cleanup.clearAcceptedPullIfBroadcastStarted()
                        self.syncPullMirrorPublishedState(presented: res.presented, acceptedSid: res.acceptedSid)
                        self.refreshStatus()
                    case .error(let msg):
                        if !msg.isEmpty {
                            self.socketServerError = msg
                        }
                        self.refreshStatus()
                    case .disconnected:
                        self.refreshStatus()
                    }
                }
            }
        )
        server.start()
        cleanup.setMirrorServer(server)
    }

    // MARK: - Polling & Helpers

    private func startClipboardObserver() {
        let obs = NotificationCenter.default.addObserver(
            forName: UIPasteboard.changedNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleLocalPasteboardChanged()
            }
        }
        cleanup.setPasteboardObserver(obs)
    }

    private func handleLocalPasteboardChanged() {
        let pasteboard = UIPasteboard.general
        guard clipboardGate.shouldReadLocalPasteboard(
            enabled: clipboardSyncEnabled,
            isConnected: connectionState == .connected,
            changeCount: pasteboard.changeCount,
            hasStrings: pasteboard.hasStrings
        ) else {
            return
        }
        guard let text = pasteboard.string,
              clipboardGate.acceptOutboundText(text, localDeviceId: localDeviceId) else {
            return
        }
        _ = text.withCString { ptr in
            tetherly_send_clip(ptr)
        }
    }

    private func startPolling(interval: TimeInterval = 0.25, tolerance: TimeInterval = 0.05) {
        let timer = Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshStatus()
            }
        }
        timer.tolerance = tolerance
        cleanup.setPollTimer(timer)
    }

    public func refreshStatus() {
        let prevConnectionState = connectionState
        let nextConnectionState = TetherlyConnectionState(rawValue: tetherly_state()) ?? .error
        if connectionState != nextConnectionState { connectionState = nextConnectionState }
        if prevConnectionState != .connected && nextConnectionState == .connected {
            if let dataDir = dataDirectoryURL {
                Self.protectSensitiveStateFiles(in: dataDir)
            }
            reloadHosts()
        }

        let prevConnectedPeer = connectedPeer
        let nextConnectedPeer = Self.consumeCString(tetherly_connected_peer())
        if connectedPeer != nextConnectedPeer { connectedPeer = nextConnectedPeer }

        let nextLastError = Self.consumeCString(tetherly_last_error())
        if lastError != nextLastError { lastError = nextLastError }

        let nextActiveAddr = Self.consumeCString(tetherly_active_addr())
        if activeAddr != nextActiveAddr { activeAddr = nextActiveAddr }

        let nextRouteKind = Self.consumeCString(tetherly_route_kind())
        if routeKind != nextRouteKind { routeKind = nextRouteKind }

        let nextPeerPlatform = Self.consumeCString(tetherly_peer_platform())
        if peerPlatform != nextPeerPlatform { peerPlatform = nextPeerPlatform }

        let nextRdState = TetherlyRDState(rawValue: tetherly_rd_state()) ?? .error
        if rdState != nextRdState { rdState = nextRdState }

        let nextRdLastError = Self.consumeCString(tetherly_rd_last_error())
        if rdLastError != nextRdLastError { rdLastError = nextRdLastError }

        let packedSize = tetherly_rd_screen_size()
        let nextRdScreenWidth = UInt32(truncatingIfNeeded: packedSize >> 32)
        if rdScreenWidth != nextRdScreenWidth { rdScreenWidth = nextRdScreenWidth }

        let nextRdScreenHeight = UInt32(truncatingIfNeeded: packedSize & 0xFFFF_FFFF)
        if rdScreenHeight != nextRdScreenHeight { rdScreenHeight = nextRdScreenHeight }

        let displaysJson = Self.consumeCString(tetherly_rd_displays_json())
        if displaysJson.isEmpty {
            if nextRdState == .idle {
                lastDisplaysJson = ""
                if displaysSnapshot != nil {
                    displaysSnapshot = nil
                }
            }
        } else if displaysJson != lastDisplaysJson {
            lastDisplaysJson = displaysJson
            if let data = displaysJson.data(using: .utf8),
               let nextDisplays = try? JSONDecoder().decode(DisplaysSnapshot.self, from: data),
               displaysSnapshot != nextDisplays {
                displaysSnapshot = nextDisplays
            }
        }

        let nextMirrorState = TetherlyMirrorState(rawValue: tetherly_mirror_state()) ?? .error
        if mirrorState != nextMirrorState { mirrorState = nextMirrorState }

        let mErr = Self.consumeCString(tetherly_mirror_last_error())
        if !mErr.isEmpty {
            rustMirrorError = mErr
        } else if nextMirrorState != .error {
            rustMirrorError = ""
        }
        let combinedMirrorErr = !rustMirrorError.isEmpty ? rustMirrorError : socketServerError
        if mirrorLastError != combinedMirrorErr {
            mirrorLastError = combinedMirrorErr
        }

        let isConnected = (nextConnectionState == .connected)
        let nextRttMs: Int
        if isConnected {
            let rawRtt = tetherly_rtt_ms()
            nextRttMs = rawRtt >= 0 ? Int(rawRtt) : -1
        } else {
            nextRttMs = -1
        }
        if rttMs != nextRttMs {
            rttMs = nextRttMs
        }

        let originKey = isConnected ? "\(nextActiveAddr)|\(nextConnectedPeer)" : nil
        let connChange = cleanup.updateConnectionSnapshot(isConnected: isConnected, originKey: originKey)
        if isConnected {
            for rej in connChange.invalidations {
                sendPullMirrorReject(sessionId: rej.sessionId, reason: rej.reason)
            }
        }
        syncPullMirrorPublishedState(presented: connChange.presented, acceptedSid: connChange.acceptedSid)

        if isConnected {
            if prevConnectionState == .connected && !prevConnectedPeer.isEmpty && prevConnectedPeer != nextConnectedPeer {
                clearDesktopParityState()
            }
            pollInboundClipboard()
            pollPullMirrorRequests(
                originKey: originKey,
                isMirrorBusy: nextMirrorState == .connecting || nextMirrorState == .streaming
            )
            pollInboundHandoffs()
            pollRemoteMediaState()
            pollLocateEvents()
        } else {
            clearDesktopParityState()
        }
        pollReceivedFiles()
        refreshFileTransfers(forState: nextConnectionState)
    }

    private func pollInboundHandoffs() {
        let handoffsJson = Self.consumeCString(tetherly_take_handoffs_json())
        let parsed = parseReceivedHandoffs(handoffsJson)
        guard !parsed.isEmpty else { return }

        let autoOpenTarget = handoffPolicy.ingest(parsed, isAppActive: isAppActive)
        syncHandoffPublishedState()

        if let target = autoOpenTarget,
           let url = validatedWebURL(target.url) {
            UIApplication.shared.open(url, options: [:], completionHandler: nil)
        }
    }

    private func pollRemoteMediaState() {
        let mediaJson = Self.consumeCString(tetherly_media_state_json())
        let trimmed = mediaJson.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            lastMediaStateJson = ""
            if remoteMediaState != nil {
                remoteMediaState = nil
            }
            return
        }
        guard mediaJson != lastMediaStateJson else { return }
        lastMediaStateJson = mediaJson
        let parsed = parseRemoteMediaState(mediaJson)
        if remoteMediaState != parsed {
            remoteMediaState = parsed
        }
    }

    private func pollLocateEvents() {
        let locateJson = Self.consumeCString(tetherly_take_locate_events_json())
        let events = parseLocateEvents(locateJson)
        guard !events.isEmpty else { return }

        switch locatePolicy.apply(events) {
        case .none:
            break

        case .start(let alert):
            if activeLocateAlert != alert {
                activeLocateAlert = alert
            }
            let targetId = alert.requestId
            let targetReceivedMs = alert.receivedMs
            locateController.start(
                durationSecs: alert.durationSecs,
                overrideSilent: alert.overrideSilent
            ) { [weak self] in
                self?.handleLocateAutoStop(requestId: targetId, receivedMs: targetReceivedMs)
            }

        case .stop:
            locateController.stop()
            if activeLocateAlert != nil {
                activeLocateAlert = nil
            }
        }
    }

    private func handleLocateAutoStop(requestId: String, receivedMs: UInt64) {
        guard let current = activeLocateAlert,
              current.requestId == requestId,
              current.receivedMs == receivedMs else {
            return
        }
        _ = locatePolicy.stop()
        if activeLocateAlert != nil {
            activeLocateAlert = nil
        }
    }

    private func syncHandoffPublishedState() {
        if recentHandoffs != handoffPolicy.recentHandoffs {
            recentHandoffs = handoffPolicy.recentHandoffs
        }
        if activeHandoffBanner != handoffPolicy.activeBanner {
            activeHandoffBanner = handoffPolicy.activeBanner
        }
    }

    private func clearDesktopParityState() {
        handoffPolicy.clearSessionState(keepAutoOpenHistory: true)
        syncHandoffPublishedState()
        lastMediaStateJson = ""
        if remoteMediaState != nil {
            remoteMediaState = nil
        }
        if locatePolicy.stop() || activeLocateAlert != nil {
            locateController.stop()
            if activeLocateAlert != nil {
                activeLocateAlert = nil
            }
        }
    }

    private func pollInboundClipboard() {
        let clipsJson = Self.consumeCString(tetherly_take_clips_json())
        guard !clipsJson.isEmpty,
              let data = clipsJson.data(using: .utf8),
              let clips = try? JSONDecoder().decode([String].self, from: data),
              let latest = clips.last,
              clipboardGate.shouldApplyInboundText(latest, enabled: clipboardSyncEnabled) else {
            return
        }
        UIPasteboard.general.string = latest
        clipboardGate.recordAppWrite(text: latest, newChangeCount: UIPasteboard.general.changeCount)
    }

    private func pollPullMirrorRequests(originKey: String?, isMirrorBusy: Bool) {
        let reqsJson = Self.consumeCString(tetherly_take_pull_mirror_requests_json())
        guard !reqsJson.isEmpty,
              let data = reqsJson.data(using: .utf8),
              let reqs = try? JSONDecoder().decode([PullMirrorRequest].self, from: data),
              !reqs.isEmpty else {
            return
        }

        let eval = cleanup.evaluatePullMirrorBatch(
            reqs,
            isConnected: true,
            isMirrorBusy: isMirrorBusy,
            originKey: originKey
        )
        for rej in eval.rejections {
            sendPullMirrorReject(sessionId: rej.sessionId, reason: rej.reason)
        }
        syncPullMirrorPublishedState(presented: eval.presented, acceptedSid: eval.acceptedSid)
    }

    private func pollReceivedFiles() {
        let filesJson = Self.consumeCString(tetherly_take_received_files_json())
        guard !filesJson.isEmpty,
              let data = filesJson.data(using: .utf8),
              let files = try? JSONDecoder().decode([ReceivedFile].self, from: data) else {
            return
        }
        var newestInserted: ReceivedFile?
        for file in files {
            if let existingIdx = receivedFiles.firstIndex(where: { $0.id == file.id || $0.path == file.path }) {
                if receivedFiles[existingIdx].id != file.id {
                    receivedFiles[existingIdx] = file
                }
            } else {
                receivedFiles.insert(file, at: 0)
                newestInserted = file
            }
        }
        if let newestInserted {
            latestReceivedFileNotice = newestInserted
        }
    }

    private func refreshFileTransfers(forState state: TetherlyConnectionState) {
        if state == .idle {
            if !fileTransfers.isEmpty {
                fileTransfers = []
            }
            cleanupAllOutboundStagedFiles()
            return
        }
        let json = Self.consumeCString(tetherly_file_transfers_json())
        let parsed = FileTransferParser.parse(json)
        if fileTransfers != parsed {
            fileTransfers = parsed
        }
        reconcileOutboundStagedFiles(with: parsed)
    }

    private func reconcileOutboundStagedFiles(with transfers: [FileTransferStatus]) {
        guard !outboundStagedFiles.isEmpty else { return }
        var statusById: [String: FileTransferStatus] = [:]
        statusById.reserveCapacity(transfers.count)
        for transfer in transfers {
            statusById[transfer.transferId] = transfer
        }
        var idsToUnlink: [String] = []
        for (transferId, _) in outboundStagedFiles {
            guard let transfer = statusById[transferId] else {
                idsToUnlink.append(transferId)
                continue
            }
            if transfer.isCompleted || transfer.isFailed || transfer.isCancelled {
                idsToUnlink.append(transferId)
            }
        }
        for transferId in idsToUnlink {
            unlinkOutboundStagedFile(forTransferId: transferId)
        }
    }

    private func unlinkOutboundStagedFile(forTransferId transferId: String) {
        guard let url = outboundStagedFiles.removeValue(forKey: transferId) else { return }
        try? FileManager.default.removeItem(at: url)
    }

    private func cleanupAllOutboundStagedFiles() {
        guard !outboundStagedFiles.isEmpty else { return }
        let urls = Array(outboundStagedFiles.values)
        outboundStagedFiles.removeAll()
        let fm = FileManager.default
        for url in urls {
            try? fm.removeItem(at: url)
        }
    }

    public nonisolated static func consumeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String {
        guard let ptr else { return "" }
        defer { tetherly_string_free(ptr) }
        return String(cString: ptr)
    }
}

// MARK: - Background Keepalive & App Group Unix Domain Socket Server

/// Minimal silent `AVAudioEngine` + `AVAudioSourceNode` keepalive used solely while an active ReplayKit
/// broadcast client is connected so iOS does not suspend `MirrorSocketServer` after 30s in the background.
private final class MirrorBackgroundKeepalive: @unchecked Sendable {
    private static let keepaliveClientID = "mirror-background-keepalive"
    private let lifecycleQueue = DispatchQueue(
        label: "app.tetherly.ios.mirror-keepalive",
        qos: .utility
    )
    private let lock = NSLock()
    private var engine: AVAudioEngine?
    private var sourceNode: AVAudioSourceNode?
    private var observers: [NSObjectProtocol] = []
    private var running = false
    private var generation: UInt64 = 0

    func start() {
        lock.lock()
        if running {
            lock.unlock()
            return
        }
        running = true
        generation &+= 1
        let token = generation
        lock.unlock()

        installObservers(token: token)
        lifecycleQueue.async { [weak self] in
            self?.activateAndStartEngine(token: token)
        }
    }

    func stop() {
        lock.lock()
        let wasRunning = running
        running = false
        generation &+= 1
        let oldObservers = observers
        observers.removeAll()
        let oldEngine = engine
        let oldNode = sourceNode
        engine = nil
        sourceNode = nil
        lock.unlock()

        let center = NotificationCenter.default
        for obs in oldObservers {
            center.removeObserver(obs)
        }
        guard wasRunning || oldEngine != nil else { return }

        lifecycleQueue.async { [oldEngine, oldNode] in
            if let oldNode {
                oldEngine?.detach(oldNode)
            }
            oldEngine?.stop()
            TetherlyAudioSessionCoordinator.deactivate(client: Self.keepaliveClientID)
        }
    }

    private func isActive(token: UInt64) -> Bool {
        lock.lock()
        let active = running && generation == token
        lock.unlock()
        return active
    }

    private func installObservers(token: UInt64) {
        let center = NotificationCenter.default
        let intObs = center.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: nil
        ) { [weak self] notification in
            let typeRaw = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            self?.handleInterruption(typeRaw: typeRaw, token: token)
        }
        let routeObs = center.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            self?.scheduleRecovery(token: token, forceRebuild: false)
        }
        let cfgObs = center.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: nil,
            queue: nil
        ) { [weak self] notification in
            let changedEngine = notification.object as? AVAudioEngine
            self?.handleEngineConfigChange(sourceEngine: changedEngine, token: token)
        }
        let resetObs = center.addObserver(
            forName: AVAudioSession.mediaServicesWereResetNotification,
            object: nil,
            queue: nil
        ) { [weak self] _ in
            self?.scheduleRecovery(token: token, forceRebuild: true)
        }

        lock.lock()
        let stillActive = running && generation == token
        let prev = observers
        if stillActive {
            observers = [intObs, routeObs, cfgObs, resetObs]
        }
        lock.unlock()

        for old in prev {
            center.removeObserver(old)
        }
        if !stillActive {
            for fresh in [intObs, routeObs, cfgObs, resetObs] {
                center.removeObserver(fresh)
            }
        }
    }

    private func handleInterruption(typeRaw: UInt?, token: UInt64) {
        guard let typeRaw,
              let type = AVAudioSession.InterruptionType(rawValue: typeRaw) else {
            return
        }
        switch type {
        case .began:
            lifecycleQueue.async { [weak self] in
                guard let self, self.isActive(token: token) else { return }
                self.lock.lock()
                let activeEngine = self.engine
                self.lock.unlock()
                activeEngine?.pause()
            }
        case .ended:
            scheduleRecovery(token: token, forceRebuild: false)
        @unknown default:
            break
        }
    }

    private func handleEngineConfigChange(sourceEngine: AVAudioEngine?, token: UInt64) {
        lifecycleQueue.async { [weak self] in
            guard let self, self.isActive(token: token) else { return }
            self.lock.lock()
            let currentEngine = self.engine
            self.lock.unlock()
            guard sourceEngine == nil || sourceEngine === currentEngine else { return }
            self.scheduleRecovery(token: token, forceRebuild: true)
        }
    }

    private func scheduleRecovery(token: UInt64, forceRebuild: Bool) {
        lifecycleQueue.async { [weak self] in
            guard let self, self.isActive(token: token) else { return }
            if forceRebuild {
                self.teardownEngineOnQueue()
            } else {
                self.lock.lock()
                let runningEngine = self.engine?.isRunning == true
                self.lock.unlock()
                if runningEngine {
                    return
                }
            }
            TetherlyAudioSessionCoordinator.reactivateIfNeeded(client: Self.keepaliveClientID) { [weak self] in
                guard let self else { return }
                self.lifecycleQueue.async {
                    guard self.isActive(token: token) else { return }
                    self.startOrResumeEngineOnQueue(token: token, forceRebuild: forceRebuild)
                }
            }
        }
    }

    private func activateAndStartEngine(token: UInt64) {
        guard isActive(token: token) else { return }
        TetherlyAudioSessionCoordinator.activate(client: Self.keepaliveClientID) { [weak self] in
            guard let self else { return }
            self.lifecycleQueue.async {
                self.startOrResumeEngineOnQueue(token: token, forceRebuild: true)
            }
        }
    }

    private func teardownEngineOnQueue() {
        lock.lock()
        let oldEngine = engine
        let oldNode = sourceNode
        engine = nil
        sourceNode = nil
        lock.unlock()

        if let oldNode {
            oldEngine?.detach(oldNode)
        }
        oldEngine?.stop()
    }

    private func startOrResumeEngineOnQueue(token: UInt64, forceRebuild: Bool) {
        guard isActive(token: token) else { return }

        if !forceRebuild {
            lock.lock()
            let existing = engine
            lock.unlock()
            if let existing {
                if existing.isRunning { return }
                do {
                    try existing.start()
                    return
                } catch {
                    teardownEngineOnQueue()
                }
            }
        }

        teardownEngineOnQueue()

        let newEngine = AVAudioEngine()
        let outFormat = newEngine.outputNode.outputFormat(forBus: 0)
        let format: AVAudioFormat
        if outFormat.sampleRate > 0 && outFormat.channelCount > 0 {
            format = outFormat
        } else if let fallback = AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 1) {
            format = fallback
        } else {
            return
        }

        let node = AVAudioSourceNode(format: format) { isSilence, _, _, outputData in
            isSilence.pointee = true
            let abl = UnsafeMutableAudioBufferListPointer(outputData)
            for buffer in abl {
                if let ptr = buffer.mData {
                    memset(ptr, 0, Int(buffer.mDataByteSize))
                }
            }
            return noErr
        }

        newEngine.attach(node)
        newEngine.connect(node, to: newEngine.mainMixerNode, format: format)

        do {
            try newEngine.start()
        } catch {
            newEngine.stop()
            newEngine.detach(node)
            return
        }

        lock.lock()
        guard running && generation == token else {
            lock.unlock()
            newEngine.stop()
            newEngine.detach(node)
            return
        }
        engine = newEngine
        sourceNode = node
        lock.unlock()
    }
}

/// Background POSIX `AF_UNIX` stream socket server receiving video & audio packets from the ReplayKit
/// Broadcast Upload Extension (`SampleHandler`) and forwarding reverse encoder directives back to it.
private final class MirrorSocketServer: @unchecked Sendable {
    private enum ReadPhase {
        case header(offset: Int)
        case payload(length: Int, kind: MirrorPacketKind, width: UInt16, height: UInt16, offset: Int)
    }

    private let socketPath: String
    private let queue = DispatchQueue(label: "app.tetherly.ios.mirror-sock", qos: .userInteractive)
    private let takePullSessionId: @Sendable () -> String?
    private let onFrameCount: @Sendable (UInt64) -> Void
    private let onAudioFrameCount: @Sendable (UInt64) -> Void
    private let onEvent: @Sendable (MirrorServerEvent) -> Void

    private let stateLock = NSLock()
    private let clientFdLock = NSLock()
    private let writeLock = NSLock()
    private let stopBroadcastQueue = DispatchQueue(label: "app.tetherly.ios.mirror-stop", qos: .userInitiated)
    private let keepalive = MirrorBackgroundKeepalive()

    private var serverFd: Int32 = -1
    private var wakeReadFd: Int32 = -1
    private var wakeWriteFd: Int32 = -1
    private var activeClientFd: Int32 = -1
    private var running = false
    private var stopped = false

    init(
        socketPath: String,
        takePullSessionId: @escaping @Sendable () -> String?,
        onFrameCount: @escaping @Sendable (UInt64) -> Void,
        onAudioFrameCount: @escaping @Sendable (UInt64) -> Void,
        onEvent: @escaping @Sendable (MirrorServerEvent) -> Void
    ) {
        self.socketPath = socketPath
        self.takePullSessionId = takePullSessionId
        self.onFrameCount = onFrameCount
        self.onAudioFrameCount = onAudioFrameCount
        self.onEvent = onEvent
    }

    private func isRunning() -> Bool {
        stateLock.lock()
        let active = running && !stopped
        stateLock.unlock()
        return active
    }

    private func isStopped() -> Bool {
        stateLock.lock()
        let value = stopped
        stateLock.unlock()
        return value
    }

    func start() {
        stateLock.lock()
        let shouldStart = !stopped
        stateLock.unlock()
        guard shouldStart else { return }

        queue.async { [weak self] in
            self?.runAcceptLoop()
        }
    }

    func stop() {
        stateLock.lock()
        stopped = true
        running = false
        if wakeWriteFd >= 0 {
            var wakeByte: UInt8 = 1
            _ = Darwin.write(wakeWriteFd, &wakeByte, 1)
        }
        stateLock.unlock()

        clientFdLock.lock()
        let clientFd = activeClientFd
        if clientFd >= 0 {
            Darwin.shutdown(clientFd, SHUT_RDWR)
        }
        clientFdLock.unlock()

        keepalive.stop()
        Darwin.unlink(socketPath)
    }

    func requestStopActiveBroadcast() {
        stopBroadcastQueue.async { [weak self] in
            guard let self else { return }
            self.clientFdLock.lock()
            let fd = self.activeClientFd
            if fd >= 0 {
                let cmdBytes = MirrorSocketCodec.encodeDirectiveCommand(.stop, arg: 0)
                _ = self.writeExact(fd: fd, bytes: cmdBytes, nonBlocking: true)
                Darwin.shutdown(fd, SHUT_WR)
            }
            self.clientFdLock.unlock()
        }
    }

    private func runAcceptLoop() {
        guard !isStopped() else { return }
        Darwin.signal(SIGPIPE, SIG_IGN)
        Darwin.unlink(socketPath)

        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            onEvent(.error("创建 mirror.sock 失败: errno=\(errno)"))
            return
        }

        var addr = sockaddr_un()
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        addr.sun_family = sa_family_t(AF_UNIX)

        let pathBytes = Array(socketPath.utf8)
        let maxSunPath = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxSunPath else {
            Darwin.close(fd)
            onEvent(.error("App Group socket 路径过长"))
            return
        }

        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            _ = raw.initializeMemory(as: UInt8.self, repeating: 0)
            for (idx, b) in pathBytes.enumerated() {
                raw[idx] = b
            }
        }

        let bindResult = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                Darwin.bind(fd, sockPtr, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bindResult == 0 else {
            let err = errno
            Darwin.close(fd)
            onEvent(.error("绑定 mirror.sock 失败: errno=\(err)"))
            return
        }

        guard Darwin.listen(fd, 4) == 0 else {
            let err = errno
            Darwin.close(fd)
            onEvent(.error("监听 mirror.sock 失败: errno=\(err)"))
            return
        }

        _ = Darwin.fcntl(fd, F_SETFL, O_NONBLOCK)

        var pipeFds: [Int32] = [-1, -1]
        guard Darwin.pipe(&pipeFds) == 0 else {
            let err = errno
            Darwin.close(fd)
            onEvent(.error("创建 mirror.sock 唤醒管道失败: errno=\(err)"))
            return
        }
        let pipeR = pipeFds[0]
        let pipeW = pipeFds[1]
        _ = Darwin.fcntl(pipeR, F_SETFL, O_NONBLOCK)
        _ = Darwin.fcntl(pipeW, F_SETFL, O_NONBLOCK)

        stateLock.lock()
        if stopped {
            stateLock.unlock()
            Darwin.close(pipeR)
            Darwin.close(pipeW)
            Darwin.close(fd)
            Darwin.unlink(socketPath)
            return
        }
        serverFd = fd
        wakeReadFd = pipeR
        wakeWriteFd = pipeW
        running = true
        stateLock.unlock()

        defer {
            stateLock.lock()
            running = false
            let remainingFd = (serverFd == fd) ? serverFd : -1
            let remainingPipeR = (wakeReadFd == pipeR) ? wakeReadFd : -1
            let remainingPipeW = (wakeWriteFd == pipeW) ? wakeWriteFd : -1
            serverFd = -1
            wakeReadFd = -1
            wakeWriteFd = -1
            stateLock.unlock()
            if remainingPipeW >= 0 {
                Darwin.close(remainingPipeW)
            }
            if remainingPipeR >= 0 {
                Darwin.close(remainingPipeR)
            }
            if remainingFd >= 0 {
                Darwin.shutdown(remainingFd, SHUT_RDWR)
                Darwin.close(remainingFd)
            }
        }

        while isRunning() {
            var pollFds = [
                pollfd(fd: fd, events: Int16(truncatingIfNeeded: POLLIN), revents: 0),
                pollfd(fd: pipeR, events: Int16(truncatingIfNeeded: POLLIN), revents: 0)
            ]
            let pollRes = pollFds.withUnsafeMutableBufferPointer { buf in
                Darwin.poll(buf.baseAddress, nfds_t(buf.count), -1)
            }
            if pollRes < 0 {
                if errno == EINTR && isRunning() { continue }
                break
            }
            if pollFds[1].revents != 0 || !isRunning() {
                break
            }
            if (Int32(pollFds[0].revents) & (POLLERR | POLLNVAL | POLLHUP)) != 0 {
                break
            }
            if (Int32(pollFds[0].revents) & POLLIN) == 0 {
                continue
            }

            let clientFd = Darwin.accept(fd, nil, nil)
            if clientFd < 0 {
                if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) && isRunning() {
                    continue
                }
                break
            }
            let clientFlags = Darwin.fcntl(clientFd, F_GETFL, 0)
            if clientFlags >= 0 && (clientFlags & O_NONBLOCK) != 0 {
                _ = Darwin.fcntl(clientFd, F_SETFL, clientFlags & ~O_NONBLOCK)
            }
            var noSigPipe: Int32 = 1
            Darwin.setsockopt(
                clientFd,
                SOL_SOCKET,
                SO_NOSIGPIPE,
                &noSigPipe,
                socklen_t(MemoryLayout<Int32>.size)
            )
            var sndTimeout = timeval(tv_sec: 2, tv_usec: 0)
            Darwin.setsockopt(
                clientFd,
                SOL_SOCKET,
                SO_SNDTIMEO,
                &sndTimeout,
                socklen_t(MemoryLayout<timeval>.size)
            )
            handleClient(clientFd, wakePipeFd: pipeR)
        }
    }

    private func handleClient(_ clientFd: Int32, wakePipeFd: Int32) {
        var header = [UInt8](repeating: 0, count: MirrorSocketCodec.headerSize)
        var payload = [UInt8]()
        var phase: ReadPhase = .header(offset: 0)
        var mirrorStarted = false
        var frames: UInt64 = 0
        var audioFrames: UInt64 = 0

        clientFdLock.lock()
        let activeNow = isRunning()
        if activeNow {
            activeClientFd = clientFd
        } else {
            Darwin.close(clientFd)
        }
        clientFdLock.unlock()
        guard activeNow else { return }

        keepalive.start()
        onEvent(.connected)
        onFrameCount(0)
        onAudioFrameCount(0)

        defer {
            clientFdLock.lock()
            if activeClientFd == clientFd {
                activeClientFd = -1
            }
            Darwin.close(clientFd)
            clientFdLock.unlock()
            keepalive.stop()
            if mirrorStarted {
                tetherly_mirror_stop()
            }
            onEvent(.disconnected)
        }

        while isRunning() {
            if mirrorStarted {
                let mirrorSt = tetherly_mirror_state()
                if mirrorSt == TETHERLY_MIRROR_ERROR || mirrorSt == TETHERLY_MIRROR_IDLE {
                    if mirrorSt == TETHERLY_MIRROR_ERROR {
                        let err = TetherlyBridge.consumeCString(tetherly_mirror_last_error())
                        onEvent(.error(err.isEmpty ? "桌面端断开或投屏异常结束" : err))
                    }
                    let stopBytes = MirrorSocketCodec.encodeDirectiveCommand(.stop, arg: 0)
                    _ = writeExact(fd: clientFd, bytes: stopBytes, nonBlocking: true)
                    gracefulStopClient(clientFd, wakePipeFd: wakePipeFd)
                    break
                }
                if forwardPendingDirectives(to: clientFd) {
                    gracefulStopClient(clientFd, wakePipeFd: wakePipeFd)
                    break
                }
            }

            var pollFds = [
                pollfd(fd: clientFd, events: Int16(truncatingIfNeeded: POLLIN), revents: 0),
                pollfd(fd: wakePipeFd, events: Int16(truncatingIfNeeded: POLLIN), revents: 0)
            ]
            let pollRes = pollFds.withUnsafeMutableBufferPointer { buf in
                Darwin.poll(buf.baseAddress, nfds_t(buf.count), 50)
            }
            if pollRes < 0 {
                if errno == EINTR && isRunning() { continue }
                break
            }
            if pollFds[1].revents != 0 || !isRunning() {
                break
            }
            if pollRes == 0 {
                continue
            }

            let revents = Int32(pollFds[0].revents)
            if (revents & (POLLERR | POLLNVAL)) != 0 {
                break
            }
            if (revents & POLLIN) == 0 {
                if (revents & POLLHUP) != 0 {
                    break
                }
                continue
            }

            // Drain any complete packets currently buffered in the socket.
            var clientClosedOrErrored = false
            var sentStopDirective = false
            drainLoop: while isRunning() {
                switch phase {
                case .header(let offset):
                    let needed = MirrorSocketCodec.headerSize - offset
                    let n = header.withUnsafeMutableBytes { raw -> Int in
                        guard let base = raw.baseAddress else { return -1 }
                        return Darwin.recv(clientFd, base.advanced(by: offset), needed, MSG_DONTWAIT)
                    }
                    if n > 0 {
                        let nextOffset = offset + n
                        if nextOffset < MirrorSocketCodec.headerSize {
                            phase = .header(offset: nextOffset)
                            continue
                        }
                        guard let parsed = MirrorSocketCodec.parsePacketHeader(header) else {
                            clientClosedOrErrored = true
                            break drainLoop
                        }
                        if payload.count < parsed.length {
                            payload = [UInt8](repeating: 0, count: parsed.length)
                        }
                        phase = .payload(
                            length: parsed.length,
                            kind: parsed.kind,
                            width: parsed.width,
                            height: parsed.height,
                            offset: 0
                        )
                    } else if n == 0 {
                        clientClosedOrErrored = true
                        break drainLoop
                    } else if errno == EINTR {
                        continue
                    } else if errno == EAGAIN || errno == EWOULDBLOCK {
                        break drainLoop
                    } else {
                        clientClosedOrErrored = true
                        break drainLoop
                    }

                case .payload(let length, let kind, let width, let height, let offset):
                    let needed = length - offset
                    let n = payload.withUnsafeMutableBytes { raw -> Int in
                        guard let base = raw.baseAddress else { return -1 }
                        return Darwin.recv(clientFd, base.advanced(by: offset), needed, MSG_DONTWAIT)
                    }
                    if n > 0 {
                        let nextOffset = offset + n
                        if nextOffset < length {
                            phase = .payload(
                                length: length,
                                kind: kind,
                                width: width,
                                height: height,
                                offset: nextOffset
                            )
                            continue
                        }

                        phase = .header(offset: 0)
                        let shouldStopClient = processCompletePacket(
                            kind: kind,
                            width: width,
                            height: height,
                            length: length,
                            payload: &payload,
                            clientFd: clientFd,
                            mirrorStarted: &mirrorStarted,
                            frames: &frames,
                            audioFrames: &audioFrames
                        )
                        if shouldStopClient {
                            sentStopDirective = true
                            clientClosedOrErrored = true
                            break drainLoop
                        }
                    } else if n == 0 {
                        clientClosedOrErrored = true
                        break drainLoop
                    } else if errno == EINTR {
                        continue
                    } else if errno == EAGAIN || errno == EWOULDBLOCK {
                        break drainLoop
                    } else {
                        clientClosedOrErrored = true
                        break drainLoop
                    }
                }
            }

            if sentStopDirective {
                gracefulStopClient(clientFd, wakePipeFd: wakePipeFd)
            }
            if clientClosedOrErrored {
                break
            }
        }
    }

    /// Half-closes the write side after transmitting a 5-byte `.stop` directive and waits briefly
    /// (up to 200 ms) for `SampleHandler` to read the directive and close its end, avoiding an
    /// `EPIPE` / `ECONNRESET` race on immediate `Darwin.close(clientFd)`.
    private func gracefulStopClient(_ clientFd: Int32, wakePipeFd: Int32) {
        Darwin.shutdown(clientFd, SHUT_WR)
        let deadlineNs = DispatchTime.now().uptimeNanoseconds &+ 200_000_000
        var drainBuf = [UInt8](repeating: 0, count: 1024)
        while isRunning() {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            if nowNs >= deadlineNs {
                break
            }
            let remainingMs = Int32(max(1, (deadlineNs - nowNs) / 1_000_000))
            var pollFds = [
                pollfd(fd: clientFd, events: Int16(truncatingIfNeeded: POLLIN), revents: 0),
                pollfd(fd: wakePipeFd, events: Int16(truncatingIfNeeded: POLLIN), revents: 0)
            ]
            let res = pollFds.withUnsafeMutableBufferPointer { buf in
                Darwin.poll(buf.baseAddress, nfds_t(buf.count), remainingMs)
            }
            if res <= 0 {
                if res < 0 && errno == EINTR { continue }
                break
            }
            if pollFds[1].revents != 0 {
                break
            }
            let revents = Int32(pollFds[0].revents)
            if (revents & (POLLERR | POLLNVAL | POLLHUP)) != 0 {
                break
            }
            if (revents & POLLIN) != 0 {
                let n = drainBuf.withUnsafeMutableBytes { raw -> Int in
                    guard let base = raw.baseAddress else { return -1 }
                    return Darwin.recv(clientFd, base, raw.count, MSG_DONTWAIT)
                }
                if n == 0 {
                    break
                }
                if n < 0 && errno != EINTR && errno != EAGAIN && errno != EWOULDBLOCK {
                    break
                }
            }
        }
    }

    /// Processes a single parsed video/audio packet and forwards pending encoder directives.
    /// Returns `true` if the client session should terminate.
    private func processCompletePacket(
        kind: MirrorPacketKind,
        width: UInt16,
        height: UInt16,
        length: Int,
        payload: inout [UInt8],
        clientFd: Int32,
        mirrorStarted: inout Bool,
        frames: inout UInt64,
        audioFrames: inout UInt64
    ) -> Bool {
        switch kind {
        case .videoPFrame, .videoIDR:
            let w = UInt32(width)
            let h = UInt32(height)
            let isIdr = (kind == .videoIDR)

            if !mirrorStarted {
                let pullSid = takePullSessionId()?.trimmingCharacters(in: .whitespacesAndNewlines)
                let startErr: String
                if let pullSid, !pullSid.isEmpty {
                    startErr = pullSid.withCString { sidPtr in
                        TetherlyBridge.consumeCString(tetherly_mirror_start(w, h, false, sidPtr))
                    }
                } else {
                    startErr = TetherlyBridge.consumeCString(tetherly_mirror_start(w, h, false, nil))
                }
                if !startErr.isEmpty {
                    let stopBytes = MirrorSocketCodec.encodeDirectiveCommand(.stop, arg: 0)
                    _ = writeExact(fd: clientFd, bytes: stopBytes, nonBlocking: true)
                    onEvent(.error(startErr))
                    return true
                }
                mirrorStarted = true
                onEvent(.streamingStarted)
            }

            let pushed = payload.withUnsafeBufferPointer { buf in
                tetherly_mirror_push_h264(w, h, isIdr, buf.baseAddress, length)
            }
            if pushed {
                frames &+= 1
                if frames == 1 || (frames % 15) == 0 {
                    onFrameCount(frames)
                }
            }

        case .audioPCM:
            guard mirrorStarted else {
                return false
            }
            let audioData = Data(payload.prefix(length))
            if let audio = MirrorSocketCodec.parseAudioPayload(audioData) {
                let pushed = TetherlyBridge.pushMirrorAudio(
                    ptsUs: audio.ptsUs,
                    sampleRate: audio.sampleRate,
                    channels: audio.channels,
                    pcm: audio.pcm
                )
                if pushed {
                    audioFrames &+= 1
                    if audioFrames == 1 || (audioFrames % 15) == 0 {
                        onAudioFrameCount(audioFrames)
                    }
                }
            }
        }

        if mirrorStarted && forwardPendingDirectives(to: clientFd) {
            return true
        }
        return false
    }

    /// Drains pending encoder directives from Rust and transmits 5B commands back to ReplayKit.
    /// Returns `true` if a `stop` directive was issued.
    private func forwardPendingDirectives(to clientFd: Int32) -> Bool {
        var shouldStop = false
        while true {
            let directiveJson = TetherlyBridge.consumeCString(tetherly_mirror_take_directive_json())
            guard !directiveJson.isEmpty,
                  let data = directiveJson.data(using: .utf8),
                  let directive = try? JSONDecoder().decode(EncoderDirective.self, from: data) else {
                break
            }

            if directive.requestIdr {
                _ = writeExact(
                    fd: clientFd,
                    bytes: MirrorSocketCodec.encodeDirectiveCommand(.requestIdr, arg: 1)
                )
            }
            if let bitrateKbps = directive.bitrateKbps {
                _ = writeExact(
                    fd: clientFd,
                    bytes: MirrorSocketCodec.encodeDirectiveCommand(.setBitrateKbps, arg: bitrateKbps)
                )
            }
            if let fps = directive.fps {
                _ = writeExact(
                    fd: clientFd,
                    bytes: MirrorSocketCodec.encodeDirectiveCommand(.setFps, arg: UInt32(fps))
                )
            }
            if let scalePct = directive.scalePct {
                _ = writeExact(
                    fd: clientFd,
                    bytes: MirrorSocketCodec.encodeDirectiveCommand(.setScalePct, arg: UInt32(scalePct))
                )
            }
            if directive.stop {
                _ = writeExact(
                    fd: clientFd,
                    bytes: MirrorSocketCodec.encodeDirectiveCommand(.stop, arg: 0)
                )
                shouldStop = true
                break
            }
        }
        return shouldStop
    }

    private func writeExact(fd: Int32, bytes: [UInt8], nonBlocking: Bool = false) -> Bool {
        writeLock.lock()
        defer { writeLock.unlock() }

        let total = bytes.count
        var offset = 0
        let flags: Int32 = nonBlocking ? MSG_DONTWAIT : 0
        return bytes.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return false }
            while offset < total {
                let n = Darwin.send(fd, base.advanced(by: offset), total - offset, flags)
                if n > 0 {
                    offset += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
    }
}
