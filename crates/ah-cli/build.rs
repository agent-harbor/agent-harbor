#![allow(clippy::disallowed_methods)]
// Build scripts must emit Cargo directives via println!
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-cli.
//!
//! Git/version metadata is intentionally NOT embedded here. Deriving it required
//! running `git` at build time and watching `.git/HEAD`, which forced a rebuild
//! of ah-cli (and everything downstream) on every commit/checkout — while
//! producing a "dishonest" hash on the usual dirty dev tree. Release provenance
//! comes from the git tag instead. `crates/ah-cli/src/version.rs` reads
//! `GIT_SHA` / `GIT_BRANCH` / … via `option_env!`, so a release/CI build can
//! still inject those as plain environment variables without reintroducing any
//! build-time git work.

fn main() {
    // Windows default stack size is 1 MB which causes stack overflows in deeply
    // nested async code paths (access-point, ACP bridge, etc.). Increase to 8 MB
    // to match the typical Linux default.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg=/STACK:8388608");
    }
}
