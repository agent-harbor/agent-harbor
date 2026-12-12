// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Emits the `tpm_backend` cfg: the `tpm` feature on Linux. `tss-esapi` is a
//! Linux-only dependency (tpm2-tss is a Linux facility), so the decision
//! service's TPM backend compiles only there, and `--all-features` still
//! builds elsewhere (the same arrangement as `ah-vault`'s build script).

#![allow(clippy::disallowed_methods)] // A build script talks to Cargo through println!.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(tpm_backend)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if std::env::var("CARGO_FEATURE_TPM").is_ok() && target_os == "linux" {
        println!("cargo:rustc-cfg=tpm_backend");
    }
}
