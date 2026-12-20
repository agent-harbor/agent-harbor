// swift-tools-version: 6.0
// The swift-tools-version declares the minimum version of Swift required to build this package.

import PackageDescription

let package = Package(
    name: "AgentHarborFSKitExtension",
    platforms: [
        .macOS("15.4")
    ],
    products: [
        .executable(
            name: "AgentHarborFSKitExtension",
            targets: ["AgentHarborFSKitExtension"]
        )
    ],
    dependencies: [
        // The open-record table (§ Open Records of
        // specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md), its own package
        // so its tests run without the Rust core this target links.
        .package(path: "AgentHarborFSOpenRecords")
    ],
    targets: [
        .target(
            name: "AgentHarborFSBridge",
            path: "AgentHarborFSKitExtension",
            sources: ["AgentHarborFSBridge.c"],
            publicHeadersPath: ".",
            cSettings: [
                .headerSearchPath(".")
            ]
        ),
        .executableTarget(
            name: "AgentHarborFSKitExtension",
            dependencies: [
                "AgentHarborFSBridge",
                .product(name: "AgentHarborFSOpenRecords", package: "AgentHarborFSOpenRecords"),
            ],
            path: "AgentHarborFSKitExtension",
            exclude: [
                "AgentHarborFSKitFFI.h",
                "AgentHarborFSKitFFI.modulemap",
                "AgentHarborFSBridge.c"
            ],
            sources: [
                "AgentHarborFSKitExtension.swift",
                "AgentHarborFsUnary.swift",
                "AgentHarborFsVolume.swift",
                "AgentHarborFsItem.swift",
                "Constants.swift"
            ],
            swiftSettings: [
                .interoperabilityMode(.Cxx)
            ],
            linkerSettings: [
                .unsafeFlags(["-L", "libs"]),
                // Link single unified library to avoid duplicate symbols
                // See: https://mozilla.github.io/application-services/book/design/swift-package-manager.html
                .linkedLibrary("agentharborfs_fskit_unified"),
                // Use NSExtensionMain as entry point (required for ExtensionKit extensions)
                // Without this, the extension exits immediately after initialization
                .unsafeFlags(["-Xlinker", "-e", "-Xlinker", "_NSExtensionMain"]),
            ]
        )
    ]
)
