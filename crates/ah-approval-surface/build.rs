// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compiles the approval surface browser's non-dumpable preload
//! (`preload/nodump_preload.c`) into a shared object on Linux targets. The
//! crate embeds it (`crate::nodump`) and hands it to the browser through a
//! sealed memfd, so nothing has to be installed beside the binary and every
//! package that ships the binary ships the object.

// Cargo reads a build script's instructions from its stdout
// (https://doc.rust-lang.org/cargo/reference/build-scripts.html#outputs-of-the-build-script).
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::process::Command;

const SOURCE: &str = "preload/nodump_preload.c";
/// The object's file name in `OUT_DIR`; `src/nodump.rs` includes it.
const OBJECT: &str = "libah_surface_nodump.so";

fn main() {
    println!("cargo:rerun-if-changed={SOURCE}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let object = out.join(OBJECT);
    // The target's C compiler, as the `cc` crate resolves it (CC, the target
    // triple's compiler, cross toolchains).
    let compiler = cc::Build::new().cargo_metadata(false).opt_level(2).debug(false).get_compiler();
    let mut command: Command = compiler.to_command();
    command
        .args([
            "-shared", "-fPIC", "-O2", "-Wall", "-Wextra", "-Werror", "-o",
        ])
        .arg(&object)
        .arg(SOURCE);
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("cannot run the C compiler for {SOURCE}: {error}"));
    assert!(
        status.success(),
        "compiling {SOURCE} into {} failed: {status}",
        object.display()
    );
}
