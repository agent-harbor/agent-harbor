// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts — the standard Cargo build-system channel.
#![allow(clippy::disallowed_methods)]

//! Build the Tier-3 EndpointSecurity C shim and link `libEndpointSecurity`.
//!
//! macOS-only: `csrc/es_shim.c` includes `<EndpointSecurity/EndpointSecurity.h>`
//! and uses Objective-C blocks, so it compiles + links only on macOS. On every
//! other host we skip the C compile entirely, so the pure `authorize` seam (and
//! its unit tests) still build cross-platform.

fn main() {
    println!("cargo:rerun-if-changed=csrc/es_shim.c");
    println!("cargo:rerun-if-changed=csrc/es_shim.h");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    cc::Build::new()
        .file("csrc/es_shim.c")
        .include("csrc")
        // Objective-C block literals (^{ ... }) for the es_handler_block_t.
        .flag("-fblocks")
        .warnings(true)
        .compile("ah_es_shim");

    // The EndpointSecurity client API (es_new_client / es_subscribe /
    // es_respond_auth_result / es_exec_arg*) lives in libEndpointSecurity.
    println!("cargo:rustc-link-lib=dylib=EndpointSecurity");
    // Objective-C blocks runtime + libdispatch are part of libSystem on macOS.
    println!("cargo:rustc-link-lib=dylib=System");
}
