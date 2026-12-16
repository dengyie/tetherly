// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation
import SwiftUI
import UIKit

private final class OrientationMaskStore: @unchecked Sendable {
    static let shared = OrientationMaskStore()

    private let lock = NSLock()
    private var mask: UIInterfaceOrientationMask = .allButUpsideDown

    func get() -> UIInterfaceOrientationMask {
        lock.lock()
        defer { lock.unlock() }
        return mask
    }

    func set(_ newMask: UIInterfaceOrientationMask) {
        lock.lock()
        mask = newMask
        lock.unlock()
    }
}

/// Manages portrait/landscape interface orientation locks for `RemoteDesktopView` on iOS 16+
/// via `UIWindowScene.requestGeometryUpdate` and `UIApplicationDelegateAdaptor`.
@MainActor
public final class OrientationController: ObservableObject {
    public static let shared = OrientationController()

    @Published public var autoLandscapeOnRemoteDesktop: Bool = true
    @Published public private(set) var isLandscape: Bool = false
    @Published public private(set) var supportedOrientations: UIInterfaceOrientationMask = .allButUpsideDown

    private init() {
        let initial: UIInterfaceOrientationMask = UIDevice.current.userInterfaceIdiom == .pad
            ? .all
            : .allButUpsideDown
        supportedOrientations = initial
        OrientationMaskStore.shared.set(initial)
    }

    public nonisolated static func currentSupportedOrientationsMask() -> UIInterfaceOrientationMask {
        OrientationMaskStore.shared.get()
    }

    public func enterRemoteDesktop() {
        if autoLandscapeOnRemoteDesktop {
            setOrientation(landscape: true)
        } else {
            syncIsLandscapeFromActiveScene()
        }
    }

    public func toggleOrientation() {
        syncIsLandscapeFromActiveScene()
        setOrientation(landscape: !isLandscape)
    }

    public func setOrientation(landscape: Bool) {
        let mask: UIInterfaceOrientationMask = landscape ? .landscape : .portrait
        isLandscape = landscape
        updateSupportedMask(mask)
        requestGeometryUpdate(mask: mask)
    }

    public func exitRemoteDesktop() {
        let defaultMask: UIInterfaceOrientationMask = UIDevice.current.userInterfaceIdiom == .pad
            ? .all
            : .allButUpsideDown
        updateSupportedMask(defaultMask)
        if UIDevice.current.userInterfaceIdiom == .phone && isLandscape {
            requestGeometryUpdate(mask: .portrait)
        } else {
            requestGeometryUpdate(mask: defaultMask)
        }
        isLandscape = false
    }

    private func updateSupportedMask(_ mask: UIInterfaceOrientationMask) {
        supportedOrientations = mask
        OrientationMaskStore.shared.set(mask)
    }

    private func syncIsLandscapeFromActiveScene() {
        let windowScenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let activeScene = windowScenes.first(where: { $0.activationState == .foregroundActive })
            ?? windowScenes.first
        if let orientation = activeScene?.interfaceOrientation, orientation != .unknown {
            isLandscape = orientation.isLandscape
        }
    }

    private func requestGeometryUpdate(mask: UIInterfaceOrientationMask) {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        for scene in scenes {
            if #available(iOS 16.0, *) {
                for window in scene.windows {
                    window.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
                }
                let preferences = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: mask)
                scene.requestGeometryUpdate(preferences) { _ in }
            }
        }
    }
}

/// `UIApplicationDelegate` adaptor exposing `OrientationController`'s active orientation mask to UIKit.
public final class TetherlyAppDelegate: NSObject, UIApplicationDelegate {
    public override init() {
        super.init()
    }

    public func application(
        _ application: UIApplication,
        supportedInterfaceOrientationsFor window: UIWindow?
    ) -> UIInterfaceOrientationMask {
        OrientationController.currentSupportedOrientationsMask()
    }
}
