// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

use ah_activation_store::{ActivationStore, LiveReference, LiveReferenceKind, VersionId};
use ah_cli::Commands;
use ah_cli::daemon::InstalledVersionStorageMode;
use ah_process_output::ReliableOutput;
use serde_json::Value;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

/// The machine-wide socket directory the CLI resolves on Linux.
///
/// This IS `ah_domain_types::LINUX_SYSTEM_SOCKET_DIR`, which is the point: the
/// assertions below cross-check that the packaged NixOS module listens exactly
/// where the CLI looks, so reading the constant rather than a literal is what
/// makes them a check and not a restatement. The constant is defined on every
/// platform (only its *resolution* is Linux-only), so there is one source of
/// truth here and no per-platform arm to drift.
const CLI_SYSTEM_SOCKET_DIR: &str = ah_domain_types::LINUX_SYSTEM_SOCKET_DIR;

#[test]
fn daemon_activate_installed_version_cli_parses_contract_flags() {
    let log = TestLog::new("daemon_activate_installed_version_cli_parses_contract_flags");
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "server",
        "activate-installed-version",
        "--installed-version-dir",
        "/nix/store/hash-agent-harbor",
        "--activation-store",
        "/home/test/.local/state/agent-harbor/activation-store",
        "--storage-mode",
        "external-immutable",
        "--version-id",
        "hash-agent-harbor",
        "--runtime-channel",
        "nix",
        "--runtime-pin",
        "/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash",
        "--pid-file",
        "/run/user/1000/agentharbor/daemon.pid",
        "--control-sock",
        "/run/user/1000/agentharbor/daemon.sock",
    ])
    .unwrap_or_else(|error| panic!("parse failed: {error}; {}", log.failure_hint()));

    let Some(Commands::Server(args)) = cli.command else {
        panic!("expected server command; {}", log.failure_hint());
    };
    let Some(ah_cli::server::ServerCommands::ActivateInstalledVersion(args)) = args.command else {
        panic!(
            "expected activate-installed-version subcommand; {}",
            log.failure_hint()
        );
    };
    assert_eq!(
        args.installed_version_dir,
        PathBuf::from("/nix/store/hash-agent-harbor"),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        args.storage_mode,
        InstalledVersionStorageMode::ExternalImmutable,
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        args.version_id.as_deref(),
        Some("hash-agent-harbor"),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        args.activation_store,
        PathBuf::from("/home/test/.local/state/agent-harbor/activation-store"),
        "{}",
        log.failure_hint()
    );
    assert_eq!(args.runtime_channel, "nix", "{}", log.failure_hint());
    assert_eq!(
        args.runtime_pin,
        Some(PathBuf::from(
            "/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash"
        )),
        "{}",
        log.failure_hint()
    );
}

#[test]
fn daemon_cleanup_installed_version_cli_parses_contract_flags() {
    let log = TestLog::new("daemon_cleanup_installed_version_cli_parses_contract_flags");
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "server",
        "cleanup-installed-version",
        "--activation-store",
        "/home/test/.local/state/agent-harbor/activation-store",
        "--storage-mode",
        "external-immutable",
        "--installed-version-dir",
        "/nix/store/hash-agent-harbor",
    ])
    .unwrap_or_else(|error| panic!("parse failed: {error}; {}", log.failure_hint()));

    let Some(Commands::Server(args)) = cli.command else {
        panic!("expected server command; {}", log.failure_hint());
    };
    let Some(ah_cli::server::ServerCommands::CleanupInstalledVersion(args)) = args.command else {
        panic!(
            "expected cleanup-installed-version subcommand; {}",
            log.failure_hint()
        );
    };
    assert_eq!(
        args.storage_mode,
        InstalledVersionStorageMode::ExternalImmutable,
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        args.installed_version_dir,
        Some(PathBuf::from("/nix/store/hash-agent-harbor")),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        args.activation_store,
        PathBuf::from("/home/test/.local/state/agent-harbor/activation-store"),
        "{}",
        log.failure_hint()
    );
}

// All `daemon_activate_*` and platform-specific activation tests below
// drive `run_activate_installed_version` end-to-end, which on Linux/macOS
// invokes systemd/launchd/Nix-store wiring that does not exist on
// Windows.  Gate them to `cfg(unix)` so the Windows build can run the
// CLI-parser tests and cleanup tests while skipping the activation
// path.
#[cfg(unix)]
#[test]
fn daemon_activate_installed_version_rejects_invalid_payload() {
    let mut log = TestLog::new("daemon_activate_installed_version_rejects_invalid_payload");
    let temp = TempDir::new().expect("tempdir");
    let valid_version_dir = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let invalid_version_dir = temp.path().join("nix/store/hash-agent-harbor-0.3.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(valid_version_dir.join("bin")).expect("create valid version dir");
    create_executable_file(&valid_version_dir.join("bin/ah")).expect("create fake ah binary");
    fs::create_dir_all(invalid_version_dir.join("bin")).expect("create invalid version dir");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let valid_output = run_external_immutable_activation(
        ah,
        &valid_version_dir,
        &activation_store,
        &pid_file,
        &mut log,
        "valid",
    );
    assert!(
        valid_output.status.success(),
        "valid activation failed; {}",
        log.failure_hint()
    );
    let before = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json before invalid activation");

    let invalid_output = run_external_immutable_activation(
        ah,
        &invalid_version_dir,
        &activation_store,
        &pid_file,
        &mut log,
        "invalid",
    );
    assert!(
        !invalid_output.status.success(),
        "invalid installed version should fail; {}",
        log.failure_hint()
    );
    assert!(
        String::from_utf8_lossy(&invalid_output.stderr).contains("installed version daemon binary"),
        "invalid payload should explain missing daemon binary; {}",
        log.failure_hint()
    );
    let after = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json after invalid activation");
    assert_eq!(
        after,
        before,
        "invalid payload changed current metadata; {}",
        log.failure_hint()
    );
    assert!(
        after.contains(valid_version_dir.to_string_lossy().as_ref())
            && !after.contains(invalid_version_dir.to_string_lossy().as_ref()),
        "current.json should still point at valid version: {after}; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn daemon_activate_installed_version_external_immutable_updates_current() {
    let mut log =
        TestLog::new("daemon_activate_installed_version_external_immutable_updates_current");
    let temp = TempDir::new().expect("tempdir");
    let version_dir = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let gc_roots_dir = temp.path().join("state/agent-harbor/nix-gcroots");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(version_dir.join("bin")).expect("create fake version dir");
    create_executable_file(&version_dir.join("bin/ah")).expect("create fake ah binary");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let output = run_external_immutable_activation(
        ah,
        &version_dir,
        &activation_store,
        &pid_file,
        &mut log,
        "external-immutable",
    );
    assert!(
        output.status.success(),
        "activate-installed-version failed; {}",
        log.failure_hint()
    );

    let current = read_current_json(&activation_store);
    assert_eq!(
        current["source"]["immutable_package_root"]["channel"],
        "nix",
        "current.json did not record an immutable package root: {current}; {}",
        log.failure_hint()
    );
    assert_eq!(
        current["root"],
        version_dir.to_string_lossy().as_ref(),
        "current.json did not record installed version dir: {current}; {}",
        log.failure_hint()
    );
    assert_eq!(
        current["metadata"]["installed_version_dir"],
        version_dir.to_string_lossy().as_ref(),
        "current.json did not record installed-version metadata: {current}; {}",
        log.failure_hint()
    );
    assert!(
        !gc_roots_dir.exists(),
        "activation without a live daemon should not create live GC roots; {}",
        log.failure_hint()
    );
}

/// A package that only links another one's `bin` (the fleet servers' package):
/// the pointer names the package the launcher lives in, so that every client
/// finds the daemon's executable under it. The metadata keeps the activated
/// directory, which the runtime pin links to.
#[cfg(unix)]
#[test]
fn an_activation_of_a_linking_package_records_the_package_its_launcher_lives_in() {
    let mut log = TestLog::new(
        "an_activation_of_a_linking_package_records_the_package_its_launcher_lives_in",
    );
    let temp = TempDir::new().expect("tempdir");
    let store = temp.path().canonicalize().expect("canonical tempdir").join("nix/store");
    let package = store.join("hash-agent-harbor-cli-0.2.0");
    let linking = store.join("hash-agent-harbor-fleet-server");
    fs::create_dir_all(package.join("bin")).expect("create the package");
    fs::create_dir_all(linking.join("bin")).expect("create the linking package");
    create_executable_file(&package.join("bin/ah")).expect("create fake ah binary");
    std::os::unix::fs::symlink(package.join("bin/ah"), linking.join("bin/ah")).expect("link ah");
    let activation_store = temp.path().join("state/activation-store");

    let output = run_external_immutable_activation(
        assert_cmd::cargo::cargo_bin!("ah"),
        &linking,
        &activation_store,
        &temp.path().join("run/daemon.pid"),
        &mut log,
        "linking-package",
    );
    assert!(
        output.status.success(),
        "the activation failed; {}",
        log.failure_hint()
    );
    let current = read_current_json(&activation_store);
    assert_eq!(
        current["root"],
        package.to_string_lossy().as_ref(),
        "{current}; {}",
        log.failure_hint()
    );
    assert_eq!(
        current["metadata"]["installed_version_dir"],
        linking.to_string_lossy().as_ref(),
        "{current}; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn daemon_activate_installed_version_managed_updates_current_version() {
    let mut log = TestLog::new("daemon_activate_installed_version_managed_updates_current_version");
    let temp = TempDir::new().expect("tempdir");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let old_version_id = "1.2.2";
    let new_version_id = "1.2.3";
    let old_version_dir = activation_store.join("versions").join(old_version_id);
    let new_version_dir = activation_store.join("versions").join(new_version_id);
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(old_version_dir.join("bin")).expect("create old managed version dir");
    fs::create_dir_all(new_version_dir.join("bin")).expect("create new managed version dir");
    create_executable_file(&old_version_dir.join("bin/ah")).expect("create old fake ah binary");
    create_executable_file(&new_version_dir.join("bin/ah")).expect("create new fake ah binary");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let old_output = Command::new(ah)
        .args([
            "server",
            "activate-installed-version",
            "--installed-version-dir",
            old_version_dir.to_str().expect("old version dir utf8"),
            "--storage-mode",
            "managed",
            "--version-id",
            old_version_id,
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "native-linux",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .reliable_output()
        .expect("run old managed ah server activate-installed-version");
    write_output(&mut log, "old_managed", &old_output);
    assert!(
        old_output.status.success(),
        "old managed activation failed; {}",
        log.failure_hint()
    );

    let store = ActivationStore::open(&activation_store).expect("open activation store");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "runner-old-managed-version",
            std::process::id(),
            VersionId::new(old_version_id).expect("old version id"),
            old_version_dir.clone(),
        ))
        .expect("write old managed version live reference");

    let new_output = Command::new(ah)
        .args([
            "server",
            "activate-installed-version",
            "--installed-version-dir",
            new_version_dir.to_str().expect("new version dir utf8"),
            "--storage-mode",
            "managed",
            "--version-id",
            new_version_id,
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "native-linux",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .reliable_output()
        .expect("run new managed ah server activate-installed-version");
    write_output(&mut log, "new_managed", &new_output);
    assert!(
        new_output.status.success(),
        "new managed activation failed; {}",
        log.failure_hint()
    );

    let current = read_current_json(&activation_store);
    assert_eq!(
        current["source"]["activation_store_version"]["version"],
        new_version_id,
        "current.json did not record managed version: {current}; {}",
        log.failure_hint()
    );
    assert_eq!(
        current["root"],
        new_version_dir.to_string_lossy().as_ref(),
        "current.json did not point at managed installed version dir: {current}; {}",
        log.failure_hint()
    );
    assert!(
        old_version_dir.is_dir()
            && activation_store
                .join("live-references/runner-old-managed-version.json")
                .is_file(),
        "managed activation should retain live old version references; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_cleanup_managed_removes_unreferenced_non_current_version() {
    let mut log = TestLog::new("daemon_cleanup_managed_removes_unreferenced_non_current_version");
    let temp = TempDir::new().expect("tempdir");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let old_version_id = "1.2.2";
    let current_version_id = "1.2.3";
    let old_version_dir = activation_store.join("versions").join(old_version_id);
    let current_version_dir = activation_store.join("versions").join(current_version_id);
    fs::create_dir_all(old_version_dir.join("bin")).expect("create old version dir");
    fs::create_dir_all(current_version_dir.join("bin")).expect("create current version dir");
    fs::write(old_version_dir.join("bin/ah"), b"old").expect("write old payload marker");
    fs::write(current_version_dir.join("bin/ah"), b"current")
        .expect("write current payload marker");
    let store = ActivationStore::open(&activation_store).expect("open activation store");
    store
        .activate_version(&VersionId::new(current_version_id).expect("current version id"))
        .expect("activate current version");

    let output = run_cleanup_managed(
        assert_cmd::cargo::cargo_bin!("ah"),
        &activation_store,
        old_version_id,
        &mut log,
        "cleanup_old_managed",
    );
    assert!(
        output.status.success(),
        "managed cleanup failed; {}",
        log.failure_hint()
    );
    assert!(
        !old_version_dir.exists() && current_version_dir.is_dir(),
        "cleanup should remove only old unreferenced version; {}",
        log.failure_hint()
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("removed managed installed version 1.2.2"),
        "managed cleanup should report removed version; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_cleanup_managed_refuses_current_version() {
    let mut log = TestLog::new("daemon_cleanup_managed_refuses_current_version");
    let temp = TempDir::new().expect("tempdir");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let current_version_id = "2.0.0";
    let current_version_dir = activation_store.join("versions").join(current_version_id);
    fs::create_dir_all(current_version_dir.join("bin")).expect("create current version dir");
    fs::write(current_version_dir.join("bin/ah"), b"current")
        .expect("write current payload marker");
    let store = ActivationStore::open(&activation_store).expect("open activation store");
    store
        .activate_version(&VersionId::new(current_version_id).expect("current version id"))
        .expect("activate current version");

    let output = run_cleanup_managed(
        assert_cmd::cargo::cargo_bin!("ah"),
        &activation_store,
        current_version_id,
        &mut log,
        "cleanup_current_managed",
    );
    assert!(
        !output.status.success(),
        "current version cleanup should fail; {}",
        log.failure_hint()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to clean current installed version `2.0.0`")
            && stderr.contains("activate a newer version"),
        "current-version refusal should be explicit: {stderr}; {}",
        log.failure_hint()
    );
    assert!(
        current_version_dir.is_dir(),
        "current version directory must remain; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_cleanup_managed_refuses_live_references_with_blocker_details() {
    let mut log =
        TestLog::new("daemon_cleanup_managed_refuses_live_references_with_blocker_details");
    let temp = TempDir::new().expect("tempdir");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let old_version_id = "3.0.0";
    let current_version_id = "3.1.0";
    let old_version_dir = activation_store.join("versions").join(old_version_id);
    let current_version_dir = activation_store.join("versions").join(current_version_id);
    let old_runner_root = old_version_dir.join("lib/ah-runner");
    let old_external_root = old_version_dir.join("lib/ah-lib");
    let gc_root = temp.path().join("state/agent-harbor/gcroots/runner-old");
    fs::create_dir_all(&old_runner_root).expect("create old runner root");
    fs::create_dir_all(&old_external_root).expect("create old external root");
    fs::create_dir_all(current_version_dir.join("bin")).expect("create current version dir");
    let store = ActivationStore::open(&activation_store).expect("open activation store");
    store
        .activate_version(&VersionId::new(current_version_id).expect("current version id"))
        .expect("activate current version");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "runner-old-managed",
            4242,
            VersionId::new(old_version_id).expect("old version id"),
            old_runner_root.clone(),
        ))
        .expect("write runner live reference");
    store
        .write_live_reference(&LiveReference::immutable_package_root_with_gc_root(
            "external-pin-old-managed",
            LiveReferenceKind::External,
            None,
            "nix",
            old_external_root.clone(),
            Some(gc_root.clone()),
        ))
        .expect("write external live reference");

    let output = run_cleanup_managed(
        assert_cmd::cargo::cargo_bin!("ah"),
        &activation_store,
        old_version_id,
        &mut log,
        "cleanup_live_managed",
    );
    assert!(
        !output.status.success(),
        "live managed cleanup should fail; {}",
        log.failure_hint()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_contains_all(
        "managed cleanup live-reference refusal",
        &stderr,
        &[
            "refusing to clean installed version root",
            "reference_id: runner-old-managed",
            "kind: runner",
            "pid: 4242",
            old_runner_root.to_str().expect("runner root utf8"),
            "reference_id: external-pin-old-managed",
            "kind: external",
            "pid: none",
            old_external_root.to_str().expect("external root utf8"),
            "gc_root:",
            gc_root.to_str().expect("gc root utf8"),
        ],
        &log,
    );
    assert!(
        old_version_dir.is_dir(),
        "live managed version directory must remain; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_cleanup_external_immutable_reports_not_managed_without_deleting_files() {
    let mut log = TestLog::new(
        "daemon_cleanup_external_immutable_reports_not_managed_without_deleting_files",
    );
    let temp = TempDir::new().expect("tempdir");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let package_root = temp.path().join("nix/store/hash-agent-harbor-4.0.0");
    let payload_marker = package_root.join("bin/ah");
    let gc_root = temp.path().join("state/agent-harbor/nix-gcroots/daemon-hash");
    fs::create_dir_all(payload_marker.parent().expect("payload parent"))
        .expect("create package payload dir");
    fs::write(&payload_marker, b"package-owned").expect("write package-owned payload");
    let store = ActivationStore::open(&activation_store).expect("open activation store");
    store
        .write_live_reference(&LiveReference::immutable_package_root_with_gc_root(
            "daemon-external-package-root",
            LiveReferenceKind::Daemon,
            Some(5151),
            "nix",
            package_root.clone(),
            Some(gc_root.clone()),
        ))
        .expect("write external immutable live reference");

    let blocked = run_cleanup_external_immutable(
        assert_cmd::cargo::cargo_bin!("ah"),
        &activation_store,
        &package_root,
        &mut log,
        "cleanup_external_blocked",
    );
    assert!(
        !blocked.status.success(),
        "external cleanup probe should fail while live references exist; {}",
        log.failure_hint()
    );
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert_contains_all(
        "external cleanup live-reference refusal",
        &stderr,
        &[
            "refusing to clean installed version root",
            "reference_id: daemon-external-package-root",
            "kind: daemon",
            "pid: 5151",
            package_root.to_str().expect("package root utf8"),
            "gc_root:",
            gc_root.to_str().expect("gc root utf8"),
        ],
        &log,
    );
    assert!(
        payload_marker.is_file(),
        "blocked external cleanup must not remove package-owned files; {}",
        log.failure_hint()
    );

    store
        .remove_live_reference("daemon-external-package-root")
        .expect("remove external live reference");
    let not_managed = run_cleanup_external_immutable(
        assert_cmd::cargo::cargo_bin!("ah"),
        &activation_store,
        &package_root,
        &mut log,
        "cleanup_external_not_managed",
    );
    assert!(
        not_managed.status.success(),
        "external cleanup probe without blockers should succeed as not-managed; {}",
        log.failure_hint()
    );
    let stdout = String::from_utf8_lossy(&not_managed.stdout);
    assert_contains_all(
        "external cleanup not-managed report",
        &stdout,
        &[
            "external immutable installed version",
            package_root.to_str().expect("package root utf8"),
            "is not managed by the activation store",
            "no files were removed",
        ],
        &log,
    );
    assert!(
        payload_marker.is_file(),
        "external cleanup probe must not delete package-owned files; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn daemon_activate_root_hidden_alias_remains_compatible() {
    let mut log = TestLog::new("daemon_activate_root_hidden_alias_remains_compatible");
    let help = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .args(["server", "--help"])
        .reliable_output()
        .expect("run ah server --help");
    write_output(&mut log, "help", &help);
    assert!(
        help.status.success(),
        "server help failed; {}",
        log.failure_hint()
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("activate-installed-version")
            && !help_stdout.contains("activate-root"),
        "public help should show only activate-installed-version: {help_stdout}; {}",
        log.failure_hint()
    );

    let temp = TempDir::new().expect("tempdir");
    let version_dir = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let pid_file = temp.path().join("run/daemon.pid");
    let runtime_gc_root = temp.path().join("state/agent-harbor/nix-gcroots/daemon-hash");
    fs::create_dir_all(version_dir.join("bin")).expect("create fake version dir");
    create_executable_file(&version_dir.join("bin/ah")).expect("create fake ah binary");

    let alias_output = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .args([
            "server",
            "activate-root",
            "--runtime-root",
            version_dir.to_str().expect("version dir utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--runtime-gc-root",
            runtime_gc_root.to_str().expect("runtime gc root utf8"),
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .reliable_output()
        .expect("run hidden activate-root alias");
    write_output(&mut log, "alias", &alias_output);
    assert!(
        alias_output.status.success(),
        "hidden activate-root alias failed; {}",
        log.failure_hint()
    );

    let current = read_current_json(&activation_store);
    assert_eq!(
        current["source"]["immutable_package_root"]["channel"],
        "nix",
        "hidden alias should publish external immutable metadata: {current}; {}",
        log.failure_hint()
    );
    assert_eq!(
        current["root"],
        version_dir.to_string_lossy().as_ref(),
        "hidden alias should map runtime root to installed-version dir: {current}; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn home_manager_module_orchestrates_nix_activate_installed_version() {
    let mut log = TestLog::new("home_manager_module_orchestrates_nix_activate_installed_version");
    let repo = repo_root();
    let module_path = repo.join("nix/home-manager-module.nix");
    let module_parse = Command::new("nix-instantiate")
        .arg("--parse")
        .arg(&module_path)
        .reliable_output()
        .expect("run nix-instantiate --parse on home-manager module");
    write_output(&mut log, "module_parse", &module_parse);
    assert!(
        module_parse.status.success(),
        "home-manager module does not parse; {}",
        log.failure_hint()
    );

    let eval = Command::new("nix-instantiate")
        .current_dir(&repo)
        .arg("--eval")
        .arg("--json")
        .arg("--strict")
        .arg("--expr")
        .arg(HOME_MANAGER_EVAL_EXPR)
        .reliable_output()
        .expect("run nix-instantiate --eval on home-manager module");
    write_output(&mut log, "eval", &eval);
    assert!(
        eval.status.success(),
        "home-manager module structural eval failed; {}",
        log.failure_hint()
    );
    let evaluated: Value =
        serde_json::from_slice(&eval.stdout).expect("parse home-manager eval JSON");
    let activation_script = evaluated["activation"].as_str().unwrap_or_default();
    assert!(
        activation_script.contains(
            "/nix/store/hash-nix/bin/nix-store --add-root /tmp/ah-state/nix-gcroots/daemon-hash-agent-harbor --indirect --realise /nix/store/hash-agent-harbor"
        )
            && activation_script.contains("/nix/store/hash-agent-harbor/bin/ah server activate-installed-version")
            && activation_script.contains("--installed-version-dir /nix/store/hash-agent-harbor")
            && activation_script.contains("--storage-mode external-immutable")
            && activation_script.contains("--runtime-channel nix")
            && activation_script.contains("--activation-store /tmp/ah-state/activation-store")
            && activation_script
                .contains("--runtime-pin /tmp/ah-state/nix-gcroots/daemon-hash-agent-harbor")
            && activation_script.contains("export AH_RUNTIME_ROOT=/nix/store/hash-agent-harbor")
            && activation_script.contains("export AH_RUNTIME_ROOT_CHANNEL=nix")
            && activation_script
                .contains("export AH_NIX_STORE_BIN=/nix/store/hash-nix/bin/nix-store"),
        "activation script does not create the Nix root and call activate-installed-version with expected roots: {activation_script}; {}",
        log.failure_hint()
    );
    assert!(
        !activation_script.contains("activate-root")
            && !activation_script.contains("--runtime-root")
            && !activation_script.contains("--runtime-gc-root"),
        "activation script should not expose old public command or flags: {activation_script}; {}",
        log.failure_hint()
    );
    assert_eq!(
        evaluated["service"]["Unit"]["X-RestartIfChanged"],
        false,
        "service should disable package-path restarts; {}",
        log.failure_hint()
    );
    assert_eq!(
        evaluated["service"]["Service"]["ExecStart"],
        "/nix/store/hash-agent-harbor/bin/ah server start --no-access-point-loop --at-startup",
        "service ExecStart should use package ah; {}",
        log.failure_hint()
    );
    let service_env = evaluated["service"]["Service"]["Environment"]
        .as_array()
        .expect("service environment array");
    for expected in [
        "AH_ACTIVATION_STORE=/tmp/ah-state/activation-store",
        "AH_RUNTIME_ROOT=/nix/store/hash-agent-harbor",
        "AH_RUNTIME_ROOT_CHANNEL=nix",
        "AH_RUNTIME_GC_ROOT=/tmp/ah-state/nix-gcroots/daemon-hash-agent-harbor",
        "AH_NIX_GC_ROOTS_DIR=/tmp/ah-state/nix-gcroots",
        "AH_NIX_STORE_BIN=/nix/store/hash-nix/bin/nix-store",
        "AH_BIN=/nix/store/hash-agent-harbor/bin/ah",
    ] {
        assert!(
            service_env.iter().any(|entry| entry.as_str() == Some(expected)),
            "service environment missing {expected}; {}",
            log.failure_hint()
        );
    }

    let exports_path = repo.join("nix/nixos-modules.nix");
    let exports_parse = Command::new("nix-instantiate")
        .arg("--parse")
        .arg(&exports_path)
        .reliable_output()
        .expect("run nix-instantiate --parse on nixos-modules.nix");
    write_output(&mut log, "exports_parse", &exports_parse);
    assert!(
        exports_parse.status.success(),
        "nix module exports do not parse; {}",
        log.failure_hint()
    );
    let exports = read_repo("nix/nixos-modules.nix");
    assert!(
        exports.contains("homeManagerModules")
            && exports.contains("agent-harbor = import ./home-manager-module.nix")
            && exports.contains("default = import ./home-manager-module.nix"),
        "flake module exports do not expose the Home Manager module; {}",
        log.failure_hint()
    );

    let packages = read_repo("nix/packages.nix");
    let wrapper = read_repo("nix/lib/agent-harbor-wrapper.nix");
    assert!(
        packages.contains("import ./lib/agent-harbor-wrapper.nix")
            && packages.contains("ahExecutable = \"${agent-harbor-cli}/bin/ah\"")
            && wrapper.contains("export AH_RUNTIME_ROOT=")
            && wrapper.contains("export AH_BIN=")
            && wrapper.contains("--add-root")
            && wrapper.contains("AH_NIX_GC_ROOTS_DIR"),
        "agent-harbor Nix wrapper should own Nix-specific runtime-root orchestration; {}",
        log.failure_hint()
    );
    assert!(
        !packages.contains("daemon nix-activate"),
        "Nix package wrapper must not depend on a Nix-specific daemon command; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn nixos_module_switch_does_not_restart_live_user_daemon() {
    let mut log = TestLog::new("nixos_module_switch_does_not_restart_live_user_daemon");
    let repo = repo_root();
    let module_path = repo.join("nix/nixos-modules/ah-user-daemon.nix");
    assert_nix_file_parses(&module_path, &mut log, "nixos_user_daemon_module_parse");

    let eval = Command::new("nix-instantiate")
        .current_dir(&repo)
        .arg("--eval")
        .arg("--json")
        .arg("--strict")
        .arg("--expr")
        .arg(NIXOS_USER_DAEMON_EVAL_EXPR)
        .reliable_output()
        .expect("run nix-instantiate --eval on NixOS user daemon module");
    write_output(&mut log, "nixos_user_daemon_eval", &eval);
    assert!(
        eval.status.success(),
        "NixOS user daemon module structural eval failed; {}",
        log.failure_hint()
    );
    let evaluated: Value = serde_json::from_slice(&eval.stdout).expect("parse NixOS eval JSON");
    let activation_script = evaluated["activation"].as_str().unwrap_or_default();
    assert_contains_all(
        "NixOS user activation script",
        activation_script,
        &[
            "/nix/store/hash-nix/bin/nix-store --add-root \"/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash-agent-harbor\" --indirect --realise /nix/store/hash-agent-harbor",
            "export AH_ACTIVATION_STORE=\"/home/test/.local/state/agent-harbor/activation-store\"",
            "export AH_RUNTIME_ROOT=/nix/store/hash-agent-harbor",
            "export AH_RUNTIME_ROOT_CHANNEL=nix",
            "export AH_RUNTIME_GC_ROOT=\"/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash-agent-harbor\"",
            "export AH_NIX_GC_ROOTS_DIR=\"/home/test/.local/state/agent-harbor/nix-gcroots\"",
            "export AH_NIX_STORE_BIN=/nix/store/hash-nix/bin/nix-store",
            "agent_harbor_activate_installed_version()",
            "/nix/store/hash-systemd/bin/systemd-run",
            "--user",
            "--scope",
            "--collect",
            "--unit=\"agent-harbor-activate-installed-version-$$\"",
            "/nix/store/hash-agent-harbor/bin/ah server activate-installed-version",
            "--installed-version-dir /nix/store/hash-agent-harbor",
            "--storage-mode external-immutable",
            "--runtime-channel nix",
            "--activation-store \"/home/test/.local/state/agent-harbor/activation-store\"",
            "--runtime-pin \"/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash-agent-harbor\"",
        ],
        &log,
    );
    assert!(
        !activation_script.contains("activate-root")
            && !activation_script.contains("--runtime-root")
            && !activation_script.contains("--runtime-gc-root"),
        "NixOS user activation script should not expose old public command or flags: {activation_script}; {}",
        log.failure_hint()
    );

    let service = &evaluated["service"];
    assert_eq!(
        service["restartIfChanged"],
        false,
        "NixOS user service should not restart live daemon generations on package path changes; {}",
        log.failure_hint()
    );
    assert_eq!(
        service["serviceConfig"]["ExecStart"],
        "/nix/store/hash-agent-harbor/bin/ah server start --no-access-point-loop --at-startup",
        "NixOS user service ExecStart should use package ah; {}",
        log.failure_hint()
    );
    let service_env = service["environment"].as_object().expect("NixOS user service environment");
    for (name, expected) in [
        (
            "AH_ACTIVATION_STORE",
            "/home/test/.local/state/agent-harbor/activation-store",
        ),
        ("AH_RUNTIME_ROOT", "/nix/store/hash-agent-harbor"),
        ("AH_RUNTIME_ROOT_CHANNEL", "nix"),
        (
            "AH_RUNTIME_GC_ROOT",
            "/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash-agent-harbor",
        ),
        (
            "AH_NIX_GC_ROOTS_DIR",
            "/home/test/.local/state/agent-harbor/nix-gcroots",
        ),
        ("AH_NIX_STORE_BIN", "/nix/store/hash-nix/bin/nix-store"),
        ("AH_BIN", "/nix/store/hash-agent-harbor/bin/ah"),
    ] {
        assert_eq!(
            service_env.get(name).and_then(Value::as_str),
            Some(expected),
            "NixOS user service environment missing {name}; {}",
            log.failure_hint()
        );
    }

    let module_index = read_repo("nix/nixos-modules/default.nix");
    assert!(
        module_index.contains("./ah-user-daemon.nix"),
        "default NixOS module set should import ah-user-daemon; {}",
        log.failure_hint()
    );
    let exports = read_repo("nix/nixos-modules.nix");
    assert!(
        exports.contains("ah-user-daemon = import ./nixos-modules/ah-user-daemon.nix"),
        "flake module exports should expose ah-user-daemon; {}",
        log.failure_hint()
    );
}

/// Evaluate one of the module expressions above to JSON.
#[cfg(unix)]
fn eval_module_expr(expr: &str, label: &str, log: &mut TestLog) -> Value {
    let eval = Command::new("nix-instantiate")
        .current_dir(repo_root())
        .arg("--eval")
        .arg("--json")
        .arg("--strict")
        .arg("--expr")
        .arg(expr)
        .reliable_output()
        .unwrap_or_else(|error| panic!("run nix-instantiate --eval for {label}: {error}"));
    write_output(log, label, &eval);
    assert!(
        eval.status.success(),
        "{label}: module structural eval failed; {}",
        log.failure_hint()
    );
    serde_json::from_slice(&eval.stdout)
        .unwrap_or_else(|error| panic!("{label}: parse eval JSON: {error}"))
}

/// The Nix modules install the per-user startup service that
/// `ah server autostart` manages: one unit, under the CLI's own name and
/// label, so `ah server autostart status` sees a module-installed unit and the
/// two never register competing jobs (Auto-Daemonization.md § "Toggling
/// afterwards"; Packaging.md § "Installed Services vs. Activated Modes";
/// product-owner decision of 2026-11-04).
///
/// Each unit starts `ah server start --at-startup`, which exits 0 both when
/// "run at startup" (`daemon.autostart`) is off and beside a daemon that is
/// already running, so a supervisor restarts it only after a crash. On
/// systemd, 3 (the on-demand "already running" status) stays listed in
/// `SuccessExitStatus=` for units an earlier release wrote; on launchd the job
/// is `KeepAlive = { SuccessfulExit = false; }`, as in the CLI's own plist.
/// Each unit also names the installer that owns it, which is how the CLI knows
/// not to rewrite it.
#[cfg(unix)]
#[test]
fn nix_modules_install_the_startup_service_the_cli_manages() {
    use ah_core::resident::DAEMON_APP;
    let mut log = TestLog::new("nix_modules_install_the_startup_service_the_cli_manages");
    let already_running = ah_cli::daemon::runtime::DAEMON_ALREADY_RUNNING_EXIT_STATUS.to_string();
    let unit_attr = DAEMON_APP
        .systemd_unit_name
        .strip_suffix(".service")
        .expect("the CLI's unit name ends in .service");
    assert_eq!(
        unit_attr,
        "agent-harbor-daemon",
        "the eval expressions select the unit by this attribute name; {}",
        log.failure_hint()
    );

    // --- Home Manager (systemd --user unit under ~/.config/systemd/user) ---
    let hm = eval_module_expr(HOME_MANAGER_EVAL_EXPR, "home_manager_eval", &mut log);
    let service = &hm["service"]["Service"];
    assert_eq!(
        service["ExecStart"],
        "/nix/store/hash-agent-harbor/bin/ah server start --no-access-point-loop --at-startup",
        "the Home Manager unit is the startup service; {}",
        log.failure_hint()
    );
    assert_eq!(service["Restart"], "on-failure", "{}", log.failure_hint());
    assert_eq!(
        service["SuccessExitStatus"],
        already_running.as_str(),
        "the Home Manager unit must count the already-running exit as success, or it restarts \
         in a loop beside a running daemon; {}",
        log.failure_hint()
    );
    assert_eq!(
        hm["service"]["Install"]["WantedBy"],
        serde_json::json!(["default.target"]),
        "the Home Manager unit is enabled at login; {}",
        log.failure_hint()
    );
    assert!(
        service["Environment"]
            .as_array()
            .expect("service environment array")
            .iter()
            .any(|entry| entry.as_str() == Some("AH_STARTUP_SERVICE_MANAGER=home-manager")),
        "the Home Manager unit names its installer; {}",
        log.failure_hint()
    );

    // A user who ran `ah server autostart enable` (or onboarding) before
    // enabling the module has a regular file at the unit's path; Home Manager
    // must replace it rather than abort the switch in checkLinkTargets.
    for path in [
        "systemd/user/agent-harbor-daemon.service",
        "systemd/user/default.target.wants/agent-harbor-daemon.service",
    ] {
        assert_eq!(
            hm["configFile"][path]["force"],
            true,
            "Home Manager must take over {path} from an earlier CLI registration; {}",
            log.failure_hint()
        );
    }

    // --- NixOS (system-wide systemd user unit) ------------------------------
    let nixos = eval_module_expr(NIXOS_USER_DAEMON_EVAL_EXPR, "nixos_eval", &mut log);
    let service = &nixos["service"];
    assert_eq!(
        service["serviceConfig"]["ExecStart"],
        "/nix/store/hash-agent-harbor/bin/ah server start --no-access-point-loop --at-startup",
        "the NixOS unit is the startup service; {}",
        log.failure_hint()
    );
    assert_eq!(
        service["serviceConfig"]["Restart"],
        "on-failure",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        service["serviceConfig"]["SuccessExitStatus"],
        already_running.as_str(),
        "the NixOS unit must count the already-running exit as success; {}",
        log.failure_hint()
    );
    assert_eq!(
        service["wantedBy"],
        serde_json::json!(["default.target"]),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        service["environment"]["AH_STARTUP_SERVICE_MANAGER"],
        "nixos",
        "the NixOS unit names its installer; {}",
        log.failure_hint()
    );

    // --- nix-darwin (LaunchAgent) -------------------------------------------
    let darwin = eval_module_expr(DARWIN_EVAL_EXPR, "darwin_eval", &mut log);
    let service_config = &darwin["launchAgent"]["serviceConfig"];
    assert_eq!(
        service_config["Label"],
        DAEMON_APP.app_id,
        "the LaunchAgent uses the CLI's label, so launchd holds one job; {}",
        log.failure_hint()
    );
    assert_eq!(
        service_config["KeepAlive"],
        serde_json::json!({ "SuccessfulExit": false }),
        "launchd restarts the startup service after a crash and never after its \
         deliberate exit 0; {}",
        log.failure_hint()
    );
    assert_eq!(service_config["RunAtLoad"], true, "{}", log.failure_hint());
    assert!(
        service_config["ProgramArguments"]
            .as_array()
            .expect("ProgramArguments array")
            .iter()
            .any(|entry| entry.as_str() == Some("--at-startup")),
        "the LaunchAgent is the startup service; {}",
        log.failure_hint()
    );
    assert_eq!(
        service_config["EnvironmentVariables"]["AH_STARTUP_SERVICE_MANAGER"],
        "nix-darwin",
        "the LaunchAgent names its installer; {}",
        log.failure_hint()
    );

    // --- Bounded restarts, the same values as the CLI's own unit and plist ---
    use ah_core::resident::autostart::{
        LAUNCHD_THROTTLE_INTERVAL_SECS, STARTUP_SERVICE_START_LIMIT_BURST,
        STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS,
    };
    for (installer, unit_section) in [
        ("Home Manager", &hm["service"]["Unit"]),
        ("NixOS", &nixos["service"]["unitConfig"]),
    ] {
        assert_eq!(
            unit_section["StartLimitIntervalSec"],
            STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS,
            "the {installer} unit bounds Restart=on-failure; {}",
            log.failure_hint()
        );
        assert_eq!(
            unit_section["StartLimitBurst"],
            STARTUP_SERVICE_START_LIMIT_BURST,
            "the {installer} unit bounds Restart=on-failure; {}",
            log.failure_hint()
        );
    }
    assert_eq!(
        service_config["ThrottleInterval"],
        LAUNCHD_THROTTLE_INTERVAL_SECS,
        "the LaunchAgent paces restarts of a start that keeps failing; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn darwin_activation_uses_launch_agent_without_rust_nix_logic() {
    use ah_process_output::ReliableOutput;
    let mut log = TestLog::new("darwin_activation_uses_launch_agent_without_rust_nix_logic");
    let repo = repo_root();
    let module_path = repo.join("nix/darwin-module.nix");
    assert_nix_file_parses(&module_path, &mut log, "darwin_module_parse");

    let eval = Command::new("nix-instantiate")
        .current_dir(&repo)
        .arg("--eval")
        .arg("--json")
        .arg("--strict")
        .arg("--expr")
        .arg(DARWIN_EVAL_EXPR)
        .reliable_output()
        .expect("run nix-instantiate --eval on Darwin module");
    write_output(&mut log, "darwin_eval", &eval);
    assert!(
        eval.status.success(),
        "Darwin module structural eval failed; {}",
        log.failure_hint()
    );
    let evaluated: Value = serde_json::from_slice(&eval.stdout).expect("parse Darwin eval JSON");
    // The handoff is NOT a root activation call: root can reach neither the
    // user's daemon nor their GUI session. The module delegates it to
    // darwin-modules/ah-user-daemon.nix (a run-once LaunchAgent). What that
    // module does under the real nix-darwin is held by
    // scripts/check-darwin-user-activation.sh (`just check-darwin-user-activation`);
    // this stand-in evaluation only checks the delegation.
    let user_daemon = &evaluated["userDaemon"];
    assert_eq!(
        user_daemon["enable"],
        true,
        "darwin module must enable the per-user handoff module; {}",
        log.failure_hint()
    );
    for (name, expected) in [
        ("package", "/nix/store/hash-agent-harbor"),
        (
            "activationStore",
            "/Users/test/Library/Application Support/Agent Harbor/activation-store",
        ),
        (
            "gcRootsDir",
            "/Users/test/Library/Application Support/Agent Harbor/nix-gcroots",
        ),
        (
            "pidFile",
            "/Users/test/Library/Application Support/Agent Harbor/server.pid",
        ),
    ] {
        assert_eq!(
            user_daemon.get(name).and_then(Value::as_str),
            Some(expected),
            "darwin module must pass {name} to the handoff module; {}",
            log.failure_hint()
        );
    }
    assert!(
        evaluated["activationNames"].is_null(),
        "darwin module must not define root activation scripts itself; {}",
        log.failure_hint()
    );

    let launch_agent = &evaluated["launchAgent"];
    let service_config = &launch_agent["serviceConfig"];
    assert_eq!(
        service_config["ProgramArguments"],
        serde_json::json!([
            "/run/current-system/sw/bin/ah",
            "server",
            "start",
            "--no-access-point-loop",
            "--at-startup",
            "--pid-file",
            "/Users/test/Library/Application Support/Agent Harbor/server.pid",
        ]),
        "LaunchAgent should execute package ah directly; {}",
        log.failure_hint()
    );
    assert!(
        !service_config["ProgramArguments"]
            .as_array()
            .expect("ProgramArguments array")
            .iter()
            .any(|entry| entry.as_str().is_some_and(|entry| entry.contains("/nix/store/"))),
        "LaunchAgent ProgramArguments should stay stable across package store path changes; {}",
        log.failure_hint()
    );
    assert_eq!(
        service_config["RunAtLoad"],
        true,
        "LaunchAgent should load the daemon at login; {}",
        log.failure_hint()
    );
    // Under `--at-startup` every deliberate end is exit 0, so launchd restarts
    // only a crash (nix_modules_install_the_startup_service_the_cli_manages).
    assert_eq!(
        service_config["KeepAlive"]["SuccessfulExit"],
        false,
        "LaunchAgent should restart failed daemon exits without pretending to be a socket unit; {}",
        log.failure_hint()
    );
    assert!(
        service_config.get("Sockets").is_none(),
        "LaunchAgent must not claim launchd socket activation before the daemon consumes launchd sockets; {}",
        log.failure_hint()
    );
    let launch_env = service_config["EnvironmentVariables"]
        .as_object()
        .expect("LaunchAgent EnvironmentVariables");
    for (name, expected) in [
        (
            "AH_ACTIVATION_STORE",
            "/Users/test/Library/Application Support/Agent Harbor/activation-store",
        ),
        ("AH_RUNTIME_ROOT_CHANNEL", "nix"),
        (
            "AH_NIX_GC_ROOTS_DIR",
            "/Users/test/Library/Application Support/Agent Harbor/nix-gcroots",
        ),
        ("AH_BIN", "/run/current-system/sw/bin/ah"),
        (
            "AH_DAEMON_PID_FILE",
            "/Users/test/Library/Application Support/Agent Harbor/server.pid",
        ),
    ] {
        assert_eq!(
            launch_env.get(name).and_then(Value::as_str),
            Some(expected),
            "LaunchAgent environment missing {name}; {}",
            log.failure_hint()
        );
    }
    for versioned_name in ["AH_RUNTIME_ROOT", "AH_RUNTIME_GC_ROOT", "AH_NIX_STORE_BIN"] {
        assert!(
            launch_env.get(versioned_name).is_none(),
            "LaunchAgent environment should not include versioned {versioned_name}; {}",
            log.failure_hint()
        );
    }

    let exports = read_repo("nix/nixos-modules.nix");
    assert!(
        exports.contains("darwinModules")
            && exports.contains("agent-harbor = import ./darwin-module.nix")
            && exports.contains("default = import ./darwin-module.nix"),
        "flake module exports should expose the nix-darwin module; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn nix_wrapper_creates_runner_runtime_pin() {
    let mut log = TestLog::new("nix_wrapper_creates_runner_runtime_pin");
    let package_path = repo_root().join("nix/packages.nix");
    let wrapper_path = repo_root().join("nix/lib/agent-harbor-wrapper.nix");
    assert_nix_file_parses(&package_path, &mut log, "in_repo_packages_parse");
    assert_nix_file_parses(&wrapper_path, &mut log, "in_repo_wrapper_parse");

    let packages = read_path(&package_path);
    let wrapper = read_path(&wrapper_path);
    assert_contains_all(
        "in-repo Nix package wrapper call site",
        &packages,
        &[
            "import ./lib/agent-harbor-wrapper.nix",
            "rm -f \"$out/bin/ah\"",
            "ahExecutable = \"${agent-harbor-cli}/bin/ah\"",
            "sandboxToolsDir = \"${agent-harbor-cli-internal}\"",
        ],
        &log,
    );
    assert_contains_all(
        "in-repo Nix wrapper builder",
        &wrapper,
        &[
            "export AH_RUNTIME_ROOT=",
            "export AH_RUNTIME_ROOT_CHANNEL=",
            "export AH_LIB_DIR=",
            "AH_LIB_DIR_PACKAGE_DEFAULT",
            "\\$AH_RUNTIME_ROOT/share/agent-harbor/ah-lib",
            "export AH_BIN=",
            "export AH_NIX_STORE_BIN=",
            "export PATH=\"$out/bin:",
            "AH_ACTIVATION_STORE",
            "AH_RUNTIME_GC_ROOT",
            "[ \"\\''${1:-}\" = \"daemon\" ]",
            "[ \"\\''${2:-}\" = \"serve\" ]",
            "candidate_gc_root=\"\\$gc_roots_dir/daemon-\\$runtime_name\"",
            "[ \"\\''${1:-}\" = \"agent\" ]",
            "[ \"\\''${2:-}\" = \"record\" ]",
            "AH_NIX_GC_ROOTS_DIR",
            "candidate_gc_root=\"\\$gc_roots_dir/runner-\\$runtime_name-\\$\\$\"",
            "--add-root \"\\$candidate_gc_root\" --indirect --realise \"\\$AH_RUNTIME_ROOT\"",
            "export AH_RUNTIME_GC_ROOT=\"\\$candidate_gc_root\"",
            "exec ${ahExecutable} \"\\$@\"",
        ],
        &log,
    );
    assert!(
        !packages.contains("daemon nix-activate") && !packages.contains("daemon activate-root"),
        "Nix wrapper should not depend on a Nix-specific daemon command or old activation alias; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn nix_package_sets_export_review_coding_agents_for_flake_eval() {
    let mut log = TestLog::new("nix_package_sets_export_review_coding_agents_for_flake_eval");
    let tools_path = repo_root().join("nix/package-sets/tools.nix");
    let expr = r#"
let
  lib = {
    optional = cond: elem: if cond then [ elem ] else [ ];
    optionals = cond: elems: if cond then elems else [ ];
    platforms = { unix = [ ]; };
  };
  pkg = name: {
    inherit name;
    pname = name;
    version = "0";
    outPath = "/nix/store/00000000000000000000000000000000-${name}";
  };
  pkgs = rec {
    inherit lib;
    stdenv = {
      hostPlatform = {
        isDarwin = false;
        isLinux = true;
        isx86_64 = true;
      };
    };
    symlinkJoin = args: pkg args.name;
    runCommand = name: env: script: pkg name;
    writeShellScriptBin = name: script: pkg name;
    makeWrapper = pkg "makeWrapper";
    claude-code-acp = pkg "claude-code-acp";
    claude-agent-acp = pkg "claude-agent-acp";
    claude-code = pkg "claude-code";
    gemini-cli = pkg "gemini-cli";
    opencode = pkg "opencode";
    qwen-code = pkg "qwen-code";
    cursor-cli = pkg "cursor-cli";
    codex = pkg "codex";
    github-copilot-cli = pkg "github-copilot-cli";
    amp = pkg "amp";
    codex-acp = pkg "codex-acp";
    goose-cli = pkg "goose-cli";
    crush = pkg "crush";
    windsurf = pkg "windsurf";
    playwright-driver = { browsers = "/nix/store/00000000000000000000000000000000-playwright-browsers"; };
    chromium = pkg "chromium";
    nodejs = pkg "nodejs";
    wf-recorder = { overrideAttrs = f: pkg "wf-recorder-patched"; };
    emacs = pkg "emacs";
  };
  module = import @TOOLS_PATH@ { inherit lib; };
  inputs' = {
    llm-agents = {
      packages = {
        grok = pkg "grok";
      };
    };
  };
  result = module.perSystem { inherit pkgs inputs'; system = "x86_64-linux"; };
in {
  review = builtins.isList result.legacyPackages.reviewCodingAgents;
  ai = builtins.isList result.legacyPackages.aiCodingAgents;
}
"#
    .replace("@TOOLS_PATH@", &tools_path.display().to_string());

    let output = Command::new("nix-instantiate")
        .args(["--eval", "--strict", "--json", "-E", &expr])
        .reliable_output()
        .unwrap_or_else(|error| panic!("run nix-instantiate: {error}; {}", log.failure_hint()));
    write_output(&mut log, "legacy_package_sets_eval", &output);
    assert!(
        output.status.success(),
        "flake legacyPackages review agent sets must evaluate for VM/devcontainer starting-point builds; {}",
        log.failure_hint()
    );

    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("parse nix eval JSON: {error}; {}", log.failure_hint()));
    let review_is_list = value["review"]
        .as_bool()
        .unwrap_or_else(|| panic!("review list check missing; {}", log.failure_hint()));
    let ai_is_list = value["ai"]
        .as_bool()
        .unwrap_or_else(|| panic!("ai list check missing; {}", log.failure_hint()));
    assert!(
        review_is_list && ai_is_list,
        "reviewCodingAgents and aiCodingAgents must evaluate to package lists; value={value}; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
#[test]
fn nix_agent_harbor_package_includes_linux_vm_session_runtime_tools() {
    let mut log = TestLog::new("nix_agent_harbor_package_includes_linux_vm_session_runtime_tools");
    let package_path = repo_root().join("nix/packages.nix");
    let devshell_path = repo_root().join("nix/devshell.nix");
    let wrapper_path = repo_root().join("nix/lib/agent-harbor-wrapper.nix");
    assert_nix_file_parses(&package_path, &mut log, "in_repo_packages_parse");
    assert_nix_file_parses(&devshell_path, &mut log, "in_repo_devshell_parse");
    assert_nix_file_parses(&wrapper_path, &mut log, "in_repo_wrapper_parse");

    let packages = read_path(&package_path);
    let devshell = read_path(&devshell_path);
    let wrapper = read_path(&wrapper_path);
    assert_contains_all(
        "agent-harbor Linux VM runtime dependencies",
        &packages,
        &[
            "vmSessionHardDeps = pkgs.lib.optionals isLinux",
            "pkgs.qemu",
            "pkgs.cloud-utils",
            "pkgs.openssh",
            "runtimeDependencies =",
            "vmSessionHardDeps",
            "computerUseHardDeps ++ vmSessionHardDeps",
        ],
        &log,
    );
    assert_contains_all(
        "Linux devshell VM runtime dependencies",
        &devshell,
        &[
            "pkgs.cloud-utils # cloud-localds",
            "pkgs.qemu # qemu-system-*, qemu-img",
            "pkgs.openssh # ssh, scp, ssh-keygen",
            "++ reviewCodingAgents",
        ],
        &log,
    );
    assert_contains_all(
        "agent-harbor wrapper exposes packaged helper tools",
        &wrapper,
        &["export PATH=\"$out/bin:"],
        &log,
    );

    let packaging = read_repo("specs/Packaging.md");
    assert_contains_all(
        "Packaging.md Linux VM session tool contract",
        &packaging,
        &[
            "Linux VM session tools",
            "`qemu-system-*`",
            "`qemu-img`",
            "`cloud-localds`",
            "`ssh`",
            "`scp`",
            "`ssh-keygen`",
        ],
        &log,
    );
}

#[cfg(unix)]
#[test]
fn nixpkgs_package_exports_same_activation_contract() {
    const TEST: &str = "nixpkgs_package_exports_same_activation_contract";
    // The fork checkout is a sibling of this repository, not part of it, so a
    // clone of agent-harbor alone (a CI runner, a fresh worktree) does not have
    // it. That is a missing resource, recorded as a skip with ci-skip-tracker
    // (docs/contributors/how-to-skip-tests-in-CI.md). A checkout the caller
    // names explicitly that is not there is a misconfiguration and still fails
    // below.
    if env::var_os("AGENT_HARBOR_NIXPKGS_CHECKOUT").is_none() && !nixpkgs_checkout().is_dir() {
        let reason = format!(
            "agent-harbor/nixpkgs fork checkout is absent at {}; set AGENT_HARBOR_NIXPKGS_CHECKOUT to run it",
            nixpkgs_checkout().display()
        );
        ci_skip_tracker::record_skipped_test(TEST, &reason);
        let _ = writeln!(std::io::stderr(), "SKIP {TEST}: {reason}");
        return;
    }
    let mut log = TestLog::new(TEST);
    let checkout = nixpkgs_checkout();
    assert!(
        checkout.is_dir(),
        "nixpkgs checkout is missing at {}; set AGENT_HARBOR_NIXPKGS_CHECKOUT to the fork checkout; {}",
        checkout.display(),
        log.failure_hint()
    );

    let package_path = checkout.join("pkgs/by-name/ag/agent-harbor/package.nix");
    let module_path = checkout.join("nixos/modules/services/misc/agent-harbor.nix");
    let update_path = checkout.join("pkgs/by-name/ag/agent-harbor/update.sh");
    assert_nix_file_parses(&package_path, &mut log, "nixpkgs_package_parse");
    assert_nix_file_parses(&module_path, &mut log, "nixpkgs_module_parse");

    let package = read_path(&package_path);
    assert_contains_all(
        "nixpkgs package wrapper",
        &package,
        &[
            "nix,",
            "$out/libexec/agent-harbor/ah",
            "cat > \"$out/bin/ah\" <<EOF",
            "export AH_RUNTIME_ROOT=",
            "export AH_RUNTIME_ROOT_CHANNEL=",
            "export AH_BIN=",
            "export AH_NIX_STORE_BIN=",
            "AH_ACTIVATION_STORE",
            "AH_RUNTIME_GC_ROOT",
            "[ \"\\''${1:-}\" = \"agent\" ]",
            "[ \"\\''${2:-}\" = \"record\" ]",
            "AH_NIX_GC_ROOTS_DIR",
            "candidate_gc_root=\"\\$gc_roots_dir/runner-\\$runtime_name-\\$\\$\"",
            "--add-root \"\\$candidate_gc_root\" --indirect --realise \"\\$AH_RUNTIME_ROOT\"",
            "export AH_RUNTIME_GC_ROOT=\"\\$candidate_gc_root\"",
            "exec \"$out/libexec/agent-harbor/ah\" \"\\$@\"",
        ],
        &log,
    );
    assert!(
        !package.contains("daemon nix-activate") && !package.contains("daemon activate-root"),
        "nixpkgs wrapper should use only the generic daemon activation contract; {}",
        log.failure_hint()
    );

    let module = read_path(&module_path);
    assert_contains_all(
        "nixpkgs NixOS module activation",
        &module,
        &[
            "activationStore",
            "gcRootsDir",
            "nixStoreBin",
            "system.activationScripts.agentHarborActivateInstalledVersion.text",
            "--add-root ${lib.escapeShellArg daemonGcRoot} --indirect --realise",
            "export AH_RUNTIME_ROOT=",
            "export AH_RUNTIME_ROOT_CHANNEL=nix",
            "export AH_RUNTIME_GC_ROOT=",
            "export AH_NIX_STORE_BIN=",
            "daemon activate-installed-version",
            "--installed-version-dir",
            "--storage-mode external-immutable",
            "--runtime-channel nix",
            "--runtime-pin",
            "restartIfChanged = false;",
        ],
        &log,
    );
    assert!(
        !module.contains("activate-root")
            && !module.contains("--runtime-root")
            && !module.contains("--runtime-gc-root"),
        "nixpkgs module should not expose old public activation command or flags; {}",
        log.failure_hint()
    );

    let eval = Command::new("nix-instantiate")
        .current_dir(&checkout)
        .arg("--eval")
        .arg("--json")
        .arg("--strict")
        .arg("--expr")
        .arg(NIXPKGS_NIXOS_EVAL_EXPR)
        .reliable_output()
        .expect("run nix-instantiate --eval on nixpkgs module");
    write_output(&mut log, "nixpkgs_module_eval", &eval);
    assert!(
        eval.status.success(),
        "nixpkgs module structural eval failed; {}",
        log.failure_hint()
    );
    let evaluated: Value = serde_json::from_slice(&eval.stdout).expect("parse nixpkgs eval JSON");
    let activation_script = evaluated["activation"].as_str().unwrap_or_default();
    assert_contains_all(
        "evaluated nixpkgs activation script",
        activation_script,
        &[
            "/nix/store/hash-nix/bin/nix-store --add-root /var/lib/agent-harbor/test-gcroots/daemon-hash-agent-harbor --indirect --realise /nix/store/hash-agent-harbor",
            "AH_ACTIVATION_STORE=/var/lib/agent-harbor/test-activation-store",
            "AH_RUNTIME_ROOT=/nix/store/hash-agent-harbor",
            "AH_RUNTIME_ROOT_CHANNEL=nix",
            "AH_RUNTIME_GC_ROOT=/var/lib/agent-harbor/test-gcroots/daemon-hash-agent-harbor",
            "AH_NIX_STORE_BIN=/nix/store/hash-nix/bin/nix-store",
            "/nix/store/hash-agent-harbor/bin/ah daemon activate-installed-version",
            "--installed-version-dir /nix/store/hash-agent-harbor",
            "--storage-mode external-immutable",
            "--runtime-channel nix",
            "--activation-store /var/lib/agent-harbor/test-activation-store",
            "--runtime-pin /var/lib/agent-harbor/test-gcroots/daemon-hash-agent-harbor",
        ],
        &log,
    );
    assert_eq!(
        evaluated["service"]["restartIfChanged"],
        false,
        "NixOS module should avoid restarting live service generations on package path changes; {}",
        log.failure_hint()
    );
    // The machine-wide socket the CLI resolves on Linux
    // (specs/FS-Snapshots/FS-Snapshots-Overview.md): the module must listen
    // exactly there and hand the same path to the daemon, or the installed
    // service is one no client ever finds.
    let system_socket = format!("{}/ah-fs-snapshots-daemon", CLI_SYSTEM_SOCKET_DIR);
    assert_eq!(
        evaluated["socket"].as_str(),
        Some(system_socket.as_str()),
        "the NixOS module must listen on the CLI's machine-wide socket; {}",
        log.failure_hint()
    );
    let exec_start =
        evaluated["service"]["serviceConfig"]["ExecStart"].as_str().unwrap_or_default();
    assert_contains_all(
        "snapshot daemon ExecStart",
        exec_start,
        &[
            "\"/nix/store/hash-agent-harbor/bin/ah-fs-snapshots-daemon\"",
            &format!("\"--socket-path\" \"{system_socket}\""),
        ],
        &log,
    );
    // Mounts the daemon makes must be visible to its callers
    // (FS-Snapshots-Overview.md, "Mount Visibility").
    assert_eq!(
        evaluated["service"]["serviceConfig"]["namespacing"],
        serde_json::json!([]),
        "the snapshot daemon must not get a private mount namespace; {}",
        log.failure_hint()
    );
    assert_eq!(
        evaluated["service"]["serviceConfig"]["PrivateMounts"],
        false,
        "the snapshot daemon must not get private mounts; {}",
        log.failure_hint()
    );
    let tmpfiles = evaluated["tmpfiles"].as_array().expect("tmpfiles array");
    for expected in [
        "d \"/var/lib/agent-harbor/test-activation-store\" 0755 \"root\" \"root\" -",
        "d \"/var/lib/agent-harbor/test-gcroots\" 0755 \"root\" \"root\" -",
        &format!(
            "d \"{}\" 0750 \"root\" \"agent-harbor\" -",
            CLI_SYSTEM_SOCKET_DIR
        ),
    ] {
        assert!(
            tmpfiles.iter().any(|entry| entry.as_str() == Some(expected)),
            "nixpkgs module tmpfiles missing {expected}; got {tmpfiles:?}; {}",
            log.failure_hint()
        );
    }

    let update_script = read_path(&update_path);
    assert_contains_all(
        "nixpkgs update script",
        &update_script,
        &[
            "PKG_NIX=\"$ROOT/package.nix\"",
            "agent-harbor-portable-${LATEST_VER}-x86_64-linux.tar.gz",
            "nix-prefetch",
        ],
        &log,
    );
}

#[test]
fn m2_milestone_and_package_docs_track_nix_activation_contract() {
    let log = TestLog::new("m2_milestone_and_package_docs_track_nix_activation_contract");
    let milestones = read_repo("milestones/Installed-Version-Activation.milestones.org");
    let m2 = org_milestone_section(&milestones, "M2")
        .expect("Installed-Version-Activation.milestones.org must contain M2");
    assert_contains_all(
        "M2 milestone state",
        m2,
        &[
            ":status: in_progress",
            "- [X] Update the in-repo flake and Home Manager module to call `activate-installed-version`.",
            "- [X] Ensure package wrappers create daemon and runner GC roots outside the Rust binary.",
            "- [X] Port the activation contract to the agent-harbor/nixpkgs fork package and NixOS module.",
            "- [X] Add NixOS user-service activation wiring where Agent Harbor is managed system-wide.",
            "- [X] Add nix-darwin LaunchAgent activation wiring with the same generic CLI command.",
            "- [X] Add a container-backed Home Manager switch test.",
            "- [X] Add NixOS VM or Incus system-container switch tests.",
            "- [X] Add an executable nix-darwin switch-flow runtime proof target",
            "test_name: home_manager_module_orchestrates_nix_activate_installed_version",
            "test_name: nix_wrapper_creates_runner_runtime_pin",
            "test_name: nixos_module_switch_does_not_restart_live_user_daemon",
            "test_name: darwin_activation_uses_launch_agent_without_rust_nix_logic",
            "test_name: nixpkgs_package_exports_same_activation_contract",
            "test_name: m2_milestone_and_package_docs_track_nix_activation_contract",
            "status: completed",
            "test_name: container_nix_home_manager_switch_preserves_live_sessions",
            "evidence: `just test-nix-home-manager-switch` passed",
            "test_name: system_nixos_rebuild_switch_preserves_live_sessions",
            "evidence: `just test-nixos-system-switch` passed",
            "`switch-to-configuration switch`",
            "test_name: local_dotfiles_agent_harbor_build_uses_tier2_installed_version_contract",
            "Commit `9cc8782081fb9a84627ce39cf6c666663344cbdc` completed the committed-state target",
            "target/test-logs/local-dotfiles-agent-harbor-build/20260526T143948Z-750681",
            "test_name: nix_darwin_rebuild_switch_preserves_live_sessions",
            "Target `just test-nix-darwin-switch` was added on 2026-05-26",
            "status: pending",
            "AH_NIX_DARWIN_SWITCH_HOST",
            "expected-failure guard validation only",
            "writes `error.log`",
            "The nixpkgs fork package now wraps the release `ah` binary",
            "The in-repo NixOS module set now includes an optional",
            "The in-repo flake now exports a nix-darwin module",
            "declare launchd `Sockets` entries yet",
            "The Docker-backed Home Manager switch-flow test now runs",
            "The NixOS VM switch-flow test now boots",
            "transient user",
            "successor daemons are not reaped",
            "The nix-darwin runtime proof harness now exists as",
            "fails on Linux without a supplied macOS guest",
            "M2 remains incomplete until the Darwin runtime proof passes",
        ],
        &log,
    );

    let packaging = read_repo("specs/Packaging.md");
    assert_contains_all(
        "Packaging.md Nix contract",
        &packaging,
        &[
            "External immutable installed version",
            "--runtime-pin <PATH>",
            "are created by packaging",
            "Rust\ndaemon binary",
            "Nix profile/home-manager",
            "GC root",
        ],
        &log,
    );

    let hot_upgrades = read_repo("specs/Daemon-Hot-Upgrades.md");
    assert_contains_all(
        "Daemon-Hot-Upgrades.md Nix contract",
        &hot_upgrades,
        &[
            "The `ah` binary does not have a Nix-specific activation subcommand.",
            "The Nix Home Manager module and Nix package wrapper are responsible",
            "`nix-store --add-root --indirect`",
            "`AH_RUNTIME_ROOT`, `AH_RUNTIME_ROOT_CHANNEL=nix`",
            "`AH_BIN`, `AH_NIX_STORE_BIN`, and `AH_NIX_GC_ROOTS_DIR`",
            "`ah agent record` invocations",
            "The current nix-darwin module uses the same installed-version activation command",
            "The module does not yet configure",
            "launchd `Sockets` entries",
        ],
        &log,
    );
}

const HOME_MANAGER_EVAL_EXPR: &str = r#"
let
  module = import ./nix/home-manager-module.nix;
  lib = rec {
    mkEnableOption = description: {
      type = "bool";
      default = false;
      inherit description;
    };
    mkOption = attrs: attrs;
    mkIf = condition: attrs: if condition then attrs else {};
    literalExpression = value: value;
    escapeShellArg = value: value;
    types = {
      package = "package";
      bool = "bool";
      str = "str";
    };
    hm.dag.entryAfter = _deps: script: script;
    # What the module's declared-enrollment code (nix/lib/
    # agent-harbor-managed-config.nix) calls; with no declaration below it
    # generates nothing, which is what this structural eval expects.
    optional = condition: value: if condition then [ value ] else [ ];
    optionalAttrs = condition: attrs: if condition then attrs else { };
    recursiveUpdate = left: right: left // right;
    inherit (builtins) any attrValues mapAttrs;
  };
  pkgs = {
    stdenv.hostPlatform.isLinux = true;
    # The module picks the hand-over command's PATH by platform (OD-18).
    stdenv.hostPlatform.isDarwin = false;
    agent-harbor = "/nix/store/hash-agent-harbor";
    ah = "/nix/store/hash-agent-harbor";
    nix = "/nix/store/hash-nix";
  };
  config = {
    home.homeDirectory = "/home/test";
    xdg.stateHome = "/tmp/ah-state";
    programs.agent-harbor = {
      enable = true;
      enableDaemon = true;
      package = "/nix/store/hash-agent-harbor";
      activationStore = "/tmp/ah-state/activation-store";
      gcRootsDir = "/tmp/ah-state/nix-gcroots";
      nixStoreBin = "/nix/store/hash-nix/bin/nix-store";
      # No declared enrollment (the option defaults, as the module system
      # would supply them).
      servers = { };
      vaultPassphraseFile = null;
      autostart = null;
      settings = { };
    };
  };
  result = module { inherit config lib pkgs; };
in
{
  activation = result.config.home.activation.agentHarborActivateInstalledVersion;
  env = result.config.home.sessionVariables;
  configFile = result.config.xdg.configFile;
  service = result.config.systemd.user.services.agent-harbor-daemon;
}
"#;

const NIXOS_USER_DAEMON_EVAL_EXPR: &str = r#"
let
  module = import ./nix/nixos-modules/ah-user-daemon.nix;
  lib = rec {
    mkEnableOption = description: {
      type = "bool";
      default = false;
      inherit description;
    };
    mkOption = attrs: attrs;
    mkIf = condition: attrs: if condition then attrs else {};
    literalExpression = value: value;
    escapeShellArg = value: value;
    types = {
      package = "package";
      bool = "bool";
      str = "str";
    };
  };
  pkgs = {
    agent-harbor = "/nix/store/hash-agent-harbor";
    ah = "/nix/store/hash-agent-harbor";
    nix = "/nix/store/hash-nix";
    systemd = "/nix/store/hash-systemd";
  };
  config = {
    services.agent-harbor.user-daemon = {
      enable = true;
      enableService = true;
      package = "/nix/store/hash-agent-harbor";
      activationStore = "/home/test/.local/state/agent-harbor/activation-store";
      gcRootsDir = "/home/test/.local/state/agent-harbor/nix-gcroots";
      nixStoreBin = "/nix/store/hash-nix/bin/nix-store";
      # The module function is called directly, without the option system,
      # so every option the module reads is given here.
      recoveryTimeoutSecs = 180;
    };
  };
  result = module { inherit config lib pkgs; };
in
{
  activation = result.config.system.userActivationScripts.agentHarborActivateInstalledVersion.text;
  service = result.config.systemd.user.services.agent-harbor-daemon;
  systemPackages = result.config.environment.systemPackages;
}
"#;

// Pure evaluation: nothing here needs macOS, so the startup-service identity
// test below evaluates it on every Unix host.
#[cfg(unix)]
const DARWIN_EVAL_EXPR: &str = r#"
let
  module = import ./nix/darwin-module.nix;
  lib = rec {
    mkEnableOption = description: {
      type = "bool";
      default = false;
      inherit description;
    };
    mkOption = attrs: attrs;
    mkIf = condition: attrs: if condition then attrs else {};
    mkBefore = value: value;
    literalExpression = value: value;
    escapeShellArg = value: value;
    types = {
      package = "package";
      bool = "bool";
      str = "str";
    };
  };
  pkgs = {
    agent-harbor = "/nix/store/hash-agent-harbor";
    ah = "/nix/store/hash-agent-harbor";
    nix = "/nix/store/hash-nix";
  };
  config = {
    system.primaryUser = "test";
    users.users.test.home = "/Users/test";
    services.agent-harbor = {
      enable = true;
      enableLaunchAgent = true;
      package = "/nix/store/hash-agent-harbor";
      user = "test";
      group = "staff";
      userHome = "/Users/test";
      applicationSupportDir = "/Users/test/Library/Application Support/Agent Harbor";
      activationStore = "/Users/test/Library/Application Support/Agent Harbor/activation-store";
      gcRootsDir = "/Users/test/Library/Application Support/Agent Harbor/nix-gcroots";
      pidFile = "/Users/test/Library/Application Support/Agent Harbor/server.pid";
      logDir = "/Users/test/Library/Logs/Agent Harbor";
      nixStoreBin = "/nix/store/hash-nix/bin/nix-store";
      launchAgentAh = "/run/current-system/sw/bin/ah";
    };
  };
  result = module { inherit config lib pkgs; };
in
{
  userDaemon = result.config.services.agent-harbor.user-daemon;
  activationNames = if result.config ? system then builtins.attrNames result.config.system.activationScripts else null;
  launchAgent = result.config.launchd.user.agents.agent-harbor-daemon;
  systemPackages = result.config.environment.systemPackages;
}
"#;

/// Evaluates the fork's module through the checkout's own NixOS module system
/// (`nixos/lib/eval-config.nix`), as its VM test does. A hand-rolled stand-in
/// for `lib` drifted behind the module (it lacked `utils`, `types.addCheck`,
/// `versionAtLeast`, ...) and stopped evaluating it at all. Only the fields the
/// activation and socket contracts care about are extracted, so nothing is
/// built.
const NIXPKGS_NIXOS_EVAL_EXPR: &str = r#"
let
  # A derivation-shaped value: the package option's type check accepts it and
  # nothing needs to exist in the store for evaluation.
  fakePackage = name: outPath: {
    type = "derivation";
    inherit name outPath;
  };
  system = import ./nixos/lib/eval-config.nix {
    system = "x86_64-linux";
    modules = [
      {
        system.stateVersion = "25.05";
        fileSystems."/" = {
          device = "/dev/vda";
          fsType = "ext4";
        };
        boot.loader.grub.device = "/dev/vda";
        services.agent-harbor = {
          enable = true;
          package = fakePackage "agent-harbor" "/nix/store/hash-agent-harbor";
          activationStore = "/var/lib/agent-harbor/test-activation-store";
          gcRootsDir = "/var/lib/agent-harbor/test-gcroots";
          nixStoreBin = "/nix/store/hash-nix/bin/nix-store";
          snapshotDaemon.readWritePaths = [ "/var/lib/agent-harbor" ];
        };
      }
    ];
  };
  inherit (system) config;
  service = config.systemd.services."ah-fs-snapshots-daemon";
in
{
  activation = config.system.activationScripts.agentHarborActivateInstalledVersion.text;
  service = {
    inherit (service) restartIfChanged;
    serviceConfig = {
      inherit (service.serviceConfig) ExecStart;
      PrivateMounts = service.serviceConfig.PrivateMounts or null;
      namespacing = builtins.filter (name: service.serviceConfig ? ${name}) [
        "ProtectSystem"
        "ProtectHome"
        "ReadWritePaths"
        "BindPaths"
        "TemporaryFileSystem"
      ];
    };
  };
  socket = config.systemd.sockets."ah-fs-snapshots-daemon".socketConfig.ListenStream;
  tmpfiles = config.systemd.tmpfiles.rules;
}
"#;

/// A daemon that holds the instance lock but has not published its PID file
/// yet (still starting, or started on demand by a client of an older build)
/// is a running daemon. An activation that finds no PID file must not take
/// it for "no daemon": it published the pointer and returned 0 with nothing
/// printed, while that daemon kept running its own build (high-mem and arch,
/// 2026-12-08; issue
/// `2026-12-08-an-activation-that-hands-nothing-over-returns-0-while-a-daemon-without-a-pid-file-runs`).
/// It waits a bounded time for the PID file and then fails, naming why.
#[cfg(unix)]
#[test]
fn an_activation_beside_a_daemon_without_a_pid_file_does_not_report_success() {
    use fs2::FileExt as _;
    let mut log =
        TestLog::new("an_activation_beside_a_daemon_without_a_pid_file_does_not_report_success");
    let temp = TempDir::new().expect("tempdir");
    let version_dir = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(version_dir.join("bin")).expect("create fake version dir");
    create_executable_file(&version_dir.join("bin/ah")).expect("create fake ah binary");
    fs::create_dir_all(pid_file.parent().unwrap()).expect("create run dir");
    // The starting daemon: its instance lock is held, its PID file absent.
    let lock = File::create(pid_file.with_extension("pid.instance-lock")).expect("lock file");
    lock.lock_exclusive().expect("hold the instance lock");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let started = std::time::Instant::now();
    let output = Command::new(ah)
        .env("AH_DAEMON_ACTIVATION_START_WAIT_SECS", "1")
        .args([
            "server",
            "activate-installed-version",
            "--installed-version-dir",
            version_dir.to_str().expect("version dir utf8"),
            "--storage-mode",
            "external-immutable",
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .reliable_output()
        .expect("run ah server activate-installed-version");
    write_output(&mut log, "daemon-without-pid-file", &output);
    let waited = started.elapsed();
    drop(lock);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "an activation that handed nothing over to the running daemon returned success; {}",
        log.failure_hint()
    );
    assert!(
        stderr.contains("instance lock") && stderr.contains("PID file"),
        "the error says a daemon holds the instance lock without a PID file: {stderr}; {}",
        log.failure_hint()
    );
    assert!(
        waited < std::time::Duration::from_secs(30),
        "the wait is bounded (took {waited:?}); {}",
        log.failure_hint()
    );
}

fn run_external_immutable_activation(
    ah: &Path,
    version_dir: &Path,
    activation_store: &Path,
    pid_file: &Path,
    log: &mut TestLog,
    label: &str,
) -> Output {
    let output = Command::new(ah)
        .args([
            "server",
            "activate-installed-version",
            "--installed-version-dir",
            version_dir.to_str().expect("version dir utf8"),
            "--storage-mode",
            "external-immutable",
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .reliable_output()
        .expect("run ah server activate-installed-version");
    write_output(log, label, &output);
    output
}

fn run_cleanup_managed(
    ah: &Path,
    activation_store: &Path,
    version_id: &str,
    log: &mut TestLog,
    label: &str,
) -> Output {
    let output = Command::new(ah)
        .args([
            "server",
            "cleanup-installed-version",
            "--storage-mode",
            "managed",
            "--version-id",
            version_id,
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
        ])
        .reliable_output()
        .expect("run ah server cleanup-installed-version --storage-mode managed");
    write_output(log, label, &output);
    output
}

fn run_cleanup_external_immutable(
    ah: &Path,
    activation_store: &Path,
    installed_version_dir: &Path,
    log: &mut TestLog,
    label: &str,
) -> Output {
    let output = Command::new(ah)
        .args([
            "server",
            "cleanup-installed-version",
            "--storage-mode",
            "external-immutable",
            "--installed-version-dir",
            installed_version_dir.to_str().expect("installed version dir utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
        ])
        .reliable_output()
        .expect("run ah server cleanup-installed-version --storage-mode external-immutable");
    write_output(log, label, &output);
    output
}

fn read_current_json(activation_store: &Path) -> Value {
    let current_json =
        fs::read_to_string(activation_store.join("current.json")).expect("read current.json");
    serde_json::from_str(&current_json).expect("parse current.json")
}

fn write_output(log: &mut TestLog, label: &str, output: &Output) {
    writeln!(
        log.file,
        "{label}_status={} {label}_stdout={} {label}_stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write command output");
}

fn read_repo(path: &str) -> String {
    read_path(&repo_root().join(path))
}

fn read_path(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn assert_nix_file_parses(path: &Path, log: &mut TestLog, label: &str) {
    let output = Command::new("nix-instantiate")
        .arg("--parse")
        .arg(path)
        .reliable_output()
        .unwrap_or_else(|error| {
            panic!(
                "run nix-instantiate --parse on {}: {error}; {}",
                path.display(),
                log.failure_hint()
            )
        });
    write_output(log, label, &output);
    assert!(
        output.status.success(),
        "Nix file does not parse: {}; {}",
        path.display(),
        log.failure_hint()
    );
}

fn assert_contains_all(label: &str, haystack: &str, needles: &[&str], log: &TestLog) {
    for needle in needles {
        assert!(
            haystack.contains(needle),
            "{label} missing `{needle}`; {}",
            log.failure_hint()
        );
    }
}

fn nixpkgs_checkout() -> PathBuf {
    env::var_os("AGENT_HARBOR_NIXPKGS_CHECKOUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().parent().expect("repo parent").join("nixpkgs"))
}

fn org_milestone_section<'a>(content: &'a str, milestone_id: &str) -> Option<&'a str> {
    let heading = format!("** {milestone_id}:");
    let start = content.find(&heading)?;
    let rest = &content[start..];
    let end = rest
        .char_indices()
        .skip(heading.len())
        .find_map(|(index, _)| rest[index..].starts_with("\n** ").then_some(index))
        .unwrap_or(rest.len());
    Some(&rest[..end])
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

fn create_executable_file(path: &Path) -> std::io::Result<()> {
    ah_test_process_tree::write_executable(
        path,
        "#!/bin/sh\ncase \"$1\" in --version) exit 0;; esac\nexit 0\n",
    )
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-cli");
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
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("full test log: {} ({size} bytes)", self.path.display())
    }
}
