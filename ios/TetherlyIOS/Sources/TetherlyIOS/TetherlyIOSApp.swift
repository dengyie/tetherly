// SPDX-License-Identifier: Apache-2.0 OR MIT

import os.log
import SwiftUI

#if TETHERLY_IOS_APP_MAIN
@main
#endif
public struct TetherlyIOSApp: App {
    @UIApplicationDelegateAdaptor(TetherlyAppDelegate.self) private var appDelegate

    public init() {}

    public var body: some Scene {
        WindowGroup {
            TetherlyRootView()
        }
    }
}

public struct TetherlyRootView: View {
    private static let logger = Logger(subsystem: "app.tetherly.ios", category: "URLRouting")

    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var bridge = TetherlyBridge()
    @StateObject private var lanBrowser = LanBrowser()
    @State private var incomingPairUri: String?

    public init() {}

    public var body: some View {
        MainHubView(
            bridge: bridge,
            lanBrowser: lanBrowser,
            incomingPairUri: $incomingPairUri
        )
        .onAppear {
            bridge.initialize()
            lanBrowser.start()
            // Note: On iOS 16–26, system-wide capture uses ReplayKit Broadcast Upload
            // Extension (`SampleHandler`) over App Group `mirror.sock`.
            // If targeting `#available(iOS 27.0, *)` in the future with in-app ScreenCaptureKit
            // (`SCStream`), frames can feed `tetherly_mirror_push_h264` directly without IPC.
        }
        .onChange(of: scenePhase) { newPhase in
            switch newPhase {
            case .active:
                lanBrowser.resumeIfNeeded()
                bridge.setAppActive(true)
                bridge.syncLocalClipboardIfNeeded()
                bridge.refreshStatus()
            case .background:
                lanBrowser.pauseForBackground()
                bridge.setAppActive(false)
            default:
                break
            }
        }
        .onOpenURL { url in
            guard url.scheme?.lowercased() == "tetherly" else {
                return
            }
            let host = url.host?.lowercased() ?? ""
            if host == "pair" {
                incomingPairUri = url.absoluteString
            } else {
                Self.logger.info("Ignoring unsupported tetherly URL route: \(host, privacy: .public)")
            }
        }
    }
}
