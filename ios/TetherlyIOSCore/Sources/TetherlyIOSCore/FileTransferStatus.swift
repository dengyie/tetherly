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
