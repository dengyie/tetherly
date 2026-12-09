// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation
import Network

public struct DiscoveredHost: Identifiable, Hashable, Sendable {
    public let name: String
    public let host: String
    public let port: UInt16

    public var id: String { "\(name)|\(host)|\(port)" }

    public init(name: String, host: String, port: UInt16) {
        self.name = name
        self.host = host
        self.port = port
    }
}

/// Bonjour / mDNS discovery for `_tetherly._tcp` desktop nodes on the local network.
@MainActor
public final class LanBrowser: ObservableObject {
    @Published public private(set) var discoveredHosts: [DiscoveredHost] = []
    @Published public private(set) var isScanning = false
    @Published public private(set) var lastError: String?

    private let queue = DispatchQueue(label: "app.tetherly.ios.lan-browser", qos: .utility)
    private let cleanup = CleanupBox()
    private var resolvedByEndpointKey: [String: DiscoveredHost] = [:]

    private final class CleanupBox: @unchecked Sendable {
        private let lock = NSLock()
        private var browser: NWBrowser?
        private var pendingResolvers: [String: NWConnection] = [:]

        func setBrowser(_ b: NWBrowser?) {
            lock.lock()
            let old = browser
            browser = b
            lock.unlock()
            old?.cancel()
        }

        func hasResolver(for key: String) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            return pendingResolvers[key] != nil
        }

        func setResolver(_ conn: NWConnection, for key: String) {
            lock.lock()
            let old = pendingResolvers.updateValue(conn, forKey: key)
            lock.unlock()
            old?.cancel()
        }

        @discardableResult
        func removeResolver(for key: String) -> NWConnection? {
            lock.lock()
            defer { lock.unlock() }
            return pendingResolvers.removeValue(forKey: key)
        }

        func pruneResolvers(keeping activeKeys: Set<String>) {
            lock.lock()
            var removed: [NWConnection] = []
            for staleKey in pendingResolvers.keys where !activeKeys.contains(staleKey) {
                if let conn = pendingResolvers.removeValue(forKey: staleKey) {
                    removed.append(conn)
                }
            }
            lock.unlock()
            for conn in removed {
                conn.cancel()
            }
        }

        func cancelAll() {
            lock.lock()
            let b = browser
            browser = nil
            let conns = Array(pendingResolvers.values)
            pendingResolvers.removeAll()
            lock.unlock()
            b?.cancel()
            for conn in conns {
                conn.cancel()
            }
        }
    }

    public init() {}

    deinit {
        cleanup.cancelAll()
    }

    public func start() {
        stop()

        let params = NWParameters.tcp
        params.includePeerToPeer = true
        let descriptor = NWBrowser.Descriptor.bonjour(type: "_tetherly._tcp", domain: nil)
        let newBrowser = NWBrowser(for: descriptor, using: params)

        newBrowser.stateUpdateHandler = { [weak self] state in
            Task { @MainActor [weak self] in
                guard let self else { return }
                switch state {
                case .ready:
                    self.isScanning = true
                    self.lastError = nil
                case .failed(let error):
                    self.isScanning = false
                    self.lastError = "局域网扫描失败: \(error.localizedDescription)"
                    self.stop()
                case .cancelled:
                    self.isScanning = false
                default:
                    break
                }
            }
        }

        newBrowser.browseResultsChangedHandler = { [weak self] results, _ in
            Task { @MainActor [weak self] in
                self?.handleResults(results)
            }
        }

        cleanup.setBrowser(newBrowser)
        isScanning = true
        lastError = nil
        newBrowser.start(queue: queue)
    }

    public func stop() {
        cleanup.cancelAll()
        isScanning = false
    }

    private func handleResults(_ results: Set<NWBrowser.Result>) {
        var activeKeys = Set<String>()

        for result in results {
            let key = endpointKey(result.endpoint)
            activeKeys.insert(key)

            switch result.endpoint {
            case .hostPort(let host, let port):
                let cleanHost = normalizeHost(host.debugDescription)
                let portNum = port.rawValue
                if !cleanHost.isEmpty && portNum > 0 {
                    resolvedByEndpointKey[key] = DiscoveredHost(
                        name: cleanHost,
                        host: cleanHost,
                        port: portNum
                    )
                }

            case .service(let name, _, _, _):
                if resolvedByEndpointKey[key] == nil && !cleanup.hasResolver(for: key) {
                    resolveServiceEndpoint(result.endpoint, serviceName: name, key: key)
                }

            default:
                break
            }
        }

        // Prune departed endpoints
        for staleKey in resolvedByEndpointKey.keys where !activeKeys.contains(staleKey) {
            resolvedByEndpointKey.removeValue(forKey: staleKey)
        }
        cleanup.pruneResolvers(keeping: activeKeys)

        rebuildPublishedList()
    }

    private func resolveServiceEndpoint(_ endpoint: NWEndpoint, serviceName: String, key: String) {
        let params = NWParameters.tcp
        params.includePeerToPeer = true
        let conn = NWConnection(to: endpoint, using: params)
        cleanup.setResolver(conn, for: key)

        conn.stateUpdateHandler = { [weak self, weak conn] state in
            switch state {
            case .ready:
                let resolvedEndpoint = conn?.currentPath?.remoteEndpoint
                conn?.cancel()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.cleanup.removeResolver(for: key)
                    if case .hostPort(let host, let port) = resolvedEndpoint {
                        let hostStr = self.extractHostString(host)
                        let portNum = port.rawValue
                        if !hostStr.isEmpty && portNum > 0 {
                            self.resolvedByEndpointKey[key] = DiscoveredHost(
                                name: serviceName,
                                host: hostStr,
                                port: portNum
                            )
                            self.rebuildPublishedList()
                        }
                    }
                }
            case .failed, .cancelled:
                conn?.cancel()
                Task { @MainActor [weak self] in
                    self?.cleanup.removeResolver(for: key)
                }
            default:
                break
            }
        }

        conn.start(queue: queue)
    }

    private func rebuildPublishedList() {
        let unique = Set(resolvedByEndpointKey.values)
        discoveredHosts = unique.sorted {
            if $0.name != $1.name {
                return $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending
            }
            return $0.host < $1.host
        }
    }

    private func endpointKey(_ endpoint: NWEndpoint) -> String {
        switch endpoint {
        case .service(let name, let type, let domain, let interface):
            return "svc:\(name)|\(type)|\(domain)|\(interface?.name ?? "")"
        case .hostPort(let host, let port):
            return "hp:\(host)|\(port.rawValue)"
        default:
            return String(describing: endpoint)
        }
    }

    private func extractHostString(_ host: NWEndpoint.Host) -> String {
        switch host {
        case .ipv4(let addr):
            return normalizeHost(addr.debugDescription)
        case .ipv6(let addr):
            return normalizeHost(addr.debugDescription)
        case .name(let name, _):
            return name
        @unknown default:
            return normalizeHost(host.debugDescription)
        }
    }

    private func normalizeHost(_ raw: String) -> String {
        var cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if let pctIdx = cleaned.firstIndex(of: "%") {
            cleaned = String(cleaned[..<pctIdx])
        }
        return cleaned
    }
}
