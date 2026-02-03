// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "AgentHarbor",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(
            name: "AgentHarbor",
            targets: ["AgentHarbor"]
        )
    ],
    dependencies: [],
    targets: [
        .executableTarget(
            name: "AgentHarbor",
            dependencies: [],
            path: "AgentHarbor",
            exclude: ["Info.plist"]
            // Note: Extension is copied manually by the build script after Swift build completes
            // to ensure proper placement in Contents/Extensions/ (required for FSKit on macOS 15+)
        )
    ]
)
