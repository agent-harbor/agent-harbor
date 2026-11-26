// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    emit_cargo_directive("cargo:rerun-if-changed=build.rs");
    emit_cargo_directive("cargo:rerun-if-changed=ui/launcher.slint");
    emit_cargo_directive("cargo:rerun-if-changed=ui/common.slint");
    emit_cargo_directive("cargo:rerun-if-changed=ui/fleet_popup.slint");
    // Debug builds carry Slint's element debug info, which the testing
    // backend's element search (`i_slint_backend_testing::ElementQuery`)
    // needs to read the accessibility tree in tests (STL-M12's Fleet popup
    // tests); release builds stay without it.
    let debug_info = std::env::var("PROFILE").as_deref() == Ok("debug");
    slint_build::compile_with_config(
        "ui/launcher.slint",
        slint_build::CompilerConfiguration::new().with_debug_info(debug_info),
    )
    .expect("failed to compile Tier-1 launcher UI");

    // Windows gives a process's main thread only a 1 MiB stack by default,
    // whereas Unix targets default to 8 MiB. The Slint renderer — exercised
    // both by the normal launcher run and by `--capture-visuals` — recurses
    // deeply enough to overflow 1 MiB, crashing the binary on Windows. The
    // Slint event loop must run on the main thread, so the work cannot simply
    // move to a larger-stack worker thread; instead reserve an 8 MiB
    // main-thread stack to match the Unix default. `/STACK` is understood by
    // both `link.exe` and `lld-link`.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        emit_cargo_directive("cargo:rustc-link-arg-bin=ah-background=/STACK:8388608");
    }

    #[cfg(target_os = "linux")]
    {
        for library in ["fontconfig", "freetype2"] {
            pkg_config::Config::new()
                .probe(library)
                .unwrap_or_else(|err| panic!("failed to locate {library} with pkg-config: {err}"));
        }
    }
}

fn emit_cargo_directive(line: &str) {
    use std::io::Write;

    let _ = std::io::stdout().write_all(line.as_bytes());
    let _ = std::io::stdout().write_all(b"\n");
}
