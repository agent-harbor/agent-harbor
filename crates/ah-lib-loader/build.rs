// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generate the `EmbeddedAhLib` declaration and tell cargo which parts of
//! `ah-lib/` are inputs to this crate, both from the one shipped list in
//! `src/shipped.rs`.
//!
//! `EmbeddedAhLib` embeds `../../ah-lib/` with `rust-embed`'s `debug-embed`, so
//! the shipped files are baked in at compile time. A derive macro cannot emit
//! `cargo:rerun-if-changed`, which only a build script may do, so without this
//! file cargo has no idea those files are inputs: it keeps a cached
//! `ah-lib-loader` after `ah-lib/` changes, and the stale unit goes on serving
//! the assets that existed when it was built.
//!
//! That is not hypothetical. On run 41772877444 the `aarch64-darwin` shard
//! failed three `ah-extensions` tests with an *empty* built-in catalogue --
//! `assertion left == right failed: exactly the six built-in templates, left:
//! []` -- while the same tests passed on `x86_64-linux` and passed locally on
//! macOS. The difference was not the platform: it was which runner's cargo
//! cache still held an `ah-lib-loader` compiled before
//! `ah-lib/templates` existed.
//!
//! Tracking the whole of `ah-lib/` overshot the other way: its git-ignored
//! `node_modules/` (Vitest's cache) and `dist/` (`tsc` output) are rewritten by
//! every Vitest run and every `just build-loop-driver`, and each such write
//! rebuilt this crate and everything above it. So the script tracks each
//! shipped top-level entry instead, and the embed includes exactly those.

use std::io::{self, Write as _};
use std::path::Path;

#[path = "src/shipped.rs"]
mod shipped;

fn main() -> io::Result<()> {
    let out_dir = std::env::var_os("OUT_DIR")
        .ok_or_else(|| io::Error::other("cargo did not set OUT_DIR for the build script"))?;
    let declaration = Path::new(&out_dir).join("embedded_ah_lib.rs");
    // Write only on change, so an unchanged declaration keeps its mtime.
    let source = shipped::embed_declaration();
    if std::fs::read_to_string(&declaration).ok().as_deref() != Some(source.as_str()) {
        std::fs::write(&declaration, source)?;
    }

    // `writeln!` to stdout rather than `println!`, which this workspace's
    // lints disallow.
    let mut stdout = io::stdout().lock();
    let ah_lib = Path::new(shipped::AH_LIB_FROM_MANIFEST);
    if !ah_lib.is_dir() {
        // A minimal build without ah-lib (the embed's `allow_missing`): watch
        // for it to appear. Cargo counts a missing path as changed, so this
        // reruns until it does, and then the per-entry lines below take over.
        writeln!(stdout, "cargo:rerun-if-changed={}", ah_lib.display())?;
    }
    for path in shipped::tracked_paths(ah_lib) {
        writeln!(stdout, "cargo:rerun-if-changed={}", path.display())?;
    }
    // Once any `rerun-if-changed` is printed, cargo stops watching the
    // package's own files for the script; `src/shipped.rs` is compiled into
    // it, so a change there rebuilds and reruns it anyway. Watch the script
    // itself explicitly as well, so that holds without relying on that.
    writeln!(stdout, "cargo:rerun-if-changed=build.rs")?;
    writeln!(stdout, "cargo:rerun-if-changed=src/shipped.rs")?;
    Ok(())
}
