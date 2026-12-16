// SPDX-License-Identifier: Apache-2.0 OR MIT

import QuickLook
import SwiftUI
import UIKit

/// SwiftUI sheet wrapping `QLPreviewController` inside a `UINavigationController`
/// with an explicit Done button for previewing a single local received file.
public struct QuickLookPreviewSheet: UIViewControllerRepresentable {
    public let url: URL

    @Environment(\.dismiss) private var dismiss

    public init(url: URL) {
        self.url = url
    }

    public func makeCoordinator() -> Coordinator {
        let dismissAction = dismiss
        return Coordinator(url: url) {
            Task { @MainActor in
                dismissAction()
            }
        }
    }

    public func makeUIViewController(context: Context) -> UINavigationController {
        let preview = QLPreviewController()
        preview.dataSource = context.coordinator
        preview.navigationItem.leftBarButtonItem = UIBarButtonItem(
            title: "完成",
            style: .done,
            target: context.coordinator,
            action: #selector(Coordinator.doneTapped)
        )
        return UINavigationController(rootViewController: preview)
    }

    public func updateUIViewController(_ uiViewController: UINavigationController, context: Context) {
        context.coordinator.url = url
        if let preview = uiViewController.viewControllers.first as? QLPreviewController {
            preview.reloadData()
        }
    }

    public final class Coordinator: NSObject, QLPreviewControllerDataSource {
        var url: URL
        private let onDismiss: @Sendable () -> Void

        init(url: URL, onDismiss: @escaping @Sendable () -> Void) {
            self.url = url
            self.onDismiss = onDismiss
            super.init()
        }

        public func numberOfPreviewItems(in controller: QLPreviewController) -> Int {
            1
        }

        public func previewController(
            _ controller: QLPreviewController,
            previewItemAt index: Int
        ) -> QLPreviewItem {
            url as NSURL
        }

        @objc func doneTapped() {
            onDismiss()
        }
    }
}

/// SwiftUI sheet wrapping `UIActivityViewController` for Save to Files / AirDrop / Share,
/// configured with a safe popover source anchor for iPadOS.
public struct ActivityShareSheet: UIViewControllerRepresentable {
    public let url: URL

    public init(url: URL) {
        self.url = url
    }

    public func makeUIViewController(context: Context) -> UIActivityViewController {
        let controller = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        if let popover = controller.popoverPresentationController {
            let windowScene = UIApplication.shared.connectedScenes
                .compactMap { $0 as? UIWindowScene }
                .first
            let anchorView = windowScene?.windows.first(where: { $0.isKeyWindow })?.rootViewController?.view
            popover.sourceView = anchorView ?? controller.view
            if let bounds = popover.sourceView?.bounds {
                popover.sourceRect = CGRect(x: bounds.midX, y: bounds.midY, width: 1, height: 1)
            }
            popover.permittedArrowDirections = []
        }
        return controller
    }

    public func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
