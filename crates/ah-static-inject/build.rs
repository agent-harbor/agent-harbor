// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts — the standard Cargo build-system channel.
#![allow(clippy::disallowed_methods)]

//! SBI-H1 build: compile the vendored absolute-jump body-patch +
//! instruction-aware trampoline + x86-64 length-decoder C primitives
//! (`csrc/stackable_linux_bodypatch.c`, vendored verbatim from
//! nim-stackable-hooks — see `csrc/VENDORED.md`).
//!
//! The C is x86_64-Linux only. On every other host we skip the C compile so the
//! crate still builds (the FFI surface is gated behind the same cfg in Rust).

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    println!("cargo:rerun-if-changed=csrc/stackable_linux_bodypatch.c");
    println!("cargo:rerun-if-changed=csrc/VENDORED.md");

    if target_os == "linux" && target_arch == "x86_64" {
        cc::Build::new()
            .file("csrc/stackable_linux_bodypatch.c")
            .flag_if_supported("-fno-stack-protector")
            .flag_if_supported("-fno-builtin")
            .warnings(true)
            .compile("ah_static_inject_bodypatch");
    }
}
