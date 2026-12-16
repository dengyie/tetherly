// SPDX-License-Identifier: Apache-2.0 OR MIT

import SwiftUI
import TetherlyIOS

@main
struct TetherlyAppMain: App {
    @UIApplicationDelegateAdaptor(TetherlyAppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup {
            TetherlyRootView()
        }
    }
}
