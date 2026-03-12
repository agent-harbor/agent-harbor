// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "AgentHarborFSKitTestHost",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(
            name: "AgentHarborFSKitTestHost",
            targets: ["AgentHarborFSKitTestHost"]
        )
    ],
    dependencies: [],
    targets: [
        .executableTarget(
            name: "AgentHarborFSKitTestHost",
            dependencies: [],
            path: "AgentHarbor",
            exclude: ["Info.plist"]
            // Note: Extension is copied manually by the build script after Swift build completes
            // to ensure proper placement in Contents/Extensions/ (required for FSKit on macOS 15+)
        )
    ]
)
