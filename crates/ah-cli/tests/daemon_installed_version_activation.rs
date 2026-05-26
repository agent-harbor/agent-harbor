// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_activation_store::{ActivationStore, LiveReference, VersionId};
use ah_cli::daemon::{DaemonSubcommands, InstalledVersionStorageMode};
use ah_cli::{Cli, Commands};
use clap::Parser;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn daemon_activate_installed_version_cli_parses_contract_flags() {
    let log = TestLog::new("daemon_activate_installed_version_cli_parses_contract_flags");
    let cli = Cli::try_parse_from([
        "ah",
        "daemon",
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

    let Commands::Daemon(args) = cli.command else {
        panic!("expected daemon command; {}", log.failure_hint());
    };
    let DaemonSubcommands::ActivateInstalledVersion(args) = args.command else {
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
            "daemon",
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
        .output()
        .expect("run old managed ah daemon activate-installed-version");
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
            "daemon",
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
        .output()
        .expect("run new managed ah daemon activate-installed-version");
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
fn daemon_activate_root_hidden_alias_remains_compatible() {
    let mut log = TestLog::new("daemon_activate_root_hidden_alias_remains_compatible");
    let help = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .args(["daemon", "--help"])
        .output()
        .expect("run ah daemon --help");
    write_output(&mut log, "help", &help);
    assert!(
        help.status.success(),
        "daemon help failed; {}",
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
            "daemon",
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
        .output()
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

#[test]
fn home_manager_module_orchestrates_nix_activate_installed_version() {
    let mut log = TestLog::new("home_manager_module_orchestrates_nix_activate_installed_version");
    let repo = repo_root();
    let module_path = repo.join("nix/home-manager-module.nix");
    let module_parse = Command::new("nix-instantiate")
        .arg("--parse")
        .arg(&module_path)
        .output()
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
        .output()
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
            && activation_script.contains("/nix/store/hash-agent-harbor/bin/ah daemon activate-installed-version")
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
        "/nix/store/hash-agent-harbor/bin/ah daemon serve",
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
        .output()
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
    assert!(
        packages.contains("export AH_RUNTIME_ROOT=")
            && packages.contains("export AH_BIN=")
            && packages.contains("--add-root")
            && packages.contains("AH_NIX_GC_ROOTS_DIR"),
        "agent-harbor Nix wrapper should own Nix-specific runtime-root orchestration; {}",
        log.failure_hint()
    );
    assert!(
        !packages.contains("daemon nix-activate"),
        "Nix package wrapper must not depend on a Nix-specific daemon command; {}",
        log.failure_hint()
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
  };
  pkgs = {
    stdenv.hostPlatform.isLinux = true;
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
    };
  };
  result = module { inherit config lib pkgs; };
in
{
  activation = result.config.home.activation.agentHarborActivateInstalledVersion;
  env = result.config.home.sessionVariables;
  service = result.config.systemd.user.services.agent-harbor;
}
"#;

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
            "daemon",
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
        .output()
        .expect("run ah daemon activate-installed-version");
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
    fs::read_to_string(repo_root().join(path)).expect("read repo file")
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
    let mut file = File::create(path)?;
    writeln!(file, "#!/bin/sh")?;
    writeln!(file, "case \"$1\" in --version) exit 0;; esac")?;
    writeln!(file, "exit 0")?;
    make_executable(path, &file)?;
    Ok(())
}

fn make_executable(path: &Path, file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = file.metadata()?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-cli");
        fs::create_dir_all(&log_dir).expect("create log dir");
        let path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create test log");
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full test log: {}", self.path.display())
    }
}
