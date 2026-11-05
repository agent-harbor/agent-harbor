// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tell cargo that the embedded ah-lib is an input to this crate.
//!
//! `AhLibAssets` embeds `../../ah-lib/` with `rust-embed`'s `debug-embed`, so
//! the directory's contents are baked in at compile time. A derive macro
//! cannot emit `cargo:rerun-if-changed`, which only a build script may do, so
//! without this file cargo has no idea those files are inputs: it keeps a
//! cached `ah-lib-loader` after `ah-lib/` changes, and the stale unit goes on
//! serving the assets that existed when it was built.
//!
//! That is not hypothetical. On run 41772877444 the `aarch64-darwin` shard
//! failed three `ah-extensions` tests with an *empty* built-in catalogue --
//! `assertion left == right failed: exactly the six built-in templates, left:
//! []` -- while the same tests passed on `x86_64-linux` and passed locally on
//! macOS. The difference was not the platform: it was which runner's cargo
//! cache still held an `ah-lib-loader` compiled before
//! `ah-lib/templates` existed.

fn main() {
    use std::io::{self, Write as _};

    // A directory makes cargo watch the tree beneath it. `writeln!` to stdout
    // rather than `println!`, which this workspace's lints disallow.
    let _ = writeln!(io::stdout(), "cargo:rerun-if-changed=../../ah-lib");
}
