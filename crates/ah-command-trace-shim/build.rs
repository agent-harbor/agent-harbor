// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        // For Windows, this shim crate must provide the exported stackable symbols
        // consumed by each hook invocation in the same dylib.
        println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    }
}
