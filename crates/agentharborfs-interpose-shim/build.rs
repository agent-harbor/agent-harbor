// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[allow(clippy::print_stdout, clippy::disallowed_methods)]
fn main() {
    // The only input is `TARGET`, which Cargo sets and tracks itself. Without
    // a `rerun-if-*` directive Cargo would rerun this script, and rebuild the
    // crate, whenever any file in the package changes
    // (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>).
    println!("cargo:rerun-if-changed=build.rs");

    // FSEventStream* symbols live in CoreServices, so ensure we link against it.
    // This is only needed on macOS.
    if std::env::var("TARGET").unwrap().contains("apple") {
        println!("cargo:rustc-link-lib=framework=CoreServices");
    }

    // On Linux, allow multiple definitions of stackable-hooks dispatch symbols.
    // The hook! macro generates #[no_mangle] symbols (__STACKABLE_SHARED_close, etc.)
    // and stackable-hooks' stub_dispatchers module defines stubs for the same functions.
    // Both create identical dispatch infrastructure symbols. The release profile uses
    // thin LTO which avoids this, but debug builds need the linker flag.
    if std::env::var("TARGET").unwrap().contains("linux") {
        println!("cargo:rustc-link-arg=-Wl,--allow-multiple-definition");
    }

    // Enable the stackable_hooks_internal_export cfg so the hook! macro generates
    // complete hook implementations (shared state, attach, dispatch) rather than
    // just extern declarations. This is needed for any crate that defines hooks.
    println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
}
