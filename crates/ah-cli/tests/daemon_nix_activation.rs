// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_cli::daemon::DaemonSubcommands;
use ah_cli::{Cli, Commands};
use clap::Parser;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn daemon_activate_root_cli_parses_contract_flags() {
    let log = TestLog::new("daemon_activate_root_cli_parses_contract_flags");
    let cli = Cli::try_parse_from([
        "ah",
        "daemon",
        "activate-root",
        "--runtime-root",
        "/nix/store/hash-agent-harbor",
        "--activation-store",
        "/home/test/.local/state/agent-harbor/activation-store",
        "--runtime-channel",
        "nix",
        "--runtime-gc-root",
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
    let DaemonSubcommands::ActivateRoot(args) = args.command else {
        panic!("expected activate-root subcommand; {}", log.failure_hint());
    };
    assert_eq!(
        args.runtime_root,
        PathBuf::from("/nix/store/hash-agent-harbor"),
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
        args.runtime_gc_root,
        Some(PathBuf::from(
            "/home/test/.local/state/agent-harbor/nix-gcroots/daemon-hash"
        )),
        "{}",
        log.failure_hint()
    );
}

#[test]
fn daemon_activate_root_updates_current_root_without_old_daemon() {
    let mut log = TestLog::new("daemon_activate_root_updates_current_root_without_old_daemon");
    let temp = TempDir::new().expect("tempdir");
    let package_root = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let gc_roots_dir = temp.path().join("state/agent-harbor/nix-gcroots");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(package_root.join("bin")).expect("create fake package root");
    create_executable_file(&package_root.join("bin/ah")).expect("create fake ah binary");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let output = Command::new(ah)
        .args([
            "daemon",
            "activate-root",
            "--runtime-root",
            package_root.to_str().expect("package root utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .output()
        .expect("run ah daemon activate-root");
    writeln!(
        log.file,
        "status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write command output");
    assert!(
        output.status.success(),
        "activate-root failed; {}",
        log.failure_hint()
    );

    let current_json =
        fs::read_to_string(activation_store.join("current.json")).expect("read current.json");
    assert!(
        current_json.contains("\"source\": {")
            && current_json.contains("\"immutable_package_root\"")
            && current_json.contains("\"channel\": \"nix\""),
        "current.json did not record an immutable package root: {current_json}; {}",
        log.failure_hint()
    );
    assert!(
        current_json.contains(package_root.to_string_lossy().as_ref()),
        "current.json did not record package root {}: {current_json}; {}",
        package_root.display(),
        log.failure_hint()
    );
    assert!(
        !gc_roots_dir.exists(),
        "activation without a live daemon should not create live GC roots; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_activate_root_rejects_invalid_runtime_root_without_changing_current() {
    let mut log =
        TestLog::new("daemon_activate_root_rejects_invalid_runtime_root_without_changing_current");
    let temp = TempDir::new().expect("tempdir");
    let valid_package_root = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let invalid_package_root = temp.path().join("nix/store/hash-agent-harbor-0.3.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(valid_package_root.join("bin")).expect("create valid package root");
    create_executable_file(&valid_package_root.join("bin/ah")).expect("create fake ah binary");
    fs::create_dir_all(invalid_package_root.join("bin")).expect("create invalid package root");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let valid_output = Command::new(Path::new(ah))
        .args([
            "daemon",
            "activate-root",
            "--runtime-root",
            valid_package_root.to_str().expect("valid package root utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .output()
        .expect("run valid ah daemon activate-root");
    writeln!(
        log.file,
        "valid_status={} valid_stdout={} valid_stderr={}",
        valid_output.status,
        String::from_utf8_lossy(&valid_output.stdout),
        String::from_utf8_lossy(&valid_output.stderr)
    )
    .expect("write valid command output");
    assert!(
        valid_output.status.success(),
        "valid activate-root failed; {}",
        log.failure_hint()
    );
    let before = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json before invalid activation");

    let invalid_output = Command::new(ah)
        .args([
            "daemon",
            "activate-root",
            "--runtime-root",
            invalid_package_root.to_str().expect("invalid package root utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .output()
        .expect("run invalid ah daemon activate-root");
    writeln!(
        log.file,
        "invalid_status={} invalid_stdout={} invalid_stderr={}",
        invalid_output.status,
        String::from_utf8_lossy(&invalid_output.stdout),
        String::from_utf8_lossy(&invalid_output.stderr)
    )
    .expect("write invalid command output");
    assert!(
        !invalid_output.status.success(),
        "invalid package root should fail; {}",
        log.failure_hint()
    );
    assert!(
        String::from_utf8_lossy(&invalid_output.stderr).contains("runtime daemon binary"),
        "invalid runtime root should explain missing daemon binary; {}",
        log.failure_hint()
    );
    let after = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json after invalid activation");
    assert_eq!(
        after,
        before,
        "invalid package root changed current.json; {}",
        log.failure_hint()
    );
    assert!(
        after.contains(valid_package_root.to_string_lossy().as_ref())
            && !after.contains(invalid_package_root.to_string_lossy().as_ref()),
        "current.json should still point at valid package root: {after}; {}",
        log.failure_hint()
    );
}

#[test]
fn daemon_activate_root_rejects_unrunnable_daemon_binary_without_changing_current() {
    let mut log = TestLog::new(
        "daemon_activate_root_rejects_unrunnable_daemon_binary_without_changing_current",
    );
    let temp = TempDir::new().expect("tempdir");
    let valid_package_root = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    let invalid_package_root = temp.path().join("nix/store/hash-agent-harbor-0.3.0");
    let activation_store = temp.path().join("state/agent-harbor/activation-store");
    let pid_file = temp.path().join("run/daemon.pid");
    fs::create_dir_all(valid_package_root.join("bin")).expect("create valid package root");
    create_executable_file(&valid_package_root.join("bin/ah")).expect("create fake ah binary");
    fs::create_dir_all(invalid_package_root.join("bin")).expect("create invalid package root");
    create_executable_text_without_shebang(&invalid_package_root.join("bin/ah"))
        .expect("create unrunnable fake ah");

    let ah = assert_cmd::cargo::cargo_bin!("ah");
    let valid_output = Command::new(Path::new(ah))
        .args([
            "daemon",
            "activate-root",
            "--runtime-root",
            valid_package_root.to_str().expect("valid package root utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .output()
        .expect("run valid ah daemon activate-root");
    writeln!(
        log.file,
        "valid_status={} valid_stdout={} valid_stderr={}",
        valid_output.status,
        String::from_utf8_lossy(&valid_output.stdout),
        String::from_utf8_lossy(&valid_output.stderr)
    )
    .expect("write valid command output");
    assert!(
        valid_output.status.success(),
        "valid activate-root failed; {}",
        log.failure_hint()
    );
    let before = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json before invalid activation");

    let invalid_output = Command::new(ah)
        .args([
            "daemon",
            "activate-root",
            "--runtime-root",
            invalid_package_root.to_str().expect("invalid package root utf8"),
            "--activation-store",
            activation_store.to_str().expect("activation store utf8"),
            "--runtime-channel",
            "nix",
            "--pid-file",
            pid_file.to_str().expect("pid file utf8"),
        ])
        .output()
        .expect("run invalid ah daemon activate-root");
    writeln!(
        log.file,
        "invalid_status={} invalid_stdout={} invalid_stderr={}",
        invalid_output.status,
        String::from_utf8_lossy(&invalid_output.stdout),
        String::from_utf8_lossy(&invalid_output.stderr)
    )
    .expect("write invalid command output");
    assert!(
        !invalid_output.status.success(),
        "unrunnable package root should fail; {}",
        log.failure_hint()
    );
    assert!(
        String::from_utf8_lossy(&invalid_output.stderr).contains("--version"),
        "unrunnable package root should fail during binary probe; {}",
        log.failure_hint()
    );
    let after = fs::read_to_string(activation_store.join("current.json"))
        .expect("read current.json after invalid activation");
    assert_eq!(
        after,
        before,
        "unrunnable package root changed current.json; {}",
        log.failure_hint()
    );
    assert!(
        after.contains(valid_package_root.to_string_lossy().as_ref())
            && !after.contains(invalid_package_root.to_string_lossy().as_ref()),
        "current.json should still point at valid package root: {after}; {}",
        log.failure_hint()
    );
}

#[test]
fn home_manager_module_orchestrates_nix_activation_and_disables_restart_if_changed() {
    let mut log = TestLog::new(
        "home_manager_module_orchestrates_nix_activation_and_disables_restart_if_changed",
    );
    let repo = repo_root();
    let module_path = repo.join("nix/home-manager-module.nix");
    let module_parse = Command::new("nix-instantiate")
        .arg("--parse")
        .arg(&module_path)
        .output()
        .expect("run nix-instantiate --parse on home-manager module");
    writeln!(
        log.file,
        "module_parse_status={} stdout={} stderr={}",
        module_parse.status,
        String::from_utf8_lossy(&module_parse.stdout),
        String::from_utf8_lossy(&module_parse.stderr)
    )
    .expect("write module parse output");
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
    writeln!(
        log.file,
        "eval_status={} stdout={} stderr={}",
        eval.status,
        String::from_utf8_lossy(&eval.stdout),
        String::from_utf8_lossy(&eval.stderr)
    )
    .expect("write eval output");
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
            && activation_script.contains("/nix/store/hash-agent-harbor/bin/ah daemon activate-root")
            && activation_script.contains("--runtime-root /nix/store/hash-agent-harbor")
            && activation_script.contains("--runtime-channel nix")
            && activation_script.contains("--activation-store /tmp/ah-state/activation-store")
            && activation_script
                .contains("--runtime-gc-root /tmp/ah-state/nix-gcroots/daemon-hash-agent-harbor")
            && activation_script.contains("export AH_RUNTIME_ROOT=/nix/store/hash-agent-harbor")
            && activation_script.contains("export AH_RUNTIME_ROOT_CHANNEL=nix")
            && activation_script
                .contains("export AH_NIX_STORE_BIN=/nix/store/hash-nix/bin/nix-store"),
        "activation script does not create the Nix root and call activate-root with expected roots: {activation_script}; {}",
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
    writeln!(
        log.file,
        "exports_parse_status={} stdout={} stderr={}",
        exports_parse.status,
        String::from_utf8_lossy(&exports_parse.stdout),
        String::from_utf8_lossy(&exports_parse.stderr)
    )
    .expect("write exports parse output");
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
  activation = result.config.home.activation.agentHarborActivateRoot;
  env = result.config.home.sessionVariables;
  service = result.config.systemd.user.services.agent-harbor;
}
"#;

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

fn create_executable_text_without_shebang(path: &Path) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    writeln!(file, "not a runnable script")?;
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
