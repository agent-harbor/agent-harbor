// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Use of println is fine in Cargo build scripts.
#[allow(clippy::disallowed_methods)]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        // Allow multiple definitions so that low-priority propagation hooks and
        // application hooks can both provide the same interposed symbols. The
        // dispatcher resolves the call chain at runtime, so duplicate symbol
        // definitions are intentional.
        println!("cargo:rustc-link-arg=-Wl,--allow-multiple-definition");

        // The C library's exec and spawn wrappers that reach the kernel
        // through its internal symbols, re-implemented over the hooked ones
        // (specs/Command-Execution-Tracing.md § 8). Only when the propagation
        // hooks are built: they are what these wrappers rely on.
        // `target_env == "gnu"` also matches windows-gnu, which has no
        // <spawn.h> or <wordexp.h>: Linux only.
        let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        if target_os == "linux" && std::env::var_os("CARGO_FEATURE_PROPAGATION_HOOKS").is_some() {
            println!("cargo:rerun-if-changed=src/exec_wrappers.c");
            cc::Build::new()
                .file("src/exec_wrappers.c")
                .warnings(true)
                // The dev shell builds with `_FORTIFY_SOURCE`, which glibc only
                // honours (and otherwise warns about) with optimisation on.
                .opt_level(2)
                // Linked whole: nothing in Rust names `execl` or `popen`, and
                // a member nobody references would otherwise be left out.
                .link_lib_modifier("+whole-archive")
                .compile("stackable_hooks_exec_wrappers");
        }
    }

    // Let the library itself know that it should export dispatcher symbols.
    println!("cargo:rustc-cfg=stackable_hooks_internal_export");
    println!("cargo:rustc-check-cfg=cfg(stackable_hooks_internal_export)");
    // macOS own-library stripping is gated behind cfg(ah_shim_own_strip_macos);
    // default builds keep standard macOS behavior.
    println!("cargo:rustc-check-cfg=cfg(ah_shim_own_strip_macos)");
}
