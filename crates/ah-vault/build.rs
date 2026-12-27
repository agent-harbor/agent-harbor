#![allow(clippy::disallowed_methods)]
// Build scripts must emit Cargo directives via println!
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-vault.
//!
//! Emits the `tpm_backend` cfg — true only when the `tpm` feature is enabled AND
//! the target OS is Linux. TPM 2.0 sealing goes through `tss-esapi` / `tpm2-tss`,
//! which is a Linux facility: macOS has no TPM and no tpm2-tss, and
//! `tss-esapi-sys` ships no aarch64-apple-darwin bindings, so building `tss-esapi`
//! there fails. The `tss-esapi` dependency is declared Linux-only (see Cargo.toml),
//! so on macOS the `tpm` feature activates no dependency; gating all TPM code on
//! `tpm_backend` (rather than `feature = "tpm"`) keeps the crate — and
//! `cargo … --all-features`, e.g. the clippy hook — building on macOS. On Linux
//! `tpm_backend` is exactly equivalent to `feature = "tpm"`, so Linux behavior is
//! unchanged.
//!
//! Also emits the `native_keystore` cfg — true when a platform-native OS keystore
//! backend is linked: always on macOS (Keychain) and Windows (Credential
//! Manager), whose store crates are unconditional target dependencies, and
//! on Linux and FreeBSD only with the `os-keychain-native` feature (the Secret
//! Service store, which needs libdbus; the feature links nothing elsewhere).
fn main() {
    // Every input is a `CARGO_CFG_*`/`CARGO_FEATURE_*` variable, which Cargo
    // tracks itself. Without a `rerun-if-*` directive Cargo would rerun this
    // script, and rebuild the crate, whenever any file in the package changes
    // (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>).
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(tpm_backend)");
    println!("cargo:rustc-check-cfg=cfg(native_keystore)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if std::env::var("CARGO_FEATURE_TPM").is_ok() && target_os == "linux" {
        println!("cargo:rustc-cfg=tpm_backend");
    }
    if matches!(target_os.as_str(), "macos" | "windows")
        || (matches!(target_os.as_str(), "linux" | "freebsd")
            && std::env::var("CARGO_FEATURE_OS_KEYCHAIN_NATIVE").is_ok())
    {
        println!("cargo:rustc-cfg=native_keystore");
    }
}
