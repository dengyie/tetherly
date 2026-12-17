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
        let rawExtSuffix = ext.isEmpty ? "" : ".\(ext)"
        let stem = (!rawExtSuffix.isEmpty && safeDisplay.hasSuffix(rawExtSuffix))
            ? String(safeDisplay.dropLast(rawExtSuffix.count))
            : safeDisplay
        let availableForDisplay = max(4, limit - prefixWithSep.utf8.count)
        let maxExtBytes = min(32, max(0, availableForDisplay - 4))
        let extSuffix: String
        if rawExtSuffix.utf8.count <= maxExtBytes {
            extSuffix = rawExtSuffix
        } else {
            let truncatedExt = truncateUTF8(rawExtSuffix, maxBytes: maxExtBytes)
            extSuffix = (truncatedExt == ".") ? "" : truncatedExt
        }
        let maxStemBytes = max(4, availableForDisplay - extSuffix.utf8.count)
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

public enum OutboundFileValidationError: Error, Equatable, Sendable {
    case emptyFile
    case exceedsMaxSize(actualBytes: UInt64, maxBytes: UInt64)
    case insufficientStorage(requiredBytes: UInt64, availableBytes: UInt64)
}

/// Pure-Swift pre-copy size & storage validator matching Android's 2 GiB cap
/// so oversized, empty, or out-of-space selections fail fast before staging copies.
public enum OutboundFileValidator {
    public static let maxFileBytes: UInt64 = 2 * 1024 * 1024 * 1024 // 2 GiB

    public static func validateFileSize(
        fileSizeBytes: UInt64,
        availableCapacityBytes: UInt64?
    ) -> OutboundFileValidationError? {
        if fileSizeBytes == 0 {
            return .emptyFile
        }
        if fileSizeBytes > maxFileBytes {
            return .exceedsMaxSize(actualBytes: fileSizeBytes, maxBytes: maxFileBytes)
        }
        if let availableCapacityBytes, fileSizeBytes > availableCapacityBytes {
            return .insufficientStorage(
                requiredBytes: fileSizeBytes,
                availableBytes: availableCapacityBytes
            )
        }
        return nil
    }

    public static func errorMessage(for error: OutboundFileValidationError) -> String {
        switch error {
        case .emptyFile:
            return "不支持发送空文件（0 字节）"
        case .exceedsMaxSize(let actualBytes, let maxBytes):
            return "文件过大（\(formatByteCount(actualBytes))），单次最大支持 \(formatByteCount(maxBytes))"
        case .insufficientStorage(let requiredBytes, let availableBytes):
            return "设备可用空间不足（需要 \(formatByteCount(requiredBytes))，可用 \(formatByteCount(availableBytes))）"
        }
    }

    public static func formatByteCount(_ bytes: UInt64) -> String {
        let gib: UInt64 = 1024 * 1024 * 1024
        let mib: UInt64 = 1024 * 1024
        let kib: UInt64 = 1024
        if bytes >= gib {
            if bytes % gib == 0 {
                return "\(bytes / gib) GiB"
            }
            let hundredths = (bytes &* 100 &+ (gib / 2)) / gib
            let frac = hundredths % 100
            let fracStr = frac < 10 ? "0\(frac)" : "\(frac)"
            return "\(hundredths / 100).\(fracStr) GiB"
        }
        if bytes >= mib {
            if bytes % mib == 0 {
                return "\(bytes / mib) MiB"
            }
            let tenths = (bytes &* 10 &+ (mib / 2)) / mib
            return "\(tenths / 10).\(tenths % 10) MiB"
        }
        if bytes >= kib {
            if bytes % kib == 0 {
                return "\(bytes / kib) KiB"
            }
            let tenths = (bytes &* 10 &+ (kib / 2)) / kib
            return "\(tenths / 10).\(tenths % 10) KiB"
        }
        return "\(bytes) B"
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
