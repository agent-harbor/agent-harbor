// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix tests verifying that `ah zcode --non-interactive` reaches the ZCode
//! binary under each user-facing sandbox mode (ZCode campaign M13).
//!
//! The cells use a fake ZCode binary selected through `AH_ZCODE_BINARY`, so
//! they need no Z.ai account, network access or ZCode build. The fake prints
//! the argv and the data-root variables the adapter sets, which is what the
//! cells check: a headless `--prompt` turn in `yolo` mode whose data root is
//! the launch home.

use ah_process_output::ReliableOutput;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use agent_matrix_sandbox_modes::resolve_ah_bin;
use tempfile::TempDir;

/// Prepare a tiny git workspace usable as the `--cwd` for `ah zcode`.
#[cfg(unix)]
fn prepare_workspace() -> anyhow::Result<TempDir> {
    let dir = TempDir::new()?;
    let path = dir.path();
    let run = |args: &[&str]| -> anyhow::Result<()> {
        let status = Command::new("git").args(args).current_dir(path).status()?;
        anyhow::ensure!(status.success(), "git {:?} failed", args);
        Ok(())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "matrix@example.test"])?;
    run(&["config", "user.name", "matrix"])?;
    fs::write(path.join("README.md"), "hello\n")?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "init"])?;
    Ok(dir)
}

fn prepare_fake_zcode() -> anyhow::Result<TempDir> {
    let dir = TempDir::new()?;
    let binary_path = fake_zcode_binary(&dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // `zcode --version` prints the bare CLI version (0.18.0 for tag
        // v4.0.0), which the adapter's version check parses.
        fs::write(
            &binary_path,
            r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
  echo "0.18.0"
  exit 0
fi

echo "zcode-sandbox-shim: OK"
printf 'ARGS='
for arg in "$@"; do
  printf '<%s>' "$arg"
done
printf '\n'
printf 'HOME=%s\n' "${HOME:-}"
printf 'ZCODE_DATA_BASE_DIR=%s\n' "${ZCODE_DATA_BASE_DIR:-}"
printf 'PWD=%s\n' "$(pwd)"
"#,
        )?;
        let mut permissions = fs::metadata(&binary_path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary_path, permissions)?;
    }

    #[cfg(windows)]
    {
        // The cmd.exe subtleties are those of `grok_sandbox_modes.rs`: each
        // argument is formatted on its own under delayed expansion.
        fs::write(
            &binary_path,
            r#"@echo off
if "%~1"=="--version" (
  echo 0.18.0
  exit /b 0
)
echo zcode-sandbox-shim: OK
setlocal EnableDelayedExpansion
set "ARGS_STR="
:collect
if "%~1"=="" goto after
set "ARGS_STR=!ARGS_STR!<%~1>"
shift
goto collect
:after
echo ARGS=!ARGS_STR!
echo HOME=%HOME%
echo ZCODE_DATA_BASE_DIR=%ZCODE_DATA_BASE_DIR%
echo PWD=%CD%
endlocal
"#,
        )?;
    }

    Ok(dir)
}

fn fake_zcode_binary(fake_dir: &TempDir) -> PathBuf {
    fake_dir.path().join(if cfg!(windows) { "zcode.cmd" } else { "zcode" })
}

/// The value the fake printed for `name` (`<name>=<value>` on its own line).
fn printed<'a>(stdout: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    stdout.lines().find_map(|line| line.strip_prefix(prefix.as_str()))
}

/// Identifier for the columns of the sandbox-mode matrix.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
enum SandboxMode {
    /// Default: `ah zcode` with no extra sandbox flags.
    Default,
    /// `--no-sandbox`: agent runs directly on the host. Used as a control.
    NoSandbox,
    /// `--allow-network true`: sandbox on, network allowed.
    AllowNetwork,
}

#[cfg(unix)]
impl SandboxMode {
    fn flags(self) -> &'static [&'static str] {
        match self {
            SandboxMode::Default => &[],
            SandboxMode::NoSandbox => &["--no-sandbox"],
            SandboxMode::AllowNetwork => &["--allow-network", "true"],
        }
    }

    fn label(self) -> &'static str {
        match self {
            SandboxMode::Default => "default",
            SandboxMode::NoSandbox => "no-sandbox",
            SandboxMode::AllowNetwork => "allow-network",
        }
    }
}

fn unique_log_path(test_name: &str) -> anyhow::Result<PathBuf> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let log_dir = repo_root.join("target").join("test-logs").join("zcode-sandbox-modes");
    fs::create_dir_all(&log_dir)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    Ok(log_dir.join(format!("{}-{}-{now}.log", test_name, std::process::id())))
}

#[cfg(unix)]
fn write_log(path: &Path, output: &Output) -> anyhow::Result<()> {
    write_named_log(path, &[("command", output)])
}

fn write_named_log(path: &Path, outputs: &[(&str, &Output)]) -> anyhow::Result<()> {
    let mut body = String::new();
    for (name, output) in outputs {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        body.push_str(&format!(
            "command: {name}\nstatus: {:?}\n----- stdout -----\n{}\n----- stderr -----\n{}\n",
            output.status, stdout, stderr
        ));
    }
    fs::write(path, body)?;
    Ok(())
}

fn log_failure_suffix(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("Full command log: {} ({} bytes)", path.display(), size)
}

#[cfg(unix)]
fn run_cell(test_name: &str, mode: SandboxMode) {
    let ah_bin = resolve_ah_bin();
    assert!(
        ah_bin.exists(),
        "ah binary missing at {:?}; run `cargo build -p ah-cli --bin ah` first",
        ah_bin,
    );

    let workspace = prepare_workspace().expect("prepare workspace");
    let workspace_path = workspace.path().to_path_buf();
    let fake_zcode = prepare_fake_zcode().expect("prepare fake zcode");
    let fake_zcode_binary = fake_zcode_binary(&fake_zcode);
    let home_dir = TempDir::new().expect("temp HOME");
    let log_path = unique_log_path(test_name).expect("unique log path");

    // No `--llm-api`: ZCode reads its endpoint only from the home's
    // `provider_config.json`, which the adapter refuses to write into the
    // caller's own home (`--home-isolation host`).
    let output = Command::new(&ah_bin)
        .arg("zcode")
        .arg("--non-interactive")
        .arg("--no-viewer")
        .arg("--no-record")
        .arg("--no-monitoring")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--cwd")
        .arg(&workspace_path)
        .arg("--home-isolation")
        .arg("host")
        .arg("--fs-snapshots")
        .arg("git")
        .args(mode.flags())
        .arg("test prompt")
        .env("AH_ZCODE_BINARY", &fake_zcode_binary)
        .env("HOME", home_dir.path())
        // `--home-isolation host` resolves the home from the passwd
        // database, not `$HOME`; this keeps the cell out of the developer's
        // real home.
        .env("_AH_TEST_HOME", home_dir.path())
        .env("NO_COLOR", "1")
        .reliable_output()
        .unwrap_or_else(|err| panic!("failed to spawn {:?}: {}", ah_bin, err));

    write_log(&log_path, &output).expect("write command log");
    let log_suffix = log_failure_suffix(&log_path);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "cell (zcode, {}) exited with status {:?}. {}\nstdout:\n{}\nstderr:\n{}",
        mode.label(),
        output.status,
        log_suffix,
        stdout,
        stderr,
    );
    assert!(
        stdout.contains("zcode-sandbox-shim: OK"),
        "cell (zcode, {}) succeeded but did not execute fake ZCode. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
    assert!(
        stdout.contains("<--prompt><test prompt>") && stdout.contains("<--mode><yolo>"),
        "cell (zcode, {}) should run a headless yolo turn. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
    let home = printed(&stdout, "HOME").unwrap_or_default();
    let data_root = printed(&stdout, "ZCODE_DATA_BASE_DIR").unwrap_or_default();
    assert!(
        !data_root.is_empty() && data_root == home,
        "cell (zcode, {}) should point ZCode's data root at the launch home \
         (HOME={home:?}, ZCODE_DATA_BASE_DIR={data_root:?}). {}",
        mode.label(),
        log_suffix,
    );
}

#[cfg(unix)]
#[test]
fn cell_zcode_default_sandbox() {
    run_cell("cell_zcode_default_sandbox", SandboxMode::Default);
}

#[cfg(unix)]
#[test]
fn cell_zcode_no_sandbox() {
    run_cell("cell_zcode_no_sandbox", SandboxMode::NoSandbox);
}

#[cfg(unix)]
#[test]
fn cell_zcode_allow_network() {
    run_cell("cell_zcode_allow_network", SandboxMode::AllowNetwork);
}

#[test]
fn fake_zcode_contract_self_check() {
    let fake_zcode = prepare_fake_zcode().expect("prepare fake zcode");
    let fake_zcode_binary = fake_zcode_binary(&fake_zcode);
    let log_path = unique_log_path("fake_zcode_contract_self_check").expect("unique log path");

    let version = Command::new(&fake_zcode_binary)
        .arg("--version")
        .reliable_output()
        .expect("run fake zcode --version");
    let launch = Command::new(&fake_zcode_binary)
        .args(["--prompt", "test prompt", "--mode", "yolo"])
        .env("HOME", "/tmp/fake-zcode-home")
        .env("ZCODE_DATA_BASE_DIR", "/tmp/fake-zcode-home")
        .reliable_output()
        .expect("run fake zcode launch");
    write_named_log(&log_path, &[("version", &version), ("launch", &launch)])
        .expect("write command log");
    let log_suffix = log_failure_suffix(&log_path);
    assert!(
        version.status.success() && String::from_utf8_lossy(&version.stdout).trim() == "0.18.0",
        "fake ZCode --version must print a bare version, as the CLI does. {log_suffix}"
    );
    let stdout = String::from_utf8_lossy(&launch.stdout);
    assert!(
        launch.status.success()
            && stdout.contains("zcode-sandbox-shim: OK")
            && stdout.contains("ARGS=<--prompt><test prompt><--mode><yolo>")
            && printed(&stdout, "ZCODE_DATA_BASE_DIR") == Some("/tmp/fake-zcode-home"),
        "fake ZCode launch must expose the contract the matrix cells check. {log_suffix}\nstdout:\n{stdout}"
    );
}
