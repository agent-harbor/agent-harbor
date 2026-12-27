// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts — the standard Cargo build-system channel.
#![allow(clippy::disallowed_methods)]

//! SBI-H1/H4 build:
//!
//! 1. Compile the vendored absolute-jump body-patch + instruction-aware
//!    trampoline + x86-64 length-decoder C primitives
//!    (`csrc/stackable_linux_bodypatch.c`, vendored verbatim from
//!    nim-stackable-hooks — see `csrc/VENDORED.md`) into the crate rlib so the
//!    host-side [`crate::bodypatch`] FFI can exercise them.
//! 2. (SBI-H4) Build the INJECTABLE hybrid shim `.so` — the zero-`DT_NEEDED`
//!    freestanding cdylib carrying `ah_h1_install` (scan+patch installer),
//!    `ah_h2_exec_policy` (in-tracee route policy) and `ah_h3_arm_req` (seccomp
//!    PC-range backstop) — from the same csrc the H1/H2/H3 tests build. Its
//!    path is exported as `cargo:rustc-env=AH_HYBRID_SHIM_SO=<path>` so the
//!    `ah agent static-hybrid` launcher can `spawn_and_inject` it in production
//!    without any test-only build step. Same recipe as the tests:
//!    `-shared -fPIC -nostdlib -ffreestanding` → zero DT_NEEDED / zero undef.
//!
//! The C is x86_64-Linux only. On every other host we skip the C compile so the
//! crate still builds (the FFI surface is gated behind the same cfg in Rust) and
//! export an empty `AH_HYBRID_SHIM_SO` so the runtime path lookup fails loudly.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    for f in [
        "csrc/stackable_linux_bodypatch.c",
        "csrc/stackable_linux_bodypatch_aarch64.c",
        "csrc/h1_installer.c",
        "csrc/h1_installer_aarch64.c",
        "csrc/agentharborfs_fs_client.c",
        "csrc/agentharborfs_fs_client_aarch64.c",
        "csrc/h3_backstop.c",
        "csrc/h3_backstop_aarch64.c",
        "csrc/h1_freestanding.c",
        "csrc/VENDORED.md",
    ] {
        println!("cargo:rerun-if-changed={f}");
    }
    // The hybrid shim is compiled with `$CC` read directly below, not through
    // the `cc` crate, so the variable is declared here rather than left to the
    // `cc::Build` calls happening to read it too.
    println!("cargo:rerun-if-env-changed=CC");

    // SBI-A (aarch64-linux): compile the vendored A64 body-patch + fixed-width
    // decoder + branch-relocator primitives into the rlib so the host-side
    // [`crate::bodypatch`] FFI (and its execute-on-hardware tests) can exercise
    // them.
    //
    // SBI-A5a: additionally build the INJECTABLE aarch64 hybrid shim `.so`
    // (h1_installer_aarch64.c — the A64 scan → body-patch → exec-route core)
    // with the same freestanding recipe as x86_64 (0 DT_NEEDED). Its path is
    // exported as `AH_HYBRID_SHIM_SO` so the aarch64 hybrid test + launcher use
    // the real shim. SBI-A5b additionally folds in the aarch64 seccomp PC-range
    // backstop (h3_backstop_aarch64.c — the seccomp filter + in-process SIGSYS
    // backstop for scan-missed `svc` sites). The H5 non-exec / AgentHarborFS / external
    // USER_NOTIF notifier port is still x86_64-only and is NOT part of this
    // shim. SBI-A5c-1 additionally folds in the aarch64 H5 in-tracee file
    // interpose policy + the SBI-F1 AgentHarborFS SSZ FsRequest client
    // (agentharborfs_fs_client_aarch64.c — openat/write/close byte-forwarding to a
    // remote-FS/AgentHarborFS interpose socket); the connect-redirect policy and the
    // external USER_NOTIF notifier remain x86_64-only. The x86_64 path below is
    // untouched (byte-identical).
    if target_os == "linux" && target_arch == "aarch64" {
        cc::Build::new()
            .file("csrc/stackable_linux_bodypatch_aarch64.c")
            .flag_if_supported("-fno-stack-protector")
            .flag_if_supported("-fno-builtin")
            .warnings(true)
            .compile("ah_static_inject_bodypatch_aarch64");

        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let csrc = manifest.join("csrc");
        let shim_so = out_dir.join("libah_hybrid_shim_aarch64.so");

        let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let status = Command::new(&cc)
            .args([
                "-shared",
                "-fPIC",
                "-nostdlib",
                "-ffreestanding",
                "-O2",
                "-fno-stack-protector",
                "-fno-builtin",
                "-o",
            ])
            .arg(&shim_so)
            .arg(csrc.join("h1_installer_aarch64.c"))
            .arg(csrc.join("agentharborfs_fs_client_aarch64.c"))
            .arg(csrc.join("stackable_linux_bodypatch_aarch64.c"))
            .arg(csrc.join("h3_backstop_aarch64.c"))
            .arg(csrc.join("h1_freestanding.c"))
            .status();

        match status {
            Ok(s) if s.success() => {
                println!("cargo:rustc-env=AH_HYBRID_SHIM_SO={}", shim_so.display());
            }
            Ok(s) => {
                println!(
                    "cargo:warning=ah-static-inject: aarch64 hybrid shim build failed (cc exit \
                     {s:?}); the hybrid will report the shim unavailable"
                );
                println!("cargo:rustc-env=AH_HYBRID_SHIM_SO=");
            }
            Err(e) => {
                println!(
                    "cargo:warning=ah-static-inject: cc `{cc}` not runnable for the aarch64 \
                     hybrid shim ({e}); the hybrid will report the shim unavailable"
                );
                println!("cargo:rustc-env=AH_HYBRID_SHIM_SO=");
            }
        }
        return;
    }

    if target_os != "linux" || target_arch != "x86_64" {
        // Keep the env defined on unsupported hosts so the `env!` compile-time
        // read succeeds; the runtime lookup treats an empty/missing file as a
        // loud "hybrid unavailable" and falls back to the supervisor/ACP.
        println!("cargo:rustc-env=AH_HYBRID_SHIM_SO=");
        return;
    }

    // (1) Host-side bodypatch primitives compiled into the rlib.
    cc::Build::new()
        .file("csrc/stackable_linux_bodypatch.c")
        .flag_if_supported("-fno-stack-protector")
        .flag_if_supported("-fno-builtin")
        .warnings(true)
        .compile("ah_static_inject_bodypatch");

    // (2) The injectable hybrid shim `.so` (SBI-H4). Built with the same
    // freestanding recipe the H1/H2/H3 integration tests use so the injected
    // behaviour is byte-identical to what those tests prove on fixtures.
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let csrc = manifest.join("csrc");
    let shim_so = out_dir.join("libah_hybrid_shim.so");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let status = Command::new(&cc)
        .args([
            "-shared",
            "-fPIC",
            "-nostdlib",
            "-ffreestanding",
            "-O2",
            "-fno-stack-protector",
            "-fno-builtin",
            "-o",
        ])
        .arg(&shim_so)
        .arg(csrc.join("h1_installer.c"))
        .arg(csrc.join("agentharborfs_fs_client.c"))
        .arg(csrc.join("h3_backstop.c"))
        .arg(csrc.join("stackable_linux_bodypatch.c"))
        .arg(csrc.join("h1_freestanding.c"))
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-env=AH_HYBRID_SHIM_SO={}", shim_so.display());
        }
        Ok(s) => {
            // Do NOT fail the whole build for a missing/old cc — leave the env
            // empty so the runtime path lookup reports the hybrid unavailable
            // and the launcher falls back to the supervisor (default) / ACP.
            println!(
                "cargo:warning=ah-static-inject: hybrid shim build failed (cc exit {s:?}); \
                 `ah agent static-hybrid` will report the shim unavailable"
            );
            println!("cargo:rustc-env=AH_HYBRID_SHIM_SO=");
        }
        Err(e) => {
            println!(
                "cargo:warning=ah-static-inject: cc `{cc}` not runnable for the hybrid shim ({e}); \
                 `ah agent static-hybrid` will report the shim unavailable"
            );
            println!("cargo:rustc-env=AH_HYBRID_SHIM_SO=");
        }
    }
}
