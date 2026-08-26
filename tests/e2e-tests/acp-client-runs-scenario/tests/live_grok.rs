// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ignored/manual live Grok Build smoke tests.
//!
//! These tests intentionally do not run in normal automated coverage. To run:
//!
//! ```bash
//! AH_LIVE_GROK=1 just test-rust-package acp-client-runs-scenario \
//!   -E 'test(/manual_live_grok_/)'
//! ```
//!
//! They require the real `grok` binary plus either `XAI_API_KEY`,
//! `GROK_CODE_XAI_API_KEY`, `$GROK_HOME/auth.json`, or `~/.grok/auth.json`.

use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tempfile::TempDir;
use uuid::Uuid;
use wait_timeout::ChildExt;

const LIVE_ENABLE_ENV: &str = "AH_LIVE_GROK";
const TIMEOUT: Duration = Duration::from_secs(120);

struct CommandOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    log_path: PathBuf,
}

fn require_manual_live_grok() -> Result<()> {
    anyhow::ensure!(
        std::env::var_os(LIVE_ENABLE_ENV).is_some_and(|value| value == OsStr::new("1")),
        "manual live Grok tests require {LIVE_ENABLE_ENV}=1"
    );
    anyhow::ensure!(
        which::which("grok").is_ok(),
        "manual live Grok tests require `grok` on PATH"
    );
    Ok(())
}

fn prepare_grok_home(temp: &TempDir) -> Result<PathBuf> {
    let grok_home = temp.path().join("grok-home");
    fs::create_dir_all(&grok_home).context("create temp GROK_HOME")?;
    fs::write(
        grok_home.join("config.toml"),
        "[ui]\npermission_mode = \"always-approve\"\nyolo = true\n\n[hints]\nproject_picker_disabled = true\n",
    )
    .context("write temp Grok config")?;

    if std::env::var_os("XAI_API_KEY").is_some()
        || std::env::var_os("GROK_CODE_XAI_API_KEY").is_some()
    {
        return Ok(grok_home);
    }

    let auth_source = std::env::var_os("GROK_HOME")
        .map(PathBuf::from)
        .map(|home| home.join("auth.json"))
        .filter(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".grok/auth.json"))
                .filter(|path| path.is_file())
        });
    let Some(auth_source) = auth_source else {
        anyhow::bail!(
            "manual live Grok tests require XAI_API_KEY, GROK_CODE_XAI_API_KEY, \
             $GROK_HOME/auth.json, or ~/.grok/auth.json"
        );
    };
    fs::copy(&auth_source, grok_home.join("auth.json"))
        .with_context(|| format!("copy Grok auth from {}", auth_source.display()))?;
    Ok(grok_home)
}

fn log_path(test_name: &str) -> Result<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("repo root")
        .join("target/ah-test-logs/live-grok");
    fs::create_dir_all(&dir).context("create live Grok log dir")?;
    Ok(dir.join(format!("{test_name}-{}.log", Uuid::new_v4())))
}

fn run_grok<I, S>(test_name: &str, args: I, cwd: &Path, grok_home: &Path) -> Result<CommandOutput>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let log_path = log_path(test_name)?;
    let stdout_path = log_path.with_extension("stdout");
    let stderr_path = log_path.with_extension("stderr");
    let stdout_file = fs::File::create(&stdout_path).context("create stdout capture")?;
    let stderr_file = fs::File::create(&stderr_path).context("create stderr capture")?;

    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect();

    // cwd AND `$PWD` together: grok-cli is a Node CLI and can resolve its project root from `$PWD`.
    // See `ah_core::child_working_dir`.
    let mut command = Command::new("grok");
    ah_core::child_working_dir::set_child_working_dir(&mut command, cwd);
    let mut child = command
        .args(&args)
        .env("GROK_HOME", grok_home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .with_context(|| format!("spawn grok for {test_name}"))?;

    let status = match child.wait_timeout(TIMEOUT).context("wait for grok")? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "grok timed out after {TIMEOUT:?}; log path: {}",
                log_path.display()
            );
        }
    };
    let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    fs::write(
        &log_path,
        format!(
            "test={test_name}\ncommand=grok {}\ncwd={}\nGROK_HOME={}\nstatus={status}\n\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n",
            args.join(" "),
            cwd.display(),
            grok_home.display()
        ),
    )
    .with_context(|| format!("write log {}", log_path.display()))?;

    Ok(CommandOutput {
        status,
        stdout,
        stderr,
        log_path,
    })
}

#[test]
#[ignore = "manual live xAI/Grok provider smoke; run with AH_LIVE_GROK=1"]
fn manual_live_grok_headless_plain_smoke() -> Result<()> {
    require_manual_live_grok()?;
    let temp = TempDir::new().context("create temp dir")?;
    let grok_home = prepare_grok_home(&temp)?;
    let output = run_grok(
        "manual_live_grok_headless_plain_smoke",
        [
            "-p",
            "Reply with exactly: AH_GROK_LIVE_SMOKE",
            "--output-format",
            "plain",
            "--always-approve",
            "--no-subagents",
            "--max-turns",
            "1",
            "--cwd",
            temp.path().to_str().expect("temp path utf8"),
        ],
        temp.path(),
        &grok_home,
    )?;

    anyhow::ensure!(
        output.status.success(),
        "grok headless live smoke failed; log path: {}",
        output.log_path.display()
    );
    anyhow::ensure!(
        output.stdout.contains("AH_GROK_LIVE_SMOKE")
            || output.stderr.contains("AH_GROK_LIVE_SMOKE"),
        "grok headless live smoke did not echo expected marker; log path: {}",
        output.log_path.display()
    );
    Ok(())
}

#[test]
#[ignore = "manual live xAI/Grok provider smoke; run with AH_LIVE_GROK=1"]
fn manual_live_grok_models_smoke() -> Result<()> {
    require_manual_live_grok()?;
    let temp = TempDir::new().context("create temp dir")?;
    let grok_home = prepare_grok_home(&temp)?;
    let output = run_grok(
        "manual_live_grok_models_smoke",
        ["models"],
        temp.path(),
        &grok_home,
    )?;

    anyhow::ensure!(
        output.status.success(),
        "grok models live smoke failed; log path: {}",
        output.log_path.display()
    );
    let combined = format!("{}\n{}", output.stdout, output.stderr);
    anyhow::ensure!(
        combined.to_ascii_lowercase().contains("grok"),
        "grok models live smoke did not list a Grok model; log path: {}",
        output.log_path.display()
    );
    Ok(())
}
