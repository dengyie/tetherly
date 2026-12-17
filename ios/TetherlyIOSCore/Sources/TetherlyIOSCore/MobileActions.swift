// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

public enum HandoffUrlValidationError: Error, Equatable, Sendable {
    case empty
    case tooLong
    case invalidCharacters
    case unsafePath
    case unsupportedScheme
    case missingHost
    case forbiddenCredentials
    case forbiddenMetadataHost
    case invalidPort
}

public struct SanitizedHandoffInput: Equatable, Sendable {
    public let url: String
    public let title: String?

    public init(url: String, title: String? = nil) {
        self.url = url
        self.title = title
    }
}

/// Pure-Swift validator matching Rust `ResourceHandoffValidator` and `sanitize_handoff_title`
/// for outbound Mobile -> Desktop HTTP/HTTPS URL handoffs.
public enum HandoffUrlValidator {
    public static let maxUrlBytes = 4096
    public static let maxTitleBytes = 256

    public static func validate(
        _ rawUrl: String,
        title rawTitle: String? = nil
    ) -> Result<SanitizedHandoffInput, HandoffUrlValidationError> {
        let trimmed = rawUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return .failure(.empty)
        }
        guard trimmed.utf8.count <= maxUrlBytes else {
            return .failure(.tooLong)
        }

        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x1F
                || scalar.value == 0x7F
                || scalar.value == 0x20
                || scalar.value == 0x5C // '\\'
                || CharacterSet.controlCharacters.contains(scalar)
                || CharacterSet.whitespacesAndNewlines.contains(scalar) {
                return .failure(.invalidCharacters)
            }
        }

        if trimmed.contains("..") {
            return .failure(.unsafePath)
        }

        let lower = trimmed.lowercased()
        let normalizedScheme: String
        let restAfterScheme: String
        if lower.hasPrefix("https://") {
            normalizedScheme = "https://"
            restAfterScheme = String(trimmed.dropFirst("https://".count))
        } else if lower.hasPrefix("http://") {
            normalizedScheme = "http://"
            restAfterScheme = String(trimmed.dropFirst("http://".count))
        } else {
            return .failure(.unsupportedScheme)
        }

        guard !restAfterScheme.isEmpty else {
            return .failure(.missingHost)
        }

        let authorityEnd = restAfterScheme.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" })
            ?? restAfterScheme.endIndex
        let authority = String(restAfterScheme[..<authorityEnd])
        guard !authority.isEmpty else {
            return .failure(.missingHost)
        }

        if authority.contains("@") {
            return .failure(.forbiddenCredentials)
        }

        let hostResult = validateAuthority(authority)
        switch hostResult {
        case .failure(let err):
            return .failure(err)
        case .success(let hostLower):
            if hostLower == "169.254.169.254" {
                return .failure(.forbiddenMetadataHost)
            }
        }

        let cleanUrl = normalizedScheme + restAfterScheme
        let cleanTitle = sanitizeTitle(rawTitle)
        return .success(SanitizedHandoffInput(url: cleanUrl, title: cleanTitle))
    }

    public static func validatedUrl(_ rawUrl: String) -> String? {
        if case .success(let sanitized) = validate(rawUrl) {
            return sanitized.url
        }
        return nil
    }

    public static func isValid(_ rawUrl: String) -> Bool {
        validatedUrl(rawUrl) != nil
    }

    public static func sanitizeTitle(_ rawTitle: String?) -> String? {
        guard let rawTitle else { return nil }
        let trimmed = rawTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        var cleaned = ""
        cleaned.reserveCapacity(trimmed.count)
        for scalar in trimmed.unicodeScalars {
            if scalar.value == 0 || CharacterSet.controlCharacters.contains(scalar) {
                continue
            }
            cleaned.unicodeScalars.append(scalar)
        }
        cleaned = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return nil }

        if cleaned.utf8.count <= maxTitleBytes {
            return cleaned
        }

        var truncated = ""
        var usedBytes = 0
        for scalar in cleaned.unicodeScalars {
            let scalarLen = scalar.utf8.count
            if usedBytes + scalarLen > maxTitleBytes {
                break
            }
            truncated.unicodeScalars.append(scalar)
            usedBytes += scalarLen
        }
        let finalTitle = truncated.trimmingCharacters(in: .whitespacesAndNewlines)
        return finalTitle.isEmpty ? nil : finalTitle
    }

    public static func errorMessage(for error: HandoffUrlValidationError) -> String {
        switch error {
        case .empty:
            return "请输入网页链接"
        case .tooLong:
            return "链接过长（最多 4096 字节）"
        case .invalidCharacters:
            return "链接不能包含空格、换行、反斜杠或控制字符"
        case .unsafePath:
            return "链接包含不安全的路径片段 (..)"
        case .unsupportedScheme:
            return "仅支持 http:// 或 https:// 开头的网页链接"
        case .missingHost:
            return "链接缺少有效的域名或 IP 主机"
        case .forbiddenCredentials:
            return "链接不允许包含用户名或密码凭据"
        case .forbiddenMetadataHost:
            return "不允许访问受限元数据地址"
        case .invalidPort:
            return "链接端口号无效（需为 1-65535）"
        }
    }

    private static func validateAuthority(_ authority: String) -> Result<String, HandoffUrlValidationError> {
        if authority.hasPrefix("[") {
            guard let closeIdx = authority.firstIndex(of: "]") else {
                return .failure(.missingHost)
            }
            let hostStart = authority.index(after: authority.startIndex)
            let host = String(authority[hostStart..<closeIdx]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard !host.isEmpty else {
                return .failure(.missingHost)
            }
            let rest = String(authority[authority.index(after: closeIdx)...])
            if rest.isEmpty {
                return .success(host)
            }
            guard rest.hasPrefix(":") else {
                return .failure(.invalidPort)
            }
            let portStr = String(rest.dropFirst())
            guard let port = UInt16(portStr), port > 0 else {
                return .failure(.invalidPort)
            }
            return .success(host)
        }

        let firstColon = authority.firstIndex(of: ":")
        let lastColon = authority.lastIndex(of: ":")
        if let firstColon, let lastColon {
            guard firstColon == lastColon else {
                return .failure(.missingHost)
            }
            let host = String(authority[..<lastColon]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard !host.isEmpty else {
                return .failure(.missingHost)
            }
            let portStr = String(authority[authority.index(after: lastColon)...])
            guard let port = UInt16(portStr), port > 0 else {
                return .failure(.invalidPort)
            }
            return .success(host)
        }

        let host = authority.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !host.isEmpty else {
            return .failure(.missingHost)
        }
        return .success(host)
    }
}

/// Wire media playback & volume commands accepted by `tetherly_send_media_command`.
public enum MediaCommand: String, CaseIterable, Codable, Equatable, Hashable, Sendable {
    case play = "play"
    case pause = "pause"
    case playPause = "play_pause"
    case stop = "stop"
    case next = "next"
    case previous = "previous"
    case mute = "mute"
    case volumeUp = "volume_up"
    case volumeDown = "volume_down"

    public var wireValue: String { rawValue }

    public static func from(_ raw: String) -> MediaCommand? {
        MediaCommandMapper.from(raw)
    }
}

/// Pure-Swift mapper normalizing string aliases into canonical `MediaCommand` wire values.
public enum MediaCommandMapper {
    public static func from(_ raw: String) -> MediaCommand? {
        let normalized = raw
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .replacingOccurrences(of: "-", with: "_")
            .replacingOccurrences(of: " ", with: "_")
        switch normalized {
        case "play":
            return .play
        case "pause":
            return .pause
        case "play_pause", "playpause":
            return .playPause
        case "stop":
            return .stop
        case "next":
            return .next
        case "previous", "prev":
            return .previous
        case "mute", "toggle_mute", "togglemute":
            return .mute
        case "volume_up", "vol_up", "volumeup":
            return .volumeUp
        case "volume_down", "vol_down", "voldown":
            return .volumeDown
        default:
            return nil
        }
    }

    public static func wireValue(for command: MediaCommand) -> String {
        command.wireValue
    }
}
