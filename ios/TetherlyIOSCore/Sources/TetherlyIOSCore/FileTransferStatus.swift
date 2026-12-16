// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

/// Snapshot of an active or recent inbound file transfer emitted by `tetherly_file_transfers_json()`.
public struct FileTransferStatus: Codable, Equatable, Identifiable, Sendable {
    public let transferId: String
    public let fileName: String
    public let bytesReceived: UInt64
    public let totalBytes: UInt64
    public let state: String
    public let error: String?

    public var id: String { transferId }

    enum CodingKeys: String, CodingKey {
        case transferId = "transfer_id"
        case fileName = "file_name"
        case bytesReceived = "bytes_received"
        case totalBytes = "total_bytes"
        case state
        case error
    }

    public init(
        transferId: String,
        fileName: String,
        bytesReceived: UInt64,
        totalBytes: UInt64,
        state: String,
        error: String? = nil
    ) {
        self.transferId = transferId
        self.fileName = fileName
        self.bytesReceived = bytesReceived
        self.totalBytes = totalBytes
        self.state = state
        self.error = error
    }

    /// Bounded progress fraction in `0.0...1.0`, guarding `totalBytes == 0`.
    public var progressFraction: Double {
        guard totalBytes > 0 else { return 0.0 }
        let ratio = Double(bytesReceived) / Double(totalBytes)
        return min(1.0, max(0.0, ratio))
    }

    public var isActive: Bool {
        state == "receiving"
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
            } else if transfer.isFailed || transfer.isCancelled {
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
