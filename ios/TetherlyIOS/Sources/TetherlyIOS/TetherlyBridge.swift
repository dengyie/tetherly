// SPDX-License-Identifier: Apache-2.0 OR MIT

import CTetherlyMobile
import Darwin
import Foundation
import UIKit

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

public struct H264PackedFrame: Sendable {
    public let generation: UInt64
    public let sequence: UInt64
    public let width: UInt32
    public let height: UInt32
    public let isIDR: Bool
    public let isH264: Bool
    public let discontinuity: Bool
    public let annexB: Data
}

/// Thread-safe bridge between SwiftUI / VideoToolbox / ReplayKit and the Rust C-ABI (`tetherly_mobile.h`).
@MainActor
public final class TetherlyBridge: ObservableObject {
    public static let appGroupID = "group.app.tetherly.shared"
    public static let broadcastExtensionBundleID = "app.tetherly.ios.BroadcastUpload"
    public static let mirrorSocketFileName = "mirror.sock"

    @Published public private(set) var initialized = false
    @Published public private(set) var initError: String?
    @Published public private(set) var connectionState: TetherlyConnectionState = .idle
    @Published public private(set) var connectedPeer: String = ""
    @Published public private(set) var lastError: String = ""
    @Published public private(set) var activeAddr: String = ""
    @Published public private(set) var routeKind: String = ""
    @Published public private(set) var peerPlatform: String = ""
    @Published public private(set) var hosts: [SavedHost] = []

    @Published public private(set) var rdState: TetherlyRDState = .idle
    @Published public private(set) var rdLastError: String = ""
    @Published public private(set) var rdScreenWidth: UInt32 = 0
    @Published public private(set) var rdScreenHeight: UInt32 = 0
    @Published public private(set) var displaysSnapshot: DisplaysSnapshot?

    @Published public private(set) var mirrorState: TetherlyMirrorState = .idle
    @Published public private(set) var mirrorLastError: String = ""
    @Published public private(set) var mirrorFrameCount: UInt64 = 0
    @Published public private(set) var pendingPullMirrorRequests: [PullMirrorRequest] = []
    @Published public private(set) var receivedFiles: [ReceivedFile] = []

    @Published public var clipboardSyncEnabled = true

    private var lastSyncedClipboard: String = ""
    private let cleanup = BridgeCleanup()

    private final class BridgeCleanup: @unchecked Sendable {
        private let lock = NSLock()
        private var pollTimer: Timer?
        private var mirrorServer: MirrorSocketServer?
        private var pasteboardObserver: NSObjectProtocol?
        private var pendingPullSessionId: String?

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

        func setPendingPullSessionId(_ sid: String?) {
            lock.lock()
            pendingPullSessionId = sid
            lock.unlock()
        }

        func takePendingPullSessionId() -> String? {
            lock.lock()
            let sid = pendingPullSessionId
            pendingPullSessionId = nil
            lock.unlock()
            return sid
        }

        func clearPendingPullSessionIdIfMatches(_ sid: String) {
            lock.lock()
            if pendingPullSessionId == sid {
                pendingPullSessionId = nil
            }
            lock.unlock()
        }

        func teardown() {
            lock.lock()
            let timer = pollTimer
            pollTimer = nil
            let server = mirrorServer
            mirrorServer = nil
            let obs = pasteboardObserver
            pasteboardObserver = nil
            pendingPullSessionId = nil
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
        }
    }

    public init() {}

    deinit {
        cleanup.teardown()
    }

    // MARK: - Lifecycle & Persistence

    public func initialize() {
        guard !initialized else { return }

        let docsURL = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let dataDir = docsURL.appendingPathComponent("tetherly", isDirectory: true)
        try? FileManager.default.createDirectory(at: dataDir, withIntermediateDirectories: true)

        let deviceName = UIDevice.current.name.isEmpty ? "iPhone" : UIDevice.current.name
        let err = dataDir.path.withCString { dirPtr in
            deviceName.withCString { namePtr in
                "ios".withCString { platPtr in
                    Self.consumeCString(tetherly_init(dirPtr, namePtr, platPtr))
                }
            }
        }

        if err.isEmpty {
            initialized = true
            initError = nil
            reloadHosts()
            startClipboardObserver()
            startPolling()
            startMirrorSocketServer()
        } else {
            initError = err
        }
    }

    public func reloadHosts() {
        let json = Self.consumeCString(tetherly_list_hosts())
        guard let data = json.data(using: .utf8), !json.isEmpty else {
            hosts = []
            return
        }
        do {
            hosts = try JSONDecoder().decode([SavedHost].self, from: data)
        } catch {
            lastError = "解析主机列表失败: \(error.localizedDescription)"
        }
    }

    public func parsePairUri(_ uri: String) -> PairUri? {
        let json = uri.withCString { ptr in
            Self.consumeCString(tetherly_parse_pair_uri(ptr))
        }
        guard let data = json.data(using: .utf8), !json.isEmpty else { return nil }
        return try? JSONDecoder().decode(PairUri.self, from: data)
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
            reloadHosts()
        }
        return err
    }

    @discardableResult
    public func deleteHost(id: String) -> String {
        let err = id.withCString { ptr in
            Self.consumeCString(tetherly_delete_host(ptr))
        }
        if err.isEmpty {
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
        let err = json.withCString { hostPtr in
            cleanPin.withCString { pinPtr in
                Self.consumeCString(tetherly_attach_host(hostPtr, pinPtr))
            }
        }
        refreshStatus()
        return err
    }

    public func detach() {
        tetherly_detach()
        refreshStatus()
    }

    // MARK: - Clipboard & PullMirror

    @discardableResult
    public func sendClipboardText(_ text: String) -> Bool {
        guard !text.isEmpty else { return false }
        lastSyncedClipboard = text
        return text.withCString { ptr in
            tetherly_send_clip(ptr)
        }
    }

    public func acceptPullMirrorRequest(id: String) {
        cleanup.setPendingPullSessionId(id)
        pendingPullMirrorRequests.removeAll { $0.sessionId == id }
    }

    public func dismissPullMirrorRequest(id: String, reason: String = "rejected") {
        cleanup.clearPendingPullSessionIdIfMatches(id)
        _ = id.withCString { sidPtr in
            reason.withCString { reasonPtr in
                tetherly_reject_pull_mirror(sidPtr, reasonPtr)
            }
        }
        pendingPullMirrorRequests.removeAll { $0.sessionId == id }
    }

    public func dismissReceivedFile(id: String) {
        receivedFiles.removeAll { $0.id == id }
    }

    // MARK: - Remote Desktop (Phone -> Desktop)

    @discardableResult
    public func startRemoteDesktop(preset: String = "auto") -> String {
        let err = preset.withCString { ptr in
            Self.consumeCString(tetherly_rd_start(ptr))
        }
        refreshStatus()
        return err
    }

    public func stopRemoteDesktop() {
        tetherly_rd_stop()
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

        guard let ptr = bytes.ptr, bytes.len > 28 else {
            return nil
        }

        let buf = UnsafeBufferPointer(start: ptr, count: bytes.len)
        let gen = readUInt64LE(buf, offset: 0)
        let seq = readUInt64LE(buf, offset: 8)
        let w = readUInt32LE(buf, offset: 16)
        let h = readUInt32LE(buf, offset: 20)
        let flags = readUInt32LE(buf, offset: 24)
        let annexB = Data(bytes: ptr.advanced(by: 28), count: bytes.len - 28)

        return H264PackedFrame(
            generation: gen,
            sequence: seq,
            width: w,
            height: h,
            isIDR: (flags & 1) != 0,
            isH264: (flags & 2) != 0,
            discontinuity: (flags & 4) != 0,
            annexB: annexB
        )
    }

    // MARK: - Reverse Screen Mirror (Phone -> Desktop)

    public func stopMirror() {
        tetherly_mirror_stop()
        refreshStatus()
    }

    // MARK: - App Group Unix Domain Socket Server

    public func startMirrorSocketServer() {
        guard cleanup.getMirrorServer() == nil else { return }
        guard let containerURL = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: Self.appGroupID
        ) else {
            mirrorLastError = "未配置 App Group (\(Self.appGroupID))"
            return
        }

        let sockPath = containerURL.appendingPathComponent(Self.mirrorSocketFileName).path
        let server = MirrorSocketServer(
            socketPath: sockPath,
            takePullSessionId: { [cleanup] in
                cleanup.takePendingPullSessionId()
            },
            onFrameCount: { [weak self] frameCount in
                Task { @MainActor [weak self] in
                    self?.mirrorFrameCount = frameCount
                }
            },
            onStateChange: { [weak self] errMsg in
                Task { @MainActor [weak self] in
                    if let errMsg, !errMsg.isEmpty {
                        self?.mirrorLastError = errMsg
                    }
                    self?.refreshStatus()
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
        guard clipboardSyncEnabled, connectionState == .connected else { return }
        guard let text = UIPasteboard.general.string,
              !text.isEmpty,
              text != lastSyncedClipboard else {
            return
        }
        _ = sendClipboardText(text)
    }

    private func startPolling() {
        let timer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshStatus()
            }
        }
        cleanup.setPollTimer(timer)
    }

    public func refreshStatus() {
        connectionState = TetherlyConnectionState(rawValue: tetherly_state()) ?? .error
        connectedPeer = Self.consumeCString(tetherly_connected_peer())
        lastError = Self.consumeCString(tetherly_last_error())
        activeAddr = Self.consumeCString(tetherly_active_addr())
        routeKind = Self.consumeCString(tetherly_route_kind())
        peerPlatform = Self.consumeCString(tetherly_peer_platform())

        rdState = TetherlyRDState(rawValue: tetherly_rd_state()) ?? .error
        rdLastError = Self.consumeCString(tetherly_rd_last_error())
        let packedSize = tetherly_rd_screen_size()
        rdScreenWidth = UInt32(truncatingIfNeeded: packedSize >> 32)
        rdScreenHeight = UInt32(truncatingIfNeeded: packedSize & 0xFFFF_FFFF)

        let displaysJson = Self.consumeCString(tetherly_rd_displays_json())
        if !displaysJson.isEmpty, let data = displaysJson.data(using: .utf8) {
            displaysSnapshot = try? JSONDecoder().decode(DisplaysSnapshot.self, from: data)
        } else if rdState == .idle {
            displaysSnapshot = nil
        }

        mirrorState = TetherlyMirrorState(rawValue: tetherly_mirror_state()) ?? .error
        let mErr = Self.consumeCString(tetherly_mirror_last_error())
        if !mErr.isEmpty {
            mirrorLastError = mErr
        } else if mirrorState != .error {
            mirrorLastError = ""
        }

        if connectionState == .connected {
            pollInboundClipboard()
            pollPullMirrorRequests()
            pollReceivedFiles()
        }
    }

    private func pollInboundClipboard() {
        guard clipboardSyncEnabled else { return }
        let clipsJson = Self.consumeCString(tetherly_take_clips_json())
        guard !clipsJson.isEmpty,
              let data = clipsJson.data(using: .utf8),
              let clips = try? JSONDecoder().decode([String].self, from: data),
              let latest = clips.last,
              !latest.isEmpty,
              latest != lastSyncedClipboard else {
            return
        }
        lastSyncedClipboard = latest
        UIPasteboard.general.string = latest
    }

    private func pollPullMirrorRequests() {
        let reqsJson = Self.consumeCString(tetherly_take_pull_mirror_requests_json())
        guard !reqsJson.isEmpty,
              let data = reqsJson.data(using: .utf8),
              let reqs = try? JSONDecoder().decode([PullMirrorRequest].self, from: data) else {
            return
        }
        for req in reqs where !pendingPullMirrorRequests.contains(where: { $0.sessionId == req.sessionId }) {
            pendingPullMirrorRequests.append(req)
        }
        if let latest = pendingPullMirrorRequests.last {
            cleanup.setPendingPullSessionId(latest.sessionId)
        }
    }

    private func pollReceivedFiles() {
        let filesJson = Self.consumeCString(tetherly_take_received_files_json())
        guard !filesJson.isEmpty,
              let data = filesJson.data(using: .utf8),
              let files = try? JSONDecoder().decode([ReceivedFile].self, from: data) else {
            return
        }
        for file in files where !receivedFiles.contains(where: { $0.id == file.id }) {
            receivedFiles.append(file)
        }
    }

    public nonisolated static func consumeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String {
        guard let ptr else { return "" }
        defer { tetherly_string_free(ptr) }
        return String(cString: ptr)
    }

    private nonisolated static func readUInt32LE(_ buf: UnsafeBufferPointer<UInt8>, offset: Int) -> UInt32 {
        UInt32(buf[offset])
            | (UInt32(buf[offset + 1]) << 8)
            | (UInt32(buf[offset + 2]) << 16)
            | (UInt32(buf[offset + 3]) << 24)
    }

    private nonisolated static func readUInt64LE(_ buf: UnsafeBufferPointer<UInt8>, offset: Int) -> UInt64 {
        let lo = UInt64(readUInt32LE(buf, offset: offset))
        let hi = UInt64(readUInt32LE(buf, offset: offset + 4))
        return lo | (hi << 32)
    }
}

// MARK: - App Group Unix Domain Socket Server

/// Background POSIX `AF_UNIX` stream socket server receiving `[u32le len][u8 is_idr][u16le w][u16le h][annex_b]`
/// frames from the ReplayKit Broadcast Upload Extension and pushing directly into `tetherly_mirror_push_h264`.
private final class MirrorSocketServer {
    private static let maxFrameBytes = 16 * 1024 * 1024

    private let socketPath: String
    private let queue = DispatchQueue(label: "app.tetherly.ios.mirror-sock", qos: .userInteractive)
    private let takePullSessionId: @Sendable () -> String?
    private let onFrameCount: @Sendable (UInt64) -> Void
    private let onStateChange: @Sendable (String?) -> Void

    private var serverFd: Int32 = -1
    private var running = false

    init(
        socketPath: String,
        takePullSessionId: @escaping @Sendable () -> String?,
        onFrameCount: @escaping @Sendable (UInt64) -> Void,
        onStateChange: @escaping @Sendable (String?) -> Void
    ) {
        self.socketPath = socketPath
        self.takePullSessionId = takePullSessionId
        self.onFrameCount = onFrameCount
        self.onStateChange = onStateChange
    }

    func start() {
        queue.async { [weak self] in
            self?.runAcceptLoop()
        }
    }

    func stop() {
        running = false
        let fd = serverFd
        serverFd = -1
        if fd >= 0 {
            Darwin.close(fd)
        }
        Darwin.unlink(socketPath)
    }

    private func runAcceptLoop() {
        Darwin.signal(SIGPIPE, SIG_IGN)
        Darwin.unlink(socketPath)

        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            onStateChange("创建 mirror.sock 失败: errno=\(errno)")
            return
        }

        var addr = sockaddr_un()
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        addr.sun_family = sa_family_t(AF_UNIX)

        let pathBytes = Array(socketPath.utf8)
        let maxSunPath = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxSunPath else {
            Darwin.close(fd)
            onStateChange("App Group socket 路径过长")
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
            onStateChange("绑定 mirror.sock 失败: errno=\(err)")
            return
        }

        guard Darwin.listen(fd, 4) == 0 else {
            let err = errno
            Darwin.close(fd)
            onStateChange("监听 mirror.sock 失败: errno=\(err)")
            return
        }

        serverFd = fd
        running = true

        while running {
            let clientFd = Darwin.accept(fd, nil, nil)
            if clientFd < 0 {
                if errno == EINTR { continue }
                break
            }
            var noSigPipe: Int32 = 1
            Darwin.setsockopt(
                clientFd,
                SOL_SOCKET,
                SO_NOSIGPIPE,
                &noSigPipe,
                socklen_t(MemoryLayout<Int32>.size)
            )
            handleClient(clientFd)
            Darwin.close(clientFd)
        }
    }

    private func handleClient(_ clientFd: Int32) {
        var header = [UInt8](repeating: 0, count: 9)
        var payload = [UInt8]()
        var mirrorStarted = false
        var frames: UInt64 = 0

        defer {
            if mirrorStarted {
                tetherly_mirror_stop()
                onStateChange(nil)
            }
        }

        while running {
            guard readExact(fd: clientFd, into: &header, count: 9) else {
                break
            }

            let len = Int(UInt32(header[0])
                | (UInt32(header[1]) << 8)
                | (UInt32(header[2]) << 16)
                | (UInt32(header[3]) << 24))
            let isIdr = header[4] != 0
            let w = UInt32(UInt16(header[5]) | (UInt16(header[6]) << 8))
            let h = UInt32(UInt16(header[7]) | (UInt16(header[8]) << 8))

            guard len > 0, len <= Self.maxFrameBytes, w > 0, h > 0 else {
                break
            }

            if payload.count < len {
                payload = [UInt8](repeating: 0, count: len)
            }
            guard readExact(fd: clientFd, into: &payload, count: len) else {
                break
            }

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
                    onStateChange(startErr)
                    break
                }
                mirrorStarted = true
                onStateChange(nil)
            }

            _ = payload.withUnsafeBufferPointer { buf in
                tetherly_mirror_push_h264(w, h, isIdr, buf.baseAddress, len)
            }

            frames &+= 1
            if frames == 1 || (frames % 15) == 0 {
                onFrameCount(frames)
            }

            let directiveJson = TetherlyBridge.consumeCString(tetherly_mirror_take_directive_json())
            if !directiveJson.isEmpty,
               let data = directiveJson.data(using: .utf8),
               let directive = try? JSONDecoder().decode(EncoderDirective.self, from: data),
               directive.stop {
                break
            }
        }
    }

    private func readExact(fd: Int32, into buffer: inout [UInt8], count: Int) -> Bool {
        var offset = 0
        while offset < count {
            let n = buffer.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return -1 }
                return Darwin.recv(fd, base.advanced(by: offset), count - offset, 0)
            }
            if n > 0 {
                offset += n
            } else if n == 0 {
                return false
            } else if errno == EINTR {
                continue
            } else {
                return false
            }
        }
        return true
    }
}
