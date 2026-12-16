// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

// MARK: - Relay Endpoint Classification

public enum RelayTransportKind: Equatable, Sendable {
    case plaintext
    case tls
}

public struct ParsedRelayEndpoint: Equatable, Sendable {
    public let transport: RelayTransportKind
    public let host: String
    public let port: UInt16
    public let normalizedAddress: String

    public init(transport: RelayTransportKind, host: String, port: UInt16, normalizedAddress: String) {
        self.transport = transport
        self.host = host
        self.port = port
        self.normalizedAddress = normalizedAddress
    }
}

public enum RelayValidationError: Error, Equatable, Sendable {
    case empty
    case containsWhitespace
    case unsupportedScheme
    case invalidPathOrQuery
    case missingHost
    case invalidPort
}

public enum RelayConfigValidation: Equatable, Sendable {
    case valid(transport: RelayTransportKind?)
    case missingAddressAndRelay
    case relayOnlyRequiresDeviceId
    case invalidRelay(RelayValidationError)
}

/// Pure-Swift classifier matching `tetherly-net::relay::RelayEndpoint::parse`.
public enum RelayEndpointClassifier {
    public static let defaultPlainPort: UInt16 = 45721
    public static let defaultTLSPort: UInt16 = 45722
    public static let tlsSchemePrefix = "relay+tls://"

    public static func parse(_ raw: String) -> Result<ParsedRelayEndpoint, RelayValidationError> {
        guard !raw.isEmpty else { return .failure(.empty) }
        if raw.unicodeScalars.contains(where: { CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0) }) {
            return .failure(.containsWhitespace)
        }

        if let range = raw.range(of: tlsSchemePrefix, options: [.anchored]) {
            let authority = String(raw[range.upperBound...])
            return parseAuthority(authority, defaultPort: defaultTLSPort).map { host, port, addr in
                ParsedRelayEndpoint(
                    transport: .tls,
                    host: host,
                    port: port,
                    normalizedAddress: "\(tlsSchemePrefix)\(addr)"
                )
            }
        }

        if raw.contains("://") {
            return .failure(.unsupportedScheme)
        }

        return parseAuthority(raw, defaultPort: defaultPlainPort).map { host, port, addr in
            ParsedRelayEndpoint(
                transport: .plaintext,
                host: host,
                port: port,
                normalizedAddress: addr
            )
        }
    }

    public static func isTLSEndpoint(_ raw: String?) -> Bool {
        guard let raw else { return false }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if case .success(let parsed) = parse(trimmed) {
            return parsed.transport == .tls
        }
        return trimmed.lowercased().hasPrefix(tlsSchemePrefix)
    }

    public static func validateHostConfiguration(
        addrs: [String],
        relayServer: String?,
        deviceId: String?
    ) -> RelayConfigValidation {
        let cleanAddrs = addrs
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let cleanRelay = relayServer?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cleanDeviceId = deviceId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""

        if cleanAddrs.isEmpty && cleanRelay.isEmpty {
            return .missingAddressAndRelay
        }

        guard !cleanRelay.isEmpty else {
            return .valid(transport: nil)
        }

        switch parse(cleanRelay) {
        case .failure(let err):
            return .invalidRelay(err)
        case .success(let parsed):
            if cleanAddrs.isEmpty && cleanDeviceId.isEmpty {
                return .relayOnlyRequiresDeviceId
            }
            return .valid(transport: parsed.transport)
        }
    }

    private static func parseAuthority(
        _ authority: String,
        defaultPort: UInt16
    ) -> Result<(host: String, port: UInt16, normalizedAddress: String), RelayValidationError> {
        guard !authority.isEmpty else { return .failure(.missingHost) }
        if authority.contains("/") || authority.contains("?") || authority.contains("#") || authority.contains("@") {
            return .failure(.invalidPathOrQuery)
        }

        if authority.hasPrefix("[") {
            guard let closeIdx = authority.firstIndex(of: "]") else {
                return .failure(.missingHost)
            }
            let hostStart = authority.index(after: authority.startIndex)
            let host = String(authority[hostStart..<closeIdx]).lowercased()
            guard !host.isEmpty else { return .failure(.missingHost) }
            let rest = String(authority[authority.index(after: closeIdx)...])
            if rest.isEmpty {
                return .success((host, defaultPort, "[\(host)]:\(defaultPort)"))
            }
            guard rest.hasPrefix(":") else { return .failure(.invalidPort) }
            let portStr = String(rest.dropFirst())
            guard let port = UInt16(portStr), port > 0 else {
                return .failure(.invalidPort)
            }
            return .success((host, port, "[\(host)]:\(port)"))
        }

        let firstColon = authority.firstIndex(of: ":")
        let lastColon = authority.lastIndex(of: ":")
        if let firstColon, let lastColon {
            guard firstColon == lastColon else {
                return .failure(.missingHost)
            }
            let host = String(authority[..<lastColon]).lowercased()
            let portStr = String(authority[authority.index(after: lastColon)...])
            guard !host.isEmpty else { return .failure(.missingHost) }
            guard let port = UInt16(portStr), port > 0 else {
                return .failure(.invalidPort)
            }
            return .success((host, port, "\(host):\(port)"))
        }

        let host = authority.lowercased()
        return .success((host, defaultPort, "\(host):\(defaultPort)"))
    }
}

// MARK: - Host Matching, Dedup & Auto-Connect Policies

public struct HostMatchEntry: Equatable, Hashable, Sendable {
    public let id: String
    public let name: String
    public let addrs: [String]
    public let port: UInt16
    public let lastAddr: String?
    public let deviceId: String?
    public let autoConnect: Bool
    public let relayServer: String?

    public init(
        id: String,
        name: String = "",
        addrs: [String],
        port: UInt16 = 45717,
        lastAddr: String? = nil,
        deviceId: String? = nil,
        autoConnect: Bool = false,
        relayServer: String? = nil
    ) {
        self.id = id
        self.name = name
        self.addrs = addrs
        self.port = port
        self.lastAddr = lastAddr
        self.deviceId = deviceId
        self.autoConnect = autoConnect
        self.relayServer = relayServer
    }
}

public enum HostMatchPolicy {
    public static func parseEndpoint(_ raw: String) -> (host: String, port: UInt16?)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("://") else { return nil }

        if trimmed.hasPrefix("[") {
            guard let closeIdx = trimmed.firstIndex(of: "]") else { return nil }
            let hostStart = trimmed.index(after: trimmed.startIndex)
            let host = String(trimmed[hostStart..<closeIdx]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard !host.isEmpty else { return nil }
            let rest = String(trimmed[trimmed.index(after: closeIdx)...]).trimmingCharacters(in: .whitespacesAndNewlines)
            if rest.isEmpty {
                return (host, nil)
            }
            guard rest.hasPrefix(":") else { return nil }
            guard let port = UInt16(rest.dropFirst()), port > 0 else { return nil }
            return (host, port)
        }

        let firstColon = trimmed.firstIndex(of: ":")
        let lastColon = trimmed.lastIndex(of: ":")
        guard let firstColon, let lastColon else {
            return (trimmed.lowercased(), nil)
        }
        if firstColon != lastColon {
            // Unbracketed IPv6 literal without explicit port.
            return (trimmed.lowercased(), nil)
        }
        let host = String(trimmed[..<lastColon]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !host.isEmpty else { return nil }
        guard let port = UInt16(trimmed[trimmed.index(after: lastColon)...]), port > 0 else {
            return nil
        }
        return (host, port)
    }

    public static func matchesEndpoint(_ host: HostMatchEntry, activeAddr: String) -> Bool {
        let cleanActive = activeAddr.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanActive.isEmpty else { return false }

        if let cleanRelay = host.relayServer?.trimmingCharacters(in: .whitespacesAndNewlines),
           !cleanRelay.isEmpty {
            if cleanRelay.caseInsensitiveCompare(cleanActive) == .orderedSame {
                return true
            }
            if case .success(let rParsed) = RelayEndpointClassifier.parse(cleanRelay),
               case .success(let aParsed) = RelayEndpointClassifier.parse(cleanActive),
               rParsed.transport == aParsed.transport,
               rParsed.normalizedAddress == aParsed.normalizedAddress {
                return true
            }
        }

        guard let (activeHost, activePort) = parseEndpoint(cleanActive) else {
            return false
        }

        var candidates = host.addrs
        if let lastAddr = host.lastAddr, !lastAddr.isEmpty {
            candidates.append(lastAddr)
        }

        for rawCandidate in candidates {
            guard let (candHost, candPort) = parseEndpoint(rawCandidate) else { continue }
            guard candHost == activeHost else { continue }
            let effectivePort = candPort ?? host.port
            if activePort == nil || effectivePort == activePort {
                return true
            }
        }
        return false
    }

    public static func hostMatchesActive(
        host: HostMatchEntry,
        activeAddr: String,
        activeHostId: String?,
        allHosts: [HostMatchEntry]
    ) -> Bool {
        let cleanActive = activeAddr.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanActive.isEmpty else { return false }
        guard matchesEndpoint(host, activeAddr: cleanActive) else { return false }

        if let explicitId = activeHostId?.trimmingCharacters(in: .whitespacesAndNewlines),
           !explicitId.isEmpty,
           let explicitTarget = allHosts.first(where: { $0.id == explicitId }),
           matchesEndpoint(explicitTarget, activeAddr: cleanActive) {
            return host.id == explicitId
        }

        let matching = allHosts.filter { matchesEndpoint($0, activeAddr: cleanActive) }
        if matching.count > 1 {
            let owner = matching.first(where: { $0.autoConnect }) ?? matching[0]
            return host.id == owner.id
        }
        return true
    }

    /// Finds an existing saved host matching `deviceId` first, then `(addrs, port)`,
    /// so re-pairing updates in place without duplicates.
    public static func pickExistingHostId(
        existing: [HostMatchEntry],
        deviceId: String?,
        addrs: [String],
        port: UInt16
    ) -> String? {
        if let cleanId = deviceId?.trimmingCharacters(in: .whitespacesAndNewlines),
           !cleanId.isEmpty,
           let matchedById = existing.first(where: {
               $0.deviceId?.trimmingCharacters(in: .whitespacesAndNewlines) == cleanId
           }) {
            return matchedById.id
        }

        let incomingKeys = Set(addrs.compactMap { normalizedEndpointKey($0, defaultPort: port) })
        guard !incomingKeys.isEmpty else { return nil }

        for host in existing {
            let hostKeys = Set(host.addrs.compactMap { normalizedEndpointKey($0, defaultPort: host.port) })
            if !hostKeys.isDisjoint(with: incomingKeys) {
                return host.id
            }
        }
        return nil
    }

    /// Deduplicates a list of hosts by `deviceId` and overlapping `(addrs, port)`, preserving order.
    public static func deduplicateHosts(_ hosts: [HostMatchEntry]) -> [HostMatchEntry] {
        var result: [HostMatchEntry] = []
        var seenDeviceIds = Set<String>()
        var seenEndpoints = Set<String>()

        for host in hosts {
            let devId = host.deviceId?.trimmingCharacters(in: .whitespacesAndNewlines)
            if let devId, !devId.isEmpty {
                if seenDeviceIds.contains(devId) {
                    continue
                }
            }

            let keys = Set(host.addrs.compactMap { normalizedEndpointKey($0, defaultPort: host.port) })
            if !keys.isEmpty && !seenEndpoints.isDisjoint(with: keys) {
                continue
            }

            if let devId, !devId.isEmpty {
                seenDeviceIds.insert(devId)
            }
            seenEndpoints.formUnion(keys)
            result.append(host)
        }
        return result
    }

    private static func normalizedEndpointKey(_ raw: String, defaultPort: UInt16) -> String? {
        guard let (host, explicitPort) = parseEndpoint(raw) else { return nil }
        let effectivePort = explicitPort ?? defaultPort
        return "\(host):\(effectivePort)"
    }
}

public enum AutoConnectPolicy {
    public static func shouldAutoStart(host: HostMatchEntry?, identityPersisted: Bool) -> Bool {
        guard identityPersisted, let host, host.autoConnect else { return false }
        let hasDirect = host.addrs.contains { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        let hasRelay = !(host.relayServer?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
        return hasDirect || hasRelay
    }

    public static func selectAutoConnectHost(
        hosts: [HostMatchEntry],
        identityPersisted: Bool
    ) -> HostMatchEntry? {
        guard identityPersisted else { return nil }
        return hosts.first { shouldAutoStart(host: $0, identityPersisted: true) }
    }

    public static func requiresAuthPinRecovery(errorMessage: String) -> Bool {
        let lower = errorMessage.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !lower.isEmpty else { return false }
        let needles = [
            "revoked",
            "wrong pin",
            "bad pin",
            "peer n_pk changed",
            "pairing failed",
            "mitm",
            "requires trust",
            "re-pair"
        ]
        return needles.contains { lower.contains($0) }
    }
}

// MARK: - PullMirror Consent Policy

public struct PullMirrorCandidate: Equatable, Sendable {
    public let sessionId: String
    public let clientDeviceId: String
    public let allowControl: Bool
    public let timestampMs: UInt64

    public init(
        sessionId: String,
        clientDeviceId: String,
        allowControl: Bool,
        timestampMs: UInt64
    ) {
        self.sessionId = sessionId
        self.clientDeviceId = clientDeviceId
        self.allowControl = allowControl
        self.timestampMs = timestampMs
    }
}

public struct PullMirrorRejection: Equatable, Sendable {
    public let sessionId: String
    public let reason: String

    public init(sessionId: String, reason: String) {
        self.sessionId = sessionId
        self.reason = reason
    }
}

public struct PullMirrorBatchDecision: Equatable, Sendable {
    public let presentRequest: PullMirrorCandidate?
    public let rejections: [PullMirrorRejection]

    public init(presentRequest: PullMirrorCandidate?, rejections: [PullMirrorRejection]) {
        self.presentRequest = presentRequest
        self.rejections = rejections
    }
}

/// Manages PullMirror request batch dedup/superseding, busy auto-reject,
/// and host-switch / disconnect invalidation without prematurely rejecting accepted sessions.
public struct PullMirrorConsentPolicy: Sendable {
    public static let maxTrackedIds = 256

    private var seenOrder: [String] = []
    private var seenSet = Set<String>()
    private var rejectedOrder: [String] = []
    private var rejectedSet = Set<String>()

    public private(set) var presentedRequest: PullMirrorCandidate?
    public private(set) var presentedOriginKey: String?
    public private(set) var acceptedPendingSessionId: String?
    public private(set) var acceptedOriginKey: String?

    public init() {}

    public func isRejectedOrSuperseded(_ sessionId: String) -> Bool {
        let clean = sessionId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return true }
        return rejectedSet.contains(clean)
    }

    public mutating func evaluateIncomingBatch(
        _ requests: [PullMirrorCandidate],
        isConnected: Bool,
        isMirrorBusy: Bool,
        activeOriginKey: String?
    ) -> PullMirrorBatchDecision {
        guard !requests.isEmpty else {
            return PullMirrorBatchDecision(presentRequest: nil, rejections: [])
        }

        if !isConnected {
            for req in requests {
                let sid = req.sessionId.trimmingCharacters(in: .whitespacesAndNewlines)
                if !sid.isEmpty {
                    markRejectedOrSuperseded(sid)
                }
            }
            return PullMirrorBatchDecision(presentRequest: nil, rejections: [])
        }

        var unseenValid: [PullMirrorCandidate] = []
        var batchSeenIds = Set<String>()
        for req in requests {
            let sid = req.sessionId.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !sid.isEmpty,
                  !seenSet.contains(sid),
                  !rejectedSet.contains(sid),
                  !batchSeenIds.contains(sid) else {
                continue
            }
            batchSeenIds.insert(sid)
            unseenValid.append(PullMirrorCandidate(
                sessionId: sid,
                clientDeviceId: req.clientDeviceId,
                allowControl: req.allowControl,
                timestampMs: req.timestampMs
            ))
        }

        guard !unseenValid.isEmpty else {
            return PullMirrorBatchDecision(presentRequest: nil, rejections: [])
        }

        if isMirrorBusy || acceptedPendingSessionId != nil {
            var rejections: [PullMirrorRejection] = []
            for req in unseenValid {
                markRejectedOrSuperseded(req.sessionId)
                rejections.append(PullMirrorRejection(sessionId: req.sessionId, reason: "busy"))
            }
            return PullMirrorBatchDecision(presentRequest: nil, rejections: rejections)
        }

        var rejections: [PullMirrorRejection] = []
        if unseenValid.count > 1 {
            for older in unseenValid.dropLast() {
                markRejectedOrSuperseded(older.sessionId)
                rejections.append(PullMirrorRejection(sessionId: older.sessionId, reason: "superseded"))
            }
        }

        let latest = unseenValid[unseenValid.count - 1]
        if let prevPresented = presentedRequest, prevPresented.sessionId != latest.sessionId {
            markRejectedOrSuperseded(prevPresented.sessionId)
            rejections.append(PullMirrorRejection(sessionId: prevPresented.sessionId, reason: "superseded"))
        }

        markSeen(latest.sessionId)
        presentedRequest = latest
        presentedOriginKey = activeOriginKey
        return PullMirrorBatchDecision(presentRequest: latest, rejections: rejections)
    }

    /// Marks the currently presented request as accepted by the user (step 1 of consent).
    /// Returns the accepted session ID without marking it rejected so queued follow-up requests are unaffected.
    @discardableResult
    public mutating func acceptPresented(id sessionId: String? = nil) -> String? {
        guard let req = presentedRequest else { return nil }
        if let sessionId, req.sessionId != sessionId { return nil }
        acceptedPendingSessionId = req.sessionId
        acceptedOriginKey = presentedOriginKey
        presentedRequest = nil
        presentedOriginKey = nil
        return req.sessionId
    }

    @discardableResult
    public mutating func rejectOrCancel(sessionId: String, reason: String = "rejected") -> PullMirrorRejection? {
        let clean = sessionId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return nil }
        if presentedRequest?.sessionId == clean {
            presentedRequest = nil
            presentedOriginKey = nil
        }
        if acceptedPendingSessionId == clean {
            acceptedPendingSessionId = nil
            acceptedOriginKey = nil
        }
        if rejectedSet.contains(clean) {
            return nil
        }
        markRejectedOrSuperseded(clean)
        return PullMirrorRejection(sessionId: clean, reason: reason)
    }

    /// Consumes the accepted session ID when ReplayKit connects, provided the connection & host still match.
    public mutating func takeAcceptedSessionForBroadcast(
        isConnected: Bool,
        currentOriginKey: String?
    ) -> String? {
        guard isConnected, let sid = acceptedPendingSessionId else { return nil }
        acceptedPendingSessionId = nil
        let origin = acceptedOriginKey
        acceptedOriginKey = nil

        if let origin, !origin.isEmpty, let currentOriginKey, origin != currentOriginKey {
            markRejectedOrSuperseded(sid)
            return nil
        }
        if rejectedSet.contains(sid) {
            return nil
        }
        return sid
    }

    /// Invalidates any pending consent or accepted-but-unstarted broadcast if connection drops or target host changes.
    public mutating func invalidateOnConnectionChange(
        isConnected: Bool,
        activeOriginKey: String?
    ) -> [PullMirrorRejection] {
        var toNotify: [PullMirrorRejection] = []

        if let req = presentedRequest {
            let originChanged = !isConnected || (
                presentedOriginKey != nil &&
                activeOriginKey != nil &&
                presentedOriginKey != activeOriginKey
            )
            if originChanged {
                presentedRequest = nil
                presentedOriginKey = nil
                markRejectedOrSuperseded(req.sessionId)
                if isConnected {
                    toNotify.append(PullMirrorRejection(sessionId: req.sessionId, reason: "superseded"))
                }
            }
        }

        if let sid = acceptedPendingSessionId {
            let originChanged = !isConnected || (
                acceptedOriginKey != nil &&
                activeOriginKey != nil &&
                acceptedOriginKey != activeOriginKey
            )
            if originChanged {
                acceptedPendingSessionId = nil
                acceptedOriginKey = nil
                markRejectedOrSuperseded(sid)
                if isConnected {
                    toNotify.append(PullMirrorRejection(sessionId: sid, reason: "superseded"))
                }
            }
        }

        return toNotify
    }

    public mutating func markRejectedOrSuperseded(_ sessionId: String) {
        let clean = sessionId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        markSeen(clean)
        rememberBounded(clean, order: &rejectedOrder, set: &rejectedSet)
    }

    private mutating func markSeen(_ sessionId: String) {
        rememberBounded(sessionId, order: &seenOrder, set: &seenSet)
    }

    private func rememberBounded(_ id: String, order: inout [String], set: inout Set<String>) {
        guard !set.contains(id) else { return }
        if order.count >= Self.maxTrackedIds {
            let evicted = order.removeFirst()
            set.remove(evicted)
        }
        order.append(id)
        set.insert(id)
    }
}

// MARK: - Pair URI Classifier

public enum PairScanClassification: Equatable, Sendable {
    case pairUri(String)
    case unsupported(String)
}

public enum PairUriValidation: Equatable, Sendable {
    case valid(hasDirectAddrs: Bool, hasRelay: Bool, hasPin: Bool)
    case invalid(String)
}

public enum PairUriClassifier {
    public static func classifyScan(_ raw: String) -> PairScanClassification {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = trimmed.lowercased()
        let prefix = "tetherly://pair"
        guard lower.hasPrefix(prefix) else {
            return .unsupported(trimmed)
        }
        let suffix = lower.dropFirst(prefix.count)
        if suffix.isEmpty || suffix.hasPrefix("?") || suffix.hasPrefix("/") || suffix.hasPrefix("#") {
            return .pairUri(trimmed)
        }
        return .unsupported(trimmed)
    }

    public static func validateUri(_ raw: String) -> PairUriValidation {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return .invalid("配对链接不能为空")
        }
        let withoutFrag = trimmed.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? trimmed
        guard withoutFrag.lowercased().hasPrefix("tetherly://") else {
            return .invalid("链接必须以 tetherly://pair 开头")
        }
        let rest = String(withoutFrag.dropFirst("tetherly://".count))
        let parts = rest.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        let authority = String(parts[0]).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard authority.lowercased() == "pair" else {
            return .invalid("配对链接主机部分必须为 pair")
        }
        guard parts.count == 2, !parts[1].isEmpty else {
            return .invalid("配对链接缺少查询参数")
        }

        let query = String(parts[1])
        var hasDirect = false
        var hasRelay = false
        var hasPin = false

        for item in query.split(separator: "&") where !item.isEmpty {
            let kv = item.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            let rawKey = String(kv[0]).removingPercentEncoding ?? String(kv[0])
            let rawVal = kv.count > 1 ? (String(kv[1]).removingPercentEncoding ?? String(kv[1])) : ""
            let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let val = rawVal.trimmingCharacters(in: .whitespacesAndNewlines)

            switch key {
            case "addrs", "addr":
                let entries = val.split(separator: ",").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
                for entry in entries {
                    if entry.unicodeScalars.contains(where: { CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0) }) {
                        return .invalid("直连地址包含非法空白或控制字符")
                    }
                    hasDirect = true
                }
            case "port":
                if !val.isEmpty {
                    guard let p = UInt16(val), p > 0 else {
                        return .invalid("端口必须在 1..=65535 之间")
                    }
                }
            case "pin":
                if !val.isEmpty {
                    let allowedChars = val.unicodeScalars.allSatisfy {
                        ($0.value >= 0x30 && $0.value <= 0x39) || $0.value == 0x20 || $0.value == 0x2D
                    }
                    let digits = val.unicodeScalars.filter { $0.value >= 0x30 && $0.value <= 0x39 }
                    guard allowedChars, digits.count == 8 else {
                        return .invalid("配对 PIN 必须为 8 位数字")
                    }
                    hasPin = true
                }
            case "relay", "relay_server", "relay_addr":
                if !val.isEmpty {
                    if case .failure = RelayEndpointClassifier.parse(val) {
                        return .invalid("Relay 地址格式无效")
                    }
                    hasRelay = true
                }
            default:
                break
            }
        }

        guard hasDirect || hasRelay else {
            return .invalid("配对链接至少需要包含 addrs 或 relay 地址")
        }
        return .valid(hasDirectAddrs: hasDirect, hasRelay: hasRelay, hasPin: hasPin)
    }
}

// MARK: - Audio Buffer Gate

/// Pure-Swift concurrency-token gate for `RemoteAudioPlayer` ensuring stale
/// `AVAudioPlayerNode` completion callbacks never corrupt `pendingBuffers` across engine rebuilds.
public struct AudioBufferGate: Equatable, Sendable {
    public let maxPendingBuffers: Int
    public private(set) var isRunning: Bool = false
    public private(set) var isMuted: Bool = false
    public private(set) var engineGeneration: UInt64 = 0
    public private(set) var pendingBuffers: Int = 0

    public init(maxPendingBuffers: Int = 6) {
        self.maxPendingBuffers = max(1, maxPendingBuffers)
    }

    public mutating func beginStart() -> Bool {
        guard !isRunning else { return false }
        isRunning = true
        pendingBuffers = 0
        engineGeneration &+= 1
        return true
    }

    public mutating func stop() {
        isRunning = false
        pendingBuffers = 0
        engineGeneration &+= 1
    }

    @discardableResult
    public mutating func advanceEngineGeneration() -> UInt64 {
        pendingBuffers = 0
        engineGeneration &+= 1
        return engineGeneration
    }

    public mutating func setMuted(_ muted: Bool) {
        isMuted = muted
    }

    public var canDecodePacket: Bool {
        isRunning && !isMuted && pendingBuffers < maxPendingBuffers
    }

    /// Reserves a buffer slot and returns the current `engineGeneration` token if scheduling is allowed.
    public mutating func tryReserveScheduleToken() -> UInt64? {
        guard isRunning, !isMuted, pendingBuffers < maxPendingBuffers else {
            return nil
        }
        pendingBuffers += 1
        return engineGeneration
    }

    /// Releases a buffer slot ONLY if `token` matches the active `engineGeneration`.
    public mutating func completeScheduledBuffer(token: UInt64) {
        guard token == engineGeneration, pendingBuffers > 0 else { return }
        pendingBuffers -= 1
    }
}

// MARK: - Network Path Transition Policy

/// Normalized network path signature derived from `NWPath` (or unit-test fixtures).
public struct NetworkPathSignature: Equatable, Sendable {
    public let isSatisfied: Bool
    public let interfaceSummary: String
    public let isExpensive: Bool
    public let isConstrained: Bool

    public init(
        isSatisfied: Bool,
        interfaceSummary: String,
        isExpensive: Bool,
        isConstrained: Bool
    ) {
        self.isSatisfied = isSatisfied
        self.interfaceSummary = Self.normalizeInterfaceSummary(interfaceSummary)
        self.isExpensive = isExpensive
        self.isConstrained = isConstrained
    }

    public static func normalizeInterfaceSummary(_ raw: String) -> String {
        raw
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
            .filter { !$0.isEmpty }
            .joined(separator: ",")
    }
}

/// Pure-Swift value type suppressing the initial `NWPathMonitor` callback and duplicate
/// normalized path updates so `tetherly_on_network_changed()` only fires on genuine transitions.
public struct NetworkPathTransitionPolicy: Equatable, Sendable {
    public private(set) var lastSignature: NetworkPathSignature?

    public init() {}

    public mutating func reset() {
        lastSignature = nil
    }

    /// Evaluates a path callback and returns `true` iff a genuine change occurred after the initial baseline.
    @discardableResult
    public mutating func recordTransition(
        isSatisfied: Bool,
        interfaceSummary: String,
        isExpensive: Bool,
        isConstrained: Bool
    ) -> Bool {
        recordTransition(
            NetworkPathSignature(
                isSatisfied: isSatisfied,
                interfaceSummary: interfaceSummary,
                isExpensive: isExpensive,
                isConstrained: isConstrained
            )
        )
    }

    /// Evaluates a path signature and returns `true` iff a genuine change occurred after the initial baseline.
    @discardableResult
    public mutating func recordTransition(_ signature: NetworkPathSignature) -> Bool {
        let normalized = NetworkPathSignature(
            isSatisfied: signature.isSatisfied,
            interfaceSummary: signature.interfaceSummary,
            isExpensive: signature.isExpensive,
            isConstrained: signature.isConstrained
        )
        guard let previous = lastSignature else {
            lastSignature = normalized
            return false
        }
        guard previous != normalized else {
            return false
        }
        lastSignature = normalized
        return true
    }
}
