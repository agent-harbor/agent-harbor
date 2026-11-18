// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, LiveReference, LiveReferenceKind,
    VersionId,
};
#[cfg(unix)]
use ah_process_output::ReliableOutput;
use serde_yaml::{Mapping, Value};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Eq, PartialEq)]
struct PackageEntry {
    src: String,
    dst: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ResourceEntry {
    from: String,
    to: String,
}

#[test]
#[cfg(unix)]
fn e2e_native_linux_nfpm_package_contract_stages_versioned_payloads() {
    let mut log = TestLog::new("e2e_native_linux_nfpm_package_contract_stages_versioned_payloads");

    let agent_harbor = nfpm_entries("packaging/nfpm/agent-harbor.yaml", &log);
    assert_launcher_entry(&agent_harbor, "/usr/bin/ah", &log);
    assert_launcher_entry(&agent_harbor, "/usr/bin/ah-fs-snapshots-daemon", &log);
    assert_launcher_entry(&agent_harbor, "/usr/bin/llm-api-proxy", &log);
    assert_launcher_entry(&agent_harbor, "/usr/bin/agentharborfs-fuse", &log);
    assert_launcher_entry(&agent_harbor, "/usr/bin/agentharborfs-daemon", &log);
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/ah",
        &log,
    );
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/agentharborfs-fuse",
        &log,
    );
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/agentharborfs-daemon",
        &log,
    );
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/lib/libagentharborfs_interpose_shim.so",
        &log,
    );
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/share/agent-harbor/ah-lib/",
        &log,
    );
    assert_entry_dst(
        &agent_harbor,
        "/usr/lib/agent-harbor/pkg/${VERSION}/opt/agent-harbor/electron/",
        &log,
    );
    assert_no_direct_usr_bin_payloads(&agent_harbor, &log);

    let cli = nfpm_entries("packaging/nfpm/agent-harbor-cli.yaml", &log);
    for dst in [
        "/usr/bin/ah",
        "/usr/bin/ah-fs-snapshots-daemon",
        "/usr/bin/llm-api-proxy",
    ] {
        assert_launcher_entry(&cli, dst, &log);
    }
    for dst in [
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/ah",
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/ah-fs-snapshots-daemon",
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/llm-api-proxy",
    ] {
        assert_entry_dst(&cli, dst, &log);
    }
    assert_no_direct_usr_bin_payloads(&cli, &log);

    let fs_pkg = nfpm_entries("packaging/nfpm/agent-harbor-fs.yaml", &log);
    assert_launcher_entry(&fs_pkg, "/usr/bin/agentharborfs-fuse", &log);
    assert_launcher_entry(&fs_pkg, "/usr/bin/agentharborfs-daemon", &log);
    assert_entry_dst(
        &fs_pkg,
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/agentharborfs-fuse",
        &log,
    );
    assert_entry_dst(
        &fs_pkg,
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/agentharborfs-daemon",
        &log,
    );
    assert_entry_dst(
        &fs_pkg,
        "/usr/lib/agent-harbor/pkg/${VERSION}/lib/libagentharborfs_interpose_shim.so",
        &log,
    );
    assert_no_direct_usr_bin_payloads(&fs_pkg, &log);

    let ai_tools = nfpm_entries("packaging/nfpm/agent-harbor-ai-tools.yaml", &log);
    for dst in [
        "/usr/bin/codex",
        "/usr/bin/codex-acp",
        "/usr/bin/claude-code-acp",
    ] {
        assert_launcher_entry(&ai_tools, dst, &log);
    }
    for dst in [
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/codex",
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/codex-acp",
        "/usr/lib/agent-harbor/pkg/${VERSION}/bin/claude-code-acp",
        "/usr/lib/agent-harbor/pkg/${VERSION}/lib/agent-harbor/claude-code-acp",
    ] {
        assert_entry_dst(&ai_tools, dst, &log);
    }
    assert_no_direct_usr_bin_payloads(&ai_tools, &log);

    assert_nfpm_launcher_falls_back_to_versioned_package_source(&mut log);
    assert_nfpm_hooks_do_not_stop_or_restart_on_upgrade(&mut log);
    assert_native_activation_blocks_live_version_cleanup(&mut log);
}

/// APR-AREQ6 (`specs/Interactive-Login-Requests.md`): an installed Linux build
/// confirms the person through the polkit action
/// `org.agentharbor.approval.confirm-person`, so both packages that ship `ah`
/// install its policy where polkit reads actions, and every script that
/// expands the nFPM configs expands the directory it comes from (nFPM itself
/// does not expand `contents[].src`).
#[test]
fn e2e_native_linux_nfpm_packages_install_the_approval_polkit_action() {
    let log = TestLog::new("e2e_native_linux_nfpm_packages_install_the_approval_polkit_action");
    const SRC: &str = "${POLKIT_DIR}/org.agentharbor.approval.policy";
    const DST: &str = "/usr/share/polkit-1/actions/org.agentharbor.approval.policy";
    for path in [
        "packaging/nfpm/agent-harbor.yaml",
        "packaging/nfpm/agent-harbor-cli.yaml",
    ] {
        let entries = nfpm_entries(path, &log);
        assert!(
            entries.iter().any(|entry| entry.src == SRC && entry.dst == DST),
            "{path} must install {SRC} at {DST}; entries={entries:#?}; {}",
            log.failure_hint()
        );
    }
    let policy = read_repo(
        "packaging/linux/polkit/org.agentharbor.approval.policy",
        &log,
    );
    assert!(
        policy.contains(r#"<action id="org.agentharbor.approval.confirm-person">"#),
        "the packaged policy declares the action the daemon asks for; {}",
        log.failure_hint()
    );

    let mut expanders = vec![PathBuf::from("scripts/build-lightweight-packages.sh")];
    let upgrade_tests = repo_root().join("tests/native-linux-package-upgrade");
    for entry in fs::read_dir(&upgrade_tests).expect("the package upgrade tests") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|ext| ext == "sh") {
            expanders.push(path.strip_prefix(repo_root()).expect("in the repo").to_path_buf());
        }
    }
    for script in expanders {
        let text = read_repo(&script.to_string_lossy(), &log);
        if text.contains("s|\\${SYSTEMD_DIR}|") {
            assert!(
                text.contains("s|\\${POLKIT_DIR}|"),
                "{} expands the nFPM configs but not ${{POLKIT_DIR}}; {}",
                script.display(),
                log.failure_hint()
            );
        }
    }
}

/// `specs/Packaging.md` § Package Components (operator decision 2026-11-17):
/// both native Linux packages that ship `ah` put the bundled `oq` on `PATH`
/// through the same stable launcher as `ah`, at `/usr/bin/oq`, beside the
/// versioned `pkg/<version>/bin/oq` payload that `ah` names in `AH_OQ_BIN`.
///
/// The launcher is the real `packaging/nfpm/launchers/agent-harbor-launcher`,
/// run under the name `oq` against a real temporary package-source tree: it
/// must exec the `oq` payload, not the `ah` one beside it, and with no `oq`
/// payload it must fail naming `oq` rather than run anything else (the
/// negative control). The manifest check is also run on each package with its
/// `/usr/bin/oq` entry removed, and must reject it.
#[test]
#[cfg(unix)]
fn e2e_native_linux_nfpm_packages_put_oq_on_path() {
    use std::os::unix::fs::PermissionsExt;

    let mut log = TestLog::new("e2e_native_linux_nfpm_packages_put_oq_on_path");
    const OQ_LAUNCHER: &str = "/usr/bin/oq";
    const OQ_PAYLOAD: &str = "/usr/lib/agent-harbor/pkg/${VERSION}/bin/oq";
    for path in [
        "packaging/nfpm/agent-harbor.yaml",
        "packaging/nfpm/agent-harbor-cli.yaml",
    ] {
        let entries = nfpm_entries(path, &log);
        assert_launcher_entry(&entries, OQ_LAUNCHER, &log);
        assert!(
            entries
                .iter()
                .any(|entry| entry.src == "${BINDIR}/oq" && entry.dst == OQ_PAYLOAD),
            "{path} must install ${{BINDIR}}/oq at {OQ_PAYLOAD}; entries={entries:#?}; {}",
            log.failure_hint()
        );
        assert_eq!(
            entries.iter().filter(|entry| entry.dst == OQ_LAUNCHER).count(),
            1,
            "{path} must declare {OQ_LAUNCHER} exactly once; {}",
            log.failure_hint()
        );

        // Negative control: the same manifest without its oq launcher fails
        // the check above, so the check is not vacuous.
        let without: Vec<PackageEntry> =
            entries.into_iter().filter(|entry| entry.dst != OQ_LAUNCHER).collect();
        assert!(
            !has_launcher_entry(&without, OQ_LAUNCHER),
            "{path} without {OQ_LAUNCHER} must fail the launcher check; {}",
            log.failure_hint()
        );
    }

    let temp = TempDir::new().expect("tempdir");
    let launcher = temp.path().join("oq");
    fs::copy(
        repo_root().join("packaging/nfpm/launchers/agent-harbor-launcher"),
        &launcher,
    )
    .expect("copy nFPM launcher");
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).expect("chmod nFPM launcher");
    let bin = temp.path().join("pkg/2026.11.17/bin");
    fs::create_dir_all(&bin).expect("create payload bin");
    let write_payload = |name: &str, text: &str| {
        let payload = bin.join(name);
        fs::write(
            &payload,
            format!("#!/bin/sh\nprintf '{text} %s\\n' \"$*\"\n"),
        )
        .expect("write payload");
        fs::set_permissions(&payload, fs::Permissions::from_mode(0o755)).expect("chmod payload");
    };
    write_payload("ah", "nfpm-versioned-ah");
    let run_launcher = |log: &mut TestLog, label: &str| {
        let output = Command::new(&launcher)
            .arg("--version")
            .env("AH_ACTIVATION_STORE", temp.path().join("empty-store"))
            .env("AH_PACKAGE_SOURCE_ROOT", temp.path().join("pkg"))
            .reliable_output()
            .expect("run nFPM launcher as oq");
        writeln!(
            log.file,
            "{label} status={} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .expect("write launcher log");
        output
    };

    // Negative control first: only `ah` is staged, so the launcher named `oq`
    // has nothing to run and must say so instead of running `ah`.
    let missing = run_launcher(&mut log, "oq_launcher_without_payload");
    assert_eq!(missing.status.code(), Some(127), "{}", log.failure_hint());
    assert!(missing.stdout.is_empty(), "{}", log.failure_hint());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("no activated or package payload for oq"),
        "{}",
        log.failure_hint()
    );

    write_payload("oq", "nfpm-versioned-oq");
    let found = run_launcher(&mut log, "oq_launcher_with_payload");
    assert!(found.status.success(), "{}", log.failure_hint());
    assert_eq!(
        String::from_utf8(found.stdout).expect("launcher stdout utf8"),
        "nfpm-versioned-oq --version\n",
        "{}",
        log.failure_hint()
    );
}

#[test]
fn e2e_native_linux_nfpm_desktop_runtime_declares_dbus_send() {
    let log = TestLog::new("e2e_native_linux_nfpm_desktop_runtime_declares_dbus_send");
    let path = "packaging/nfpm/agent-harbor.yaml";

    assert!(
        nfpm_dependencies(path, None, &log)
            .iter()
            .any(|dependency| dependency == "dbus"),
        "Debian/Alpine package metadata must install the dbus package that provides dbus-send; {}",
        log.failure_hint()
    );
    assert!(
        nfpm_dependencies(path, Some("rpm"), &log)
            .iter()
            .any(|dependency| dependency == "dbus-tools"),
        "RPM package metadata must install dbus-tools, which provides dbus-send; {}",
        log.failure_hint()
    );
    assert!(
        nfpm_dependencies(path, Some("archlinux"), &log)
            .iter()
            .any(|dependency| dependency == "dbus"),
        "Arch package metadata must install dbus, which provides dbus-send; {}",
        log.failure_hint()
    );
}

#[test]
fn e2e_macos_app_upgrade_activates_side_by_side_payload() {
    let mut log = TestLog::new("e2e_macos_app_upgrade_activates_side_by_side_payload");
    let temp = TempDir::new().expect("tempdir");
    let applications = temp.path().join("Applications");
    fs::create_dir_all(&applications).expect("create Applications");
    let app_bundle = applications.join("Agent Harbor.app");
    stage_macos_app_source(&app_bundle, "macos-source-v1");

    let user_store = ActivationStore::open(
        temp.path().join("Users/test/Library/Application Support/Agent Harbor"),
    )
    .expect("open user store");
    let privileged_store = ActivationStore::open(
        temp.path().join("Library/Application Support/Agent Harbor/privileged"),
    )
    .expect("open privileged store");
    let v1 = VersionId::new("m5-macos-app-n").expect("v1");
    let v2 = VersionId::new("m5-macos-app-n-plus-1").expect("v2");
    let user_v1 = stage_payload_files(
        &user_store,
        &v1,
        &[
            ("bin/ah", "macos-user-ah-v1\n"),
            ("bin/llm-api-proxy", "macos-proxy-v1\n"),
            ("share/agent-harbor/ah-lib/version", "macos-ah-lib-v1\n"),
            ("sandbox-tools/bin/bash", "macos-sandbox-tools-v1\n"),
        ],
        &mut log,
    );
    let privileged_v1 = stage_payload_files(
        &privileged_store,
        &v1,
        &[("bin/ah-fs-snapshots-daemon", "macos-privileged-daemon-v1\n")],
        &mut log,
    );
    stage_payload_files(
        &user_store,
        &v2,
        &[
            ("bin/ah", "macos-user-ah-v2\n"),
            ("bin/llm-api-proxy", "macos-proxy-v2\n"),
            ("share/agent-harbor/ah-lib/version", "macos-ah-lib-v2\n"),
            ("sandbox-tools/bin/bash", "macos-sandbox-tools-v2\n"),
        ],
        &mut log,
    );
    stage_payload_files(
        &privileged_store,
        &v2,
        &[("bin/ah-fs-snapshots-daemon", "macos-privileged-daemon-v2\n")],
        &mut log,
    );

    user_store.activate_version(&v1).expect("activate macOS user v1");
    privileged_store.activate_version(&v1).expect("activate macOS privileged v1");
    user_store
        .write_live_reference(&LiveReference::activation_runner(
            "macos-live-runner",
            std::process::id(),
            v1.clone(),
            user_v1.join("share/agent-harbor/ah-lib"),
        ))
        .expect("write macOS runner reference");
    privileged_store
        .write_live_reference(&LiveReference::activation_mount(
            "macos-privileged-helper",
            std::process::id(),
            v1.clone(),
            privileged_v1.join("bin/ah-fs-snapshots-daemon"),
        ))
        .expect("write macOS privileged reference");

    let previous_bundle = applications.join("Agent Harbor.app.previous.m5");
    let new_bundle = applications.join("Agent Harbor.app.new");
    stage_macos_app_source(&new_bundle, "macos-source-v2");
    fs::rename(&app_bundle, &previous_bundle).expect("move old app aside");
    fs::rename(&new_bundle, &app_bundle).expect("install new app bundle");

    user_store.activate_version(&v2).expect("activate macOS user v2");
    privileged_store.activate_version(&v2).expect("activate macOS privileged v2");
    assert_current_version(&user_store, &v2, &log);
    assert_current_version(&privileged_store, &v2, &log);
    assert_file_eq(user_v1.join("bin/ah"), "macos-user-ah-v1\n", &log);
    assert_file_eq(
        privileged_v1.join("bin/ah-fs-snapshots-daemon"),
        "macos-privileged-daemon-v1\n",
        &log,
    );
    assert_file_eq(
        app_bundle.join("Contents/Resources/cli/ah"),
        "macos-source-v2-ah\n",
        &log,
    );

    assert_live_blockers_exactly(
        user_store.cleanup_version(&v1),
        &[("macos-live-runner", LiveReferenceKind::Runner)],
        &log,
    );
    assert_live_blockers_exactly(
        privileged_store.cleanup_version(&v1),
        &[("macos-privileged-helper", LiveReferenceKind::Mount)],
        &log,
    );

    let cask = read_repo("packaging/homebrew/agent-harbor.rb.cask", &log);
    assert!(
        cask.contains("ah-launcher") && !cask.contains("Contents/Resources/cli/ah-#{"),
        "Homebrew cask must expose the stable launcher, not an arch-specific app-bundle runtime ah; {}",
        log.failure_hint()
    );
    let install_native = read_repo("install/install-native.sh", &log);
    assert!(
        install_native.contains("ah-launcher")
            && install_native.contains(".previous.")
            && !install_native.contains("rm -rf \"$dest\""),
        "install-native.sh must move old app bundles aside and symlink the stable launcher; {}",
        log.failure_hint()
    );
}

#[test]
fn e2e_windows_installer_upgrade_preserves_locked_cli_and_voice_assets() {
    let mut log =
        TestLog::new("e2e_windows_installer_upgrade_preserves_locked_cli_and_voice_assets");
    let temp = TempDir::new().expect("tempdir");
    let install_dir = temp.path().join("Program Files/Agent Harbor");
    stage_windows_installer_source(&install_dir, "windows-source-v1");

    let store = ActivationStore::open(temp.path().join("ProgramData/Agent Harbor")).expect("store");
    let v1 = VersionId::new("m5-windows-installer-n").expect("v1");
    let v2 = VersionId::new("m5-windows-installer-n-plus-1").expect("v2");
    let v1_root = stage_windows_activation_payload(&store, &v1, "windows-v1", &mut log);
    let v2_root = stage_windows_activation_payload(&store, &v2, "windows-v2", &mut log);
    store.activate_version(&v1).expect("activate windows v1");

    let locked_paths = [
        v1_root.join("resources/cli/ah.exe"),
        v1_root.join("resources/cli/ah_sandbox_interpose_shim.dll"),
        v1_root.join("resources/cli/agentharborfs-winfsp-host.exe"),
        v1_root.join("resources/voice-models/whisper/ggml-base.bin"),
        v1_root.join("resources/voice-models/piper/voices/en_US-lessac-medium.onnx"),
    ];
    let _locked_handles: Vec<File> = locked_paths
        .iter()
        .map(|path| {
            writeln!(log.file, "locked_windows_payload={}", path.display()).expect("write log");
            File::open(path).unwrap_or_else(|error| {
                panic!(
                    "open simulated locked payload {}: {error}; {}",
                    path.display(),
                    log.failure_hint()
                )
            })
        })
        .collect();

    for (reference_id, kind, path) in [
        (
            "windows-locked-cli",
            LiveReferenceKind::Runner,
            v1_root.join("resources/cli/ah.exe"),
        ),
        (
            "windows-mapped-interpose-dll",
            LiveReferenceKind::MappedShim,
            v1_root.join("resources/cli/ah_sandbox_interpose_shim.dll"),
        ),
        (
            "windows-winfsp-host",
            LiveReferenceKind::Mount,
            v1_root.join("resources/cli/agentharborfs-winfsp-host.exe"),
        ),
        (
            "windows-whisper-model",
            LiveReferenceKind::VoiceSession,
            v1_root.join("resources/voice-models/whisper/ggml-base.bin"),
        ),
        (
            "windows-piper-voice",
            LiveReferenceKind::VoiceSession,
            v1_root.join("resources/voice-models/piper/voices/en_US-lessac-medium.onnx"),
        ),
    ] {
        store
            .write_live_reference(&LiveReference::activation_version(
                reference_id,
                kind,
                Some(std::process::id()),
                v1.clone(),
                path,
            ))
            .expect("write Windows live reference");
    }

    let new_install_dir = temp.path().join("Program Files/Agent Harbor.new");
    stage_windows_installer_source(&new_install_dir, "windows-source-v2");
    fs::rename(
        &install_dir,
        temp.path().join("Program Files/Agent Harbor.previous"),
    )
    .expect("move old installer source aside");
    fs::rename(&new_install_dir, &install_dir).expect("install new Windows source");
    store.activate_version(&v2).expect("activate windows v2");
    assert_current_version(&store, &v2, &log);

    assert_file_eq(
        v1_root.join("resources/cli/ah.exe"),
        "windows-v1-ah.exe\n",
        &log,
    );
    assert_file_eq(
        v1_root.join("resources/cli/ah_sandbox_interpose_shim.dll"),
        "windows-v1-shim.dll\n",
        &log,
    );
    assert_file_eq(
        v1_root.join("resources/voice-models/whisper/ggml-base.bin"),
        "windows-v1-whisper\n",
        &log,
    );
    assert_file_eq(
        v2_root.join("resources/cli/ah.exe"),
        "windows-v2-ah.exe\n",
        &log,
    );
    assert_live_blockers_exactly(
        store.cleanup_version(&v1),
        &[
            ("windows-locked-cli", LiveReferenceKind::Runner),
            (
                "windows-mapped-interpose-dll",
                LiveReferenceKind::MappedShim,
            ),
            ("windows-piper-voice", LiveReferenceKind::VoiceSession),
            ("windows-whisper-model", LiveReferenceKind::VoiceSession),
            ("windows-winfsp-host", LiveReferenceKind::Mount),
        ],
        &log,
    );

    let installer_nsh = read_repo("electron-app/build-resources/installer.nsh", &log);
    assert!(
        installer_nsh.contains("WinFsp")
            && installer_nsh.contains("SOFTWARE\\WinFsp")
            && installer_nsh.contains("https://winfsp.dev"),
        "NSIS installer must keep the WinFsp prerequisite check; {}",
        log.failure_hint()
    );
    let msi_hook = read_repo("electron-app/build-resources/msiWinFsp.cjs", &log);
    assert!(
        msi_hook.contains("WinFsp")
            && msi_hook.contains("RegistrySearch")
            && msi_hook.contains("SOFTWARE\\\\WinFsp")
            && msi_hook.contains("Return=\"ignore\""),
        "MSI hook must keep the non-fatal WinFsp prerequisite check; {}",
        log.failure_hint()
    );
    let yml = read_repo("electron-app/electron-builder.yml", &log);
    assert!(
        yml.contains("msiProjectCreated: ./build-resources/msiWinFsp.cjs")
            && yml.contains("include: build-resources/installer.nsh"),
        "electron-builder.yml must wire both Windows WinFsp checks; {}",
        log.failure_hint()
    );
}

#[test]
fn e2e_electron_payload_contract_covers_cli_ahlib_voice_and_helpers() {
    let mut log = TestLog::new("e2e_electron_payload_contract_covers_cli_ahlib_voice_and_helpers");
    let yml = parse_yaml("electron-app/electron-builder.yml", &log);

    let mac_resources = platform_entries(&yml, "mac", "extraResources", &log);
    for required in [
        "cli/ah-launcher",
        "ah-lib",
        "cli/ah",
        "cli/ah-fs-snapshots-daemon",
        "cli/llm-api-proxy",
        "sandbox-tools/bin",
        "sandbox-tools/lib",
    ] {
        assert_resource_to(&mac_resources, required, "mac.extraResources", &log);
    }
    let mac_extra_files = platform_entries(&yml, "mac", "extraFiles", &log);
    for required in [
        "Extensions/AgentHarborFSKitExtension.appex",
        "Resources/daemons/com.agentharbor.daemon.plist",
    ] {
        assert_resource_to(&mac_extra_files, required, "mac.extraFiles", &log);
    }

    let win_resources = platform_entries(&yml, "win", "extraResources", &log);
    for required in [
        "ah-lib",
        "cli/ah.exe",
        "cli/llm-api-proxy.exe",
        "cli/agentharborfs-winfsp-host.exe",
        "cli/ah_sandbox_interpose_shim.dll",
        "voice-models/whisper/ggml-base.bin",
        "voice-models/piper/runtime/windows-x86_64",
        "voice-models/piper/voices",
    ] {
        assert_resource_to(&win_resources, required, "win.extraResources", &log);
    }

    let linux_resources = platform_entries(&yml, "linux", "extraResources", &log);
    for required in [
        "ah-lib",
        "cli/ah",
        "cli/ah-fs-snapshots-daemon",
        "cli/llm-api-proxy",
        "cli/agentharborfs-fuse",
        "sandbox-tools/bin",
        "sandbox-tools/lib",
    ] {
        assert_resource_to(&linux_resources, required, "linux.extraResources", &log);
    }

    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("electron-activation")).expect("store");
    let v1 = VersionId::new("m5-electron-payload-n").expect("v1");
    let v2 = VersionId::new("m5-electron-payload-n-plus-1").expect("v2");
    let v1_root = stage_payload_files(
        &store,
        &v1,
        &[
            ("mac/Resources/ah-lib/version", "electron-mac-ahlib-v1\n"),
            ("mac/Resources/cli/ah", "electron-mac-ah-v1\n"),
            (
                "mac/Resources/sandbox-tools/bin/bash",
                "electron-mac-tools-v1\n",
            ),
            (
                "linux/resources/cli/agentharborfs-fuse",
                "electron-linux-fuse-v1\n",
            ),
            (
                "win/resources/cli/agentharborfs-winfsp-host.exe",
                "electron-win-winfsp-v1\n",
            ),
            (
                "win/resources/cli/ah_sandbox_interpose_shim.dll",
                "electron-win-shim-v1\n",
            ),
            (
                "win/resources/voice-models/whisper/ggml-base.bin",
                "electron-win-whisper-v1\n",
            ),
        ],
        &mut log,
    );
    stage_payload_files(
        &store,
        &v2,
        &[
            ("mac/Resources/ah-lib/version", "electron-mac-ahlib-v2\n"),
            ("mac/Resources/cli/ah", "electron-mac-ah-v2\n"),
            (
                "mac/Resources/sandbox-tools/bin/bash",
                "electron-mac-tools-v2\n",
            ),
            (
                "linux/resources/cli/agentharborfs-fuse",
                "electron-linux-fuse-v2\n",
            ),
            (
                "win/resources/cli/agentharborfs-winfsp-host.exe",
                "electron-win-winfsp-v2\n",
            ),
            (
                "win/resources/cli/ah_sandbox_interpose_shim.dll",
                "electron-win-shim-v2\n",
            ),
            (
                "win/resources/voice-models/whisper/ggml-base.bin",
                "electron-win-whisper-v2\n",
            ),
        ],
        &mut log,
    );
    store.activate_version(&v2).expect("activate electron v2");
    for (reference_id, kind, path) in [
        (
            "electron-macos-ah-lib",
            LiveReferenceKind::Runner,
            v1_root.join("mac/Resources/ah-lib"),
        ),
        (
            "electron-linux-agentharborfs",
            LiveReferenceKind::Mount,
            v1_root.join("linux/resources/cli/agentharborfs-fuse"),
        ),
        (
            "electron-windows-winfsp",
            LiveReferenceKind::Mount,
            v1_root.join("win/resources/cli/agentharborfs-winfsp-host.exe"),
        ),
        (
            "electron-windows-shim",
            LiveReferenceKind::MappedShim,
            v1_root.join("win/resources/cli/ah_sandbox_interpose_shim.dll"),
        ),
        (
            "electron-windows-voice",
            LiveReferenceKind::VoiceSession,
            v1_root.join("win/resources/voice-models/whisper/ggml-base.bin"),
        ),
    ] {
        store
            .write_live_reference(&LiveReference::activation_version(
                reference_id,
                kind,
                Some(std::process::id()),
                v1.clone(),
                path,
            ))
            .expect("write electron live reference");
    }
    assert_live_blockers_exactly(
        store.cleanup_version(&v1),
        &[
            ("electron-linux-agentharborfs", LiveReferenceKind::Mount),
            ("electron-macos-ah-lib", LiveReferenceKind::Runner),
            ("electron-windows-shim", LiveReferenceKind::MappedShim),
            ("electron-windows-voice", LiveReferenceKind::VoiceSession),
            ("electron-windows-winfsp", LiveReferenceKind::Mount),
        ],
        &log,
    );
}

#[test]
fn e2e_docker_upgrade_strategy_requires_rolling_replacement() {
    let log = TestLog::new("e2e_docker_upgrade_strategy_requires_rolling_replacement");
    let packaging = read_repo("specs/Packaging.md", &log);
    assert!(
        packaging.contains("Not an in-place hot upgrade")
            && packaging.contains("Use rolling replacement")
            && packaging.contains("host-side runners"),
        "Packaging.md must document the Docker rolling-replacement boundary; {}",
        log.failure_hint()
    );
    let docker_readme = read_repo("packaging/docker/README.md", &log);
    assert!(
        docker_readme.contains("Rolling replacement")
            && docker_readme.contains("Host-side runners")
            && docker_readme.contains(
                "does not claim an\nin-place daemon hot upgrade inside a running container"
            ),
        "Docker README must reject in-place hot upgrade and name supported strategies; {}",
        log.failure_hint()
    );
    let compose = read_repo("packaging/docker/docker-compose.yml", &log);
    assert!(
        compose.contains("Do not run in-place hot")
            && compose.contains("rolling\n#   replacement")
            && compose.contains("runners on the host"),
        "docker-compose.yml must carry the same upgrade boundary; {}",
        log.failure_hint()
    );

    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("container-state")).expect("store");
    let image_root = temp.path().join("images/agent-harbor-sha256-old");
    fs::create_dir_all(image_root.join("bin")).expect("create docker image root");
    fs::write(image_root.join("bin/ah"), "docker-image-v1\n").expect("write docker ah");
    store
        .write_live_reference(&LiveReference::immutable_package_root(
            "docker-container-runner",
            LiveReferenceKind::Runner,
            Some(std::process::id()),
            "docker-image",
            image_root.clone(),
        ))
        .expect("write docker live reference");
    assert_live_blockers_exactly(
        store.cleanup_external_root(&image_root),
        &[("docker-container-runner", LiveReferenceKind::Runner)],
        &log,
    );
    store
        .remove_live_reference("docker-container-runner")
        .expect("remove docker live reference");
    assert_eq!(
        store.cleanup_external_root(&image_root).expect("docker external cleanup guard"),
        CleanupOutcome::ExternalRootNotManaged { root: image_root },
        "{}",
        log.failure_hint()
    );
}

#[test]
fn e2e_portable_and_appimage_side_by_side_upgrade() {
    let log = TestLog::new("e2e_portable_and_appimage_side_by_side_upgrade");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("portable-state")).expect("store");

    let portable_v1 = temp.path().join("agent-harbor-portable-1.0.0");
    let portable_v2 = temp.path().join("agent-harbor-portable-1.1.0");
    stage_external_payload(&portable_v1, "portable-v1");
    stage_external_payload(&portable_v2, "portable-v2");
    let current_manifest = temp.path().join("portable-current.txt");
    fs::write(&current_manifest, portable_v2.display().to_string()).expect("write current");
    store
        .write_live_reference(&LiveReference::immutable_package_root(
            "portable-runner-v1",
            LiveReferenceKind::Runner,
            Some(std::process::id()),
            "portable-tarball",
            portable_v1.clone(),
        ))
        .expect("write portable reference");
    assert_live_blockers_exactly(
        store.cleanup_external_root(&portable_v1),
        &[("portable-runner-v1", LiveReferenceKind::Runner)],
        &log,
    );
    assert_file_eq(portable_v1.join("bin/ah"), "portable-v1-ah\n", &log);
    assert_file_eq(portable_v2.join("bin/ah"), "portable-v2-ah\n", &log);

    let appimage_v1 = temp.path().join("Agent-Harbor-1.0.0.AppImage.extract");
    let appimage_v2 = temp.path().join("Agent-Harbor-1.1.0.AppImage.extract");
    stage_external_payload(&appimage_v1, "appimage-v1");
    stage_external_payload(&appimage_v2, "appimage-v2");
    store
        .write_live_reference(&LiveReference::immutable_package_root(
            "appimage-runner-v1",
            LiveReferenceKind::Runner,
            Some(std::process::id()),
            "appimage-extract",
            appimage_v1.clone(),
        ))
        .expect("write appimage reference");
    assert_live_blockers_exactly(
        store.cleanup_external_root(&appimage_v1),
        &[("appimage-runner-v1", LiveReferenceKind::Runner)],
        &log,
    );

    let unsafe_same_path = temp.path().join("unsafe-live-extract");
    stage_external_payload(&unsafe_same_path, "unsafe-v1");
    fs::write(unsafe_same_path.join("bin/ah"), "unsafe-v2-ah\n").expect("overwrite unsafe root");
    assert_ne!(
        fs::read_to_string(unsafe_same_path.join("bin/ah")).expect("read unsafe root"),
        "unsafe-v1-ah\n",
        "same-path overwrite was not detected; {}",
        log.failure_hint()
    );
    let packaging = read_repo("specs/Packaging.md", &log);
    assert!(
        packaging
            .contains("Hot upgrade requires user-managed side-by-side extraction/current pointer")
            && packaging.contains("Overwriting an extracted live directory voids the guarantee"),
        "Packaging.md must document portable/AppImage side-by-side requirements and same-path overwrite boundary; {}",
        log.failure_hint()
    );
}

fn assert_native_activation_blocks_live_version_cleanup(log: &mut TestLog) {
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("var/lib/agent-harbor")).expect("store");
    let v1 = VersionId::new("m5-linux-native-n").expect("v1");
    let v2 = VersionId::new("m5-linux-native-n-plus-1").expect("v2");
    let v1_root = stage_payload_files(
        &store,
        &v1,
        &[
            ("bin/ah", "native-ah-v1\n"),
            ("bin/agentharborfs-fuse", "native-fuse-v1\n"),
            ("bin/ah-fs-snapshots-daemon", "native-daemon-v1\n"),
            ("share/agent-harbor/ah-lib/version", "native-ah-lib-v1\n"),
        ],
        log,
    );
    stage_payload_files(
        &store,
        &v2,
        &[
            ("bin/ah", "native-ah-v2\n"),
            ("bin/agentharborfs-fuse", "native-fuse-v2\n"),
            ("bin/ah-fs-snapshots-daemon", "native-daemon-v2\n"),
            ("share/agent-harbor/ah-lib/version", "native-ah-lib-v2\n"),
        ],
        log,
    );
    store.activate_version(&v1).expect("activate native v1");
    store
        .write_live_reference(&LiveReference::activation_daemon(
            "native-live-daemon",
            std::process::id(),
            v1.clone(),
            v1_root.join("bin/ah"),
        ))
        .expect("write daemon reference");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "native-live-runner",
            std::process::id(),
            v1.clone(),
            v1_root.join("share/agent-harbor/ah-lib"),
        ))
        .expect("write runner reference");
    store
        .write_live_reference(&LiveReference::activation_mount(
            "native-live-mount",
            std::process::id(),
            v1.clone(),
            v1_root.join("bin/agentharborfs-fuse"),
        ))
        .expect("write mount reference");
    store.activate_version(&v2).expect("activate native v2");
    assert_current_version(&store, &v2, log);
    assert_file_eq(v1_root.join("bin/ah"), "native-ah-v1\n", log);
    assert_live_blockers_exactly(
        store.cleanup_version(&v1),
        &[
            ("native-live-daemon", LiveReferenceKind::Daemon),
            ("native-live-mount", LiveReferenceKind::Mount),
            ("native-live-runner", LiveReferenceKind::Runner),
        ],
        log,
    );
    for reference in [
        "native-live-daemon",
        "native-live-runner",
        "native-live-mount",
    ] {
        store.remove_live_reference(reference).expect("remove native reference");
    }
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup native v1"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root,
        },
        "{}",
        log.failure_hint()
    );
}

#[cfg(unix)]
fn assert_nfpm_launcher_falls_back_to_versioned_package_source(log: &mut TestLog) {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().expect("tempdir");
    let launcher = temp.path().join("ah");
    fs::copy(
        repo_root().join("packaging/nfpm/launchers/agent-harbor-launcher"),
        &launcher,
    )
    .expect("copy nFPM launcher");
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).expect("chmod nFPM launcher");

    let payload = temp.path().join("pkg/2026.05.24/bin/ah");
    fs::create_dir_all(payload.parent().expect("payload parent")).expect("create payload parent");
    fs::write(&payload, "#!/bin/sh\nprintf 'nfpm-versioned-ah\\n'\n").expect("write payload");
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o755)).expect("chmod payload");

    let output = Command::new(&launcher)
        .env("AH_ACTIVATION_STORE", temp.path().join("empty-store"))
        .env("AH_PACKAGE_SOURCE_ROOT", temp.path().join("pkg"))
        .reliable_output()
        .expect("run nFPM launcher");
    writeln!(
        log.file,
        "nfpm_launcher status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write launcher log");
    assert!(
        output.status.success(),
        "nFPM launcher did not exec the package-source fallback; {}",
        log.failure_hint()
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("launcher stdout utf8"),
        "nfpm-versioned-ah\n",
        "{}",
        log.failure_hint()
    );
}

#[cfg(unix)]
fn assert_nfpm_hooks_do_not_stop_or_restart_on_upgrade(log: &mut TestLog) {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().expect("tempdir");
    let fake_bin = temp.path().join("bin");
    let fake_systemd = temp.path().join("run-systemd-system");
    let systemctl_log = temp.path().join("systemctl.log");
    fs::create_dir_all(&fake_bin).expect("create fake bin");
    fs::create_dir_all(&fake_systemd).expect("create fake systemd runtime");
    fs::write(&systemctl_log, "").expect("create systemctl log");
    let systemctl = fake_bin.join("systemctl");
    fs::write(
        &systemctl,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SYSTEMCTL_LOG\"\n",
    )
    .expect("write fake systemctl");
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))
        .expect("chmod fake systemctl");

    let preremove = repo_root().join("packaging/nfpm/scripts/preremove.sh");
    for args in [
        vec!["upgrade"],
        vec!["deconfigure"],
        vec!["failed-upgrade"],
        vec!["abort-upgrade"],
        vec!["1"],
    ] {
        fs::write(&systemctl_log, "").expect("clear systemctl log");
        run_hook(
            &preremove,
            &fake_bin,
            &fake_systemd,
            &systemctl_log,
            &args,
            log,
        );
        assert_log_lines_exactly(&systemctl_log, &[], log);
    }

    let postinstall = repo_root().join("packaging/nfpm/scripts/postinstall.sh");
    fs::write(&systemctl_log, "").expect("clear systemctl log");
    run_hook(
        &postinstall,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["configure"],
        log,
    );
    assert_log_lines_exactly(&systemctl_log, &["daemon-reload"], log);
}

fn stage_windows_activation_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_files(
        store,
        version,
        &[
            ("resources/ah-lib/version", &format!("{marker}-ahlib\n")),
            ("resources/cli/ah.exe", &format!("{marker}-ah.exe\n")),
            (
                "resources/cli/llm-api-proxy.exe",
                &format!("{marker}-proxy.exe\n"),
            ),
            (
                "resources/cli/agentharborfs-winfsp-host.exe",
                &format!("{marker}-winfsp.exe\n"),
            ),
            (
                "resources/cli/ah_sandbox_interpose_shim.dll",
                &format!("{marker}-shim.dll\n"),
            ),
            (
                "resources/voice-models/whisper/ggml-base.bin",
                &format!("{marker}-whisper\n"),
            ),
            (
                "resources/voice-models/piper/runtime/windows-x86_64/piper.exe",
                &format!("{marker}-piper.exe\n"),
            ),
            (
                "resources/voice-models/piper/voices/en_US-lessac-medium.onnx",
                &format!("{marker}-piper-voice\n"),
            ),
        ],
        log,
    )
}

fn stage_payload_files(
    store: &ActivationStore,
    version: &VersionId,
    files: &[(&str, &str)],
    log: &mut TestLog,
) -> PathBuf {
    let staged = store
        .stage_version(version.clone())
        .unwrap_or_else(|error| panic!("stage {version}: {error}; {}", log.failure_hint()));
    for (relative, contents) in files {
        let path = staged.path().join(relative);
        fs::create_dir_all(path.parent().expect("payload parent")).expect("create payload parent");
        fs::write(&path, contents).unwrap_or_else(|error| {
            panic!(
                "write staged payload {}: {error}; {}",
                path.display(),
                log.failure_hint()
            )
        });
    }
    let final_root = staged.commit().expect("commit staged payload");
    writeln!(
        log.file,
        "staged version={version} root={}",
        final_root.display()
    )
    .expect("write log");
    final_root
}

fn stage_macos_app_source(app_bundle: &Path, marker: &str) {
    fs::create_dir_all(app_bundle.join("Contents/Resources/cli")).expect("create macOS cli");
    fs::create_dir_all(app_bundle.join("Contents/Resources/ah-lib")).expect("create ah-lib");
    fs::create_dir_all(app_bundle.join("Contents/Resources/sandbox-tools/bin"))
        .expect("create sandbox tools");
    fs::create_dir_all(app_bundle.join("Contents/Extensions/AgentHarborFSKitExtension.appex"))
        .expect("create FSKit extension");
    fs::write(
        app_bundle.join("Contents/Resources/cli/ah"),
        format!("{marker}-ah\n"),
    )
    .expect("write app ah");
    fs::write(
        app_bundle.join("Contents/Resources/cli/ah-launcher"),
        format!("{marker}-launcher\n"),
    )
    .expect("write app launcher");
    fs::write(
        app_bundle.join("Contents/Resources/cli/ah-fs-snapshots-daemon"),
        format!("{marker}-snapshot-daemon\n"),
    )
    .expect("write app daemon");
    fs::write(
        app_bundle.join("Contents/Resources/ah-lib/version"),
        format!("{marker}-ah-lib\n"),
    )
    .expect("write app ah-lib");
}

fn stage_windows_installer_source(install_dir: &Path, marker: &str) {
    fs::create_dir_all(install_dir.join("resources/cli")).expect("create Windows cli");
    fs::create_dir_all(install_dir.join("resources/ah-lib")).expect("create ah-lib");
    fs::create_dir_all(install_dir.join("resources/voice-models/whisper")).expect("create whisper");
    fs::create_dir_all(install_dir.join("resources/voice-models/piper/runtime/windows-x86_64"))
        .expect("create piper runtime");
    fs::create_dir_all(install_dir.join("resources/voice-models/piper/voices"))
        .expect("create piper voices");
    for (relative, suffix) in [
        ("ah.exe", "stable-launcher"),
        ("resources/cli/ah.exe", "ah"),
        ("resources/cli/llm-api-proxy.exe", "proxy"),
        ("resources/cli/agentharborfs-winfsp-host.exe", "winfsp"),
        ("resources/cli/ah_sandbox_interpose_shim.dll", "shim"),
        ("resources/voice-models/whisper/ggml-base.bin", "whisper"),
        (
            "resources/voice-models/piper/runtime/windows-x86_64/piper.exe",
            "piper-runtime",
        ),
        (
            "resources/voice-models/piper/voices/en_US-lessac-medium.onnx",
            "piper-voice",
        ),
    ] {
        fs::write(install_dir.join(relative), format!("{marker}-{suffix}\n"))
            .expect("write Windows source file");
    }
}

fn stage_external_payload(root: &Path, marker: &str) {
    fs::create_dir_all(root.join("bin")).expect("create external bin");
    fs::create_dir_all(root.join("share/agent-harbor/ah-lib")).expect("create external ah-lib");
    fs::write(root.join("bin/ah"), format!("{marker}-ah\n")).expect("write external ah");
    fs::write(
        root.join("share/agent-harbor/ah-lib/version"),
        format!("{marker}-ah-lib\n"),
    )
    .expect("write external ah-lib");
}

fn nfpm_entries(path: &str, log: &TestLog) -> Vec<PackageEntry> {
    let yaml = parse_yaml(path, log);
    let mapping = yaml
        .as_mapping()
        .unwrap_or_else(|| panic!("{path} is not a YAML mapping; {}", log.failure_hint()));
    let contents = get_key(mapping, "contents", path, log)
        .as_sequence()
        .unwrap_or_else(|| panic!("{path} contents is not a sequence; {}", log.failure_hint()));
    let mut entries = Vec::new();
    for item in contents {
        let item = item
            .as_mapping()
            .unwrap_or_else(|| panic!("{path} contents item is not a map; {}", log.failure_hint()));
        let src = required_string(item, "src", path, log);
        let dst = required_string(item, "dst", path, log);
        entries.push(PackageEntry { src, dst });
    }
    entries
}

fn nfpm_dependencies(path: &str, package_type: Option<&str>, log: &TestLog) -> Vec<String> {
    let yaml = parse_yaml(path, log);
    let top = yaml
        .as_mapping()
        .unwrap_or_else(|| panic!("{path} is not a YAML mapping; {}", log.failure_hint()));
    let dependencies = if let Some(package_type) = package_type {
        let overrides = get_key(top, "overrides", path, log)
            .as_mapping()
            .unwrap_or_else(|| panic!("{path} overrides is not a map; {}", log.failure_hint()));
        let package_override =
            get_key(overrides, package_type, path, log).as_mapping().unwrap_or_else(|| {
                panic!(
                    "{path} override {package_type} is not a map; {}",
                    log.failure_hint()
                )
            });
        get_key(package_override, "depends", path, log)
    } else {
        get_key(top, "depends", path, log)
    };

    dependencies
        .as_sequence()
        .unwrap_or_else(|| panic!("{path} dependencies are not a list; {}", log.failure_hint()))
        .iter()
        .map(|dependency| {
            dependency.as_str().unwrap_or_else(|| {
                panic!(
                    "{path} dependency is not a string: {dependency:?}; {}",
                    log.failure_hint()
                )
            })
        })
        .map(ToOwned::to_owned)
        .collect()
}

fn platform_entries(yaml: &Value, platform: &str, key: &str, log: &TestLog) -> Vec<ResourceEntry> {
    let top = yaml
        .as_mapping()
        .unwrap_or_else(|| panic!("electron-builder.yml is not a map; {}", log.failure_hint()));
    let platform_value = get_key(top, platform, "electron-builder.yml", log);
    let platform_map = platform_value.as_mapping().unwrap_or_else(|| {
        panic!(
            "electron-builder.yml {platform} block is not a map; {}",
            log.failure_hint()
        )
    });
    let sequence = get_key(platform_map, key, "electron-builder.yml", log)
        .as_sequence()
        .unwrap_or_else(|| {
            panic!(
                "electron-builder.yml {platform}.{key} is not a sequence; {}",
                log.failure_hint()
            )
        });
    sequence
        .iter()
        .map(|item| {
            let item = item.as_mapping().unwrap_or_else(|| {
                panic!(
                    "electron-builder.yml {platform}.{key} item is not a map; {}",
                    log.failure_hint()
                )
            });
            ResourceEntry {
                from: required_string(item, "from", "electron-builder.yml", log),
                to: required_string(item, "to", "electron-builder.yml", log),
            }
        })
        .collect()
}

fn parse_yaml(path: &str, log: &TestLog) -> Value {
    let content = read_repo(path, log);
    serde_yaml::from_str(&content)
        .unwrap_or_else(|error| panic!("parse YAML {path}: {error}; {}", log.failure_hint()))
}

fn get_key<'a>(mapping: &'a Mapping, key: &str, source: &str, log: &TestLog) -> &'a Value {
    mapping.get(Value::String(key.to_owned())).unwrap_or_else(|| {
        panic!(
            "{source} is missing required YAML key `{key}`; {}",
            log.failure_hint()
        )
    })
}

fn required_string(mapping: &Mapping, key: &str, source: &str, log: &TestLog) -> String {
    get_key(mapping, key, source, log)
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{source} key `{key}` is not a string; {}",
                log.failure_hint()
            )
        })
        .to_owned()
}

fn assert_resource_to(resources: &[ResourceEntry], expected_to: &str, label: &str, log: &TestLog) {
    assert!(
        resources.iter().any(|resource| resource.to == expected_to),
        "{label} is missing resource destination `{expected_to}`; resources={resources:#?}; {}",
        log.failure_hint()
    );
}

/// Whether `entries` install the stable nFPM launcher at `dst`.
fn has_launcher_entry(entries: &[PackageEntry], dst: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.dst == dst && entry.src == "${LAUNCHER_DIR}/agent-harbor-launcher")
}

fn assert_launcher_entry(entries: &[PackageEntry], dst: &str, log: &TestLog) {
    assert!(
        has_launcher_entry(entries, dst),
        "nFPM package missing stable launcher entry for {dst}; entries={entries:#?}; {}",
        log.failure_hint()
    );
}

fn assert_entry_dst(entries: &[PackageEntry], dst: &str, log: &TestLog) {
    assert!(
        entries.iter().any(|entry| entry.dst == dst),
        "nFPM package missing destination {dst}; entries={entries:#?}; {}",
        log.failure_hint()
    );
}

fn assert_no_direct_usr_bin_payloads(entries: &[PackageEntry], log: &TestLog) {
    let direct_payloads: Vec<&PackageEntry> = entries
        .iter()
        .filter(|entry| {
            entry.dst.starts_with("/usr/bin/")
                && entry.src != "${LAUNCHER_DIR}/agent-harbor-launcher"
        })
        .collect();
    assert!(
        direct_payloads.is_empty(),
        "runner-capable nFPM /usr/bin entries must be stable launchers; direct entries={direct_payloads:#?}; {}",
        log.failure_hint()
    );
}

fn assert_current_version(store: &ActivationStore, expected: &VersionId, log: &TestLog) {
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(expected),
        "{}",
        log.failure_hint()
    );
}

fn assert_file_eq(path: impl AsRef<Path>, expected: &str, log: &TestLog) {
    let path = path.as_ref();
    let actual = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}; {}", path.display(), log.failure_hint()));
    assert_eq!(
        actual,
        expected,
        "unexpected contents at {}; {}",
        path.display(),
        log.failure_hint()
    );
}

fn assert_live_blockers_exactly<T: std::fmt::Debug>(
    result: Result<T, ActivationStoreError>,
    expected: &[(&str, LiveReferenceKind)],
    log: &TestLog,
) {
    let Err(ActivationStoreError::LiveReferences { mut blockers, .. }) = result else {
        panic!(
            "expected live-reference cleanup refusal, got {result:?}; {}",
            log.failure_hint()
        );
    };
    blockers.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));

    let actual: Vec<(&str, LiveReferenceKind)> = blockers
        .iter()
        .map(|blocker| (blocker.reference_id.as_str(), blocker.kind.clone()))
        .collect();
    assert_eq!(actual, expected, "{}", log.failure_hint());
}

#[cfg(unix)]
fn run_hook(
    script: &Path,
    fake_bin: &Path,
    fake_systemd: &Path,
    systemctl_log: &Path,
    arguments: &[&str],
    log: &mut TestLog,
) {
    let output = Command::new("sh")
        .arg(script)
        .args(arguments)
        .env(
            "PATH",
            format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("SYSTEMCTL_LOG", systemctl_log)
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", fake_systemd)
        .env("AH_NFPM_SYSTEMD_SERVICE_FILE", systemctl_log)
        .reliable_output()
        .expect("run package hook");
    writeln!(
        log.file,
        "hook={} args={:?} status={} stdout={} stderr={}",
        script.display(),
        arguments,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write hook log");
    assert!(
        output.status.success(),
        "hook {} {arguments:?} failed; {}",
        script.display(),
        log.failure_hint()
    );
}

#[cfg(unix)]
fn assert_log_lines_exactly(log_path: &Path, expected: &[&str], log: &TestLog) {
    let contents = fs::read_to_string(log_path).expect("read systemctl log");
    let actual: Vec<&str> = contents.lines().collect();
    assert_eq!(
        actual,
        expected,
        "systemctl log was not exact; contents={contents:?}; {}",
        log.failure_hint()
    );
}

fn read_repo(path: &str, log: &TestLog) -> String {
    let full = repo_root().join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|error| panic!("read {}: {error}; {}", full.display(), log.failure_hint()))
        .replace("\r\n", "\n")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-activation-store");
        fs::create_dir_all(&log_dir).expect("create log dir");
        // The log name has to be unique per run, not just per process:
        // `TEST_NONCE` restarts at 0 in every process and Windows recycles
        // PIDs aggressively, so `<test>-<pid>-<nonce>` could name a log left
        // behind by an earlier run, and `create_new` then aborted the test
        // before its body ran. The wall-clock stamp separates runs that reuse
        // a PID; the nonce keeps logs distinct inside one process.
        let run_stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "{test_name}-{}-{run_stamp}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create test log {}: {error}", path.display()));
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full test log: {}", self.path.display())
    }
}
