// SPDX-License-Identifier: Apache-2.0 OR MIT

import Darwin
import Foundation
import Network
import TetherlyIOSCore

public struct DiscoveredHost: Identifiable, Hashable, Sendable {
    public let name: String
    public let host: String
    public let port: UInt16
    public let deviceId: String?

    public var id: String { "\(name)|\(host)|\(port)" }

    public init(name: String, host: String, port: UInt16, deviceId: String? = nil) {
        self.name = name
        self.host = host
        self.port = port
        self.deviceId = deviceId
    }
}

/// Bonjour / mDNS discovery for `_tetherly._tcp` desktop nodes on the local network.
/// Uses pure mDNS `NetService.resolve(withTimeout:)` rather than opening TCP connections to port 45717.
@MainActor
public final class LanBrowser: ObservableObject {
    @Published public private(set) var discoveredHosts: [DiscoveredHost] = []
    @Published public private(set) var isScanning = false
    @Published public private(set) var lastError: String?

    private let queue = DispatchQueue(label: "app.tetherly.ios.lan-browser", qos: .utility)
    private let cleanup = CleanupBox()
    private var resolvedByEndpointKey: [String: DiscoveredHost] = [:]
    private var activeNetResolvers: [String: NetServiceResolverProxy] = [:]
    private var wantsScanActive = false

    private final class CleanupBox: @unchecked Sendable {
        private let lock = NSLock()
        private var browser: NWBrowser?
        private var services: [String: NetService] = [:]

        func setBrowser(_ b: NWBrowser?) {
            lock.lock()
            let old = browser
            browser = b
            lock.unlock()
            old?.cancel()
        }

        func registerService(_ service: NetService, for key: String) {
            lock.lock()
            let old = services.updateValue(service, forKey: key)
            lock.unlock()
            if let old {
                DispatchQueue.main.async { old.stop() }
            }
        }

        func unregisterService(for key: String) {
            lock.lock()
            let old = services.removeValue(forKey: key)
            lock.unlock()
            if let old {
                if Thread.isMainThread {
                    old.stop()
                } else {
                    DispatchQueue.main.async { old.stop() }
                }
            }
        }

        func pruneServices(keeping activeKeys: Set<String>) {
            lock.lock()
            var removed: [NetService] = []
            for key in services.keys where !activeKeys.contains(key) {
                if let svc = services.removeValue(forKey: key) {
                    removed.append(svc)
                }
            }
            lock.unlock()
            if !removed.isEmpty {
                if Thread.isMainThread {
                    removed.forEach { $0.stop() }
                } else {
                    DispatchQueue.main.async { removed.forEach { $0.stop() } }
                }
            }
        }

        func cancelAll() {
            lock.lock()
            let b = browser
            browser = nil
            let pendingServices = Array(services.values)
            services.removeAll()
            lock.unlock()
            b?.cancel()
            if !pendingServices.isEmpty {
                if Thread.isMainThread {
                    pendingServices.forEach { $0.stop() }
                } else {
                    DispatchQueue.main.async { pendingServices.forEach { $0.stop() } }
                }
            }
        }
    }

    public init() {}

    deinit {
        cleanup.cancelAll()
    }

    public func start() {
        wantsScanActive = true
        beginDiscovery()
    }

    public func stop() {
        wantsScanActive = false
        stopDiscoveryOnly()
    }

    public func pauseForBackground() {
        stopDiscoveryOnly()
    }

    public func resumeIfNeeded() {
        guard wantsScanActive, !isScanning else { return }
        beginDiscovery()
    }

    private func stopDiscoveryOnly() {
        cleanup.cancelAll()
        for proxy in activeNetResolvers.values {
            proxy.cancel()
        }
        activeNetResolvers.removeAll()
        resolvedByEndpointKey.removeAll()
        discoveredHosts = []
        isScanning = false
    }

    private func beginDiscovery() {
        stopDiscoveryOnly()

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
                    self.stopDiscoveryOnly()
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

    private func handleResults(_ results: Set<NWBrowser.Result>) {
        var activeKeys = Set<String>()

        for result in results {
            let key = endpointKey(result.endpoint)
            activeKeys.insert(key)

            switch result.endpoint {
            case .hostPort(let host, let port):
                let cleanHost = extractHostString(host)
                let portNum = port.rawValue
                if !cleanHost.isEmpty && portNum > 0 {
                    resolvedByEndpointKey[key] = DiscoveredHost(
                        name: cleanHost,
                        host: cleanHost,
                        port: portNum
                    )
                }

            case .service(let name, let type, let domain, _):
                if resolvedByEndpointKey[key] == nil && activeNetResolvers[key] == nil {
                    resolveViaMDNS(name: name, type: type, domain: domain, key: key)
                }

            default:
                break
            }
        }

        // Prune departed endpoints
        for staleKey in resolvedByEndpointKey.keys where !activeKeys.contains(staleKey) {
            resolvedByEndpointKey.removeValue(forKey: staleKey)
        }
        for staleKey in activeNetResolvers.keys where !activeKeys.contains(staleKey) {
            activeNetResolvers.removeValue(forKey: staleKey)?.cancel()
        }
        cleanup.pruneServices(keeping: activeKeys)

        rebuildPublishedList()
    }

    private func resolveViaMDNS(name: String, type: String, domain: String, key: String) {
        let normalizedDomain = domain.isEmpty ? "local." : domain
        let normalizedType = type.hasSuffix(".") ? type : "\(type)."
        let service = NetService(domain: normalizedDomain, type: normalizedType, name: name)
        let proxy = NetServiceResolverProxy(
            service: service,
            onResolved: { [weak self] resolvedHost, resolvedPort, deviceId in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.activeNetResolvers.removeValue(forKey: key)
                    self.cleanup.unregisterService(for: key)
                    if !resolvedHost.isEmpty && resolvedPort > 0 {
                        self.resolvedByEndpointKey[key] = DiscoveredHost(
                            name: name,
                            host: resolvedHost,
                            port: resolvedPort,
                            deviceId: deviceId
                        )
                        self.rebuildPublishedList()
                    }
                }
            },
            onFailed: { [weak self] in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.activeNetResolvers.removeValue(forKey: key)
                    self.cleanup.unregisterService(for: key)
                }
            }
        )
        activeNetResolvers[key] = proxy
        cleanup.registerService(service, for: key)
        proxy.start(timeout: 5.0)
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

private final class NetServiceResolverProxy: NSObject, NetServiceDelegate {
    private let service: NetService
    private let onResolved: (String, UInt16, String?) -> Void
    private let onFailed: () -> Void
    private var finished = false

    init(
        service: NetService,
        onResolved: @escaping (String, UInt16, String?) -> Void,
        onFailed: @escaping () -> Void
    ) {
        self.service = service
        self.onResolved = onResolved
        self.onFailed = onFailed
        super.init()
        service.delegate = self
    }

    func start(timeout: TimeInterval) {
        service.schedule(in: .main, forMode: .common)
        service.resolve(withTimeout: timeout)
    }

    func cancel() {
        guard !finished else { return }
        finished = true
        service.delegate = nil
        service.stop()
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard !finished else { return }
        finished = true
        sender.delegate = nil
        sender.stop()

        let portNum = UInt16(clamping: max(0, sender.port))
        let ips = Self.extractIPAddresses(from: sender.addresses ?? [])
        let deviceId = BonjourTXTRecordParser.extractDeviceId(from: sender.txtRecordData())
        if let bestIP = ips.first, portNum > 0 {
            onResolved(bestIP, portNum, deviceId)
        } else {
            onFailed()
        }
    }

    func netService(_ sender: NetService, didNotResolve errorDict: [String: NSNumber]) {
        guard !finished else { return }
        finished = true
        sender.delegate = nil
        sender.stop()
        onFailed()
    }

    private static func extractIPAddresses(from addresses: [Data]) -> [String] {
        var ipv4: [String] = []
        var ipv6: [String] = []

        for data in addresses {
            guard data.count >= MemoryLayout<sockaddr>.size else { continue }
            data.withUnsafeBytes { raw in
                guard let sa = raw.baseAddress?.assumingMemoryBound(to: sockaddr.self) else { return }
                let family = Int32(sa.pointee.sa_family)
                guard family == AF_INET || family == AF_INET6 else { return }

                var hostBuffer = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                let res = Darwin.getnameinfo(
                    sa,
                    socklen_t(data.count),
                    &hostBuffer,
                    socklen_t(hostBuffer.count),
                    nil,
                    0,
                    NI_NUMERICHOST
                )
                guard res == 0 else { return }
                var ip = String(cString: hostBuffer).trimmingCharacters(in: .whitespacesAndNewlines)
                if let pct = ip.firstIndex(of: "%") {
                    ip = String(ip[..<pct])
                }
                guard !ip.isEmpty else { return }

                if family == AF_INET {
                    if !ipv4.contains(ip) { ipv4.append(ip) }
                } else {
                    if !ip.lowercased().hasPrefix("fe80:") && !ipv6.contains(ip) {
                        ipv6.append(ip)
                    }
                }
            }
        }
        return ipv4 + ipv6
    }
}
