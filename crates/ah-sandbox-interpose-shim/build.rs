// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts - this is the standard Cargo way to communicate
// with the build system (cargo:rustc-cfg, cargo:rerun-if-changed, etc.)
#![allow(clippy::disallowed_methods)]

fn main() {
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        // For Windows, this shim crate must provide the exported stackable symbols
        // consumed by each hook invocation in the same dylib.
        println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    }
}
