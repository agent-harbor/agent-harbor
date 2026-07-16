// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! in build scripts - the standard Cargo way to communicate with
// the build system (cargo:rustc-link-arg, cargo:rustc-cfg, etc.).
#![allow(clippy::disallowed_methods)]

fn main() {
    let is_linux = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "linux";
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let is_supported_arch = arch == "x86_64" || arch == "aarch64";

    if is_linux && is_supported_arch {
        // The whole point of SBI-M1: produce a cdylib with ZERO DT_NEEDED and
        // ZERO undefined dynamic symbols. By default rustc links a cdylib via
        // the C compiler driver, which pulls in the CRT startup objects and
        // `-lc`/`-lgcc_s`, adding `DT_NEEDED libc.so.6` etc. We strip all of
        // that: this crate provides its own raw-syscall runtime.
        //
        //   -nostartfiles : no crt1/crti/crtn startup objects
        //   -nodefaultlibs: no implicit -lc -lgcc -lgcc_s
        //   -nostdlib     : belt-and-braces (implies both on most drivers)
        for arg in ["-nostartfiles", "-nodefaultlibs", "-nostdlib"] {
            println!("cargo:rustc-link-arg={arg}");
        }
        // Make the linker fail loudly if any undefined symbol survives, rather
        // than emitting an UND dynsym that would break the injected-runtime
        // contract. This is the linker-level twin of the CI readelf check.
        println!("cargo:rustc-link-arg=-Wl,--no-undefined");
        // Keep the output small/self-contained.
        println!("cargo:rustc-link-arg=-Wl,--as-needed");
    }
}
