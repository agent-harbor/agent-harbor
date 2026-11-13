// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use ah_activation_store::{ActivationStore, LiveReference, VersionId};
use ah_process_output::ReliableOutput;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn native_linux_postinstall_stages_and_activates_installed_version() {
    let mut log = TestLog::new("native_linux_postinstall_stages_and_activates_installed_version");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    let version = "2026.05.27";
    stage_native_package_source(temp.path(), version, "postinstall", &mut log);

    run_postinstall(&harness, temp.path(), version, &mut log);

    let store = ActivationStore::open(temp.path().join("store")).expect("open activation store");
    let version_id = VersionId::new(version).expect("version id");
    let version_root = store.version_root(&version_id);
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&version_id),
        "{}",
        log.failure_hint()
    );
    assert!(
        version_root.join("bin/ah").is_file(),
        "postinstall did not stage ah into {}; {}",
        version_root.display(),
        log.failure_hint()
    );
    assert!(
        version_root.join("bin/agentharborfs-daemon").is_file()
            && version_root.join("lib/libagentharborfs_interpose_shim.so").is_file(),
        "postinstall did not stage AgentHarborFS daemon/shim payloads into {}; {}",
        version_root.display(),
        log.failure_hint()
    );
    assert_file_eq(
        version_root.join("share/agent-harbor/ah-lib/version"),
        "postinstall-ah-lib\n",
        &log,
    );
    assert_current_json_root(temp.path().join("store/current.json"), &version_root, &log);
    assert_log_lines_exactly(&harness.systemctl_log, &["daemon-reload"], &log);
}

#[test]
fn native_linux_ai_tools_postinstall_standalone_stages_without_activation() {
    let mut log =
        TestLog::new("native_linux_ai_tools_postinstall_standalone_stages_without_activation");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    let version = "2026.05.27-ai";
    stage_native_ai_tools_package_source(temp.path(), version, "ai-standalone");

    run_postinstall(&harness, temp.path(), version, &mut log);

    let store = ActivationStore::open(temp.path().join("store")).expect("open activation store");
    let version_id = VersionId::new(version).expect("version id");
    let version_root = store.version_root(&version_id);
    assert!(
        store.current_version().expect("current version").is_none(),
        "standalone AI tools install should not activate without bin/ah; {}",
        log.failure_hint()
    );
    for tool in ["codex", "codex-acp", "claude-code-acp"] {
        assert!(
            version_root.join("bin").join(tool).is_file(),
            "standalone AI tools postinstall did not stage {tool}; {}",
            log.failure_hint()
        );
    }
    assert_file_eq(
        version_root.join("lib/agent-harbor/claude-code-acp/package-marker"),
        "ai-standalone-claude-code-acp\n",
        &log,
    );
}

#[test]
fn native_linux_postinstall_merges_ai_tools_into_core_activation_root() {
    let mut log =
        TestLog::new("native_linux_postinstall_merges_ai_tools_into_core_activation_root");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    let version = "2026.05.27-merge";

    stage_native_package_source(temp.path(), version, "core-first", &mut log);
    run_postinstall(&harness, temp.path(), version, &mut log);
    stage_native_ai_tools_package_source(temp.path(), version, "ai-second");
    run_postinstall(&harness, temp.path(), version, &mut log);

    let store = ActivationStore::open(temp.path().join("store")).expect("open activation store");
    let version_id = VersionId::new(version).expect("version id");
    let version_root = store.version_root(&version_id);
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&version_id),
        "{}",
        log.failure_hint()
    );
    assert_file_eq(
        version_root.join("share/agent-harbor/ah-lib/version"),
        "core-first-ah-lib\n",
        &log,
    );
    for tool in ["codex", "codex-acp", "claude-code-acp"] {
        assert_file_eq(
            version_root.join("bin").join(tool),
            &format!("#!/bin/sh\nprintf '{tool}:ai-second\\n'\n"),
            &log,
        );
    }
}

#[test]
fn native_linux_core_postinstall_activates_root_preseeded_by_ai_tools() {
    let mut log =
        TestLog::new("native_linux_core_postinstall_activates_root_preseeded_by_ai_tools");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    let version = "2026.05.27-preseed";

    stage_native_ai_tools_package_source(temp.path(), version, "ai-first");
    run_postinstall(&harness, temp.path(), version, &mut log);
    stage_native_package_source(temp.path(), version, "core-second", &mut log);
    run_postinstall(&harness, temp.path(), version, &mut log);

    let store = ActivationStore::open(temp.path().join("store")).expect("open activation store");
    let version_id = VersionId::new(version).expect("version id");
    let version_root = store.version_root(&version_id);
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&version_id),
        "{}",
        log.failure_hint()
    );
    assert!(
        version_root.join("bin/ah").is_file(),
        "core postinstall did not merge ah into AI-tools-preseeded root; {}",
        log.failure_hint()
    );
    assert_file_eq(
        version_root.join("bin/codex"),
        "#!/bin/sh\nprintf 'codex:ai-first\\n'\n",
        &log,
    );
}

#[test]
fn native_linux_postinstall_bootstraps_sanitized_package_environment() {
    let mut log = TestLog::new("native_linux_postinstall_bootstraps_sanitized_package_environment");
    let temp = TempDir::new().expect("tempdir");
    let version = "2026.05.27-sanitized";
    let source = temp.path().join("pkg").join(version);
    let env_probe = temp.path().join("postinstall-env.txt");
    fs::create_dir_all(source.join("bin")).expect("create package bin");
    write_postinstall_env_probe_executable(source.join("bin/ah"), &env_probe);

    run_postinstall_sanitized(temp.path(), &mut log);

    let output = fs::read_to_string(&env_probe)
        .unwrap_or_else(|error| panic!("read env probe: {error}; {}", log.failure_hint()));
    let home = env_probe_value(&output, "HOME")
        .unwrap_or_else(|| panic!("missing HOME in env probe; {}", log.failure_hint()));
    let user = env_probe_value(&output, "USER")
        .unwrap_or_else(|| panic!("missing USER in env probe; {}", log.failure_hint()));
    let logname = env_probe_value(&output, "LOGNAME")
        .unwrap_or_else(|| panic!("missing LOGNAME in env probe; {}", log.failure_hint()));
    let xdg_state_home = env_probe_value(&output, "XDG_STATE_HOME").unwrap_or_else(|| {
        panic!(
            "missing XDG_STATE_HOME in env probe; {}",
            log.failure_hint()
        )
    });
    assert!(
        !home.is_empty() && !user.is_empty(),
        "sanitized postinstall did not provide HOME/USER; output={output:?}; {}",
        log.failure_hint()
    );
    assert_eq!(
        logname,
        user,
        "sanitized postinstall did not align LOGNAME with USER; output={output:?}; {}",
        log.failure_hint()
    );
    assert_eq!(
        xdg_state_home,
        format!("{home}/.local/state"),
        "sanitized postinstall did not derive XDG_STATE_HOME from HOME; output={output:?}; {}",
        log.failure_hint()
    );
    assert!(
        output.contains("AH_ACTIVATION_STORE="),
        "env probe did not execute through postinstall activation; output={output:?}; {}",
        log.failure_hint()
    );
}

#[test]
fn native_linux_launcher_resolves_activation_store_current() {
    let mut log = TestLog::new("native_linux_launcher_resolves_activation_store_current");
    let temp = TempDir::new().expect("tempdir");
    let store_root = temp.path().join("store");
    let store = ActivationStore::open(&store_root).expect("open activation store");
    let version = VersionId::new("current-version").expect("version");
    let staged = store.stage_version(version.clone()).expect("stage version");
    write_env_probe_executable(staged.path().join("bin/ah"), "activated-current");
    staged.commit().expect("commit version");
    store.activate_version(&version).expect("activate current");
    let current_json =
        fs::read_to_string(store_root.join("current.json")).expect("read current.json");
    let version_root = store.version_root(&version);
    let symlink_runtime_root = fs::canonicalize(&version_root).expect("canonicalize version root");

    let fallback = temp.path().join("pkg/9999.99.99/bin/ah");
    write_executable(&fallback, "printf 'package-source-fallback\\n'\n");

    let launcher = copy_nfpm_launcher(temp.path());

    let output = Command::new(&launcher)
        .env("AH_ACTIVATION_STORE", &store_root)
        .env("AH_PACKAGE_SOURCE_ROOT", temp.path().join("pkg"))
        .reliable_output()
        .expect("run launcher through current.json while current symlink exists");
    assert_launcher_env_output(
        &mut log,
        "launcher_current_json_preferred_over_symlink",
        &output,
        &EnvProbeExpectation {
            payload: "activated-current",
            activation_store: &store_root,
            runtime_root: &version_root,
            runtime_root_channel: "native-linux",
            runtime_version: version.as_str(),
        },
    );

    fs::remove_file(store_root.join("current.json")).expect("remove current.json");
    let output = Command::new(&launcher)
        .env("AH_ACTIVATION_STORE", &store_root)
        .env("AH_PACKAGE_SOURCE_ROOT", temp.path().join("pkg"))
        .reliable_output()
        .expect("run launcher through current symlink only");
    assert_launcher_env_output(
        &mut log,
        "launcher_current_symlink_only",
        &output,
        &EnvProbeExpectation {
            payload: "activated-current",
            activation_store: &store_root,
            runtime_root: &symlink_runtime_root,
            runtime_root_channel: "native-linux",
            runtime_version: version.as_str(),
        },
    );

    fs::write(store_root.join("current.json"), current_json).expect("restore current.json");
    fs::remove_file(store_root.join("current")).expect("remove current symlink");
    let output = Command::new(&launcher)
        .env("AH_ACTIVATION_STORE", &store_root)
        .env("AH_PACKAGE_SOURCE_ROOT", temp.path().join("pkg"))
        .reliable_output()
        .expect("run launcher through current.json root");
    assert_launcher_env_output(
        &mut log,
        "launcher_current_json_only",
        &output,
        &EnvProbeExpectation {
            payload: "activated-current",
            activation_store: &store_root,
            runtime_root: &version_root,
            runtime_root_channel: "native-linux",
            runtime_version: version.as_str(),
        },
    );
}

#[test]
fn native_linux_launcher_exports_metadata_for_package_source_fallback() {
    let mut log =
        TestLog::new("native_linux_launcher_exports_metadata_for_package_source_fallback");
    let temp = TempDir::new().expect("tempdir");
    let store_root = temp.path().join("store");
    let package_root = temp.path().join("pkg");
    let payload_root = package_root.join("2026.05.27");
    write_env_probe_executable(payload_root.join("bin/ah"), "package-source-fallback");
    let launcher = copy_nfpm_launcher(temp.path());

    let output = Command::new(&launcher)
        .env("AH_ACTIVATION_STORE", &store_root)
        .env("AH_PACKAGE_SOURCE_ROOT", &package_root)
        .env("AH_RUNTIME_ROOT_CHANNEL", "pre-set-channel")
        .reliable_output()
        .expect("run launcher through package-source fallback");
    assert_launcher_env_output(
        &mut log,
        "launcher_package_source_fallback",
        &output,
        &EnvProbeExpectation {
            payload: "package-source-fallback",
            activation_store: &store_root,
            runtime_root: &payload_root,
            runtime_root_channel: "pre-set-channel",
            runtime_version: "2026.05.27",
        },
    );
}

#[test]
fn native_linux_upgrade_does_not_stop_daemon_or_runners() {
    let mut log = TestLog::new("native_linux_upgrade_does_not_stop_daemon_or_runners");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    stage_native_package_source(temp.path(), "1.0.0", "upgrade-old", &mut log);
    run_postinstall(&harness, temp.path(), "1.0.0", &mut log);
    clear_log(&harness.systemctl_log);

    let mut daemon = ChildGuard::spawn("daemon", &mut log);
    let mut runner = ChildGuard::spawn("runner", &mut log);
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let old = VersionId::new("1.0.0").expect("old version");
    let old_root = store.version_root(&old);
    store
        .write_live_reference(&LiveReference::activation_daemon(
            "native-linux-live-daemon",
            daemon.id(),
            old.clone(),
            old_root.join("bin/ah"),
        ))
        .expect("write daemon reference");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "native-linux-live-runner",
            runner.id(),
            old.clone(),
            old_root.join("share/agent-harbor/ah-lib"),
        ))
        .expect("write runner reference");

    run_preremove(&harness, &["upgrade"], &mut log);
    assert_log_lines_exactly(&harness.systemctl_log, &[], &log);

    stage_native_package_source(temp.path(), "1.1.0", "upgrade-new", &mut log);
    run_postinstall(&harness, temp.path(), "1.1.0", &mut log);

    assert_child_still_running(&mut daemon, &log);
    assert_child_still_running(&mut runner, &log);
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&VersionId::new("1.1.0").expect("new version")),
        "{}",
        log.failure_hint()
    );
    assert!(
        old_root.join("bin/ah").is_file()
            && store.live_references_dir().join("native-linux-live-runner.json").is_file(),
        "upgrade removed live old payloads or references; {}",
        log.failure_hint()
    );
}

#[test]
fn native_linux_final_remove_preserves_live_activation_payloads() {
    let mut log = TestLog::new("native_linux_final_remove_preserves_live_activation_payloads");
    let temp = TempDir::new().expect("tempdir");
    let harness = HookHarness::new(temp.path());
    stage_native_package_source(temp.path(), "2.0.0", "final-remove", &mut log);
    run_postinstall(&harness, temp.path(), "2.0.0", &mut log);
    clear_log(&harness.systemctl_log);

    let mut runner = ChildGuard::spawn("runner", &mut log);
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("2.0.0").expect("version");
    let version_root = store.version_root(&version);
    store
        .write_live_reference(&LiveReference::activation_runner(
            "native-linux-final-remove-runner",
            runner.id(),
            version.clone(),
            version_root.join("bin/ah"),
        ))
        .expect("write runner reference");

    run_preremove(&harness, &["remove"], &mut log);

    assert_log_lines_exactly(
        &harness.systemctl_log,
        &[
            "stop ah-fs-snapshots-daemon",
            "disable ah-fs-snapshots-daemon",
        ],
        &log,
    );
    assert_child_still_running(&mut runner, &log);
    assert!(
        version_root.join("bin/ah").is_file()
            && store
                .live_references_dir()
                .join("native-linux-final-remove-runner.json")
                .is_file(),
        "final removal deleted a live activation payload or reference; {}",
        log.failure_hint()
    );
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&version),
        "{}",
        log.failure_hint()
    );
}

struct HookHarness {
    fake_bin: PathBuf,
    fake_systemd: PathBuf,
    fake_systemd_service: PathBuf,
    systemctl_log: PathBuf,
}

impl HookHarness {
    fn new(root: &Path) -> Self {
        let fake_bin = root.join("bin");
        let fake_systemd = root.join("run-systemd-system");
        let fake_systemd_service = root.join("ah-fs-snapshots-daemon.service");
        let systemctl_log = root.join("systemctl.log");
        fs::create_dir_all(&fake_bin).expect("create fake bin");
        fs::create_dir_all(&fake_systemd).expect("create fake systemd runtime");
        fs::write(
            &fake_systemd_service,
            "[Service]\nExecStart=/usr/bin/ah-fs-snapshots-daemon\n",
        )
        .expect("create fake systemd service");
        fs::write(&systemctl_log, "").expect("create systemctl log");
        write_executable(
            fake_bin.join("systemctl"),
            "printf '%s\\n' \"$*\" >> \"$SYSTEMCTL_LOG\"\n",
        );
        Self {
            fake_bin,
            fake_systemd,
            fake_systemd_service,
            systemctl_log,
        }
    }
}

struct ChildGuard {
    label: &'static str,
    child: Child,
}

impl ChildGuard {
    fn spawn(label: &'static str, log: &mut TestLog) -> Self {
        let child = Command::new("sleep")
            .arg("300")
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {label}: {error}; {}", log.failure_hint()));
        writeln!(log.file, "{label}_pid={}", child.id()).expect("write child pid");
        Self { label, child }
    }

    fn id(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_child_still_running(child: &mut ChildGuard, log: &TestLog) {
    match child.child.try_wait().expect("check child status") {
        None => {}
        Some(status) => panic!(
            "{} exited during package hook with status {status}; {}",
            child.label,
            log.failure_hint()
        ),
    }
}

fn stage_native_package_source(root: &Path, version: &str, marker: &str, log: &mut TestLog) {
    let source = root.join("pkg").join(version);
    fs::create_dir_all(source.join("bin")).expect("create package bin");
    fs::create_dir_all(source.join("lib")).expect("create package lib");
    fs::create_dir_all(source.join("share/agent-harbor/ah-lib")).expect("create ah-lib");
    let real_ah = assert_cmd::cargo::cargo_bin("ah");
    fs::copy(&real_ah, source.join("bin/ah")).unwrap_or_else(|error| {
        panic!(
            "copy real ah from {}: {error}; {}",
            real_ah.display(),
            log.failure_hint()
        )
    });
    fs::set_permissions(source.join("bin/ah"), fs::Permissions::from_mode(0o755))
        .expect("chmod copied ah");
    write_executable(
        source.join("bin/agentharborfs-fuse"),
        &format!("printf '{marker}-agentharborfs-fuse\\n'\n"),
    );
    write_executable(
        source.join("bin/agentharborfs-daemon"),
        &format!("printf '{marker}-agentharborfs-daemon\\n'\n"),
    );
    fs::write(
        source.join("lib/libagentharborfs_interpose_shim.so"),
        format!("{marker}-agentharborfs-interpose-shim\n"),
    )
    .expect("write interpose shim marker");
    fs::write(
        source.join("share/agent-harbor/ah-lib/version"),
        format!("{marker}-ah-lib\n"),
    )
    .expect("write ah-lib marker");
}

fn stage_native_ai_tools_package_source(root: &Path, version: &str, marker: &str) {
    let source = root.join("pkg").join(version);
    fs::create_dir_all(source.join("bin")).expect("create AI tools package bin");
    fs::create_dir_all(source.join("lib/agent-harbor/claude-code-acp"))
        .expect("create claude-code-acp lib tree");
    for tool in ["codex", "codex-acp", "claude-code-acp"] {
        write_executable(
            source.join("bin").join(tool),
            &format!("printf '{tool}:{marker}\\n'\n"),
        );
    }
    fs::write(
        source.join("lib/agent-harbor/claude-code-acp/package-marker"),
        format!("{marker}-claude-code-acp\n"),
    )
    .expect("write claude-code-acp marker");
}

fn run_postinstall(harness: &HookHarness, root: &Path, version: &str, log: &mut TestLog) {
    run_hook(
        &repo_root().join("packaging/nfpm/scripts/postinstall.sh"),
        harness,
        root,
        &[("AH_NFPM_VERSION", version)],
        &["configure"],
        log,
    );
}

fn run_postinstall_sanitized(root: &Path, log: &mut TestLog) {
    let script = repo_root().join("packaging/nfpm/scripts/postinstall.sh");
    let output = Command::new("sh")
        .arg(&script)
        .arg("configure")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("AH_PACKAGE_SOURCE_ROOT", root.join("pkg"))
        .env("AH_ACTIVATION_STORE", root.join("store"))
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", root.join("missing-systemd"))
        .env(
            "AH_NFPM_SYSTEMD_SERVICE_FILE",
            root.join("missing-systemd-service"),
        )
        .reliable_output()
        .expect("run sanitized package hook");
    write_output(
        log,
        &format!("sanitized hook {}", script.display()),
        &output,
    );
    assert!(
        output.status.success(),
        "sanitized hook {} failed; {}",
        script.display(),
        log.failure_hint()
    );
}

fn run_preremove(harness: &HookHarness, arguments: &[&str], log: &mut TestLog) {
    run_hook(
        &repo_root().join("packaging/nfpm/scripts/preremove.sh"),
        harness,
        harness.systemctl_log.parent().expect("systemctl log parent"),
        &[],
        arguments,
        log,
    );
}

fn run_hook(
    script: &Path,
    harness: &HookHarness,
    root: &Path,
    extra_env: &[(&str, &str)],
    arguments: &[&str],
    log: &mut TestLog,
) {
    let mut command = Command::new("sh");
    command
        .arg(script)
        .args(arguments)
        .env(
            "PATH",
            format!(
                "{}:{}",
                harness.fake_bin.display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("SYSTEMCTL_LOG", &harness.systemctl_log)
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", &harness.fake_systemd)
        .env(
            "AH_NFPM_SYSTEMD_SERVICE_FILE",
            &harness.fake_systemd_service,
        )
        .env("AH_PACKAGE_SOURCE_ROOT", root.join("pkg"))
        .env("AH_ACTIVATION_STORE", root.join("store"))
        .env(
            "AH_NFPM_DAEMON_PID_FILE",
            root.join("run/missing-daemon.pid"),
        );
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.reliable_output().expect("run package hook");
    write_output(log, &format!("hook {}", script.display()), &output);
    assert!(
        output.status.success(),
        "hook {} {arguments:?} failed; {}",
        script.display(),
        log.failure_hint()
    );
}

fn write_executable(path: impl AsRef<Path>, body: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().expect("executable parent")).expect("create parent");
    fs::write(path, format!("#!/bin/sh\n{body}")).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod executable");
}

fn write_env_probe_executable(path: impl AsRef<Path>, payload: &str) {
    write_executable(
        path,
        &format!(
            "printf 'payload=%s\\n' '{payload}'\n\
             printf 'AH_ACTIVATION_STORE=%s\\n' \"$AH_ACTIVATION_STORE\"\n\
             printf 'AH_RUNTIME_ROOT=%s\\n' \"$AH_RUNTIME_ROOT\"\n\
             printf 'AH_RUNTIME_ROOT_CHANNEL=%s\\n' \"$AH_RUNTIME_ROOT_CHANNEL\"\n\
             printf 'AH_RUNTIME_VERSION=%s\\n' \"$AH_RUNTIME_VERSION\"\n\
             printf 'AH_DAEMON_PAYLOAD_VERSION=%s\\n' \"$AH_DAEMON_PAYLOAD_VERSION\"\n\
             printf 'AH_RUNNER_VERSION=%s\\n' \"$AH_RUNNER_VERSION\"\n"
        ),
    );
}

fn write_postinstall_env_probe_executable(path: impl AsRef<Path>, output: &Path) {
    let output = output.to_string_lossy();
    write_executable(
        path,
        &format!(
            "printf 'HOME=%s\\n' \"$HOME\" > '{output}'\n\
             printf 'USER=%s\\n' \"$USER\" >> '{output}'\n\
             printf 'LOGNAME=%s\\n' \"$LOGNAME\" >> '{output}'\n\
             printf 'XDG_STATE_HOME=%s\\n' \"$XDG_STATE_HOME\" >> '{output}'\n\
             printf 'AH_ACTIVATION_STORE=%s\\n' \"$AH_ACTIVATION_STORE\" >> '{output}'\n"
        ),
    );
}

fn copy_nfpm_launcher(root: &Path) -> PathBuf {
    let launcher = root.join("ah");
    fs::copy(
        repo_root().join("packaging/nfpm/launchers/agent-harbor-launcher"),
        &launcher,
    )
    .expect("copy launcher");
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).expect("chmod launcher");
    launcher
}

struct EnvProbeExpectation<'a> {
    payload: &'a str,
    activation_store: &'a Path,
    runtime_root: &'a Path,
    runtime_root_channel: &'a str,
    runtime_version: &'a str,
}

fn assert_launcher_env_output(
    log: &mut TestLog,
    label: &str,
    output: &std::process::Output,
    expected: &EnvProbeExpectation<'_>,
) {
    write_output(log, label, output);
    assert!(output.status.success(), "{}", log.failure_hint());
    let expected_stdout = format!(
        "payload={}\n\
         AH_ACTIVATION_STORE={}\n\
         AH_RUNTIME_ROOT={}\n\
         AH_RUNTIME_ROOT_CHANNEL={}\n\
         AH_RUNTIME_VERSION={}\n\
         AH_DAEMON_PAYLOAD_VERSION={}\n\
         AH_RUNNER_VERSION={}\n",
        expected.payload,
        expected.activation_store.display(),
        expected.runtime_root.display(),
        expected.runtime_root_channel,
        expected.runtime_version,
        expected.runtime_version,
        expected.runtime_version,
    );
    assert_eq!(
        String::from_utf8(output.stdout.clone()).expect("stdout utf8"),
        expected_stdout,
        "{}",
        log.failure_hint()
    );
}

fn assert_file_eq(path: impl AsRef<Path>, expected: &str, log: &TestLog) {
    let path = path.as_ref();
    let actual = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}; {}", path.display(), log.failure_hint()));
    assert_eq!(actual, expected, "{}", log.failure_hint());
}

fn env_probe_value<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    output.lines().find_map(|line| line.strip_prefix(&format!("{key}=")))
}

fn assert_current_json_root(path: impl AsRef<Path>, expected: &Path, log: &TestLog) {
    let path = path.as_ref();
    let current: Value = serde_json::from_str(&fs::read_to_string(path).unwrap_or_else(|error| {
        panic!("read {}: {error}; {}", path.display(), log.failure_hint())
    }))
    .unwrap_or_else(|error| panic!("parse current.json: {error}; {}", log.failure_hint()));
    assert_eq!(
        current["root"],
        expected.to_string_lossy().as_ref(),
        "{}",
        log.failure_hint()
    );
}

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

fn clear_log(path: &Path) {
    fs::write(path, "").expect("clear log");
}

fn write_output(log: &mut TestLog, label: &str, output: &std::process::Output) {
    writeln!(
        log.file,
        "{label} status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write command output");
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
        writeln!(file, "test_name={test_name}").expect("write test name");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full log: {}", self.path.display())
    }
}
