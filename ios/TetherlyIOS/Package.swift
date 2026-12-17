// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "TetherlyIOS",
    platforms: [
        .iOS(.v16)
    ],
    products: [
        .library(
            name: "TetherlyIOS",
            targets: ["TetherlyIOS"]
        )
    ],
    dependencies: [
        .package(path: "../TetherlyIOSCore")
    ],
    targets: [
        // C-ABI header module wrapping crates/tetherly-android/include/tetherly_mobile.h.
        // In the Xcode app project, also link TetherlyMobile.xcframework (built via
        // scripts/build-ios-xcframework.sh) to the main app target.
        .systemLibrary(
            name: "CTetherlyMobile",
            path: "Sources/CTetherlyMobile"
        ),
        .target(
            name: "TetherlyIOS",
            dependencies: [
                "CTetherlyMobile",
                .product(name: "TetherlyIOSCore", package: "TetherlyIOSCore")
            ],
            path: "Sources/TetherlyIOS",
            swiftSettings: [
                .define("TETHERLY_IOS")
            ],
            linkerSettings: [
                .linkedFramework("AudioToolbox"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("Network"),
                .linkedFramework("QuickLook"),
                .linkedFramework("ReplayKit"),
                .linkedFramework("UIKit"),
                .linkedFramework("UniformTypeIdentifiers"),
                .linkedFramework("VideoToolbox"),
                .linkedLibrary("resolv")
            ]
        )
    ]
)
