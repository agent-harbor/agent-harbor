// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts - this is the standard Cargo way to communicate
// with the build system (cargo:rustc-cfg, cargo:rerun-if-changed, etc.)
#![allow(clippy::disallowed_methods)]

fn main() {
    // Every input is a `CARGO_CFG_*`/`CARGO_FEATURE_*` variable, which Cargo
    // tracks itself. Without a `rerun-if-*` directive Cargo would rerun this
    // script, and rebuild the crate, whenever any file in the package changes
    // (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>).
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
    // macOS own-library stripping is gated behind cfg(ah_shim_own_strip_macos);
    // default builds keep standard macOS behavior.
    println!("cargo:rustc-check-cfg=cfg(ah_shim_own_strip_macos)");
    let is_windows = std::env::var("CARGO_CFG_WINDOWS").is_ok();
    let is_gnu_linux = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default() == "gnu"
        && std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "linux";
    // The shim hooks functions that are not provided by stackable-hooks'
    // propagation_hooks (e.g. `connect`). Those dispatcher symbols
    // (`__stackable_get_shared_*`, `__stackable_call_real_*`,
    // `__stackable_call_next_*`, `__stackable_register_dynamic_*`) must be
    // defined in the same dylib that contains the hook invocations. On Linux
    // gnu the symbols use `.gnu.linkonce.*` sections and stackable-hooks
    // applies `--allow-multiple-definition`, so duplicate dispatcher
    // definitions across crates resolve safely. Without this cfg the test
    // binary (a regular ELF that disallows undefined symbols) fails to link.
    if is_windows || is_gnu_linux {
        println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    }
    if is_gnu_linux {
        // stackable-hooks itself emits the same flag for its own targets, but
        // cargo only propagates rustc-link-arg to the producing crate, so the
        // shim's cdylib + test binary must opt in explicitly.
        println!("cargo:rustc-link-arg=-Wl,--allow-multiple-definition");
    }
}
