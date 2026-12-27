// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{self, Write};

fn main() {
    // Every input is a `CARGO_CFG_*` variable, which Cargo tracks itself.
    // Without a `rerun-if-*` directive Cargo would rerun this script, and
    // rebuild the crate, whenever any file in the package changes
    // (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>).
    let _ = writeln!(io::stdout(), "cargo:rerun-if-changed=build.rs");

    // Link against CoreFoundation framework on macOS.  Use the
    // `CARGO_CFG_TARGET_OS` env var (Cargo sets this for the target
    // triple) rather than `#[cfg(target_os = "macos")]`, which
    // resolves against the *host* triple of the build script and
    // therefore wrongly emits `framework=CoreFoundation` when the
    // workspace is cross-compiled from macOS to aarch64-linux.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let _ = writeln!(
            io::stdout(),
            "cargo:rustc-link-lib=framework=CoreFoundation"
        );
    }
}
