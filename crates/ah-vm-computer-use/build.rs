// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts — the standard Cargo build-system channel.
#![allow(clippy::disallowed_methods)]

//! VM3 build: compile the Objective-C OCR shim (`csrc/ocr_shim.m`) and link
//! Apple Vision / CoreGraphics / CoreText / Foundation.
//!
//! macOS-only: the shim `#import`s `<Vision/Vision.h>` and Core Text, so it
//! compiles + links only on macOS. On every other host we skip the compile
//! entirely — the `Ocr` trait and the pure `vision_norm_to_pixel` coordinate
//! transform (and their unit tests) are cfg-independent and still build, while
//! `ocr::vision` (the only `cfg(target_os = "macos")` part) is absent. Mirrors
//! the `cc`-based shim build in `ah-es-observer` / `ah-static-inject`.

fn main() {
    println!("cargo:rerun-if-changed=csrc/ocr_shim.m");
    println!("cargo:rerun-if-changed=csrc/ocr_shim.h");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    cc::Build::new()
        .file("csrc/ocr_shim.m")
        .include("csrc")
        // Objective-C ARC so the shim's NS/CF/Vision object handling is
        // memory-managed by the compiler.
        .flag("-fobjc-arc")
        .warnings(true)
        .compile("ah_ocr_shim");

    // Text recognition (VNRecognizeTextRequest), the CGImage/CGContext image
    // plumbing, the Core Text fixture renderer, and NSString/NSError.
    println!("cargo:rustc-link-lib=framework=Vision");
    println!("cargo:rustc-link-lib=framework=CoreGraphics");
    println!("cargo:rustc-link-lib=framework=CoreText");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
