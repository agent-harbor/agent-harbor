// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix tests verifying that `ah grok --non-interactive` reaches the Grok
//! binary under each user-facing sandbox mode.
//!
//! The cells use a fake Grok binary selected through `AH_GROK_BINARY`, so they
//! do not need real xAI credentials, network access, or a live Grok install.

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

/// Prepare a tiny git workspace usable as the `--cwd` for `ah grok`.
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

fn prepare_fake_grok() -> anyhow::Result<TempDir> {
    let dir = TempDir::new()?;
    let binary_path = dir.path().join(if cfg!(windows) { "grok.cmd" } else { "grok" });

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::write(
            &binary_path,
            r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
  echo "grok 0.2.73 (sandbox-shim)"
  exit 0
fi

echo "grok-sandbox-shim: OK"
printf 'ARGS='
for arg in "$@"; do
  printf '<%s>' "$arg"
done
printf '\n'
printf 'GROK_HOME=%s\n' "${GROK_HOME:-}"
printf 'XAI_API_KEY=%s\n' "${XAI_API_KEY:-}"
printf 'PWD=%s\n' "$(pwd)"
"#,
        )?;
        let mut permissions = fs::metadata(&binary_path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary_path, permissions)?;
    }

    #[cfg(windows)]
    {
        // NOTE(cmd): Two Windows batch subtleties are load-bearing here:
        //   1. `(sandbox-shim)` inside a parenthesised `if` block must have
        //      its parens escaped with `^` — otherwise the cmd.exe parser
        //      treats the inner `)` as the block terminator, which both
        //      truncates the `--version` output AND silently skips the tail
        //      of the file when the `if` branch is not taken.
        //   2. `%*` prints the concatenated raw command line ("-p \"test
        //      prompt\""), not each arg individually. The matrix cells and
        //      the contract self-check assert the `<-p><test prompt>` shape,
        //      so we walk the argument vector with `shift` and format each
        //      value ourselves under `EnableDelayedExpansion`.
        fs::write(
            &binary_path,
            r#"@echo off
if "%~1"=="--version" (
  echo grok 0.2.73 ^(sandbox-shim^)
  exit /b 0
)
echo grok-sandbox-shim: OK
setlocal EnableDelayedExpansion
set "ARGS_STR="
:collect
if "%~1"=="" goto after
set "ARGS_STR=!ARGS_STR!<%~1>"
shift
goto collect
:after
echo ARGS=!ARGS_STR!
echo GROK_HOME=%GROK_HOME%
echo XAI_API_KEY=%XAI_API_KEY%
echo PWD=%CD%
endlocal
"#,
        )?;
    }

    Ok(dir)
}

fn fake_grok_binary(fake_dir: &TempDir) -> PathBuf {
    fake_dir.path().join(if cfg!(windows) { "grok.cmd" } else { "grok" })
}

/// Identifier for the columns of the sandbox-mode matrix.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
enum SandboxMode {
    /// Default: `ah grok` with no extra sandbox flags.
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
    let log_dir = repo_root.join("target").join("test-logs").join("grok-sandbox-modes");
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
    let fake_grok = prepare_fake_grok().expect("prepare fake grok");
    let fake_grok_binary = fake_grok_binary(&fake_grok);
    let home_dir = TempDir::new().expect("temp HOME");
    let log_path = unique_log_path(test_name).expect("unique log path");

    let output = Command::new(&ah_bin)
        .arg("grok")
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
        .arg("--llm-api")
        .arg("http://127.0.0.1:9/v1")
        .arg("--llm-api-key")
        .arg("xai-test-key")
        .args(mode.flags())
        .arg("test prompt")
        .env("AH_GROK_BINARY", &fake_grok_binary)
        .env("HOME", home_dir.path())
        // `--home-isolation host` resolves the home from the passwd database,
        // not `$HOME`; without this the Grok launcher wrote this cell's
        // `--llm-api` endpoint into the developer's real `~/.grok/config.toml`.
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
        "cell (grok, {}) exited with status {:?}. {}\nstdout:\n{}\nstderr:\n{}",
        mode.label(),
        output.status,
        log_suffix,
        stdout,
        stderr,
    );
    assert!(
        stdout.contains("grok-sandbox-shim: OK"),
        "cell (grok, {}) succeeded but did not execute fake Grok. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
    assert!(
        stdout.contains("ARGS=<-p><test prompt>") || stdout.contains("ARGS=<--single>"),
        "cell (grok, {}) should invoke Grok in headless mode. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
    assert!(
        stdout.contains("GROK_HOME=") && stdout.contains(".grok"),
        "cell (grok, {}) should set an isolated GROK_HOME. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
    assert!(
        stdout.contains("XAI_API_KEY=xai-test-key"),
        "cell (grok, {}) should pass the configured xAI API key. {}\nstdout:\n{}",
        mode.label(),
        log_suffix,
        stdout,
    );
}

#[cfg(unix)]
#[test]
fn cell_grok_default_sandbox() {
    run_cell("cell_grok_default_sandbox", SandboxMode::Default);
}

#[cfg(unix)]
#[test]
fn cell_grok_no_sandbox() {
    run_cell("cell_grok_no_sandbox", SandboxMode::NoSandbox);
}

#[cfg(unix)]
#[test]
fn cell_grok_allow_network() {
    run_cell("cell_grok_allow_network", SandboxMode::AllowNetwork);
}

#[test]
fn fake_grok_contract_self_check() {
    let fake_grok = prepare_fake_grok().expect("prepare fake grok");
    let fake_grok_binary = fake_grok_binary(&fake_grok);
    let log_path = unique_log_path("fake_grok_contract_self_check").expect("unique log path");

    let version = Command::new(&fake_grok_binary)
        .arg("--version")
        .reliable_output()
        .expect("run fake grok --version");

    let launch = Command::new(&fake_grok_binary)
        .arg("-p")
        .arg("test prompt")
        .env("GROK_HOME", "/tmp/fake-grok-home")
        .env("XAI_API_KEY", "xai-test-key")
        .reliable_output()
        .expect("run fake grok launch");
    write_named_log(&log_path, &[("version", &version), ("launch", &launch)])
        .expect("write command log");
    let log_suffix = log_failure_suffix(&log_path);
    assert!(
        version.status.success(),
        "fake Grok --version must exit successfully. {log_suffix}"
    );
    assert!(
        String::from_utf8_lossy(&version.stdout).contains("grok 0.2.73"),
        "fake Grok --version must look like the real Grok CLI version output. {log_suffix}"
    );

    let stdout = String::from_utf8_lossy(&launch.stdout);
    assert!(
        launch.status.success(),
        "fake Grok launch must exit successfully. {log_suffix}"
    );
    assert!(
        stdout.contains("grok-sandbox-shim: OK")
            && stdout.contains("ARGS=<-p><test prompt>")
            && stdout.contains("GROK_HOME=/tmp/fake-grok-home")
            && stdout.contains("XAI_API_KEY=xai-test-key"),
        "fake Grok launch must expose the contract asserted by the matrix cells. {log_suffix}\nstdout:\n{stdout}"
    );
}
