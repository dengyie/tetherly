// SPDX-License-Identifier: Apache-2.0 OR MIT

import AVFoundation
import SwiftUI
import TetherlyIOSCore
import UIKit

/// Full-screen QR scanner sheet for importing `tetherly://pair?...` URIs without external packages.
public struct QRScannerSheet: View {
    public let onScanned: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var authStatus: AVAuthorizationStatus = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var hasCamera: Bool = AVCaptureDevice.default(for: .video) != nil
    @State private var hasTorch: Bool = AVCaptureDevice.default(for: .video)?.hasTorch ?? false
    @State private var torchOn = false
    @State private var setupError: String?
    @State private var invalidCodeMessage: String?
    @State private var didScan = false

    public init(onScanned: @escaping (String) -> Void) {
        self.onScanned = onScanned
    }

    public var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()

                if !hasCamera {
                    simulatorFallbackView
                } else if authStatus == .denied || authStatus == .restricted {
                    permissionDeniedView
                } else if authStatus == .authorized {
                    if let setupError {
                        errorFallbackView(setupError)
                    } else {
                        ZStack {
                            QRCameraPreviewRepresentable(
                                torchOn: torchOn,
                                onCodeScanned: { code in
                                    handleScanned(code)
                                },
                                onUnsupportedCode: {
                                    showInvalidCodeHint()
                                },
                                onSetupError: { err in
                                    setupError = err
                                }
                            )
                            .ignoresSafeArea()

                            reticleOverlay
                        }
                    }
                } else {
                    ProgressView("正在请求相机权限...")
                        .tint(.white)
                        .foregroundStyle(.white)
                }
            }
            .navigationTitle("扫描配对二维码")
            .navigationBarTitleDisplayMode(.inline)
            .toolbarColorScheme(.dark, for: .navigationBar)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") {
                        dismiss()
                    }
                }

                if hasCamera && hasTorch && authStatus == .authorized && setupError == nil {
                    ToolbarItem(placement: .navigationBarTrailing) {
                        Button {
                            torchOn.toggle()
                        } label: {
                            Image(systemName: torchOn ? "flashlight.on.fill" : "flashlight.off.fill")
                        }
                        .accessibilityLabel(torchOn ? "关闭手电筒" : "打开手电筒")
                    }
                }
            }
        }
        .onAppear {
            refreshCameraStatus()
        }
    }

    private var reticleOverlay: some View {
        VStack(spacing: 18) {
            ZStack {
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .stroke(Color.white.opacity(0.9), lineWidth: 2.5)
                    .frame(width: 240, height: 240)
                    .shadow(color: .black.opacity(0.6), radius: 6)

                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(Color.accentColor.opacity(0.7), lineWidth: 1)
                    .frame(width: 224, height: 224)
            }

            Text("将桌面端显示的 Tetherly 配对二维码放入框内")
                .font(.footnote.weight(.medium))
                .foregroundStyle(.white)
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(.ultraThinMaterial, in: Capsule())

            if let invalidCodeMessage {
                Label(invalidCodeMessage, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.yellow)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .background(Color.black.opacity(0.75), in: Capsule())
                    .overlay(
                        Capsule()
                            .stroke(Color.yellow.opacity(0.55), lineWidth: 1)
                    )
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }
        }
        .allowsHitTesting(false)
    }

    private var simulatorFallbackView: some View {
        VStack(spacing: 14) {
            Image(systemName: "camera.metering.unknown")
                .font(.system(size: 44))
                .foregroundStyle(.secondary)
            Text("当前设备无可用相机")
                .font(.headline)
                .foregroundStyle(.white)
            Text("iOS 模拟器或无摄像头环境无法进行扫码，请返回使用「从剪贴板粘贴」或手动填写主机地址。")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 28)
            Button("返回") {
                dismiss()
            }
            .buttonStyle(.borderedProminent)
        }
        .padding()
    }

    private var permissionDeniedView: some View {
        VStack(spacing: 14) {
            Image(systemName: "camera.badge.ellipsis")
                .font(.system(size: 44))
                .foregroundStyle(.orange)
            Text("未开启相机权限")
                .font(.headline)
                .foregroundStyle(.white)
            Text("请在「系统设置 -> Tetherly -> 相机」中允许访问相机，以扫描桌面端生成的配对二维码。")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 28)
            HStack(spacing: 12) {
                Button("关闭") {
                    dismiss()
                }
                .buttonStyle(.bordered)

                Button("前往设置") {
                    if let url = URL(string: UIApplication.openSettingsURLString) {
                        UIApplication.shared.open(url)
                    }
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding()
    }

    private func errorFallbackView(_ message: String) -> some View {
        VStack(spacing: 12) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 40))
                .foregroundStyle(.yellow)
            Text("无法启动扫码相机")
                .font(.headline)
                .foregroundStyle(.white)
            Text(message)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
            Button("关闭") {
                dismiss()
            }
            .buttonStyle(.borderedProminent)
        }
        .padding()
    }

    private func refreshCameraStatus() {
        let device = AVCaptureDevice.default(for: .video)
        hasCamera = device != nil
        hasTorch = device?.hasTorch ?? false

        let status = AVCaptureDevice.authorizationStatus(for: .video)
        authStatus = status
        if status == .notDetermined && hasCamera {
            AVCaptureDevice.requestAccess(for: .video) { granted in
                Task { @MainActor in
                    authStatus = granted ? .authorized : .denied
                }
            }
        }
    }

    private func showInvalidCodeHint() {
        let message = "非 Tetherly 配对二维码"
        withAnimation(.easeInOut(duration: 0.2)) {
            invalidCodeMessage = message
        }
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 2_500_000_000)
            if invalidCodeMessage == message {
                withAnimation(.easeInOut(duration: 0.2)) {
                    invalidCodeMessage = nil
                }
            }
        }
    }

    private func handleScanned(_ code: String) {
        guard !didScan else { return }
        didScan = true
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        onScanned(code)
        dismiss()
    }
}

// MARK: - AVFoundation Preview & Capture Controller

private final class CameraPreviewUIView: UIView {
    override class var layerClass: AnyClass {
        AVCaptureVideoPreviewLayer.self
    }

    var previewLayer: AVCaptureVideoPreviewLayer {
        // Guaranteed by `layerClass` override above.
        layer as! AVCaptureVideoPreviewLayer
    }

    private var rotationCoordinatorStorage: Any?

    override func didMoveToWindow() {
        super.didMoveToWindow()
        updatePreviewOrientation()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        updatePreviewOrientation()
    }

    func updatePreviewOrientation() {
        #if canImport(AVFoundation)
        guard let connection = previewLayer.connection else { return }
        if #available(iOS 17.0, *) {
            if rotationCoordinatorStorage == nil,
               let device = AVCaptureDevice.default(for: .video) {
                rotationCoordinatorStorage = AVCaptureDevice.RotationCoordinator(
                    device: device,
                    previewLayer: previewLayer
                )
            }
            if let coordinator = rotationCoordinatorStorage as? AVCaptureDevice.RotationCoordinator {
                let angle = coordinator.videoRotationAngleForHorizonLevelPreview
                if connection.isVideoRotationAngleSupported(angle) {
                    connection.videoRotationAngle = angle
                }
            }
        } else {
            guard let interfaceOrientation = window?.windowScene?.interfaceOrientation,
                  interfaceOrientation != .unknown,
                  let videoOrientation = Self.captureVideoOrientation(for: interfaceOrientation),
                  connection.isVideoOrientationSupported else {
                return
            }
            connection.videoOrientation = videoOrientation
        }
        #endif
    }

    private static func captureVideoOrientation(
        for interfaceOrientation: UIInterfaceOrientation
    ) -> AVCaptureVideoOrientation? {
        switch interfaceOrientation {
        case .portrait:
            return .portrait
        case .portraitUpsideDown:
            return .portraitUpsideDown
        case .landscapeLeft:
            return .landscapeLeft
        case .landscapeRight:
            return .landscapeRight
        case .unknown:
            return nil
        @unknown default:
            return nil
        }
    }
}

private struct QRCameraPreviewRepresentable: UIViewRepresentable {
    let torchOn: Bool
    let onCodeScanned: (String) -> Void
    let onUnsupportedCode: () -> Void
    let onSetupError: (String) -> Void

    func makeCoordinator() -> CaptureController {
        CaptureController(
            onCodeScanned: { code in
                Task { @MainActor in
                    onCodeScanned(code)
                }
            },
            onUnsupportedCode: {
                Task { @MainActor in
                    onUnsupportedCode()
                }
            },
            onSetupError: { err in
                Task { @MainActor in
                    onSetupError(err)
                }
            }
        )
    }

    func makeUIView(context: Context) -> CameraPreviewUIView {
        let view = CameraPreviewUIView()
        view.backgroundColor = .black
        view.previewLayer.videoGravity = .resizeAspectFill
        view.previewLayer.session = context.coordinator.session
        context.coordinator.start { [weak view] in
            view?.updatePreviewOrientation()
        }
        return view
    }

    func updateUIView(_ uiView: CameraPreviewUIView, context: Context) {
        context.coordinator.setTorch(torchOn)
        uiView.updatePreviewOrientation()
    }

    static func dismantleUIView(_ uiView: CameraPreviewUIView, coordinator: CaptureController) {
        coordinator.stop()
        uiView.previewLayer.session = nil
    }

    final class CaptureController: NSObject, AVCaptureMetadataOutputObjectsDelegate, @unchecked Sendable {
        let session = AVCaptureSession()

        private let sessionQueue = DispatchQueue(label: "app.tetherly.ios.qr-scanner")
        private let stateLock = NSLock()
        private var configured = false
        private var emitted = false
        private var lastUnsupportedNoticeNs: UInt64 = 0
        private let onCodeScanned: @Sendable (String) -> Void
        private let onUnsupportedCode: @Sendable () -> Void
        private let onSetupError: @Sendable (String) -> Void

        init(
            onCodeScanned: @escaping @Sendable (String) -> Void,
            onUnsupportedCode: @escaping @Sendable () -> Void,
            onSetupError: @escaping @Sendable (String) -> Void
        ) {
            self.onCodeScanned = onCodeScanned
            self.onUnsupportedCode = onUnsupportedCode
            self.onSetupError = onSetupError
            super.init()
        }

        func start(onSessionStarted: (@MainActor @Sendable () -> Void)? = nil) {
            sessionQueue.async { [weak self] in
                guard let self else { return }
                if !self.configured {
                    guard self.configureSession() else { return }
                    self.configured = true
                }
                if !self.session.isRunning {
                    self.session.startRunning()
                }
                if let onSessionStarted {
                    Task { @MainActor in
                        onSessionStarted()
                    }
                }
            }
        }

        func stop() {
            sessionQueue.async { [weak self] in
                guard let self else { return }
                if self.session.isRunning {
                    self.session.stopRunning()
                }
                self.applyTorch(false)
            }
        }

        func setTorch(_ enabled: Bool) {
            sessionQueue.async { [weak self] in
                self?.applyTorch(enabled)
            }
        }

        private func configureSession() -> Bool {
            guard let device = AVCaptureDevice.default(for: .video) else {
                onSetupError("未检测到可用摄像头")
                return false
            }

            let input: AVCaptureDeviceInput
            do {
                input = try AVCaptureDeviceInput(device: device)
            } catch {
                onSetupError("初始化相机输入失败: \(error.localizedDescription)")
                return false
            }

            session.beginConfiguration()
            defer { session.commitConfiguration() }

            guard session.canAddInput(input) else {
                onSetupError("无法绑定相机输入流")
                return false
            }
            session.addInput(input)

            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else {
                onSetupError("无法挂载二维码识别输出")
                return false
            }
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: sessionQueue)
            if output.availableMetadataObjectTypes.contains(.qr) {
                output.metadataObjectTypes = [.qr]
            } else {
                onSetupError("当前摄像头不支持 QR 二维码识别")
                return false
            }

            return true
        }

        private func applyTorch(_ enabled: Bool) {
            guard let device = AVCaptureDevice.default(for: .video), device.hasTorch else { return }
            do {
                try device.lockForConfiguration()
                defer { device.unlockForConfiguration() }
                if enabled && device.isTorchModeSupported(.on) {
                    device.torchMode = .on
                } else if device.isTorchModeSupported(.off) {
                    device.torchMode = .off
                }
            } catch {
                // Ignore transient torch lock errors
            }
        }

        func metadataOutput(
            _ output: AVCaptureMetadataOutput,
            didOutput metadataObjects: [AVMetadataObject],
            from connection: AVCaptureConnection
        ) {
            for obj in metadataObjects {
                guard let readable = obj as? AVMetadataMachineReadableCodeObject,
                      readable.type == .qr,
                      let value = readable.stringValue,
                      !value.isEmpty else {
                    continue
                }

                switch PairUriClassifier.classifyScan(value) {
                case .pairUri(let cleanUri):
                    stateLock.lock()
                    let shouldEmit = !emitted
                    if shouldEmit {
                        emitted = true
                    }
                    stateLock.unlock()

                    if shouldEmit {
                        session.stopRunning()
                        applyTorch(false)
                        onCodeScanned(cleanUri)
                    }
                    return

                case .unsupported:
                    let nowNs = DispatchTime.now().uptimeNanoseconds
                    stateLock.lock()
                    let alreadyEmitted = emitted
                    let shouldNotify = !alreadyEmitted && (
                        lastUnsupportedNoticeNs == 0
                            || (nowNs &- lastUnsupportedNoticeNs) >= 1_200_000_000
                    )
                    if shouldNotify {
                        lastUnsupportedNoticeNs = nowNs
                    }
                    stateLock.unlock()
                    if shouldNotify {
                        onUnsupportedCode()
                    }
                }
            }
        }
    }
}
