// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows installer contract tests.
//!
//! These tests lock in the contract between the Windows packaging spec
//! and the actual installer payload. Models on the Linux
//! `scripts/verify-portable-*.sh` family but adapted for the
//! electron-builder `win-unpacked` payload and the .nsh installer config.
//!
//! Verification scope:
//!
//! 1. **electron-builder.yml** declares every binary the spec requires
//!    in its Windows `extraResources` section.
//!
//! 2. **installer.nsh** exists and references WinFsp (sandbox/AgentFS
//!    hard dependency per
//!    specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §3
//!    "Windows prerequisites").
//!
//! 3. **customSign.js** exists for production Azure Artifact Signing
//!    (W3 deliverable).
//!
//! 4. **publish:** block in electron-builder.yml configures
//!    auto-update (W3 deliverable).
//!
//! 5. When an actual win-unpacked build exists on disk, the test also
//!    asserts the binaries are present in `Resources/cli/`.
//!
//! The tests run on every platform because they read static config
//! files; the optional "actual build" assertion is gated to runs where
//! the build dir exists.

use std::path::{Path, PathBuf};

/// Locate the workspace root by walking up from CARGO_MANIFEST_DIR.
fn workspace_root() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // crate is at crates/ah-sandbox-windows-e2e-tests
    p.pop(); // crates
    p.pop(); // workspace root
    p
}

fn read(p: &Path) -> String {
    // Normalize line endings so the structural needles below
    // (which use `\n`) work on both Windows (CRLF) and Unix (LF) checkouts.
    let raw = std::fs::read_to_string(p)
        .unwrap_or_else(|e| panic!("failed to read {}: {}", p.display(), e));
    raw.replace("\r\n", "\n")
}

/// Every Windows binary the spec requires the installer to ship.
/// Sources:
///   - specs/Public/Packaging.md §Package Components
///   - specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §15
///   - specs/Public/AgentFS/AgentFS-WinFsp-Adapter.md
const REQUIRED_WIN_BINARIES: &[&str] = &[
    "cli/ah.exe",
    "cli/llm-api-proxy.exe",
    "cli/agentfs-winfsp-host.exe",
    "cli/ah_sandbox_interpose_shim.dll",
];

#[test]
fn electron_builder_yml_declares_all_required_windows_binaries() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    // Find the `win:` section and ensure every required binary is declared
    // via an `extraResources` entry with a `to:` matching its bundle path.
    let win_section_start = content
        .find("\nwin:\n")
        .expect("electron-builder.yml is missing a top-level `win:` section");
    // Find end of win section: the next top-level key (matches "\n<word>:\n" at column 0)
    let after = &content[win_section_start + 1..];
    let win_end = after
        .find("\nnsis:\n")
        .or_else(|| after.find("\nlinux:\n"))
        .unwrap_or(after.len());
    let win_block = &after[..win_end];

    for binary in REQUIRED_WIN_BINARIES {
        let needle = format!("to: {}", binary);
        assert!(
            win_block.contains(&needle),
            "electron-builder.yml win.extraResources is missing required binary: \
             expected `{}` in `win:` block.\n\n\
             win block:\n{}",
            needle,
            win_block
        );
    }
}

#[test]
fn electron_builder_yml_wires_production_sign_hook() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    // Production CI activates the Azure Artifact Signing hook via env vars,
    // but the path to the hook must be wired into the yml so electron-builder
    // can find it. W3 deliverable.
    assert!(
        content.contains("signtoolOptions"),
        "electron-builder.yml win: block is missing signtoolOptions for the \
         production code-signing hook (W3 deliverable)"
    );
    assert!(
        content.contains("build-resources/customSign.js"),
        "electron-builder.yml does not reference build-resources/customSign.js \
         under win.signtoolOptions.sign (W3 deliverable)"
    );
}

#[test]
fn custom_sign_js_exists_and_uses_azure_signing() {
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("customSign.js");
    let content = read(&p);

    // Sanity-check the hook actually targets Azure Artifact Signing.
    // (W3 deliverable: production signing via Azure Key Vault.)
    assert!(
        content.contains("AZURE_CODE_SIGNING_ENDPOINT"),
        "customSign.js does not reference AZURE_CODE_SIGNING_ENDPOINT — \
         it must wire Azure Artifact Signing for production builds"
    );
    assert!(
        content.contains("signtool.exe"),
        "customSign.js does not invoke signtool.exe"
    );
    assert!(
        content.contains("Azure.CodeSigning.Dlib.dll"),
        "customSign.js does not reference the Azure.CodeSigning.Dlib.dll"
    );
}

#[test]
fn installer_nsh_checks_for_winfsp() {
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("installer.nsh");
    let content = read(&p);

    // Per specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §3,
    // WinFsp is a hard prerequisite — the installer must detect it.
    assert!(
        content.contains("WinFsp"),
        "installer.nsh does not reference WinFsp anywhere — the WinFsp \
         dependency check required by the Windows sandbox prerequisites \
         is missing"
    );
    assert!(
        content.contains("SOFTWARE\\WinFsp"),
        "installer.nsh does not read the SOFTWARE\\WinFsp registry key \
         that WinFsp installers create"
    );
    assert!(
        content.contains("https://winfsp.dev"),
        "installer.nsh does not surface the official WinFsp download URL \
         (https://winfsp.dev) to users"
    );
}

#[test]
fn electron_builder_yml_references_installer_nsh() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    let nsis_start = content
        .find("\nnsis:\n")
        .expect("electron-builder.yml is missing a top-level `nsis:` section");
    let after = &content[nsis_start + 1..];
    let nsis_end = after
        .find("\nmsi:\n")
        .or_else(|| after.find("\nlinux:\n"))
        .unwrap_or(after.len());
    let nsis_block = &after[..nsis_end];

    assert!(
        nsis_block.contains("include: build-resources/installer.nsh"),
        "nsis: block in electron-builder.yml does not reference \
         `include: build-resources/installer.nsh` — the WinFsp \
         dependency check will not be compiled into the installer"
    );
}

#[test]
fn electron_builder_yml_configures_auto_update_publish() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    // W3 deliverable: auto-update configuration for Windows.
    // electron-builder uses the top-level `publish:` block for all platforms;
    // the same provider works for NSIS and MSI auto-updates on Windows.
    assert!(
        content.contains("\npublish:\n"),
        "electron-builder.yml is missing a `publish:` block, so auto-update \
         is not configured for any platform (Windows W3 deliverable)"
    );
    // Provider must be set — the placeholder check ensures we don't strip it.
    let publish_start = content
        .find("\npublish:\n")
        .expect("publish: block missing");
    let publish_block = &content[publish_start..];
    assert!(
        publish_block.contains("provider:"),
        "publish: block does not specify a `provider:` — auto-update will fail"
    );
}

#[test]
fn justfile_builds_interpose_shim_for_windows() {
    let p = workspace_root().join("Justfile");
    let content = read(&p);

    // The build-cli-windows-x64 recipe must build the interpose shim DLL,
    // not just the executables — otherwise the binary is missing from
    // target/x86_64-pc-windows-msvc/release/ at electron-builder time.
    let start = content
        .find("\nbuild-cli-windows-x64:")
        .expect("Justfile is missing build-cli-windows-x64 recipe");
    let after = &content[start..];
    let end = after
        .find("\n# ")
        .or_else(|| after.find("\nbuild-electron-windows"))
        .unwrap_or(after.len());
    let recipe = &after[..end];

    assert!(
        recipe.contains("ah-sandbox-interpose-shim"),
        "Justfile build-cli-windows-x64 does not build the \
         ah-sandbox-interpose-shim package; the DLL declared in \
         electron-builder.yml win.extraResources will not exist."
    );
}

#[test]
fn nsis_disables_one_click_install() {
    // The spec requires user-facing onboarding (license acceptance, install
    // dir choice, shortcuts) — that means oneClick: false. A regression to
    // oneClick: true would silently rewrite the installer UX.
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    let start = content.find("\nnsis:\n").expect("nsis: block missing");
    let after = &content[start + 1..];
    let end = after
        .find("\nmsi:\n")
        .or_else(|| after.find("\nlinux:\n"))
        .unwrap_or(after.len());
    let block = &after[..end];

    assert!(
        block.contains("oneClick: false"),
        "nsis: block must have `oneClick: false` so the installer can \
         show license acceptance, install dir, and the WinFsp warning."
    );
    assert!(
        block.contains("license: ../LICENSE"),
        "nsis: block must reference the workspace LICENSE so the installer \
         shows it during install (legal requirement for AGPL-3.0-only)."
    );
}

/// When a real `win-unpacked` build directory is present, additionally
/// assert the binaries listed in REQUIRED_WIN_BINARIES are physically there.
///
/// This is an "extra-strong" assertion that only fires after running
/// `just build-electron-windows-x64`; we cannot require it on every CI
/// host (e.g. macOS/Linux dev machines), but when the artifacts exist we
/// hold them to the spec.
#[test]
fn actual_unpacked_build_has_required_binaries_when_present() {
    let release_dir = workspace_root().join("electron-app").join("release");
    if !release_dir.exists() {
        eprintln!(
            "release dir not present at {} — skipping physical asset check",
            release_dir.display()
        );
        return;
    }

    // Find any */win-unpacked/resources/cli directory
    let mut cli_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&release_dir) {
        for e in entries.flatten() {
            let cli = e
                .path()
                .join("win-unpacked")
                .join("resources")
                .join("cli");
            if cli.is_dir() {
                cli_dirs.push(cli);
            }
        }
    }

    if cli_dirs.is_empty() {
        eprintln!(
            "no win-unpacked/resources/cli directory found under {} — \
             skipping physical asset check",
            release_dir.display()
        );
        return;
    }

    for cli_dir in &cli_dirs {
        for binary in REQUIRED_WIN_BINARIES {
            // strip the "cli/" prefix because we are already inside cli/
            let name = binary
                .strip_prefix("cli/")
                .expect("REQUIRED_WIN_BINARIES entries must start with cli/");
            let path = cli_dir.join(name);
            assert!(
                path.exists(),
                "win-unpacked build is missing required binary {}: \
                 expected to find {} on disk after `just build-electron-windows-x64`",
                binary,
                path.display()
            );
            let meta = std::fs::metadata(&path).unwrap_or_else(|e| {
                panic!("could not stat {}: {}", path.display(), e)
            });
            assert!(
                meta.len() > 0,
                "win-unpacked binary {} is zero bytes",
                path.display()
            );
        }
    }
}
