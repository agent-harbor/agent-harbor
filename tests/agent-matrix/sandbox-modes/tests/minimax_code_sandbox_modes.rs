// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix tests verifying that `ah minimax-code --non-interactive` reaches the
//! MiniMax Code binary under each user-facing sandbox mode (MiniMax Code
//! campaign M13).
//!
//! The cells use a fake `mcode` selected through `AH_MCODE_BINARY`, so they do
//! not need a MiniMax key, network access, or a live MiniMax Code install.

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

/// Prepare a tiny git workspace usable as the `--cwd` for `ah minimax-code`.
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

fn prepare_fake_mcode() -> anyhow::Result<TempDir> {
    // Under Cargo's per-target scratch directory, not the system temp dir:
    // the sandbox gives the agent a private `/tmp`, so a fake binary in a
    // `TMPDIR` below `/tmp` (a nix shell's, for one) is not there to run.
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let binary_path = fake_mcode_binary(&dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // `mcode --version` prints the bare package version (commander.js),
        // which is all the adapter's strict version parser accepts. A turn
        // echoes its argv, its data directory, and the `baseURL` the adapter
        // wrote into that directory's `config.yaml` for `--llm-api`.
        fs::write(
            &binary_path,
            r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
  echo "0.7.6"
  exit 0
fi

echo "mcode-sandbox-shim: OK"
printf 'ARGS='
for arg in "$@"; do
  printf '<%s>' "$arg"
done
printf '\n'
printf 'MINIMAX_DATA_DIR=%s\n' "${MINIMAX_DATA_DIR:-}"
if [ -f "${MINIMAX_DATA_DIR:-/nonexistent}/config.yaml" ]; then
  grep -o 'baseURL: .*' "$MINIMAX_DATA_DIR/config.yaml" | sed 's/^/CONFIG_/'
fi
"#,
        )?;
        let mut permissions = fs::metadata(&binary_path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary_path, permissions)?;
    }

    #[cfg(windows)]
    {
        // `^` escapes the parentheses cmd.exe would otherwise read as block
        // delimiters; see grok_sandbox_modes.rs for the full rationale.
        fs::write(
            &binary_path,
            r#"@echo off
if "%~1"=="--version" (
  echo 0.7.6
  exit /b 0
)
echo mcode-sandbox-shim: OK
setlocal EnableDelayedExpansion
set "ARGS_STR="
:collect
if "%~1"=="" goto after
set "ARGS_STR=!ARGS_STR!<%~1>"
shift
goto collect
:after
echo ARGS=!ARGS_STR!
echo MINIMAX_DATA_DIR=%MINIMAX_DATA_DIR%
endlocal
"#,
        )?;
    }

    Ok(dir)
}

fn fake_mcode_binary(fake_dir: &TempDir) -> PathBuf {
    fake_dir.path().join(if cfg!(windows) { "mcode.cmd" } else { "mcode" })
}

/// Identifier for the columns of the sandbox-mode matrix.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
enum SandboxMode {
    /// Default: `ah minimax-code` with no extra sandbox flags.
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
    let log_dir = repo_root.join("target").join("test-logs").join("minimax-code-sandbox-modes");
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
    let fake_mcode = prepare_fake_mcode().expect("prepare fake mcode");
    let fake_mcode_binary = fake_mcode_binary(&fake_mcode);
    let home_dir = TempDir::new().expect("temp HOME");
    let ah_home = TempDir::new().expect("temp AH_HOME");
    let log_path = unique_log_path(test_name).expect("unique log path");

    let output = Command::new(&ah_bin)
        .arg("minimax-code")
        .arg("--non-interactive")
        .arg("--no-viewer")
        .arg("--no-record")
        .arg("--no-monitoring")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--cwd")
        .arg(&workspace_path)
        .arg("--fs-snapshots")
        .arg("git")
        .arg("--llm-api")
        .arg("http://127.0.0.1:9")
        .arg("--llm-api-key")
        .arg("minimax-test-key")
        .args(mode.flags())
        .arg("test prompt")
        .env("AH_MCODE_BINARY", &fake_mcode_binary)
        // The default `--home-isolation isolated`: MiniMax Code reads its
        // endpoint only from `config.yaml`, so the adapter refuses to route a
        // launch that uses the caller's own home (`host`). The managed home is
        // created under this cell's own AH_HOME, and the caller's HOME is a
        // temp dir too, so nothing reaches the developer's real `~/.minimax`.
        .env("HOME", home_dir.path())
        .env("_AH_TEST_HOME", home_dir.path())
        .env("AH_HOME", ah_home.path())
        .env_remove("MINIMAX_DATA_DIR")
        .env_remove("MCODE_PROVIDER_API_KEY")
        .env("NO_COLOR", "1")
        .reliable_output()
        .unwrap_or_else(|err| panic!("failed to spawn {:?}: {}", ah_bin, err));

    write_log(&log_path, &output).expect("write command log");
    let log_suffix = log_failure_suffix(&log_path);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let label = mode.label();

    assert!(
        output.status.success(),
        "cell (minimax-code, {label}) exited with status {:?}. {log_suffix}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status,
    );
    assert!(
        stdout.contains("mcode-sandbox-shim: OK"),
        "cell (minimax-code, {label}) succeeded but did not execute fake mcode. {log_suffix}\nstdout:\n{stdout}",
    );
    assert!(
        // The prompt is the last argument, after `--`; Agent Harbor may
        // prepend its own instructions to it (the session-report preamble).
        stdout.contains("ARGS=<exec><--cwd>")
            && stdout.contains("<--permission>")
            && stdout.contains("test prompt>\n"),
        "cell (minimax-code, {label}) should run a headless `mcode exec` turn. {log_suffix}\nstdout:\n{stdout}",
    );
    let data_dir = stdout
        .lines()
        .find_map(|line| line.strip_prefix("MINIMAX_DATA_DIR="))
        .unwrap_or_default();
    let callers_own = home_dir.path().join(".minimax");
    assert!(
        data_dir.ends_with("/.minimax") && Path::new(data_dir) != callers_own,
        "cell (minimax-code, {label}) should point MINIMAX_DATA_DIR at the isolated launch home's \
         .minimax, not the caller's {callers_own:?}. {log_suffix}\nstdout:\n{stdout}",
    );
    // A sandboxed launch reaches a loopback `--llm-api` at the slirp host
    // address (`sandbox_reachable_llm_api` in ah-cli's agent start).
    let endpoint_host = match mode {
        SandboxMode::NoSandbox => "127.0.0.1",
        SandboxMode::Default | SandboxMode::AllowNetwork => "10.0.2.2",
    };
    assert!(
        stdout.contains(&format!("CONFIG_baseURL: http://{endpoint_host}:9")),
        "cell (minimax-code, {label}) should route the custom provider to --llm-api \
         (at {endpoint_host}). {log_suffix}\nstdout:\n{stdout}",
    );
}

#[cfg(unix)]
#[test]
fn cell_minimax_code_default_sandbox() {
    run_cell("cell_minimax_code_default_sandbox", SandboxMode::Default);
}

#[cfg(unix)]
#[test]
fn cell_minimax_code_no_sandbox() {
    run_cell("cell_minimax_code_no_sandbox", SandboxMode::NoSandbox);
}

#[cfg(unix)]
#[test]
fn cell_minimax_code_allow_network() {
    run_cell("cell_minimax_code_allow_network", SandboxMode::AllowNetwork);
}

#[test]
fn fake_mcode_contract_self_check() {
    let fake_mcode = prepare_fake_mcode().expect("prepare fake mcode");
    let fake_mcode_binary = fake_mcode_binary(&fake_mcode);
    let log_path = unique_log_path("fake_mcode_contract_self_check").expect("unique log path");

    let version = Command::new(&fake_mcode_binary)
        .arg("--version")
        .reliable_output()
        .expect("run fake mcode --version");
    let launch = Command::new(&fake_mcode_binary)
        .args(["exec", "--", "test prompt"])
        .env("MINIMAX_DATA_DIR", "/tmp/fake-minimax-data")
        .reliable_output()
        .expect("run fake mcode launch");
    write_named_log(&log_path, &[("version", &version), ("launch", &launch)])
        .expect("write command log");
    let log_suffix = log_failure_suffix(&log_path);

    assert!(
        version.status.success(),
        "fake mcode --version must exit successfully. {log_suffix}"
    );
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        "0.7.6",
        "fake mcode --version must print the bare version the adapter parses. {log_suffix}"
    );
    let stdout = String::from_utf8_lossy(&launch.stdout);
    assert!(
        launch.status.success()
            && stdout.contains("mcode-sandbox-shim: OK")
            && stdout.contains("ARGS=<exec><--><test prompt>")
            && stdout.contains("MINIMAX_DATA_DIR=/tmp/fake-minimax-data"),
        "fake mcode launch must expose the contract asserted by the matrix cells. {log_suffix}\nstdout:\n{stdout}"
    );
}
