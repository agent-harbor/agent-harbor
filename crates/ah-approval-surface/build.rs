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
    // triple's compiler, cross toolchains). Cargo metadata stays on: it is how
    // the `cc` crate prints `rerun-if-env-changed` for each variable it reads
    // (CC, CFLAGS and their per-target forms), so changing the compiler reruns
    // this script. `get_compiler` links nothing, so it prints no link lines.
    let compiler = cc::Build::new().opt_level(2).debug(false).get_compiler();
    let mut command: Command = compiler.to_command();
    // The object uses no C library (its system calls are raw, see the
    // source), so it links with every toolchain the crate is built with and
    // loads into a browser whatever C library that browser uses. The flags
    // keep it that way:
    // - `-nostdlib`: no libc, libgcc or start files. Besides keeping the object
    //   free of `DT_NEEDED` entries, it keeps out `crtbeginT.o`, which the
    //   fully static musl toolchain links when the `cc` crate passes `-static`
    //   (for `+crt-static` targets) and which cannot go into a shared object.
    // - `-ffreestanding`: no assumption that a hosted C library exists, so the
    //   compiler does not turn code into calls to `memcpy`, `memset` and the
    //   like.
    // - `-fno-stack-protector`: the stack protector calls libc's
    //   `__stack_chk_fail` and reads a canary libc sets up; hardened toolchains
    //   (Nix's among them) turn it on by default.
    // - `-Wl,-z,defs`: any undefined symbol is a link error here, rather than a
    //   load failure inside the browser.
    // - `-shared -fPIC`: an `LD_PRELOAD`-able shared object.
    command
        .args([
            "-nostdlib",
            "-ffreestanding",
            "-fno-stack-protector",
            "-shared",
            "-fPIC",
            "-Wl,-z,defs",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-o",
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
