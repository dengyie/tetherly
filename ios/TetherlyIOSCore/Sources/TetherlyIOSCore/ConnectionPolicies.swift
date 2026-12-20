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

    /// Upgrades a user-entered relay address (or invalid scheme like `http://` / `https://`)
    /// to `relay+tls://`, rewriting the default plaintext port `:45721` to `:45722`.
    public static func upgradeToTLSEndpoint(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let authority: String
        if let schemeRange = trimmed.range(of: "://") {
            authority = String(trimmed[schemeRange.upperBound...])
                .trimmingCharacters(in: .whitespacesAndNewlines)
        } else {
            authority = trimmed
        }

        guard !authority.isEmpty else {
            return "\(tlsSchemePrefix)relay.example.com:\(defaultTLSPort)"
        }

        switch parseAuthority(authority, defaultPort: defaultTLSPort) {
        case .success(let parsed):
            let upgradedPort = (parsed.port == defaultPlainPort) ? defaultTLSPort : parsed.port
            let hostPart = parsed.host.contains(":") ? "[\(parsed.host)]" : parsed.host
            return "\(tlsSchemePrefix)\(hostPart):\(upgradedPort)"
        case .failure:
            return "\(tlsSchemePrefix)\(authority)"
        }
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
        if authority.unicodeScalars.contains(where: { CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0) }) {
            return .failure(.containsWhitespace)
        }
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

    /// Preserves an existing host's `lastAddr` across host edits or re-pairing
    /// whenever it still matches one of `(newAddrs, newPort)`.
    public static func preservedLastAddr(
        existingLastAddr: String?,
        newAddrs: [String],
        newPort: UInt16
    ) -> String? {
        guard let rawLast = existingLastAddr?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawLast.isEmpty,
              let (lastHost, lastPort) = parseEndpoint(rawLast) else {
            return nil
        }
        let effectiveLastPort = lastPort ?? newPort
        for rawCand in newAddrs {
            guard let (candHost, candPort) = parseEndpoint(rawCand) else { continue }
            let effectiveCandPort = candPort ?? newPort
            if candHost == lastHost && effectiveCandPort == effectiveLastPort {
                return rawLast
            }
        }
        return nil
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
            "pin required",
            "invalid pin",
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

    /// Splits manual host-form address text across commas, semicolons, and whitespace.
    public static func splitAddresses(_ raw: String) -> [String] {
        raw.components(separatedBy: CharacterSet(charactersIn: ",; \n\t"))
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
    }

    /// Returns `true` if a URI string contains a non-empty `relay_token` query parameter.
    public static func containsRelayTokenParameter(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let withoutFrag = trimmed.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? trimmed
        let parts = withoutFrag.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[1].isEmpty else { return false }
        for item in parts[1].split(separator: "&") where !item.isEmpty {
            let kv = item.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            let rawKey = String(kv[0]).removingPercentEncoding ?? String(kv[0])
            let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard key == "relay_token" else { continue }
            let rawVal = kv.count > 1 ? (String(kv[1]).removingPercentEncoding ?? String(kv[1])) : ""
            if !rawVal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return true
            }
        }
        return false
    }
}

// MARK: - Audio Buffer Gate

/// Pure-Swift concurrency-token gate for `RemoteAudioPlayer` ensuring stale
/// `AVAudioPlayerNode` completion callbacks never corrupt `pendingBuffers` across engine rebuilds,
/// and audio session interruptions pause packet decoding cleanly.
public struct AudioBufferGate: Equatable, Sendable {
    public let maxPendingBuffers: Int
    public private(set) var isRunning: Bool = false
    public private(set) var isMuted: Bool = false
    public private(set) var isInterrupted: Bool = false
    public private(set) var engineGeneration: UInt64 = 0
    public private(set) var pendingBuffers: Int = 0

    public init(maxPendingBuffers: Int = 6) {
        self.maxPendingBuffers = max(1, maxPendingBuffers)
    }

    public mutating func beginStart() -> Bool {
        guard !isRunning else { return false }
        isRunning = true
        isInterrupted = false
        pendingBuffers = 0
        engineGeneration &+= 1
        return true
    }

    public mutating func stop() {
        isRunning = false
        isInterrupted = false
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

    public mutating func beginInterruption() {
        isInterrupted = true
    }

    public mutating func endInterruption() {
        isInterrupted = false
    }

    public var canDecodePacket: Bool {
        isRunning && !isMuted && !isInterrupted && pendingBuffers < maxPendingBuffers
    }

    /// Reserves a buffer slot and returns the current `engineGeneration` token if scheduling is allowed.
    public mutating func tryReserveScheduleToken() -> UInt64? {
        guard isRunning, !isMuted, !isInterrupted, pendingBuffers < maxPendingBuffers else {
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

// MARK: - Remote Desktop Reconnect Policy

/// Bounded exponential-backoff auto-reconnect policy for `RemoteDesktopView`.
/// Mirrors Android's `RdReconnectPolicy`: retries `RD_ERROR (4)` only while the control
/// session is connected (`STATE_CONNECTED (2)`), pausing without burning attempts if offline,
/// and skipping permanent `"rejected"`/`"denied"` failures (while retrying `"busy"`).
public struct RdReconnectPolicy: Equatable, Sendable {
    public static let rdIdle: Int32 = 0
    public static let rdConnecting: Int32 = 1
    public static let rdStreaming: Int32 = 2
    public static let rdControlling: Int32 = 3
    public static let rdError: Int32 = 4
    public static let sessionConnected: Int32 = 2

    public static let defaultMaxAttempts = 5
    public static let defaultBaseDelayMs: UInt64 = 1_000
    public static let defaultMaxDelayMs: UInt64 = 16_000

    public let maxAutoAttempts: Int
    public let baseDelayMs: UInt64
    public let maxDelayMs: UInt64

    public private(set) var attempts: Int = 0
    private var scheduledRetryAtMs: UInt64?

    public init(
        maxAutoAttempts: Int = defaultMaxAttempts,
        baseDelayMs: UInt64 = defaultBaseDelayMs,
        maxDelayMs: UInt64 = defaultMaxDelayMs
    ) {
        self.maxAutoAttempts = max(0, maxAutoAttempts)
        self.baseDelayMs = max(1, baseDelayMs)
        self.maxDelayMs = max(self.baseDelayMs, maxDelayMs)
    }

    public static func isRetryableError(_ error: String) -> Bool {
        let trimmed = error.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return true }
        let lower = trimmed.lowercased()
        if lower.contains("busy") { return true }
        if lower.contains("rejected") || lower.contains("denied") {
            return false
        }
        return true
    }

    public func nextBackoffMs(attemptIndex: Int) -> UInt64 {
        let safeIdx = min(max(attemptIndex, 0), 10)
        let raw = baseDelayMs &* (UInt64(1) << UInt64(safeIdx))
        return min(raw, maxDelayMs)
    }

    public mutating func onStreamingConnected() {
        attempts = 0
        scheduledRetryAtMs = nil
    }

    public mutating func resetForManualRetry() {
        attempts = 0
        scheduledRetryAtMs = nil
    }

    public var isExhausted: Bool {
        attempts >= maxAutoAttempts
    }

    public var isPendingRetry: Bool {
        scheduledRetryAtMs != nil
    }

    public func pendingDelayMs(nowMs: UInt64) -> UInt64? {
        guard let target = scheduledRetryAtMs else { return nil }
        return target > nowMs ? (target - nowMs) : 0
    }

    /// Evaluates whether a reconnect should happen at `nowMs`.
    /// Returns `true` only once per scheduled attempt when the backoff deadline has elapsed.
    @discardableResult
    public mutating func evaluate(
        rdState: Int32,
        controlSessionState: Int32,
        rdError: String,
        nowMs: UInt64
    ) -> Bool {
        if rdState == Self.rdStreaming || rdState == Self.rdControlling {
            onStreamingConnected()
            return false
        }
        if rdState != Self.rdError || controlSessionState != Self.sessionConnected {
            scheduledRetryAtMs = nil
            return false
        }
        if !Self.isRetryableError(rdError) || attempts >= maxAutoAttempts {
            scheduledRetryAtMs = nil
            return false
        }
        guard let deadline = scheduledRetryAtMs else {
            scheduledRetryAtMs = nowMs + nextBackoffMs(attemptIndex: attempts)
            return false
        }
        if nowMs < deadline {
            return false
        }
        scheduledRetryAtMs = nil
        attempts += 1
        return true
    }
}

// MARK: - Clipboard Sync Gate (iOS 16+ Pasteboard Alert Guard)

/// Pure-Swift gate preventing repeated `UIPasteboard.general.string` reads on iOS 16+
/// (which trigger system "Allow Paste" prompts) unless `changeCount` changed and `hasStrings` is true.
public struct ClipboardSyncGate: Equatable, Sendable {
    public private(set) var lastObservedChangeCount: Int?
    public private(set) var lastSyncedText: String = ""
    public private(set) var suppressedLocalText: String?

    public init(lastObservedChangeCount: Int? = nil) {
        self.lastObservedChangeCount = lastObservedChangeCount
    }

    public mutating func primeBaseline(changeCount: Int) {
        lastObservedChangeCount = changeCount
    }

    public mutating func shouldReadLocalPasteboard(
        enabled: Bool,
        isConnected: Bool,
        changeCount: Int,
        hasStrings: Bool
    ) -> Bool {
        guard enabled, isConnected else { return false }
        if let last = lastObservedChangeCount, last == changeCount {
            return false
        }
        lastObservedChangeCount = changeCount
        return hasStrings
    }

    public mutating func recordAppWrite(text: String, newChangeCount: Int) {
        lastObservedChangeCount = newChangeCount
        lastSyncedText = text
    }

    public mutating func recordSuppressedCopy(text: String, newChangeCount: Int) {
        suppressedLocalText = text
        lastSyncedText = text
        lastObservedChangeCount = newChangeCount
    }

    public mutating func acceptOutboundText(_ text: String, localDeviceId: String) -> Bool {
        guard !text.isEmpty else { return false }
        if !localDeviceId.isEmpty && text == localDeviceId {
            return false
        }
        if let suppressed = suppressedLocalText, text == suppressed {
            return false
        }
        suppressedLocalText = nil
        guard text != lastSyncedText else {
            return false
        }
        lastSyncedText = text
        return true
    }

    public mutating func shouldApplyInboundText(_ text: String, enabled: Bool) -> Bool {
        guard enabled, !text.isEmpty, text != lastSyncedText else {
            return false
        }
        return true
    }
}

// MARK: - Remote Desktop Settings Normalizer & UserDefaults Store

public struct RemoteDesktopSettings: Equatable, Sendable {
    public var preset: String
    public var sensitivity: Double
    public var naturalScroll: Bool
    public var audioVolume: Float
    public var autoLandscape: Bool

    public init(
        preset: String = RemoteDesktopSettingsNormalizer.defaultPreset,
        sensitivity: Double = RemoteDesktopSettingsNormalizer.defaultSensitivity,
        naturalScroll: Bool = true,
        audioVolume: Float = RemoteDesktopSettingsNormalizer.defaultVolume,
        autoLandscape: Bool = true
    ) {
        self.preset = preset
        self.sensitivity = sensitivity
        self.naturalScroll = naturalScroll
        self.audioVolume = audioVolume
        self.autoLandscape = autoLandscape
    }
}

public enum RemoteDesktopSettingsNormalizer {
    public static let defaultPreset = "auto"
    public static let validPresets: Set<String> = [
        "auto", "ultra_smooth", "smooth", "balanced", "sharp", "lossless"
    ]
    public static let minSensitivity: Double = 0.4
    public static let maxSensitivity: Double = 2.5
    public static let defaultSensitivity: Double = 1.0
    public static let defaultVolume: Float = 1.0

    public static func normalizePreset(_ raw: String?) -> String {
        let clean = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        return validPresets.contains(clean) ? clean : defaultPreset
    }

    public static func clampSensitivity(_ value: Double) -> Double {
        guard value.isFinite else { return defaultSensitivity }
        return min(max(value, minSensitivity), maxSensitivity)
    }

    public static func clampVolume(_ value: Float) -> Float {
        guard value.isFinite else { return defaultVolume }
        return min(max(value, 0.0), 1.0)
    }

    public static func normalize(_ settings: RemoteDesktopSettings) -> RemoteDesktopSettings {
        RemoteDesktopSettings(
            preset: normalizePreset(settings.preset),
            sensitivity: clampSensitivity(settings.sensitivity),
            naturalScroll: settings.naturalScroll,
            audioVolume: clampVolume(settings.audioVolume),
            autoLandscape: settings.autoLandscape
        )
    }
}

public enum RemoteDesktopSettingsStore {
    public static let presetKey = "tetherly.rd.preset"
    public static let sensitivityKey = "tetherly.rd.sensitivity"
    public static let naturalScrollKey = "tetherly.rd.natural_scroll"
    public static let audioVolumeKey = "tetherly.rd.audio_volume"
    public static let autoLandscapeKey = "tetherly.rd.auto_landscape"
    public static let audioEnabledKey = "tetherly.rd.audio_enabled"

    public static func load(from defaults: UserDefaults = .standard) -> RemoteDesktopSettings {
        let rawPreset = defaults.string(forKey: presetKey)
        let rawSensitivity = defaults.object(forKey: sensitivityKey) != nil
            ? defaults.double(forKey: sensitivityKey)
            : RemoteDesktopSettingsNormalizer.defaultSensitivity
        let naturalScroll = defaults.object(forKey: naturalScrollKey) != nil
            ? defaults.bool(forKey: naturalScrollKey)
            : true
        let rawVolume = defaults.object(forKey: audioVolumeKey) != nil
            ? defaults.float(forKey: audioVolumeKey)
            : RemoteDesktopSettingsNormalizer.defaultVolume
        let autoLandscape = defaults.object(forKey: autoLandscapeKey) != nil
            ? defaults.bool(forKey: autoLandscapeKey)
            : true

        return RemoteDesktopSettingsNormalizer.normalize(RemoteDesktopSettings(
            preset: rawPreset ?? RemoteDesktopSettingsNormalizer.defaultPreset,
            sensitivity: rawSensitivity,
            naturalScroll: naturalScroll,
            audioVolume: rawVolume,
            autoLandscape: autoLandscape
        ))
    }

    public static func save(_ settings: RemoteDesktopSettings, to defaults: UserDefaults = .standard) {
        let normalized = RemoteDesktopSettingsNormalizer.normalize(settings)
        defaults.set(normalized.preset, forKey: presetKey)
        defaults.set(normalized.sensitivity, forKey: sensitivityKey)
        defaults.set(normalized.naturalScroll, forKey: naturalScrollKey)
        defaults.set(normalized.audioVolume, forKey: audioVolumeKey)
        defaults.set(normalized.autoLandscape, forKey: autoLandscapeKey)
    }

    public static func loadAudioEnabled(from defaults: UserDefaults = .standard) -> Bool {
        defaults.object(forKey: audioEnabledKey) != nil
            ? defaults.bool(forKey: audioEnabledKey)
            : true
    }

    public static func saveAudioEnabled(_ enabled: Bool, to defaults: UserDefaults = .standard) {
        defaults.set(enabled, forKey: audioEnabledKey)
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

// MARK: - Video Display Lifecycle Gate

/// Pure-Swift background/foreground lifecycle gate for `VideoDisplayView`.
/// Prevents hardware H.264 `AVSampleBufferDisplayLayer` enqueues while the app
/// is inactive/backgrounded under `UIBackgroundModes: audio` and ensures a single
/// flush + IDR recovery pass on foreground resume.
public struct VideoDisplayLifecycleGate: Equatable, Sendable {
    public private(set) var isRunning: Bool = false
    public private(set) var isPausedForBackground: Bool = false
    public private(set) var needsRecoveryOnResume: Bool = false

    public init() {}

    public var canEnqueueVideo: Bool {
        isRunning && !isPausedForBackground
    }

    public mutating func start(initiallyBackgrounded: Bool = false) {
        isRunning = true
        isPausedForBackground = initiallyBackgrounded
        needsRecoveryOnResume = initiallyBackgrounded
    }

    public mutating func stop() {
        isRunning = false
        isPausedForBackground = false
        needsRecoveryOnResume = false
    }

    /// Marks the display paused due to `willResignActive` / `didEnterBackground`.
    /// Returns `true` on the first active -> paused transition so the caller flushes once.
    @discardableResult
    public mutating func pauseForBackground() -> Bool {
        guard isRunning else { return false }
        let wasActive = !isPausedForBackground
        isPausedForBackground = true
        needsRecoveryOnResume = true
        return wasActive
    }

    /// Resumes playback on `didBecomeActive`.
    /// Returns `true` exactly once when returning from a paused background state so the caller
    /// flushes the renderer, sets `awaitingIDR`, and requests a single IDR keyframe.
    @discardableResult
    public mutating func resumeFromBackground() -> Bool {
        guard isRunning else { return false }
        isPausedForBackground = false
        guard needsRecoveryOnResume else { return false }
        needsRecoveryOnResume = false
        return true
    }
}

// MARK: - Broadcast Socket Reconnect Policy

/// Pure-Swift reconnect grace-window & timeout policy matching `SampleHandler`.
/// Ensures `firstConnectFailureNs` is only cleared after a connection survives past
/// `stableGraceNs` (2s) so rapid 350ms disconnect loops hit `unreachableTimeoutNs` (6s).
public struct BroadcastReconnectPolicy: Equatable, Sendable {
    public static let defaultStableGraceNs: UInt64 = 2_000_000_000
    public static let defaultUnreachableTimeoutNs: UInt64 = 6_000_000_000

    public let stableGraceNs: UInt64
    public let unreachableTimeoutNs: UInt64

    public private(set) var firstFailureNs: UInt64 = 0
    public private(set) var connectedAtNs: UInt64 = 0

    public init(
        stableGraceNs: UInt64 = defaultStableGraceNs,
        unreachableTimeoutNs: UInt64 = defaultUnreachableTimeoutNs
    ) {
        self.stableGraceNs = stableGraceNs
        self.unreachableTimeoutNs = unreachableTimeoutNs
    }

    public mutating func reset() {
        firstFailureNs = 0
        connectedAtNs = 0
    }

    /// Records a newly established Unix socket connection without immediately clearing `firstFailureNs`.
    public mutating func onConnected(nowNs: UInt64) {
        connectedAtNs = nowNs
    }

    /// Clears `firstFailureNs` once the active socket has remained alive past `stableGraceNs`.
    @discardableResult
    public mutating func markStableIfEligible(nowNs: UInt64) -> Bool {
        guard connectedAtNs > 0,
              nowNs >= connectedAtNs,
              (nowNs - connectedAtNs) >= stableGraceNs else {
            return false
        }
        let hadFailure = firstFailureNs != 0
        firstFailureNs = 0
        return hadFailure
    }

    /// Records a connection/write/EOF failure. Returns `true` when the failure window has reached
    /// `unreachableTimeoutNs` and the broadcast must abort with an error.
    public mutating func recordFailureAndShouldAbort(nowNs: UInt64) -> Bool {
        _ = markStableIfEligible(nowNs: nowNs)
        connectedAtNs = 0
        if firstFailureNs == 0 {
            firstFailureNs = nowNs
        }
        return nowNs >= firstFailureNs && (nowNs - firstFailureNs) >= unreachableTimeoutNs
    }
}
