// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    emit_cargo_directive("cargo:rerun-if-changed=build.rs");
    // The `launcher` namespace's compiled catalogs and typed IDs for the Rust
    // side (specs/Localization.md § Slint launcher).
    ah_l10n::build::generate().unwrap_or_else(|error| panic!("{error}"));
    emit_cargo_directive("cargo:rerun-if-changed=ui/launcher.slint");
    emit_cargo_directive("cargo:rerun-if-changed=ui/common.slint");
    emit_cargo_directive("cargo:rerun-if-changed=ui/fleet_popup.slint");
    // Debug builds carry Slint's element debug info, which the testing
    // backend's element search (`i_slint_backend_testing::ElementQuery`)
    // needs to read the accessibility tree in tests (STL-M12's Fleet popup
    // tests); release builds stay without it.
    let debug_info = std::env::var("PROFILE").as_deref() == Ok("debug");
    // The `.slint` text's catalogs (specs/Localization.md § Slint launcher):
    // ui/translations/<locale>/LC_MESSAGES/ah-background.po, plus the en-XA and
    // ar-XB catalogs generated from the @tr() calls (L10N-AREQ5).
    emit_cargo_directive("cargo:rerun-if-changed=ui/translations");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set"));
    let translations = ah_l10n::slint_tr::bundle(
        &[
            "ui/launcher.slint",
            "ui/common.slint",
            "ui/fleet_popup.slint",
        ]
        .map(std::path::PathBuf::from),
        std::path::Path::new("ui/translations"),
        &out_dir,
        "ah-background",
    )
    .unwrap_or_else(|error| panic!("Slint translations: {error}"));
    slint_build::compile_with_config(
        "ui/launcher.slint",
        slint_build::CompilerConfiguration::new()
            .with_debug_info(debug_info)
            .with_bundled_translations(translations),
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
