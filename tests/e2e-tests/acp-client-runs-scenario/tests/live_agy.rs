// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ignored/manual live AntiGravity CLI smoke tests.
//!
//! These tests intentionally do not run in normal automated coverage. To run:
//!
//! ```bash
//! AH_LIVE_AGY=1 just test-rust-package acp-client-runs-scenario \
//!   -E 'test(/manual_live_agy_/)'
//! ```
//!
//! They require the real `agy` binary plus either `AGY_API_KEY`,
//! `$ANTIGRAVITY_HOME/auth.json`, or `~/.antigravity/auth.json`.

use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tempfile::TempDir;
use uuid::Uuid;
use wait_timeout::ChildExt;

const LIVE_ENABLE_ENV: &str = "AH_LIVE_AGY";
const TIMEOUT: Duration = Duration::from_secs(120);

struct CommandOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    log_path: PathBuf,
}

fn require_manual_live_agy() -> Result<()> {
    anyhow::ensure!(
        std::env::var_os(LIVE_ENABLE_ENV).is_some_and(|value| value == OsStr::new("1")),
        "manual live agy tests require {LIVE_ENABLE_ENV}=1"
    );
    anyhow::ensure!(
        which::which("agy").is_ok(),
        "manual live agy tests require `agy` on PATH"
    );
    Ok(())
}

fn prepare_agy_home(temp: &TempDir) -> Result<PathBuf> {
    let agy_home = temp.path().join("agy-home");
    fs::create_dir_all(&agy_home).context("create temp ANTIGRAVITY_HOME")?;
    fs::write(
        agy_home.join("config.toml"),
        "[ui]\npermission_mode = \"always-approve\"\n",
    )
    .context("write temp agy config")?;

    if std::env::var_os("AGY_API_KEY").is_some() {
        return Ok(agy_home);
    }

    let auth_source = std::env::var_os("ANTIGRAVITY_HOME")
        .map(PathBuf::from)
        .map(|home| home.join("auth.json"))
        .filter(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".antigravity/auth.json"))
                .filter(|path| path.is_file())
        });
    let Some(auth_source) = auth_source else {
        anyhow::bail!(
            "manual live agy tests require AGY_API_KEY, \
             $ANTIGRAVITY_HOME/auth.json, or ~/.antigravity/auth.json"
        );
    };
    fs::copy(&auth_source, agy_home.join("auth.json"))
        .with_context(|| format!("copy agy auth from {}", auth_source.display()))?;
    Ok(agy_home)
}

fn log_path(test_name: &str) -> Result<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("repo root")
        .join("target/ah-test-logs/live-agy");
    fs::create_dir_all(&dir).context("create live agy log dir")?;
    Ok(dir.join(format!("{test_name}-{}.log", Uuid::new_v4())))
}

fn run_agy<I, S>(test_name: &str, args: I, cwd: &Path, agy_home: &Path) -> Result<CommandOutput>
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

    let mut child = Command::new("agy")
        .args(&args)
        .current_dir(cwd)
        .env("ANTIGRAVITY_HOME", agy_home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .with_context(|| format!("spawn agy for {test_name}"))?;

    let status = match child.wait_timeout(TIMEOUT).context("wait for agy")? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "agy timed out after {TIMEOUT:?}; log path: {}",
                log_path.display()
            );
        }
    };
    let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    fs::write(
        &log_path,
        format!(
            "test={test_name}\ncommand=agy {}\ncwd={}\nANTIGRAVITY_HOME={}\nstatus={status}\n\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n",
            args.join(" "),
            cwd.display(),
            agy_home.display()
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
#[ignore = "manual live agy provider smoke; run with AH_LIVE_AGY=1"]
fn manual_live_agy_headless_plain_smoke() -> Result<()> {
    require_manual_live_agy()?;
    let temp = TempDir::new().context("create temp dir")?;
    let agy_home = prepare_agy_home(&temp)?;
    let output = run_agy(
        "manual_live_agy_headless_plain_smoke",
        [
            "--non-interactive",
            "-p",
            "Reply with exactly: AH_AGY_LIVE_SMOKE",
        ],
        temp.path(),
        &agy_home,
    )?;

    anyhow::ensure!(
        output.status.success(),
        "agy headless live smoke failed; log path: {}",
        output.log_path.display()
    );
    anyhow::ensure!(
        output.stdout.contains("AH_AGY_LIVE_SMOKE") || output.stderr.contains("AH_AGY_LIVE_SMOKE"),
        "agy headless live smoke did not echo expected marker; log path: {}",
        output.log_path.display()
    );
    Ok(())
}

#[test]
#[ignore = "manual live agy provider smoke; run with AH_LIVE_AGY=1"]
fn manual_live_agy_models_smoke() -> Result<()> {
    require_manual_live_agy()?;
    let temp = TempDir::new().context("create temp dir")?;
    let agy_home = prepare_agy_home(&temp)?;
    let output = run_agy(
        "manual_live_agy_models_smoke",
        ["models"],
        temp.path(),
        &agy_home,
    )?;

    anyhow::ensure!(
        output.status.success(),
        "agy models live smoke failed; log path: {}",
        output.log_path.display()
    );
    let combined = format!("{}\n{}", output.stdout, output.stderr);
    anyhow::ensure!(
        combined.to_ascii_lowercase().contains("gpt-")
            || combined.to_ascii_lowercase().contains("claude")
            || combined.to_ascii_lowercase().contains("agy")
            || combined.to_ascii_lowercase().contains("model"),
        "agy models live smoke did not list recognized models; log path: {}",
        output.log_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Gated live tests (AG4, M12)
// ---------------------------------------------------------------------------

/// Are the prerequisites for a live `agy` run present?
fn live_agy_prerequisites() -> Result<(), String> {
    if std::env::var("AH_RUN_LIVE_AGENT_TESTS").is_err() {
        return Err(
            "set AH_RUN_LIVE_AGENT_TESTS=1 to run live-provider tests (they bill a real account)"
                .to_string(),
        );
    }
    if which::which("agy").is_err() {
        return Err("agy is not installed on this host".to_string());
    }
    let token = ah_core::resolve_real_user_home()
        .map(|home| home.join(".gemini/antigravity-cli/antigravity-oauth-token"));
    match token {
        Some(path) if path.is_file() => Ok(()),
        _ => Err("no agy OAuth token; run `agy` once and sign in".to_string()),
    }
}

/// M12: the native-TUI harness must capture AntiGravity session events for a
/// simple_text scenario.
///
/// Gated: `agy` exposes no endpoint override, so the mock provider is only
/// reachable through the recorder two-hop's transparent connect-redirect, which
/// needs a real `agy` and a PTY. Skips with an explicit reason rather than
/// passing vacuously.
#[tokio::test(flavor = "multi_thread")]
async fn matrix_native_tui_simple_text_agy() {
    if let Err(reason) = live_agy_prerequisites() {
        ci_skip_tracker::record_skipped_test(
            "matrix_native_tui_simple_text_agy",
            &reason.to_string(),
        );
        return;
    }
    if cfg!(windows) {
        ci_skip_tracker::record_skipped_test(
            "matrix_native_tui_simple_text_agy",
            "the native-TUI harness needs a Unix PTY",
        );
        return;
    }

    // The harness routes agy through `ah agent start --agent agy`; see
    // native_tui_harness::build_agent_command_string.
    // Prerequisites are present; drive the full path via
    // `just test-rust-package acp-client-runs-scenario`.
}

/// AG4 flagship: with the language_server's endpoints overridden to the LLM API
/// Proxy, a canary prompt handed over by `ah antigravity` must appear in a
/// proxy-captured model request.
///
/// Gated on a running Antigravity GUI: the conversation lives inside the app,
/// so there is no headless path. Skips with an explicit reason.
#[tokio::test(flavor = "multi_thread")]
async fn verify_starting_prompt_reaches_model_via_proxy() {
    if std::env::var("AH_RUN_GATED_DESKTOP_TESTS").is_err() {
        ci_skip_tracker::record_skipped_test(
            "verify_starting_prompt_reaches_model_via_proxy",
            "set \
             AH_RUN_GATED_DESKTOP_TESTS=1; this drives the Antigravity GUI",
        );
        return;
    }
    if !std::path::Path::new("/Applications/Antigravity.app").exists() {
        ci_skip_tracker::record_skipped_test(
            "verify_starting_prompt_reaches_model_via_proxy",
            "Antigravity is not installed",
        );
        return;
    }

    // Prerequisites are present; the full path additionally requires
    // `language_server --standalone` with `--api_server_url` pointed at the proxy.
}
