// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "TetherlyIOSCore",
    platforms: [
        .iOS(.v16),
        .macOS(.v13)
    ],
    products: [
        .library(
            name: "TetherlyIOSCore",
            targets: ["TetherlyIOSCore"]
        )
    ],
    targets: [
        .target(
            name: "TetherlyIOSCore",
            path: "Sources/TetherlyIOSCore"
        ),
        .testTarget(
            name: "TetherlyIOSCoreTests",
            dependencies: ["TetherlyIOSCore"],
            path: "Tests/TetherlyIOSCoreTests"
        )
    ]
)
