// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

// MARK: - Safe Inbound Web URL Validator

/// Validates an untrusted URL string as a safe `http://` or `https://` `URL`,
/// rejecting unsafe schemes (`file://`, `javascript:`, `tetherly://`, etc.),
/// oversized payloads, embedded credentials, metadata IPs, `..`, whitespace, and control chars.
public func validatedWebURL(_ raw: String) -> URL? {
    HandoffUrlValidator.validatedWebURL(raw)
}

public extension HandoffUrlValidator {
    static func validatedWebURL(_ raw: String) -> URL? {
        guard case .success(let sanitized) = validate(raw) else {
            return nil
        }
        let candidate = URL(string: sanitized.url)
            ?? percentEncodeNonASCII(sanitized.url).flatMap { URL(string: $0) }
        guard let url = candidate,
              let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              let host = url.host?.lowercased(),
              !host.isEmpty,
              host != "169.254.169.254",
              url.user == nil,
              url.password == nil else {
            return nil
        }
        return url
    }

    private static func percentEncodeNonASCII(_ value: String) -> String? {
        var encoded = ""
        encoded.reserveCapacity(value.utf8.count)
        for byte in value.utf8 {
            if byte < 0x80 {
                encoded.append(Character(UnicodeScalar(byte)))
            } else {
                encoded.append("%")
                if byte < 0x10 {
                    encoded.append("0")
                }
                encoded.append(String(byte, radix: 16, uppercase: true))
            }
        }
        return encoded
    }
}

// MARK: - Text Sanitization & Lossy Array Decoding Helpers

private enum ParitySanitizer {
    static func cleanText(_ raw: String, maxUTF8Bytes: Int) -> String {
        var stripped = ""
        stripped.reserveCapacity(raw.count)
        for scalar in raw.unicodeScalars {
            if scalar.value == 0 || scalar.value == 0x7F || CharacterSet.controlCharacters.contains(scalar) {
                continue
            }
            stripped.unicodeScalars.append(scalar)
        }
        let trimmed = stripped.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, maxUTF8Bytes > 0 else {
            return ""
        }
        if trimmed.utf8.count <= maxUTF8Bytes {
            return trimmed
        }
        var truncated = ""
        var used = 0
        for scalar in trimmed.unicodeScalars {
            let len = scalar.utf8.count
            if used + len > maxUTF8Bytes {
                break
            }
            truncated.unicodeScalars.append(scalar)
            used += len
        }
        return truncated.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

private struct LossyDecodable<Element: Decodable>: Decodable {
    let value: Element?

    init(from decoder: Decoder) throws {
        value = try? Element(from: decoder)
    }
}

// MARK: - Inbound Desktop -> Mobile Handoffs

/// Inbound Desktop -> Mobile URL handoff emitted by `tetherly_take_handoffs_json()`.
public struct ReceivedHandoff: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let url: String
    public let title: String
    public let autoOpen: Bool
    public let receivedMs: UInt64

    enum CodingKeys: String, CodingKey {
        case id
        case url
        case title
        case autoOpen = "auto_open"
        case receivedMs = "received_ms"
    }

    public init(
        id: String,
        url: String,
        title: String = "",
        autoOpen: Bool = false,
        receivedMs: UInt64 = 0
    ) {
        self.id = id.trimmingCharacters(in: .whitespacesAndNewlines)
        self.url = url.trimmingCharacters(in: .whitespacesAndNewlines)
        self.title = ParitySanitizer.cleanText(title, maxUTF8Bytes: HandoffUrlValidator.maxTitleBytes)
        self.autoOpen = autoOpen
        self.receivedMs = receivedMs
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = try container.decodeIfPresent(String.self, forKey: .id) ?? ""
        let rawUrl = try container.decode(String.self, forKey: .url)
        let rawTitle = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        let rawAutoOpen = try container.decodeIfPresent(Bool.self, forKey: .autoOpen) ?? false
        let rawReceivedMs = try container.decodeIfPresent(UInt64.self, forKey: .receivedMs) ?? 0

        self.init(
            id: rawId,
            url: rawUrl,
            title: rawTitle,
            autoOpen: rawAutoOpen,
            receivedMs: rawReceivedMs
        )
    }

    public var validatedURL: URL? {
        validatedWebURL(url)
    }

    public var dedupKey: String {
        id.isEmpty ? "\(url)#\(receivedMs)" : id
    }

    public var displayTitle: String {
        if !title.isEmpty {
            return title
        }
        if let host = validatedURL?.host, !host.isEmpty {
            return host
        }
        return url
    }
}

/// Decodes a JSON array from `tetherly_take_handoffs_json()`, filtering out invalid or unsafe URLs.
public func parseReceivedHandoffs(_ json: String) -> [ReceivedHandoff] {
    let trimmed = json.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty,
          trimmed != "[]",
          let data = trimmed.data(using: .utf8),
          let decoded = try? JSONDecoder().decode([LossyDecodable<ReceivedHandoff>].self, from: data) else {
        return []
    }
    return decoded.compactMap { entry in
        guard let item = entry.value, item.validatedURL != nil else {
            return nil
        }
        return item
    }
}

/// Pure-Swift policy managing recent inbound handoffs, banner visibility, and once-per-ID foreground auto-open.
public struct HandoffInboxPolicy: Equatable, Sendable {
    public static let maxRecentCount = 20
    public static let maxTrackedIds = 256

    public private(set) var recentHandoffs: [ReceivedHandoff] = []
    public private(set) var activeBanner: ReceivedHandoff?
    public private(set) var pendingAutoOpen: ReceivedHandoff?

    private var autoOpenedOrder: [String] = []
    private var autoOpenedSet = Set<String>()

    public init() {}

    /// Ingests a batch of validated inbound handoffs.
    /// Returns a handoff to auto-open immediately if `isAppActive` is `true` and an unseen `autoOpen == true` item arrived.
    public mutating func ingest(_ batch: [ReceivedHandoff], isAppActive: Bool) -> ReceivedHandoff? {
        let validBatch = batch.filter { $0.validatedURL != nil }
        guard !validBatch.isEmpty else { return nil }

        for item in validBatch {
            let key = item.dedupKey
            recentHandoffs.removeAll { $0.dedupKey == key }
            recentHandoffs.insert(item, at: 0)
        }
        if recentHandoffs.count > Self.maxRecentCount {
            recentHandoffs.removeLast(recentHandoffs.count - Self.maxRecentCount)
        }

        activeBanner = validBatch[validBatch.count - 1]

        let autoOpenCandidates = validBatch.filter { item in
            item.autoOpen && !autoOpenedSet.contains(item.dedupKey)
        }
        guard let newestAutoOpen = autoOpenCandidates.last else {
            return nil
        }

        if isAppActive {
            for candidate in autoOpenCandidates {
                rememberAutoOpened(candidate.dedupKey)
            }
            pendingAutoOpen = nil
            return newestAutoOpen
        } else {
            for candidate in autoOpenCandidates.dropLast() {
                rememberAutoOpened(candidate.dedupKey)
            }
            pendingAutoOpen = newestAutoOpen
            return nil
        }
    }

    public mutating func takePendingAutoOpenIfActive(_ isAppActive: Bool) -> ReceivedHandoff? {
        guard isAppActive, let pending = pendingAutoOpen else {
            return nil
        }
        pendingAutoOpen = nil
        let key = pending.dedupKey
        guard !autoOpenedSet.contains(key), pending.validatedURL != nil else {
            return nil
        }
        rememberAutoOpened(key)
        return pending
    }

    public mutating func markOpened(id: String) {
        let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        rememberAutoOpened(clean)
        if activeBanner?.dedupKey == clean || activeBanner?.id == clean {
            activeBanner = nil
        }
        if pendingAutoOpen?.dedupKey == clean || pendingAutoOpen?.id == clean {
            pendingAutoOpen = nil
        }
    }

    public mutating func dismissBanner(id: String? = nil) {
        guard let banner = activeBanner else { return }
        if let id {
            let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
            guard banner.dedupKey == clean || banner.id == clean else { return }
        }
        activeBanner = nil
    }

    public mutating func removeRecent(id: String) {
        let clean = id.trimmingCharacters(in: .whitespacesAndNewlines)
        recentHandoffs.removeAll { $0.dedupKey == clean || $0.id == clean }
        if activeBanner?.dedupKey == clean || activeBanner?.id == clean {
            activeBanner = nil
        }
        if pendingAutoOpen?.dedupKey == clean || pendingAutoOpen?.id == clean {
            pendingAutoOpen = nil
        }
    }

    public mutating func clearSessionState(keepAutoOpenHistory: Bool = true) {
        recentHandoffs = []
        activeBanner = nil
        pendingAutoOpen = nil
        if !keepAutoOpenHistory {
            autoOpenedOrder = []
            autoOpenedSet = []
        }
    }

    private mutating func rememberAutoOpened(_ key: String) {
        guard !key.isEmpty, !autoOpenedSet.contains(key) else { return }
        if autoOpenedOrder.count >= Self.maxTrackedIds {
            let evicted = autoOpenedOrder.removeFirst()
            autoOpenedSet.remove(evicted)
        }
        autoOpenedOrder.append(key)
        autoOpenedSet.insert(key)
    }
}

// MARK: - Inbound Desktop -> Mobile Media State

/// Playback state enum matching `MediaStateFrame` (`"playing" | "paused" | "stopped"`).
public enum RemotePlaybackState: String, CaseIterable, Codable, Equatable, Hashable, Sendable {
    case playing = "playing"
    case paused = "paused"
    case stopped = "stopped"

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = (try? container.decode(String.self))?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased() ?? ""
        switch raw {
        case "playing", "play":
            self = .playing
        case "paused", "pause":
            self = .paused
        case "stopped", "stop", "":
            self = .stopped
        default:
            self = .stopped
        }
    }
}

/// Sanitized Desktop -> Mobile Now Playing snapshot emitted by `tetherly_media_state_json()`.
public struct RemoteMediaState: Codable, Equatable, Sendable {
    public static let maxVolumePercent: UInt8 = 100
    public static let defaultVolumePercent: UInt8 = 100

    public let playerId: String
    public let title: String
    public let artist: String
    public let album: String
    public let state: RemotePlaybackState
    public let positionMs: UInt64
    public let durationMs: UInt64
    public let volumePercent: UInt8
    public let muted: Bool
    public let canPlayPause: Bool
    public let canNext: Bool
    public let canPrevious: Bool
    public let canSeek: Bool
    public let updatedMs: UInt64

    enum CodingKeys: String, CodingKey {
        case playerId = "player_id"
        case title
        case artist
        case album
        case state
        case positionMs = "position_ms"
        case durationMs = "duration_ms"
        case volumePercent = "volume_percent"
        case muted
        case canPlayPause = "can_play_pause"
        case canNext = "can_next"
        case canPrevious = "can_previous"
        case canSeek = "can_seek"
        case updatedMs = "updated_ms"
    }

    public init(
        playerId: String = "",
        title: String = "",
        artist: String = "",
        album: String = "",
        state: RemotePlaybackState = .stopped,
        positionMs: UInt64 = 0,
        durationMs: UInt64 = 0,
        volumePercent: UInt8 = defaultVolumePercent,
        muted: Bool = false,
        canPlayPause: Bool = true,
        canNext: Bool = true,
        canPrevious: Bool = true,
        canSeek: Bool = true,
        updatedMs: UInt64 = 0
    ) {
        self.playerId = ParitySanitizer.cleanText(playerId, maxUTF8Bytes: 64)
        self.title = ParitySanitizer.cleanText(title, maxUTF8Bytes: 256)
        self.artist = ParitySanitizer.cleanText(artist, maxUTF8Bytes: 128)
        self.album = ParitySanitizer.cleanText(album, maxUTF8Bytes: 128)
        self.state = state
        self.durationMs = durationMs
        self.positionMs = durationMs > 0 ? min(positionMs, durationMs) : positionMs
        self.volumePercent = min(volumePercent, Self.maxVolumePercent)
        self.muted = muted
        self.canPlayPause = canPlayPause
        self.canNext = canNext
        self.canPrevious = canPrevious
        self.canSeek = canSeek
        self.updatedMs = updatedMs
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)

        let hasState = container.contains(.state)
        let hasPlayer = container.contains(.playerId)
        let hasTitle = container.contains(.title)
        let hasArtist = container.contains(.artist)
        let hasAlbum = container.contains(.album)
        guard hasState || hasPlayer || hasTitle || hasArtist || hasAlbum else {
            throw DecodingError.dataCorrupted(
                DecodingError.Context(
                    codingPath: decoder.codingPath,
                    debugDescription: "Empty media state JSON object"
                )
            )
        }

        let rawPlayerId = try container.decodeIfPresent(String.self, forKey: .playerId) ?? ""
        let rawTitle = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
        let rawArtist = try container.decodeIfPresent(String.self, forKey: .artist) ?? ""
        let rawAlbum = try container.decodeIfPresent(String.self, forKey: .album) ?? ""
        let rawState = try container.decodeIfPresent(RemotePlaybackState.self, forKey: .state) ?? .stopped

        let rawDuration = Self.decodeClampedUInt64(container: container, key: .durationMs) ?? 0
        let rawPosition = Self.decodeClampedUInt64(container: container, key: .positionMs) ?? 0

        let rawVolInt = try container.decodeIfPresent(Int.self, forKey: .volumePercent)
            ?? Int(Self.defaultVolumePercent)
        let clampedVol = UInt8(min(max(rawVolInt, 0), Int(Self.maxVolumePercent)))

        let rawMuted = try container.decodeIfPresent(Bool.self, forKey: .muted) ?? false
        let rawCanPlayPause = try container.decodeIfPresent(Bool.self, forKey: .canPlayPause) ?? true
        let rawCanNext = try container.decodeIfPresent(Bool.self, forKey: .canNext) ?? true
        let rawCanPrevious = try container.decodeIfPresent(Bool.self, forKey: .canPrevious) ?? true
        let rawCanSeek = try container.decodeIfPresent(Bool.self, forKey: .canSeek) ?? true
        let rawUpdatedMs = Self.decodeClampedUInt64(container: container, key: .updatedMs) ?? 0

        self.init(
            playerId: rawPlayerId,
            title: rawTitle,
            artist: rawArtist,
            album: rawAlbum,
            state: rawState,
            positionMs: rawPosition,
            durationMs: rawDuration,
            volumePercent: clampedVol,
            muted: rawMuted,
            canPlayPause: rawCanPlayPause,
            canNext: rawCanNext,
            canPrevious: rawCanPrevious,
            canSeek: rawCanSeek,
            updatedMs: rawUpdatedMs
        )
    }

    private static func decodeClampedUInt64(
        container: KeyedDecodingContainer<CodingKeys>,
        key: CodingKeys
    ) -> UInt64? {
        if let unsigned = try? container.decodeIfPresent(UInt64.self, forKey: key) {
            return unsigned
        }
        if let signed = try? container.decodeIfPresent(Int64.self, forKey: key) {
            return signed > 0 ? UInt64(signed) : 0
        }
        return nil
    }

    public var progressFraction: Double {
        guard durationMs > 0 else { return 0.0 }
        return min(1.0, max(0.0, Double(positionMs) / Double(durationMs)))
    }

    public var subtitleSummary: String {
        let parts = [artist, album].filter { !$0.isEmpty }
        return parts.joined(separator: " · ")
    }

    public static func formatTimestampMs(_ ms: UInt64) -> String {
        let totalSecs = ms / 1_000
        let hours = totalSecs / 3_600
        let mins = (totalSecs % 3_600) / 60
        let secs = totalSecs % 60
        let minsPadded = mins < 10 ? "0\(mins)" : "\(mins)"
        let secsPadded = secs < 10 ? "0\(secs)" : "\(secs)"
        if hours > 0 {
            return "\(hours):\(minsPadded):\(secsPadded)"
        }
        return "\(mins):\(secsPadded)"
    }
}

/// Decodes a JSON snapshot from `tetherly_media_state_json()`, treating `""` / whitespace as `nil`.
public func parseRemoteMediaState(_ json: String) -> RemoteMediaState? {
    let trimmed = json.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty,
          trimmed != "null",
          let data = trimmed.data(using: .utf8) else {
        return nil
    }
    return try? JSONDecoder().decode(RemoteMediaState.self, from: data)
}

// MARK: - Inbound Desktop -> Mobile Locate Events

/// Inbound Desktop -> Mobile locate request/stop event emitted by `tetherly_take_locate_events_json()`.
public enum LocateEvent: Codable, Equatable, Sendable {
    case start(
        requestId: String,
        durationSecs: UInt16,
        overrideSilent: Bool,
        message: String,
        receivedMs: UInt64
    )
    case stop(
        requestId: String,
        receivedMs: UInt64
    )

    enum CodingKeys: String, CodingKey {
        case kind
        case requestId = "request_id"
        case durationSecs = "duration_secs"
        case overrideSilent = "override_silent"
        case message
        case receivedMs = "received_ms"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()

        switch kind {
        case "start":
            let requestId = ParitySanitizer.cleanText(
                try container.decodeIfPresent(String.self, forKey: .requestId) ?? "",
                maxUTF8Bytes: 64
            )
            let rawDuration = try container.decodeIfPresent(Int.self, forKey: .durationSecs)
                ?? Int(LocateAlertPolicy.defaultDurationSecs)
            let durationSecs = UInt16(min(max(rawDuration, 0), Int(UInt16.max)))
            let overrideSilent = try container.decodeIfPresent(Bool.self, forKey: .overrideSilent) ?? false
            let message = ParitySanitizer.cleanText(
                try container.decodeIfPresent(String.self, forKey: .message) ?? "",
                maxUTF8Bytes: 256
            )
            let receivedMs = try container.decodeIfPresent(UInt64.self, forKey: .receivedMs) ?? 0
            self = .start(
                requestId: requestId,
                durationSecs: durationSecs,
                overrideSilent: overrideSilent,
                message: message,
                receivedMs: receivedMs
            )

        case "stop":
            let requestId = ParitySanitizer.cleanText(
                try container.decodeIfPresent(String.self, forKey: .requestId) ?? "",
                maxUTF8Bytes: 64
            )
            let receivedMs = try container.decodeIfPresent(UInt64.self, forKey: .receivedMs) ?? 0
            self = .stop(requestId: requestId, receivedMs: receivedMs)

        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind,
                in: container,
                debugDescription: "Unsupported locate event kind: \(kind)"
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .start(let requestId, let durationSecs, let overrideSilent, let message, let receivedMs):
            try container.encode("start", forKey: .kind)
            try container.encode(requestId, forKey: .requestId)
            try container.encode(durationSecs, forKey: .durationSecs)
            try container.encode(overrideSilent, forKey: .overrideSilent)
            try container.encode(message, forKey: .message)
            try container.encode(receivedMs, forKey: .receivedMs)

        case .stop(let requestId, let receivedMs):
            try container.encode("stop", forKey: .kind)
            try container.encode(requestId, forKey: .requestId)
            try container.encode(receivedMs, forKey: .receivedMs)
        }
    }
}

/// Decodes a JSON array from `tetherly_take_locate_events_json()`.
public func parseLocateEvents(_ json: String) -> [LocateEvent] {
    let trimmed = json.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty,
          trimmed != "[]",
          let data = trimmed.data(using: .utf8),
          let decoded = try? JSONDecoder().decode([LossyDecodable<LocateEvent>].self, from: data) else {
        return []
    }
    return decoded.compactMap(\.value)
}

/// Active Find-My-Phone locate alert state displayed by the host UI.
public struct ActiveLocateAlertState: Equatable, Identifiable, Sendable {
    public let requestId: String
    public let durationSecs: UInt16
    public let overrideSilent: Bool
    public let message: String
    public let receivedMs: UInt64

    public var id: String {
        requestId.isEmpty ? "locate-\(receivedMs)" : requestId
    }

    public init(
        requestId: String,
        durationSecs: UInt16,
        overrideSilent: Bool,
        message: String,
        receivedMs: UInt64
    ) {
        self.requestId = requestId
        self.durationSecs = LocateAlertPolicy.clampDurationSecs(durationSecs)
        self.overrideSilent = overrideSilent
        self.message = message
        self.receivedMs = receivedMs
    }

    public var displayMessage: String {
        message.isEmpty ? "桌面端正在响铃查找此设备" : message
    }
}

public enum LocateAlertDecision: Equatable, Sendable {
    case none
    case start(ActiveLocateAlertState)
    case stop
}

/// Pure-Swift state machine reconciling batches of `LocateEvent`s and clamping alert duration (`1...60`s).
public struct LocateAlertPolicy: Equatable, Sendable {
    public static let minDurationSecs: UInt16 = 1
    public static let maxDurationSecs: UInt16 = 60
    public static let defaultDurationSecs: UInt16 = 15

    public private(set) var activeAlert: ActiveLocateAlertState?

    public init() {}

    public static func clampDurationSecs(_ secs: UInt16) -> UInt16 {
        min(max(secs, minDurationSecs), maxDurationSecs)
    }

    public mutating func apply(_ events: [LocateEvent]) -> LocateAlertDecision {
        guard !events.isEmpty else { return .none }
        let initialActive = activeAlert
        var sawStart = false

        for event in events {
            switch event {
            case .start(let requestId, let durationSecs, let overrideSilent, let message, let receivedMs):
                activeAlert = ActiveLocateAlertState(
                    requestId: requestId,
                    durationSecs: durationSecs,
                    overrideSilent: overrideSilent,
                    message: message,
                    receivedMs: receivedMs
                )
                sawStart = true

            case .stop(let requestId, _):
                if let current = activeAlert {
                    if requestId.isEmpty || current.requestId.isEmpty || current.requestId == requestId {
                        activeAlert = nil
                    }
                }
            }
        }

        if let active = activeAlert {
            if sawStart || active != initialActive {
                return .start(active)
            }
            return .none
        }

        return initialActive != nil ? .stop : .none
    }

    @discardableResult
    public mutating func stop(requestId: String? = nil) -> Bool {
        guard let current = activeAlert else { return false }
        if let requestId {
            let clean = requestId.trimmingCharacters(in: .whitespacesAndNewlines)
            if !clean.isEmpty && !current.requestId.isEmpty && current.requestId != clean {
                return false
            }
        }
        activeAlert = nil
        return true
    }
}
