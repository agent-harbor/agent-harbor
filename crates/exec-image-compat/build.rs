// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compiles in the directory of the drop-in replacements for macOS's
//! protected binaries (`src/sip_replacement.rs`).
//!
//! The Nix package sets `AH_SANDBOX_TOOLS_DIR_DEFAULT` to its `sandbox-tools`
//! store path. A development build (any profile but `release`) made in the
//! dev shell has `AH_SANDBOX_TOOLS_DIR` instead (`nix/devshell.nix`), and
//! takes that, so a cargo-built `ah` finds the replacements the dev shell
//! provides even when it runs with an environment that no longer names them
//! — as a recorded agent's launcher does. The value is only a default: the
//! variable at run time and an app bundle's own directory come first, and a
//! directory that is gone is not used.
//!
//! A release build never takes the dev shell's directory: `just
//! build-cli-darwin-arm64` and the CLI tarball run `cargo build --release`
//! inside the dev shell, and what they ship must not depend on, or name, the
//! store path of the shell it was built in. Inside a Nix build the variable
//! is not set at all.

/// Cargo's `PROFILE` for a build whose profile is, or inherits from,
/// `release` (<https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-build-scripts>).
const RELEASE_PROFILE: &str = "release";

// Use of println is fine in Cargo build scripts.
#[allow(clippy::disallowed_methods)]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AH_SANDBOX_TOOLS_DIR_DEFAULT");
    if std::env::var("AH_SANDBOX_TOOLS_DIR_DEFAULT").is_ok_and(|v| !v.is_empty()) {
        // rustc reads the explicit value itself (`option_env!`).
        return;
    }
    // Only macOS has protected binaries to replace.
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    let release = std::env::var("PROFILE").is_ok_and(|profile| profile == RELEASE_PROFILE);
    if !macos || release {
        return;
    }
    println!("cargo:rerun-if-env-changed=AH_SANDBOX_TOOLS_DIR");
    if let Some(dir) = std::env::var("AH_SANDBOX_TOOLS_DIR").ok().filter(|v| !v.is_empty()) {
        println!("cargo:rustc-env=AH_SANDBOX_TOOLS_DIR_DEFAULT={dir}");
    }
}
