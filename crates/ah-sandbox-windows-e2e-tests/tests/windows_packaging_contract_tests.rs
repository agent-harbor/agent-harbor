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
//! 2. **installer.nsh** (NSIS) and **msiWinFsp.cjs** (MSI) both reference
//!    WinFsp (sandbox/AgentFS hard dependency per
//!    specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §3
//!    "Windows prerequisites"). Both installer formats must detect WinFsp
//!    and warn the user without hard-blocking the install.
//!
//! 3. **customSign.cjs** exists for production Azure Artifact Signing,
//!    and is NOT hard-wired into electron-builder.yml (W3 deliverable).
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
fn electron_builder_yml_documents_production_sign_hook() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    // The production Azure Artifact Signing hook MUST NOT be hard-wired into
    // `win.signtoolOptions.sign`: doing so makes electron-builder use ONLY
    // that hook and bypass the native WIN_CSC_LINK / WIN_CSC_KEY_PASSWORD
    // path, silently leaving local dev builds unsigned (the hook no-ops
    // without Azure credentials). The hook is applied in CI via a CLI
    // override instead. Verify the yml does NOT bake in the hook but DOES
    // document the override so the contract stays discoverable.
    assert!(
        !content.contains("signtoolOptions:"),
        "electron-builder.yml hard-wires win.signtoolOptions — this disables \
         local WIN_CSC_LINK signing. The Azure hook must be applied via the \
         CI-only `--config.win.signtoolOptions.sign=...` override instead."
    );
    assert!(
        content.contains("build-resources/customSign.cjs"),
        "electron-builder.yml does not document the production sign hook \
         (`build-resources/customSign.cjs`) for the CI override (W3 deliverable)"
    );
}

#[test]
fn custom_sign_hook_exists_and_uses_azure_signing() {
    // The hook is `.cjs`, not `.js`: electron-app/package.json is
    // `type: module`, so a `.js` file would be parsed as ESM and the
    // CommonJS `require(...)` calls in the hook would fail to load.
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("customSign.cjs");
    assert!(
        p.is_file(),
        "production sign hook missing at electron-app/build-resources/customSign.cjs"
    );
    let content = read(&p);

    // Sanity-check the hook actually targets Azure Artifact Signing.
    // (W3 deliverable: production signing via Azure Key Vault.)
    assert!(
        content.contains("AZURE_CODE_SIGNING_ENDPOINT"),
        "customSign.cjs does not reference AZURE_CODE_SIGNING_ENDPOINT — \
         it must wire Azure Artifact Signing for production builds"
    );
    assert!(
        content.contains("signtool.exe"),
        "customSign.cjs does not invoke signtool.exe"
    );
    assert!(
        content.contains("Azure.CodeSigning.Dlib.dll"),
        "customSign.cjs does not reference the Azure.CodeSigning.Dlib.dll"
    );

    // A `.js` file in this `type: module` package would break the hook —
    // guard against a regression that reintroduces the wrong extension.
    let wrong = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("customSign.js");
    assert!(
        !wrong.is_file(),
        "customSign.js exists — electron-app is `type: module`, the hook \
         must be CommonJS `.cjs` or electron-builder cannot `require()` it"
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
fn msi_winfsp_hook_checks_for_winfsp() {
    // Parity with `installer_nsh_checks_for_winfsp`: the MSI installer is the
    // MDM/Intune deployment format (specs/Public/Packaging.md §Distribution
    // Formats). An admin pushing the MSI onto a machine without WinFsp must
    // get the same warning the NSIS installer shows — otherwise AgentFS
    // mounts silently fail. electron-builder's `msi` target compiles a fixed
    // WiX template with no hook for a custom .wxs, so the WinFsp check is
    // spliced into the generated project.wxs by the `msiProjectCreated` hook
    // build-resources/msiWinFsp.cjs.
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("msiWinFsp.cjs");
    assert!(
        p.is_file(),
        "MSI WinFsp hook missing at electron-app/build-resources/msiWinFsp.cjs \
         — the MSI installer has no WinFsp prerequisite check"
    );
    let content = read(&p);

    // Per specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §3,
    // WinFsp is a hard prerequisite — the MSI must detect it.
    assert!(
        content.contains("WinFsp"),
        "msiWinFsp.cjs does not reference WinFsp anywhere — the WinFsp \
         dependency check required by the Windows sandbox prerequisites \
         is missing from the MSI installer"
    );
    // The detection must read the same registry key WinFsp installers create
    // (HKLM\SOFTWARE\WinFsp\InstallDir) — mirroring installer.nsh. The hook
    // string embeds the key with an escaped backslash (`SOFTWARE\\WinFsp`).
    assert!(
        content.contains("SOFTWARE\\\\WinFsp"),
        "msiWinFsp.cjs does not search the SOFTWARE\\WinFsp registry key \
         that WinFsp installers create"
    );
    // It must emit a WiX <RegistrySearch> — that is the mechanism by which
    // the MSI probes the registry at install time.
    assert!(
        content.contains("RegistrySearch"),
        "msiWinFsp.cjs does not emit a WiX <RegistrySearch> — the MSI has \
         no install-time WinFsp registry probe"
    );
    assert!(
        content.contains("https://winfsp.dev"),
        "msiWinFsp.cjs does not surface the official WinFsp download URL \
         (https://winfsp.dev) to users"
    );
    // The check must be non-fatal (warn, don't hard-block) — matching the
    // NSIS `/SD IDYES` behavior. A WiX launch <Condition> would abort the
    // install; the hook instead uses a custom action with Return="ignore".
    assert!(
        content.contains("Return=\"ignore\""),
        "msiWinFsp.cjs WinFsp warning must be non-fatal (Return=\"ignore\") \
         so it warns without hard-blocking the install, matching installer.nsh"
    );
}

#[test]
fn electron_builder_yml_wires_msi_winfsp_hook() {
    // The MSI WinFsp check only runs if electron-builder is told to invoke
    // the hook. `msiProjectCreated` is a top-level electron-builder config
    // key (it receives the generated project.wxs); verify the yml wires it
    // to build-resources/msiWinFsp.cjs.
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    assert!(
        content.contains("msiProjectCreated:"),
        "electron-builder.yml does not set `msiProjectCreated` — the MSI \
         WinFsp check hook (build-resources/msiWinFsp.cjs) will never run"
    );
    assert!(
        content.contains("build-resources/msiWinFsp.cjs"),
        "electron-builder.yml `msiProjectCreated` does not point at \
         build-resources/msiWinFsp.cjs — the MSI WinFsp check is not wired in"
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
