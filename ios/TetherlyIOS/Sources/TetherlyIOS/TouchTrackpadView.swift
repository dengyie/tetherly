// SPDX-License-Identifier: Apache-2.0 OR MIT

import CTetherlyMobile
import Foundation
import SwiftUI
import TetherlyIOSCore
import UIKit

public enum RemoteControlMode: String, CaseIterable, Sendable {
    case trackpad = "触控板"
    case directTouch = "直触"
}

/// Observable trackpad state & pointer acceleration engine operating in normalized 0..=10000 coordinates.
@MainActor
public final class TrackpadController: ObservableObject {
    public static let coordMax: Int32 = TrackpadMath.coordMax
    public static let btnLeft = UInt8(TETHERLY_BTN_LEFT)
    public static let btnRight = UInt8(TETHERLY_BTN_RIGHT)
    public static let btnMiddle = UInt8(TETHERLY_BTN_MIDDLE)

    private static let minZoom: CGFloat = 1.0
    private static let maxZoom: CGFloat = 4.0

    @Published public var mode: RemoteControlMode = .trackpad {
        didSet {
            guard oldValue != mode else { return }
            cancelDirectTouch()
            setDragActive(false)
        }
    }
    @Published public private(set) var cursorX: Int32 = 5_000
    @Published public private(set) var cursorY: Int32 = 5_000
    @Published public private(set) var dragActive = false
    @Published public private(set) var directTouchButtonDown = false
    @Published public private(set) var zoomScale: CGFloat = 1.0
    @Published public private(set) var panOffset: CGSize = .zero
    @Published public var sensitivity: Double = 1.0
    @Published public var naturalScroll: Bool = true {
        didSet {
            scrollFracX = 0
            scrollFracY = 0
        }
    }
    @Published public var scrollWhileZoomed: Bool = false

    public var onPointerClickCommitted: (() -> Void)?

    private var fracX: Double = 0
    private var fracY: Double = 0
    private var scrollFracX: Double = 0
    private var scrollFracY: Double = 0

    public init() {}

    public func setCursor(x: Int32, y: Int32) {
        cursorX = min(max(x, 0), Self.coordMax)
        cursorY = min(max(y, 0), Self.coordMax)
        fracX = 0
        fracY = 0
    }

    public func onPointerDelta(dxPx: Double, dyPx: Double, dtMs: Double) {
        let step = TrackpadMath.pointerStep(
            dxPx: dxPx,
            dyPx: dyPx,
            dtMs: dtMs,
            sensitivity: sensitivity,
            fracX: &fracX,
            fracY: &fracY,
            cursorX: cursorX,
            cursorY: cursorY
        )
        guard step.changed else { return }
        cursorX = step.nextX
        cursorY = step.nextY
        TetherlyBridge.sendMove(x: cursorX, y: cursorY)
    }

    public func onDirectTouch(normX: Int32, normY: Int32, isDown: Bool, isMove: Bool) {
        let cx = min(max(normX, 0), Self.coordMax)
        let cy = min(max(normY, 0), Self.coordMax)

        if isDown {
            cursorX = cx
            cursorY = cy
            fracX = 0
            fracY = 0
            TetherlyBridge.sendMove(x: cx, y: cy)
            if !directTouchButtonDown {
                directTouchButtonDown = true
                TetherlyBridge.sendButton(mask: Self.btnLeft, down: true)
            }
        } else if isMove {
            guard directTouchButtonDown else { return }
            cursorX = cx
            cursorY = cy
            fracX = 0
            fracY = 0
            TetherlyBridge.sendMove(x: cx, y: cy)
        } else {
            guard directTouchButtonDown else { return }
            cursorX = cx
            cursorY = cy
            fracX = 0
            fracY = 0
            TetherlyBridge.sendMove(x: cx, y: cy)
            directTouchButtonDown = false
            TetherlyBridge.sendButton(mask: Self.btnLeft, down: false)
            onPointerClickCommitted?()
        }
    }

    public func cancelDirectTouch() {
        guard directTouchButtonDown else { return }
        directTouchButtonDown = false
        TetherlyBridge.sendButton(mask: Self.btnLeft, down: false)
    }

    public func onTap() {
        if dragActive {
            setDragActive(false)
            onPointerClickCommitted?()
            return
        }
        TetherlyBridge.sendButton(mask: Self.btnLeft, down: true)
        TetherlyBridge.sendButton(mask: Self.btnLeft, down: false)
        onPointerClickCommitted?()
    }

    public func onTwoFingerTap() {
        TetherlyBridge.sendButton(mask: Self.btnRight, down: true)
        TetherlyBridge.sendButton(mask: Self.btnRight, down: false)
        onPointerClickCommitted?()
    }

    public func onMiddleClick() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        TetherlyBridge.sendButton(mask: Self.btnMiddle, down: true)
        TetherlyBridge.sendButton(mask: Self.btnMiddle, down: false)
        onPointerClickCommitted?()
    }

    public func onTwoFingerScroll(dxPx: Double, dyPx: Double) {
        let step = TrackpadMath.wheelStep(
            dxPx: dxPx,
            dyPx: dyPx,
            fracX: &scrollFracX,
            fracY: &scrollFracY,
            naturalScroll: naturalScroll
        )
        guard step.dx != 0 || step.dy != 0 else { return }
        TetherlyBridge.sendWheel(dx: step.dx, dy: step.dy)
    }

    public func setDragActive(_ active: Bool) {
        guard dragActive != active else { return }
        dragActive = active
        if active {
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        }
        TetherlyBridge.sendButton(mask: Self.btnLeft, down: active)
    }

    public func applyPinchScale(_ factor: CGFloat) {
        guard factor.isFinite, factor > 0 else { return }
        let next = min(max(zoomScale * factor, Self.minZoom), Self.maxZoom)
        if next <= 1.01 {
            zoomScale = 1.0
            panOffset = .zero
            scrollWhileZoomed = false
        } else {
            zoomScale = next
        }
    }

    public func applyPinchZoom(
        factor: CGFloat,
        focal: CGPoint,
        prevFocal: CGPoint,
        containerSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) {
        let result = TrackpadMath.pinchZoomAt(
            currentZoom: Double(zoomScale),
            currentPanX: Double(panOffset.width),
            currentPanY: Double(panOffset.height),
            zoomFactor: Double(factor),
            focalX: Double(focal.x),
            focalY: Double(focal.y),
            prevFocalX: Double(prevFocal.x),
            prevFocalY: Double(prevFocal.y),
            containerSize: TetherlySize(width: Double(containerSize.width), height: Double(containerSize.height)),
            videoWidth: videoWidth,
            videoHeight: videoHeight,
            minZoom: Double(Self.minZoom),
            maxZoom: Double(Self.maxZoom)
        )
        zoomScale = CGFloat(result.zoomScale)
        panOffset = CGSize(width: result.panX, height: result.panY)
        if result.zoomScale <= 1.01 {
            scrollWhileZoomed = false
        }
    }

    public func applyZoomPan(dx: CGFloat, dy: CGFloat, maxBounds: CGSize) {
        applyZoomPan(dx: dx, dy: dy, containerSize: maxBounds, videoWidth: 0, videoHeight: 0)
    }

    public func applyZoomPan(
        dx: CGFloat,
        dy: CGFloat,
        containerSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) {
        let clamped = TrackpadMath.clampZoomPan(
            currentX: Double(panOffset.width),
            currentY: Double(panOffset.height),
            dx: Double(dx),
            dy: Double(dy),
            zoomScale: Double(zoomScale),
            containerSize: TetherlySize(width: Double(containerSize.width), height: Double(containerSize.height)),
            videoWidth: videoWidth,
            videoHeight: videoHeight
        )
        panOffset = CGSize(width: clamped.x, height: clamped.y)
    }

    public func reclampPan(maxBounds: CGSize) {
        reclampPan(containerSize: maxBounds, videoWidth: 0, videoHeight: 0)
    }

    public func reclampPan(
        containerSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) {
        let clamped = TrackpadMath.reclampPan(
            panX: Double(panOffset.width),
            panY: Double(panOffset.height),
            zoomScale: Double(zoomScale),
            containerSize: TetherlySize(width: Double(containerSize.width), height: Double(containerSize.height)),
            videoWidth: videoWidth,
            videoHeight: videoHeight
        )
        panOffset = CGSize(width: clamped.x, height: clamped.y)
    }

    public func resetZoom() {
        zoomScale = 1.0
        panOffset = .zero
        scrollWhileZoomed = false
    }

    /// Computes the aspect-fitted video rectangle inside `containerSize`.
    public static func videoRect(
        in containerSize: CGSize,
        videoWidth: UInt32,
        videoHeight: UInt32
    ) -> CGRect {
        let r = TrackpadMath.videoRect(
            in: TetherlySize(width: Double(containerSize.width), height: Double(containerSize.height)),
            videoWidth: videoWidth,
            videoHeight: videoHeight
        )
        return CGRect(x: r.x, y: r.y, width: r.width, height: r.height)
    }
}

/// Combined transparent touch gesture surface + local cursor overlay over the remote desktop stream.
/// Positioned outside the video's `.scaleEffect`/`.offset` so gestures remain full-screen while the
/// local cursor and direct-touch coordinates stay aligned with the zoomed/panned video rect.
public struct TouchTrackpadView: View {
    @ObservedObject public var controller: TrackpadController
    public let videoWidth: UInt32
    public let videoHeight: UInt32
    public let onThreeFingerTap: () -> Void

    public init(
        controller: TrackpadController,
        videoWidth: UInt32,
        videoHeight: UInt32,
        onThreeFingerTap: @escaping () -> Void
    ) {
        self.controller = controller
        self.videoWidth = videoWidth
        self.videoHeight = videoHeight
        self.onThreeFingerTap = onThreeFingerTap
    }

    public var body: some View {
        GeometryReader { geo in
            let transformed = TrackpadMath.transformedVideoRect(
                in: TetherlySize(width: Double(geo.size.width), height: Double(geo.size.height)),
                videoWidth: videoWidth,
                videoHeight: videoHeight,
                zoomScale: Double(controller.zoomScale),
                panX: Double(controller.panOffset.width),
                panY: Double(controller.panOffset.height)
            )
            let transformedRect = CGRect(
                x: transformed.x,
                y: transformed.y,
                width: transformed.width,
                height: transformed.height
            )

            ZStack(alignment: .topLeading) {
                TrackpadGestureRepresentable(
                    controller: controller,
                    videoWidth: videoWidth,
                    videoHeight: videoHeight,
                    onThreeFingerTap: onThreeFingerTap
                )

                if controller.mode == .trackpad {
                    let cx = transformedRect.minX
                        + (CGFloat(controller.cursorX) / CGFloat(TrackpadController.coordMax)) * transformedRect.width
                    let cy = transformedRect.minY
                        + (CGFloat(controller.cursorY) / CGFloat(TrackpadController.coordMax)) * transformedRect.height
                    LocalCursorOverlay(isDragging: controller.dragActive)
                        .position(x: cx, y: cy)
                        .allowsHitTesting(false)
                }
            }
            .onChange(of: geo.size) { newSize in
                controller.reclampPan(
                    containerSize: newSize,
                    videoWidth: videoWidth,
                    videoHeight: videoHeight
                )
            }
            .onChange(of: videoWidth) { newWidth in
                controller.reclampPan(
                    containerSize: geo.size,
                    videoWidth: newWidth,
                    videoHeight: videoHeight
                )
            }
            .onChange(of: videoHeight) { newHeight in
                controller.reclampPan(
                    containerSize: geo.size,
                    videoWidth: videoWidth,
                    videoHeight: newHeight
                )
            }
        }
    }
}

private struct LocalCursorOverlay: View {
    let isDragging: Bool

    var body: some View {
        ZStack {
            Circle()
                .fill(isDragging ? Color.accentColor.opacity(0.35) : Color.white.opacity(0.25))
                .frame(width: isDragging ? 24 : 18, height: isDragging ? 24 : 18)
            Image(systemName: "location.north.fill")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(.white)
                .shadow(color: .black.opacity(0.85), radius: 2, x: 0, y: 1)
                .rotationEffect(.degrees(-25))
                .offset(x: 4, y: 5)
        }
    }
}

private struct TrackpadGestureRepresentable: UIViewRepresentable {
    @ObservedObject var controller: TrackpadController
    let videoWidth: UInt32
    let videoHeight: UInt32
    let onThreeFingerTap: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(
            controller: controller,
            videoWidth: videoWidth,
            videoHeight: videoHeight,
            onThreeFingerTap: onThreeFingerTap
        )
    }

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.backgroundColor = .clear
        view.isMultipleTouchEnabled = true
        context.coordinator.installGestures(on: view)
        return view
    }

    func updateUIView(_ uiView: UIView, context: Context) {
        context.coordinator.controller = controller
        context.coordinator.videoWidth = videoWidth
        context.coordinator.videoHeight = videoHeight
        context.coordinator.onThreeFingerTap = onThreeFingerTap
    }

    @MainActor
    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var controller: TrackpadController
        var videoWidth: UInt32
        var videoHeight: UInt32
        var onThreeFingerTap: () -> Void

        private var lastPanPoint: CGPoint = .zero
        private var lastPanTime: CFTimeInterval = 0
        private weak var pinchRecognizer: UIPinchGestureRecognizer?
        private weak var twoPanRecognizer: UIPanGestureRecognizer?
        private var lastPinchFocal: CGPoint?
        private var isPinchActive = false

        nonisolated init(
            controller: TrackpadController,
            videoWidth: UInt32,
            videoHeight: UInt32,
            onThreeFingerTap: @escaping () -> Void
        ) {
            self.controller = controller
            self.videoWidth = videoWidth
            self.videoHeight = videoHeight
            self.onThreeFingerTap = onThreeFingerTap
            super.init()
        }

        func installGestures(on view: UIView) {
            let oneTap = UITapGestureRecognizer(target: self, action: #selector(handleOneFingerTap(_:)))
            oneTap.numberOfTouchesRequired = 1
            oneTap.buttonMaskRequired = .primary

            let secondaryTap = UITapGestureRecognizer(target: self, action: #selector(handleSecondaryClick(_:)))
            secondaryTap.numberOfTouchesRequired = 1
            secondaryTap.buttonMaskRequired = .secondary

            let twoTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
            twoTap.numberOfTouchesRequired = 2

            let threeTap = UITapGestureRecognizer(target: self, action: #selector(handleThreeFingerTap(_:)))
            threeTap.numberOfTouchesRequired = 3

            let onePan = UIPanGestureRecognizer(target: self, action: #selector(handleOneFingerPan(_:)))
            onePan.minimumNumberOfTouches = 1
            onePan.maximumNumberOfTouches = 1
            onePan.delegate = self

            let twoPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
            twoPan.minimumNumberOfTouches = 2
            twoPan.maximumNumberOfTouches = 2
            twoPan.allowedScrollTypesMask = .all
            twoPan.delegate = self
            twoPanRecognizer = twoPan

            let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
            longPress.minimumPressDuration = 0.35
            longPress.delegate = self

            let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
            pinch.delegate = self
            pinchRecognizer = pinch

            let hover = UIHoverGestureRecognizer(target: self, action: #selector(handleHover(_:)))

            view.addGestureRecognizer(oneTap)
            view.addGestureRecognizer(secondaryTap)
            view.addGestureRecognizer(twoTap)
            view.addGestureRecognizer(threeTap)
            view.addGestureRecognizer(onePan)
            view.addGestureRecognizer(twoPan)
            view.addGestureRecognizer(longPress)
            view.addGestureRecognizer(pinch)
            view.addGestureRecognizer(hover)
        }

        @objc private func handleOneFingerTap(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended, let view = gr.view else { return }
            if controller.mode == .directTouch {
                let pt = normalizedPoint(gr.location(in: view), in: view.bounds.size)
                controller.onDirectTouch(normX: pt.x, normY: pt.y, isDown: true, isMove: false)
                controller.onDirectTouch(normX: pt.x, normY: pt.y, isDown: false, isMove: false)
            } else {
                controller.onTap()
            }
        }

        @objc private func handleSecondaryClick(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended, let view = gr.view else { return }
            let pt = normalizedPoint(gr.location(in: view), in: view.bounds.size)
            controller.setCursor(x: pt.x, y: pt.y)
            TetherlyBridge.sendMove(x: pt.x, y: pt.y)
            controller.onTwoFingerTap()
        }

        @objc private func handleTwoFingerTap(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended else { return }
            controller.cancelDirectTouch()
            if controller.mode == .directTouch, let view = gr.view {
                let pt = normalizedPoint(gr.location(in: view), in: view.bounds.size)
                TetherlyBridge.sendMove(x: pt.x, y: pt.y)
            }
            controller.onTwoFingerTap()
        }

        @objc private func handleThreeFingerTap(_ gr: UITapGestureRecognizer) {
            guard gr.state == .ended else { return }
            controller.cancelDirectTouch()
            onThreeFingerTap()
        }

        @objc private func handleOneFingerPan(_ gr: UIPanGestureRecognizer) {
            guard let view = gr.view else { return }
            let location = gr.location(in: view)
            let now = CACurrentMediaTime()

            if controller.mode == .directTouch {
                if gr.numberOfTouches > 1 {
                    controller.cancelDirectTouch()
                    return
                }
                let pt = normalizedPoint(location, in: view.bounds.size)
                switch gr.state {
                case .began:
                    controller.onDirectTouch(normX: pt.x, normY: pt.y, isDown: true, isMove: false)
                case .changed:
                    controller.onDirectTouch(normX: pt.x, normY: pt.y, isDown: false, isMove: true)
                case .ended:
                    controller.onDirectTouch(normX: pt.x, normY: pt.y, isDown: false, isMove: false)
                case .cancelled, .failed:
                    controller.cancelDirectTouch()
                default:
                    break
                }
                return
            }

            switch gr.state {
            case .began:
                lastPanPoint = location
                lastPanTime = now
            case .changed:
                let dx = Double(location.x - lastPanPoint.x)
                let dy = Double(location.y - lastPanPoint.y)
                let dtMs = max((now - lastPanTime) * 1000.0, 1.0)
                lastPanPoint = location
                lastPanTime = now
                controller.onPointerDelta(dxPx: dx, dyPx: dy, dtMs: dtMs)
            default:
                break
            }
        }

        @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
            guard let view = gr.view else { return }
            let delta = gr.translation(in: view)
            gr.setTranslation(.zero, in: view)

            if gr.state == .began {
                controller.cancelDirectTouch()
            }

            let pinchInProgress = isPinchActive
                || pinchRecognizer?.state == .began
                || pinchRecognizer?.state == .changed
            if pinchInProgress {
                return
            }

            switch gr.state {
            case .began, .changed:
                guard delta.x != 0 || delta.y != 0 else { return }
                let isIndirectScroll = (gr.numberOfTouches == 0)
                if !isIndirectScroll && controller.zoomScale > 1.02 && !controller.scrollWhileZoomed {
                    controller.applyZoomPan(
                        dx: delta.x,
                        dy: delta.y,
                        containerSize: view.bounds.size,
                        videoWidth: videoWidth,
                        videoHeight: videoHeight
                    )
                } else {
                    controller.onTwoFingerScroll(dxPx: Double(delta.x), dyPx: Double(delta.y))
                }
            default:
                break
            }
        }

        @objc private func handleLongPress(_ gr: UILongPressGestureRecognizer) {
            guard let view = gr.view else { return }
            let location = gr.location(in: view)

            if controller.mode == .directTouch {
                if gr.state == .began {
                    controller.cancelDirectTouch()
                    let pt = normalizedPoint(location, in: view.bounds.size)
                    TetherlyBridge.sendMove(x: pt.x, y: pt.y)
                    UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                    TetherlyBridge.sendButton(mask: TrackpadController.btnRight, down: true)
                    TetherlyBridge.sendButton(mask: TrackpadController.btnRight, down: false)
                    controller.onPointerClickCommitted?()
                }
                return
            }

            let now = CACurrentMediaTime()
            switch gr.state {
            case .began:
                lastPanPoint = location
                lastPanTime = now
                controller.setDragActive(true)
            case .changed:
                let dx = Double(location.x - lastPanPoint.x)
                let dy = Double(location.y - lastPanPoint.y)
                let dtMs = max((now - lastPanTime) * 1000.0, 1.0)
                lastPanPoint = location
                lastPanTime = now
                controller.onPointerDelta(dxPx: dx, dyPx: dy, dtMs: dtMs)
            case .ended, .cancelled, .failed:
                controller.setDragActive(false)
                controller.onPointerClickCommitted?()
            default:
                break
            }
        }

        @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
            switch gr.state {
            case .began:
                isPinchActive = true
                controller.cancelDirectTouch()
                if let view = gr.view, gr.numberOfTouches >= 2 {
                    lastPinchFocal = gr.location(in: view)
                } else {
                    lastPinchFocal = nil
                }
                gr.scale = 1.0
            case .changed:
                isPinchActive = true
                if let view = gr.view, gr.numberOfTouches >= 2 {
                    let focal = gr.location(in: view)
                    let prevFocal = lastPinchFocal ?? focal
                    controller.applyPinchZoom(
                        factor: gr.scale,
                        focal: focal,
                        prevFocal: prevFocal,
                        containerSize: view.bounds.size,
                        videoWidth: videoWidth,
                        videoHeight: videoHeight
                    )
                    lastPinchFocal = focal
                }
                gr.scale = 1.0
            case .ended, .cancelled, .failed:
                isPinchActive = false
                lastPinchFocal = nil
            default:
                break
            }
        }

        @objc private func handleHover(_ gr: UIHoverGestureRecognizer) {
            guard let view = gr.view else { return }
            switch gr.state {
            case .began, .changed:
                let pt = normalizedPoint(gr.location(in: view), in: view.bounds.size)
                controller.setCursor(x: pt.x, y: pt.y)
                TetherlyBridge.sendMove(x: pt.x, y: pt.y)
            default:
                break
            }
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool {
            let isPinchAndTwoPan =
                (gestureRecognizer === pinchRecognizer && otherGestureRecognizer === twoPanRecognizer)
                || (gestureRecognizer === twoPanRecognizer && otherGestureRecognizer === pinchRecognizer)
            return isPinchAndTwoPan
        }

        private func normalizedPoint(_ pt: CGPoint, in containerSize: CGSize) -> (x: Int32, y: Int32) {
            TrackpadMath.normalizedPoint(
                viewX: Double(pt.x),
                viewY: Double(pt.y),
                in: TetherlySize(width: Double(containerSize.width), height: Double(containerSize.height)),
                videoWidth: videoWidth,
                videoHeight: videoHeight,
                zoomScale: Double(controller.zoomScale),
                panX: Double(controller.panOffset.width),
                panY: Double(controller.panOffset.height)
            )
        }
    }
}
