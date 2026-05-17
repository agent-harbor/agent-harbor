// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    emit_cargo_directive("cargo:rerun-if-changed=build.rs");
    emit_cargo_directive("cargo:rerun-if-changed=ui/launcher.slint");
    slint_build::compile("ui/launcher.slint").expect("failed to compile Tier-1 launcher UI");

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
