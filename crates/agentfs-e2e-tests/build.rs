// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    // Link against CoreFoundation framework on macOS.  Use the
    // `CARGO_CFG_TARGET_OS` env var (Cargo sets this for the target
    // triple) rather than `#[cfg(target_os = "macos")]`, which
    // resolves against the *host* triple of the build script and
    // therefore wrongly emits `framework=CoreFoundation` when the
    // workspace is cross-compiled from macOS to aarch64-linux.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        use std::io::{self, Write};
        let _ = writeln!(
            io::stdout(),
            "cargo:rustc-link-lib=framework=CoreFoundation"
        );
    }
}
