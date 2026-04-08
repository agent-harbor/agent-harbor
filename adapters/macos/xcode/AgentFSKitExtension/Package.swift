// swift-tools-version: 6.0
// The swift-tools-version declares the minimum version of Swift required to build this package.

import PackageDescription

let package = Package(
    name: "AgentFSKitExtension",
    platforms: [
        .macOS("15.4")
    ],
    products: [
        .executable(
            name: "AgentFSKitExtension",
            targets: ["AgentFSKitExtension"]
        )
    ],
    dependencies: [],
    targets: [
        .target(
            name: "AgentFSBridge",
            path: "AgentFSKitExtension",
            sources: ["AgentFSBridge.c"],
            publicHeadersPath: ".",
            cSettings: [
                .headerSearchPath(".")
            ]
        ),
        .executableTarget(
            name: "AgentFSKitExtension",
            dependencies: ["AgentFSBridge"],
            path: "AgentFSKitExtension",
            exclude: [
                "AgentFSKitFFI.h",
                "AgentFSKitFFI.modulemap",
                "AgentFSBridge.c"
            ],
            sources: [
                "AgentFSKitExtension.swift",
                "AgentFsUnary.swift",
                "AgentFsVolume.swift",
                "AgentFsItem.swift",
                "Constants.swift"
            ],
            swiftSettings: [
                .interoperabilityMode(.Cxx)
            ],
            linkerSettings: [
                .unsafeFlags(["-L", "libs"]),
                // Link single unified library to avoid duplicate symbols
                // See: https://mozilla.github.io/application-services/book/design/swift-package-manager.html
                .linkedLibrary("agentfs_fskit_unified"),
                // Use NSExtensionMain as entry point (required for ExtensionKit extensions)
                // Without this, the extension exits immediately after initialization
                .unsafeFlags(["-Xlinker", "-e", "-Xlinker", "_NSExtensionMain"]),
            ]
        )
    ]
)
