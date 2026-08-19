// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer regression coverage for private review recording-daemon
//! credential cleanup. This drives the real `ah review` command through a
//! deterministic fake Claude executable and a real stored-account projection.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_credentials::{Account, AccountStatus, AgentSoftware, CredentialsConfig};
use anyhow::{Context, Result};
use review_harness::ah_binary_path;
use tempfile::TempDir;

const REVIEWER: &str = "security";
const ACCOUNT: &str = "review-cleanup-account";
const SECRET: &str = "review-cleanup-secret-marker";
const REFRESH_SECRET: &str = "review-cleanup-refresh-marker";

fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn seed_repo() -> Result<TempDir> {
    let dir = TempDir::new().context("create test repository")?;
    run_git(dir.path(), &["init", "-q"])?;
    run_git(
        dir.path(),
        &["config", "user.email", "review-cleanup@test.invalid"],
    )?;
    run_git(dir.path(), &["config", "user.name", "Review Cleanup Test"])?;
    run_git(dir.path(), &["config", "commit.gpgsign", "false"])?;
    fs::create_dir_all(dir.path().join("src"))?;
    fs::write(dir.path().join("src/lib.rs"), "// review cleanup fixture\n")?;
    run_git(dir.path(), &["add", "."])?;
    run_git(dir.path(), &["commit", "-q", "-m", "seed"])?;
    Ok(dir)
}

fn store_claude_account(home: &Path) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new().context("create credential fixture runtime")?;
    runtime.block_on(async {
        // The repository test runner itself exports AH_HOME. Pin the fixture's
        // storage explicitly so that inherited test-runner state cannot win
        // CredentialsConfig's normal environment precedence.
        let mut config = CredentialsConfig::default().with_base_config_dir(home.to_path_buf());
        config.storage_path = Some(home.join("credentials"));
        let mut account = Account::new(ACCOUNT.to_string(), AgentSoftware::Claude);
        account.status = AccountStatus::Active;
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .context("save Claude account registry")?;
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": SECRET,
                    "refreshToken": REFRESH_SECRET,
                    "expiresAt": 4_102_444_800_000_u64,
                    "scopes": ["user:inference"],
                    "subscriptionType": null
                }
            }),
            None,
            None,
        )
        .await
        .context("write Claude credential fixture")?;
        Ok::<_, anyhow::Error>(())
    })
}

fn fake_claude_path_dir() -> Result<TempDir> {
    let dir = TempDir::new().context("create fake Claude PATH directory")?;
    let binary_name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_fake-claude-reviewer")),
        dir.path().join(binary_name),
    )
    .context("install fake Claude executable")?;
    Ok(dir)
}

fn prepend_path(dir: &Path) -> Result<OsString> {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).context("build test PATH")
}

fn write_test_log(test_name: &str, behavior: &str, output: &Output) -> Result<PathBuf> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("test clock before epoch")?
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/review-harness");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
    let mut contents = format!(
        "behavior={behavior}\nstatus={}\n--- stdout ---\n",
        output.status
    )
    .into_bytes();
    contents.extend_from_slice(&output.stdout);
    contents.extend_from_slice(b"\n--- stderr ---\n");
    contents.extend_from_slice(&output.stderr);
    fs::write(&path, contents)?;
    Ok(path)
}

fn log_hint(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root).with_context(|| format!("read directory {}", root.display()))? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&entry.path(), files)?;
        } else if file_type.is_file() {
            files.push(entry.path());
        }
    }
    Ok(())
}

struct ReviewCommandResult {
    _repo: TempDir,
    _caller_home: TempDir,
    _output_root: TempDir,
    _fake_bin: TempDir,
    run_dir: PathBuf,
    report_file: PathBuf,
    output: Output,
    log: PathBuf,
}

fn run_review_command(behavior: &str, test_name: &str) -> Result<ReviewCommandResult> {
    let repo = seed_repo()?;
    let caller_home = TempDir::new().context("create caller AH_HOME")?;
    let output_root = TempDir::new().context("create review output root")?;
    let fake_bin = fake_claude_path_dir()?;
    store_claude_account(caller_home.path())?;

    let run_dir = output_root.path().join(format!("security-vm-exec-{behavior}"));
    let report_file = run_dir.join(format!("ah-review-{REVIEWER}.json"));
    let output = Command::new(ah_binary_path())
        .current_dir(repo.path())
        .args([
            "review",
            "codebase",
            "--agent",
            "claude",
            "--reviewers",
            REVIEWER,
            "--jobs",
            "1",
            "--working-copy",
            "in-place",
            "--home-isolation",
            "isolated",
            "--account",
            ACCOUNT,
            "--no-sandbox",
            "--path",
            "src",
            "--output-dir",
        ])
        .arg(&run_dir)
        .env("AH_HOME", caller_home.path())
        .env("PATH", prepend_path(fake_bin.path())?)
        .env("FAKE_CLAUDE_BEHAVIOR", behavior)
        .env("FAKE_CLAUDE_REPORT_PATH", &report_file)
        .output()
        .with_context(|| format!("run ah review cleanup regression ({behavior})"))?;
    let log = write_test_log(test_name, behavior, &output)?;

    Ok(ReviewCommandResult {
        _repo: repo,
        _caller_home: caller_home,
        _output_root: output_root,
        _fake_bin: fake_bin,
        run_dir,
        report_file,
        output,
        log,
    })
}

fn assert_secret_material_absent(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    let agent_home = daemon_home.join("agents/claude");
    let credential_file = agent_home.join(".claude/.credentials.json");
    let helper_token_file = agent_home.join(".claude/agent-harbor-auth-token");
    let projection_marker = agent_home.join(".agent-harbor/credential-projection.json");
    anyhow::ensure!(
        !credential_file.exists(),
        "projected Claude credential survived review shutdown at {}; {}",
        credential_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !helper_token_file.exists(),
        "derived Claude auth-helper token survived review shutdown at {}; {}",
        helper_token_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !projection_marker.exists(),
        "credential projection marker survived review shutdown at {}; {}",
        projection_marker.display(),
        log_hint(&result.log)
    );

    let mut artifact_files = Vec::new();
    collect_files(&result.run_dir, &mut artifact_files).with_context(|| log_hint(&result.log))?;
    artifact_files.push(result.log.clone());
    for path in artifact_files {
        let bytes = fs::read(&path).with_context(|| {
            format!(
                "read retained review artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            )
        })?;
        for secret in [SECRET.as_bytes(), REFRESH_SECRET.as_bytes()] {
            anyhow::ensure!(
                !bytes.windows(secret.len()).any(|window| window == secret),
                "secret material remained in retained artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            );
        }
    }
    Ok(())
}

fn assert_postmortem_artifacts_remain(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    anyhow::ensure!(
        daemon_home.join("daemon.sqlite").is_file(),
        "private daemon database must remain inspectable; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        daemon_home.join("agents/claude").is_dir(),
        "non-secret agent HOME state must remain inspectable; {}",
        log_hint(&result.log)
    );

    let recordings_dir = daemon_home.join("recordings");
    let mut recording_files = Vec::new();
    collect_files(&recordings_dir, &mut recording_files).with_context(|| log_hint(&result.log))?;
    anyhow::ensure!(
        recording_files.iter().any(|path| {
            path.extension().is_some_and(|extension| extension == "ahr")
                && fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0)
        }),
        "at least one non-empty AHR recording must remain after shutdown; files={recording_files:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

/// The real review command must retire the credential capability when its
/// private recording daemon stops, without deleting the resulting report,
/// daemon database, or AHR recording.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_shutdown_removes_projected_credentials_but_keeps_recording_artifacts() -> Result<()> {
    let result = run_review_command("success", "review-recording-credential-cleanup-success")?;
    anyhow::ensure!(
        result.output.status.success(),
        "ah review failed with {}; {}",
        result.output.status,
        log_hint(&result.log)
    );

    let report_bytes = fs::read(&result.report_file).with_context(|| {
        format!(
            "review report must remain inspectable at {}; {}",
            result.report_file.display(),
            log_hint(&result.log)
        )
    })?;
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).with_context(|| {
        format!(
            "review report must be valid structured JSON; {}",
            log_hint(&result.log)
        )
    })?;
    anyhow::ensure!(
        report.get("verdict") == Some(&serde_json::Value::String("pass".to_string())),
        "review report must contain an exact pass verdict; report={report}; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        report.get("fixes_applied").is_some_and(serde_json::Value::is_array)
            && report.get("blocking_issues").is_some_and(serde_json::Value::is_array)
            && report.get("warnings").is_some_and(serde_json::Value::is_array),
        "review report arrays must retain their schema shape; report={report}; {}",
        log_hint(&result.log)
    );

    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}

/// Reviewer failure is a separately owned terminal path: the command must
/// preserve the failure while still retiring projected credentials and keeping
/// the daemon's diagnostic state.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_failure_still_removes_projected_credentials_and_keeps_postmortem_state() -> Result<()> {
    let result = run_review_command(
        "reviewer-failure",
        "review-recording-credential-cleanup-reviewer-failure",
    )?;
    anyhow::ensure!(
        !result.output.status.success(),
        "scripted reviewer failure unexpectedly succeeded; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !result.report_file.exists(),
        "failing reviewer unexpectedly produced a report at {}; {}",
        result.report_file.display(),
        log_hint(&result.log)
    );

    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}
