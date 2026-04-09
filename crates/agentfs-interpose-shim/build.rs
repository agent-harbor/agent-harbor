// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[allow(clippy::print_stdout, clippy::disallowed_methods)]
fn main() {
    // FSEventStream* symbols live in CoreServices, so ensure we link against it.
    // This is only needed on macOS.
    if std::env::var("TARGET").unwrap().contains("apple") {
        println!("cargo:rustc-link-lib=framework=CoreServices");
    }

    // Enable the stackable_hooks_internal_export cfg so the hook! macro generates
    // complete hook implementations (shared state, attach, dispatch) rather than
    // just extern declarations. This is needed for any crate that defines hooks.
    println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
}
