// swift-tools-version: 6.0
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The FSKit adapter's open-record table, as its own package.
//
// The table is pure Swift: it imports neither FSKit nor the AgentHarborFS core's
// C API, so `swift test` builds and runs it without the Rust core library that
// the extension target links (`libs/libagentharborfs_fskit_unified.a`). Run
// the tests with `just test-fskit-open-records`.

import PackageDescription

let package = Package(
    name: "AgentHarborFSOpenRecords",
    platforms: [
        // The extension's own minimum; the table itself needs nothing newer.
        .macOS("15.4")
    ],
    products: [
        .library(
            name: "AgentHarborFSOpenRecords",
            targets: ["AgentHarborFSOpenRecords"]
        )
    ],
    dependencies: [],
    targets: [
        .target(name: "AgentHarborFSOpenRecords"),
        .testTarget(
            name: "AgentHarborFSOpenRecordsTests",
            dependencies: ["AgentHarborFSOpenRecords"]
        ),
    ]
)
