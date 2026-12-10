// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows installer contract tests.
//!
//! These tests lock in the contract between the Windows packaging spec
//! and the actual installer payload. Models on the Linux
//! `scripts/verify-portable-*.sh` family but adapted for the
//! electron-builder `win-unpacked` payload and the MSI installer config.
//!
//! Verification scope:
//!
//! 1. **electron-builder.yml** declares every binary the spec requires
//!    in its Windows `extraResources` section.
//!
//! 2. **msiProject.cjs**, the MSI's project hook, references WinFsp
//!    (sandbox/AgentHarborFS hard dependency per
//!    specs/Sandboxing/Local-Sandboxing-on-Windows.md §3
//!    "Windows prerequisites"): the installer must detect WinFsp and warn
//!    the user without hard-blocking the install. The MSI is the only
//!    Windows installer (MSI1 (b), Zahary Karadjov, 2026-11-25): no NSIS
//!    target, include script or recipe exists.
//!
//! 3. **customSign.cjs** is wired into electron-builder.yml as
//!    `win.signtoolOptions.sign`, so every binary is signed inside the build,
//!    before it is packed, and delegates to `scripts/sign-windows-local.sh`
//!    (Azure Artifact Signing, or the development certificate); decision
//!    MSI4 (a), Zahary Karadjov, 2026-11-25. The full contract is in
//!    tests/windows_signing_contract_test.py.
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
///   - specs/Packaging.md §Package Components
///   - specs/Sandboxing/Local-Sandboxing-on-Windows.md §15
///   - specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md
///   - ah-lib/specs/Milestones-Files.md § "Declarative Org-Document Schema & oq"
///   - specs/Department-SaaS-Connectors.md § "The connector server"
const REQUIRED_WIN_BINARIES: &[&str] = &[
    "cli/ah.exe",
    "cli/llm-api-proxy.exe",
    "cli/agentharborfs-winfsp-host.exe",
    "cli/ah_sandbox_interpose_shim.dll",
    // The bundled oq (ah-lib/specs/Milestones-Files.md § "Declarative
    // Org-Document Schema & oq"), which ah.exe names in AH_OQ_BIN.
    "cli/oq.exe",
    // The built-in SaaS connector server, which the Connector Tool Gateway
    // starts only from beside ah.exe (decision S).
    "cli/ah-mcp-connector.exe",
];

/// Voice runtime assets the installer must bundle so `ah`'s voice features
/// work for a fresh install with no extra setup.
/// Sources:
///   - specs/Packaging.md §Voice
///   - electron-app/electron-builder.yml win.extraResources
///   - crates/ah-voice/src/bundled.rs (runtime discovery, relative to ah.exe)
///
/// Each entry is the `to:` bundle path of a `win.extraResources` declaration:
///   - the Whisper GGML model for offline STT,
///   - the Piper TTS runtime directory (piper.exe + its DLLs),
///   - the Piper voice model directory (.onnx + .onnx.json).
const REQUIRED_WIN_VOICE_RESOURCES: &[&str] = &[
    "voice-models/whisper/ggml-base.bin",
    "voice-models/piper/runtime/windows-x86_64",
    "voice-models/piper/voices",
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
        .find("\nmsi:\n")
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

/// Read the `win:` block of electron-builder.yml.
fn win_block(content: &str) -> &str {
    let win_section_start = content
        .find("\nwin:\n")
        .expect("electron-builder.yml is missing a top-level `win:` section");
    let after = &content[win_section_start + 1..];
    let win_end = after
        .find("\nmsi:\n")
        .or_else(|| after.find("\nlinux:\n"))
        .unwrap_or(after.len());
    &after[..win_end]
}

#[test]
fn electron_builder_yml_bundles_all_required_voice_resources() {
    // The Windows installer must ship the voice runtime (Whisper model + Piper
    // runtime + Piper voice), or `ah`'s voice features are dead weight for end
    // users: ah.exe is built with the voice features compiled in but ah-voice
    // can only find the model/Piper if they are physically in the package.
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);
    let block = win_block(&content);

    for resource in REQUIRED_WIN_VOICE_RESOURCES {
        let needle = format!("to: {}", resource);
        assert!(
            block.contains(&needle),
            "electron-builder.yml win.extraResources is missing required voice \
             resource: expected `{}` in `win:` block. Without it the bundled \
             voice runtime is incomplete and `ah voice` / `--voice-input` will \
             fail on a fresh install.\n\nwin block:\n{}",
            needle,
            block
        );
    }
}

#[test]
fn electron_builder_yml_bundles_a_whisper_model() {
    // Lock in that *some* Whisper GGML model is bundled. The contract is the
    // file presence, not the exact size tier — but the `from:` path must point
    // into resources/voice-models/whisper/ where provision-voice-local-models
    // places it and where ah-voice's model_manager looks.
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);
    let block = win_block(&content);

    assert!(
        block.contains("from: ../resources/voice-models/whisper/ggml-") && block.contains(".bin"),
        "electron-builder.yml win.extraResources does not bundle a Whisper \
         GGML model from resources/voice-models/whisper/ — offline STT will \
         have no model on a fresh install.\n\nwin block:\n{}",
        block
    );
}

#[test]
fn justfile_provisions_voice_models_for_windows_electron_build() {
    // The bundled voice assets live under resources/voice-models/, which is
    // gitignored. If `build-electron-windows-x64` does not provision them
    // first, electron-builder packages an empty/partial voice-models tree and
    // the contract above passes statically while the real installer ships no
    // voice runtime. Lock in that the build recipe populates them.
    let p = workspace_root().join("Justfile");
    let content = read(&p);

    let start = content
        .find("\nbuild-electron-windows-x64:")
        .expect("Justfile is missing build-electron-windows-x64 recipe");
    let after = &content[start..];
    let end = after
        .find("\n# ")
        .or_else(|| after.find("\nbuild-electron-windows-msi"))
        .unwrap_or(after.len());
    let recipe = &after[..end];

    assert!(
        recipe.contains("provision-voice-models-windows"),
        "Justfile build-electron-windows-x64 does not depend on \
         `provision-voice-models-windows`; resources/voice-models/ will be \
         empty when electron-builder packages it, so the installer ships no \
         voice runtime."
    );

    // The provisioning recipe itself must invoke the provisioning script.
    let prov_start = content
        .find("\nprovision-voice-models-windows:")
        .expect("Justfile is missing the provision-voice-models-windows recipe");
    let prov_after = &content[prov_start..];
    let prov_end = prov_after
        .find("\n# ")
        .or_else(|| prov_after.find("\nbuild-electron-windows"))
        .unwrap_or(prov_after.len());
    let prov_recipe = &prov_after[..prov_end];
    assert!(
        prov_recipe.contains("provision-voice-local-models.py"),
        "provision-voice-models-windows recipe does not invoke \
         scripts/provision-voice-local-models.py"
    );
}

#[test]
fn justfile_builds_ah_cli_with_voice_features_for_windows() {
    // ah.exe must be built with the voice features compiled in — otherwise the
    // bundled model/Piper are unreachable: ah-voice's whisper-local backend is
    // a hard error without `local-whisper`. The `voice` feature of ah-cli
    // re-exposes local-whisper + cloud-whisper + neural-vad-onnx.
    let p = workspace_root().join("Justfile");
    let content = read(&p);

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
        recipe.contains("ah-cli/voice") || recipe.contains("--features voice"),
        "Justfile build-cli-windows-x64 does not enable the `voice` feature \
         for ah-cli; ah.exe will ship with no STT/VAD backend compiled in and \
         the bundled Whisper model will be unusable."
    );
}

#[test]
fn provision_script_has_windows_package_voice_profile() {
    // The `windows-package` provisioning profile is the source of truth for
    // which voice assets the Windows installer bundles. It must exist and
    // include the Whisper model + Piper Windows runtime + Piper voice.
    let p = workspace_root().join("scripts").join("provision-voice-local-models.py");
    let content = read(&p);

    assert!(
        content.contains("\"windows-package\""),
        "provision-voice-local-models.py has no `windows-package` profile — \
         `just provision-voice-models-windows` will fail and the installer \
         will ship no voice runtime"
    );
    for asset in [
        "whisper-base",
        "piper-runtime-windows-x86_64",
        "piper-lessac-medium-onnx",
        "piper-lessac-medium-config",
    ] {
        let needle = format!("\"{}\"", asset);
        assert!(
            content.contains(&needle),
            "provision-voice-local-models.py does not define the `{}` asset \
             required by the windows-package voice bundle",
            asset
        );
    }
}

#[test]
fn electron_builder_yml_wires_the_sign_hook() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);
    let win = win_block(&content);

    // Signing happens inside electron-builder (MSI4 (a)): the hook is wired
    // in the yml, not added by a CI-only override, and the hook signs with
    // the development certificate too, so local builds stay signed.
    for needle in [
        "signtoolOptions:\n",
        "sign: ./build-resources/customSign.cjs\n",
        "signingHashAlgorithms:\n      - sha256\n",
        "publisherName: Schelling Point Labs Inc\n",
        "signExts:\n    - .dll\n",
    ] {
        assert!(
            win.contains(needle),
            "electron-builder.yml win: block lacks `{}`: the signing hook must be wired in \
             (specs/Packaging.md \"Code Signing\")",
            needle.trim_end()
        );
    }
}

#[test]
fn custom_sign_hook_exists_and_delegates_to_the_signer() {
    // The hook is `.cjs`, not `.js`: electron-app/package.json is
    // `type: module`, so a `.js` file would be parsed as ESM and the
    // CommonJS `require(...)` calls in the hook would fail to load.
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("customSign.cjs");
    assert!(
        p.is_file(),
        "sign hook missing at electron-app/build-resources/customSign.cjs"
    );
    let content = read(&p);
    assert!(
        content.contains("sign-windows-local.sh") && content.contains("--sign-file"),
        "customSign.cjs must sign through scripts/sign-windows-local.sh --sign-file"
    );

    // The signer itself targets Azure Artifact Signing in production.
    let signer = read(&workspace_root().join("scripts").join("sign-windows-local.sh"));
    for needle in [
        "AZURE_CODE_SIGNING_ENDPOINT",
        "signtool.exe",
        "Azure.CodeSigning.Dlib.dll",
        "WIN_CSC_LINK",
    ] {
        assert!(
            signer.contains(needle),
            "scripts/sign-windows-local.sh does not reference {}",
            needle
        );
    }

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
fn msi_winfsp_hook_checks_for_winfsp() {
    // The MSI is the only Windows installer, the one users, the install
    // script and MDM/Intune deployments run (specs/Packaging.md
    // §Distribution Formats). A user installing it on a machine without
    // WinFsp must be warned — otherwise AgentHarborFS mounts silently fail. electron-builder's `msi` target compiles a fixed
    // WiX template with no hook for a custom .wxs, so the WinFsp check is
    // spliced into the generated project.wxs by the `msiProjectCreated` hook
    // build-resources/msiProject.cjs.
    let p = workspace_root()
        .join("electron-app")
        .join("build-resources")
        .join("msiProject.cjs");
    assert!(
        p.is_file(),
        "MSI WinFsp hook missing at electron-app/build-resources/msiProject.cjs \
         — the MSI installer has no WinFsp prerequisite check"
    );
    let content = read(&p);

    // Per specs/Sandboxing/Local-Sandboxing-on-Windows.md §3,
    // WinFsp is a hard prerequisite — the MSI must detect it.
    assert!(
        content.contains("WinFsp"),
        "msiProject.cjs does not reference WinFsp anywhere — the WinFsp \
         dependency check required by the Windows sandbox prerequisites \
         is missing from the MSI installer"
    );
    // The detection must read the same registry key WinFsp installers create
    // (HKLM\SOFTWARE\WinFsp\InstallDir), in both registry views. The hook
    // string embeds the key with an escaped backslash (`SOFTWARE\\WinFsp`).
    assert!(
        content.contains("SOFTWARE\\\\WinFsp"),
        "msiProject.cjs does not search the SOFTWARE\\WinFsp registry key \
         that WinFsp installers create"
    );
    // It must emit a WiX <RegistrySearch> — that is the mechanism by which
    // the MSI probes the registry at install time.
    assert!(
        content.contains("RegistrySearch"),
        "msiProject.cjs does not emit a WiX <RegistrySearch> — the MSI has \
         no install-time WinFsp registry probe"
    );
    assert!(
        content.contains("https://winfsp.dev"),
        "msiProject.cjs does not surface the official WinFsp download URL \
         (https://winfsp.dev) to users"
    );
    // The check must be non-fatal (warn, don't hard-block), so the app still
    // installs and can guide the user. A WiX launch <Condition> would abort the
    // install; the hook instead uses a custom action with Return="ignore".
    assert!(
        content.contains("Return=\"ignore\""),
        "msiProject.cjs WinFsp warning must be non-fatal (Return=\"ignore\") \
         so it warns without hard-blocking the install"
    );
}

#[test]
fn msi_hook_puts_the_cli_on_the_path_of_its_install_scope() {
    // IS-M11, WQ8 (Approved by Zahary Karadjov, 2026-11-21): the MSI, not the
    // install script, adds `<install dir>\resources\cli` (where `ah.exe` is
    // installed, see `electron_builder_yml_declares_all_required_windows_binaries`)
    // to Path, and uninstall removes it. A per-user install writes the
    // user's Path (HKCU); a per-machine one (ALLUSERS=1, "everyone") the
    // machine's (MSI1 (b), Zahary Karadjov, 2026-11-25: "Fix the per-machine
    // Path component"). The hook's behaviour on a generated project.wxs,
    // including which component each install scope selects, is
    // tests/msi_user_path_hook_test.py's; this locks the contract into the
    // source the MSI build reads.
    let content = read(
        &workspace_root()
            .join("electron-app")
            .join("build-resources")
            .join("msiProject.cjs"),
    );
    for needle in [
        "<Environment",
        "Name=\"PATH\"",
        "Value=\"[APPLICATIONFOLDER]resources\\\\cli\"",
        "Part=\"last\"",
        "System=\"no\"",
        "System=\"yes\"",
        "Permanent=\"no\"",
        "Root=\"HKCU\"",
        "Root=\"HKLM\"",
        "<Condition>",
        "ALLUSERS",
        "<ComponentRef Id=",
        "Id=\"ProductFeature\"",
    ] {
        assert!(
            content.contains(needle),
            "msiProject.cjs lacks `{needle}`: the MSI must append its CLI directory to the \
             Path of its install scope (the user's per user, the machine's per machine), \
             removed on uninstall, through components ProductFeature installs"
        );
    }
}

#[test]
fn electron_builder_yml_wires_msi_winfsp_hook() {
    // The MSI WinFsp check only runs if electron-builder is told to invoke
    // the hook. `msiProjectCreated` is a top-level electron-builder config
    // key (it receives the generated project.wxs); verify the yml wires it
    // to build-resources/msiProject.cjs.
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    assert!(
        content.contains("msiProjectCreated:"),
        "electron-builder.yml does not set `msiProjectCreated` — the MSI \
         WinFsp check hook (build-resources/msiProject.cjs) will never run"
    );
    assert!(
        content.contains("build-resources/msiProject.cjs"),
        "electron-builder.yml `msiProjectCreated` does not point at \
         build-resources/msiProject.cjs — the MSI WinFsp check is not wired in"
    );
}

#[test]
fn electron_builder_yml_configures_auto_update_publish() {
    let yml = workspace_root().join("electron-app").join("electron-builder.yml");
    let content = read(&yml);

    // W3 deliverable: electron-builder writes the top-level `publish:` block
    // into every platform's app-update.yml. Windows does not update through
    // it: electron-updater cannot update an MSI, and the MSI's updater is a
    // separate design (specs/Packaging.md, Distribution Formats).
    assert!(
        content.contains("\npublish:\n"),
        "electron-builder.yml is missing a `publish:` block, so auto-update \
         is not configured for any platform (Windows W3 deliverable)"
    );
    // Provider must be set — the placeholder check ensures we don't strip it.
    let publish_start = content.find("\npublish:\n").expect("publish: block missing");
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
fn windows_ships_only_the_msi() {
    // MSI1 (b), Zahary Karadjov, 2026-11-25 (specs/Packaging.md § Windows
    // Packaging, Distribution Formats): the dual-purpose MSI is the only
    // Windows installer. An NSIS target, its `nsis:` options, its include
    // script or a recipe building it would bring back a second installer
    // with different behaviour (the audit recorded in
    // issues/2026-11-25-the-nsis-installer-force-kills-...).
    let root = workspace_root();
    let content = read(&root.join("electron-app").join("electron-builder.yml"));
    let win = win_block(&content);
    assert!(
        win.contains("    - target: msi\n"),
        "win.target must name the msi target:\n{win}"
    );
    let targets: Vec<&str> =
        win.lines().filter_map(|l| l.trim().strip_prefix("- target: ")).collect();
    assert_eq!(
        targets,
        ["msi"],
        "win.target must name the MSI and nothing else"
    );
    assert!(
        !content.contains("\nnsis:\n"),
        "electron-builder.yml must not configure an NSIS installer (`nsis:`)"
    );
    assert!(
        !root.join("electron-app/build-resources/installer.nsh").exists(),
        "electron-app/build-resources/installer.nsh exists, but no NSIS installer is built"
    );
    let justfile = read(&root.join("Justfile"));
    for line in justfile.lines() {
        assert!(
            !(line.starts_with("build-electron-windows-nsis") || line.contains("--win nsis")),
            "the Justfile still builds an NSIS installer: {line}"
        );
    }
}

#[test]
fn msi_is_assisted_and_dual_purpose() {
    // The MSI is per user by default and per machine through its scope
    // dialog or `ALLUSERS=1` (Distribution Formats). electron-builder's
    // template gives that only to an assisted (`oneClick: false`) MSI that
    // is not `perMachine` (app-builder-lib 26.18.1
    // templates/msi/template.xml: ALLUSERS=2 + MSIINSTALLPERUSER=1, the
    // InstallScopeDlg branch).
    let content = read(&workspace_root().join("electron-app").join("electron-builder.yml"));
    let start = content.find("\nmsi:\n").expect("msi: block missing");
    let after = &content[start + 1..];
    let end = after.find("\nlinux:\n").unwrap_or(after.len());
    let block = &after[..end];
    assert!(
        block.contains("oneClick: false"),
        "msi: block must have `oneClick: false` (the assisted installer with the scope and directory dialogs)"
    );
    assert!(
        !block.contains("perMachine: true"),
        "msi: block must not be perMachine: the MSI is dual-purpose, per user by default"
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
        return;
    }

    // Find any */win-unpacked/resources/cli directory
    let mut cli_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&release_dir) {
        for e in entries.flatten() {
            let cli = e.path().join("win-unpacked").join("resources").join("cli");
            if cli.is_dir() {
                cli_dirs.push(cli);
            }
        }
    }

    if cli_dirs.is_empty() {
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
            let meta = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("could not stat {}: {}", path.display(), e));
            assert!(
                meta.len() > 0,
                "win-unpacked binary {} is zero bytes",
                path.display()
            );
        }
    }
}

/// When a real `win-unpacked` build directory is present, assert the bundled
/// voice runtime assets are physically present too. Parity with
/// `actual_unpacked_build_has_required_binaries_when_present`: only fires
/// after `just build-electron-windows-x64`.
#[test]
fn actual_unpacked_build_has_required_voice_resources_when_present() {
    let release_dir = workspace_root().join("electron-app").join("release");
    if !release_dir.exists() {
        return;
    }

    // Find any */win-unpacked/resources directory.
    let mut resource_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&release_dir) {
        for e in entries.flatten() {
            let resources = e.path().join("win-unpacked").join("resources");
            if resources.is_dir() {
                resource_dirs.push(resources);
            }
        }
    }

    if resource_dirs.is_empty() {
        return;
    }

    for resources in &resource_dirs {
        for resource in REQUIRED_WIN_VOICE_RESOURCES {
            let path = resources.join(resource);
            assert!(
                path.exists(),
                "win-unpacked build is missing required voice resource {}: \
                 expected to find {} on disk after \
                 `just build-electron-windows-x64`. The voice runtime was not \
                 bundled — `ah voice` will fail on a fresh install.",
                resource,
                path.display()
            );
            // A bundled model file must be non-empty; a Piper directory must
            // contain at least one entry.
            let meta = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("could not stat {}: {}", path.display(), e));
            if meta.is_file() {
                assert!(
                    meta.len() > 0,
                    "win-unpacked voice resource {} is zero bytes",
                    path.display()
                );
            } else {
                let count = std::fs::read_dir(&path)
                    .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e))
                    .count();
                assert!(
                    count > 0,
                    "win-unpacked voice resource directory {} is empty",
                    path.display()
                );
            }
        }
    }
}
