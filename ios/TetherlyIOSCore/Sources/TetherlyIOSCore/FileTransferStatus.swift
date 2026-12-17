// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

/// Snapshot of an active or recent inbound/outbound file transfer emitted by `tetherly_file_transfers_json()`.
public struct FileTransferStatus: Codable, Equatable, Identifiable, Sendable {
    public let transferId: String
    public let direction: String
    public let fileName: String
    public let bytesReceived: UInt64
    public let bytesTransferred: UInt64
    public let totalBytes: UInt64
    public let state: String
    public let error: String?

    public var id: String { transferId }

    enum CodingKeys: String, CodingKey {
        case transferId = "transfer_id"
        case direction
        case fileName = "file_name"
        case bytesReceived = "bytes_received"
        case bytesTransferred = "bytes_transferred"
        case totalBytes = "total_bytes"
        case state
        case error
    }

    public init(
        transferId: String,
        direction: String = "inbound",
        fileName: String,
        bytesReceived: UInt64 = 0,
        bytesTransferred: UInt64? = nil,
        totalBytes: UInt64,
        state: String,
        error: String? = nil
    ) {
        self.transferId = transferId
        let trimmedDir = direction.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        self.direction = trimmedDir.isEmpty ? "inbound" : trimmedDir
        self.fileName = fileName
        self.bytesReceived = bytesReceived
        self.bytesTransferred = bytesTransferred ?? bytesReceived
        self.totalBytes = totalBytes
        self.state = state
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        transferId = try container.decode(String.self, forKey: .transferId)
        let rawDirection = try container.decodeIfPresent(String.self, forKey: .direction)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        direction = (rawDirection?.isEmpty == false) ? rawDirection! : "inbound"
        fileName = try container.decode(String.self, forKey: .fileName)
        let received = try container.decodeIfPresent(UInt64.self, forKey: .bytesReceived) ?? 0
        bytesReceived = received
        bytesTransferred = try container.decodeIfPresent(UInt64.self, forKey: .bytesTransferred) ?? received
        totalBytes = try container.decode(UInt64.self, forKey: .totalBytes)
        state = try container.decode(String.self, forKey: .state)
        error = try container.decodeIfPresent(String.self, forKey: .error)
    }

    public var isOutbound: Bool {
        direction == "outbound"
    }

    public var effectiveTransferredBytes: UInt64 {
        max(bytesTransferred, bytesReceived)
    }

    /// Bounded progress fraction in `0.0...1.0`, guarding `totalBytes == 0`.
    public var progressFraction: Double {
        guard totalBytes > 0 else { return 0.0 }
        let ratio = Double(effectiveTransferredBytes) / Double(totalBytes)
        return min(1.0, max(0.0, ratio))
    }

    public var isActive: Bool {
        state == "receiving" || state == "sending"
    }

    public var isFailed: Bool {
        state == "failed"
    }

    public var isCancelled: Bool {
        state == "cancelled"
    }

    public var isCompleted: Bool {
        state == "completed"
    }
}

/// Result JSON emitted by `tetherly_send_file(path, display_name)`.
public struct SendFileResult: Codable, Equatable, Sendable {
    public let ok: Bool
    public let transferId: String
    public let error: String

    enum CodingKeys: String, CodingKey {
        case ok
        case transferId = "transfer_id"
        case error
    }

    public init(ok: Bool, transferId: String = "", error: String = "") {
        self.ok = ok
        self.transferId = transferId
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        ok = try container.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        transferId = try container.decodeIfPresent(String.self, forKey: .transferId) ?? ""
        error = try container.decodeIfPresent(String.self, forKey: .error) ?? ""
    }
}

/// Pure-Swift parser for `tetherly_send_file()` JSON responses.
public enum SendFileResultParser {
    public static func parse(_ json: String) -> SendFileResult {
        let trimmed = json.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let data = trimmed.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(SendFileResult.self, from: data) else {
            return SendFileResult(
                ok: false,
                transferId: "",
                error: trimmed.isEmpty ? "empty send_file response" : "invalid send_file response"
            )
        }
        return decoded
    }
}

/// Pure-Swift outbound filename sanitizer matching Rust's `sanitize_inbound_filename`
/// and bounding temporary staging filenames within APFS component limits.
public enum OutboundFileNameSanitizer {
    public static let fallbackFileName = "file.bin"
    public static let maxStagingFileNameBytes = 200

    public static func sanitizeDisplayName(_ raw: String) -> String {
        let lastSegment = raw
            .split(whereSeparator: { $0 == "/" || $0 == "\\" })
            .last
            .map(String.init) ?? ""
        let trimmedBase = lastSegment.trimmingCharacters(in: .whitespacesAndNewlines)
        let bannedChars: Set<Character> = ["<", ">", ":", "\"", "/", "\\", "|", "?", "*"]

        var cleaned = ""
        cleaned.reserveCapacity(trimmedBase.count)
        for ch in trimmedBase {
            if ch == "\0" || ch.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
                continue
            }
            if bannedChars.contains(ch) {
                cleaned.append("_")
            } else {
                cleaned.append(ch)
            }
        }

        let full = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
        let withoutDots = full.trimmingCharacters(in: CharacterSet(charactersIn: "."))
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if withoutDots.isEmpty || full == "." || full == ".." {
            return fallbackFileName
        }
        return full
    }

    public static func makeStagingFileName(
        uuidPrefix: String,
        displayName: String,
        maxUTF8Bytes: Int = maxStagingFileNameBytes
    ) -> String {
        let safeDisplay = sanitizeDisplayName(displayName)
        let cleanPrefix = sanitizeDisplayName(uuidPrefix)
        let prefixWithSep = "\(cleanPrefix)_"
        let fullCandidate = prefixWithSep + safeDisplay
        let limit = max(prefixWithSep.utf8.count + 16, maxUTF8Bytes)
        if fullCandidate.utf8.count <= limit {
            return fullCandidate
        }

        let url = URL(fileURLWithPath: safeDisplay)
        let ext = url.pathExtension
        let extSuffix = ext.isEmpty ? "" : ".\(ext)"
        let stem = ext.isEmpty ? safeDisplay : String(safeDisplay.dropLast(extSuffix.count))
        let maxStemBytes = max(4, limit - prefixWithSep.utf8.count - extSuffix.utf8.count)
        let truncatedStem = truncateUTF8(stem, maxBytes: maxStemBytes)
        let finalStem = truncatedStem.isEmpty ? "file" : truncatedStem
        return prefixWithSep + finalStem + extSuffix
    }

    private static func truncateUTF8(_ value: String, maxBytes: Int) -> String {
        guard maxBytes > 0 else { return "" }
        if value.utf8.count <= maxBytes {
            return value
        }
        var result = ""
        var used = 0
        for scalar in value.unicodeScalars {
            let len = scalar.utf8.count
            if used + len > maxBytes {
                break
            }
            result.unicodeScalars.append(scalar)
            used += len
        }
        return result
    }
}

/// Pure-Swift parser for `tetherly_file_transfers_json()`.
public enum FileTransferParser {
    public static func parse(_ json: String) -> [FileTransferStatus] {
        let trimmed = json.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let data = trimmed.data(using: .utf8),
              let decoded = try? JSONDecoder().decode([FileTransferStatus].self, from: data) else {
            return []
        }
        return decoded
    }
}

/// Pure-Swift transfer row visibility & dismiss-key policy matching Android `InboxFilePolicy`.
public enum FileTransferFilterPolicy {
    public static func dismissKey(for transfer: FileTransferStatus) -> String {
        "\(transfer.transferId):\(transfer.state)"
    }

    public static func filterVisible(
        _ transfers: [FileTransferStatus],
        dismissedKeys: Set<String> = []
    ) -> [FileTransferStatus] {
        var active: [FileTransferStatus] = []
        var terminal: [FileTransferStatus] = []
        for transfer in transfers {
            if transfer.isActive {
                active.append(transfer)
            } else if transfer.isFailed || transfer.isCancelled || (transfer.isOutbound && transfer.isCompleted) {
                if !dismissedKeys.contains(dismissKey(for: transfer)) {
                    terminal.append(transfer)
                }
            }
        }
        return active.reversed() + terminal.reversed()
    }

    public static func pruneDismissedKeys(
        _ dismissedKeys: Set<String>,
        liveTransfers: [FileTransferStatus]
    ) -> Set<String> {
        guard !liveTransfers.isEmpty else { return [] }
        let liveKeys = Set(liveTransfers.map { dismissKey(for: $0) })
        return dismissedKeys.intersection(liveKeys)
    }
}

/// Pure-Swift DNS-SD TXT record parser (`[len][key=value]...` per RFC 6763) avoiding
/// deprecated / crash-prone `NetService.dictionary(fromTXTRecord:)` Swift bridging.
public enum BonjourTXTRecordParser {
    public static func parse(_ data: Data?) -> [String: String] {
        guard let data, !data.isEmpty else { return [:] }
        var result: [String: String] = [:]
        data.withUnsafeBytes { rawBuf in
            let bytes = rawBuf.bindMemory(to: UInt8.self)
            let count = bytes.count
            var offset = 0
            while offset < count {
                let entryLen = Int(bytes[offset])
                offset += 1
                guard entryLen > 0, offset + entryLen <= count else {
                    if entryLen == 0 { continue }
                    break
                }
                let slice = Data(bytes: bytes.baseAddress!.advanced(by: offset), count: entryLen)
                offset += entryLen
                if let eqIdx = slice.firstIndex(of: 0x3D) { // '='
                    let keyData = slice[..<eqIdx]
                    let valData = slice[slice.index(after: eqIdx)...]
                    if let key = String(data: keyData, encoding: .utf8)?
                        .trimmingCharacters(in: .whitespacesAndNewlines),
                       !key.isEmpty,
                       let val = String(data: valData, encoding: .utf8) {
                        result[key] = val
                    }
                }
            }
        }
        return result
    }

    public static func extractDeviceId(from data: Data?) -> String? {
        let entries = parse(data)
        guard let raw = entries["id"]?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return nil
        }
        return raw
    }
}
