// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer cells for Bug F from the 2026-05-30 platform security
//! campaign findings: `ah review codebase --security-suite --agent claude
//! --working-copy isolated` must default `--jobs` to a value that doesn't
//! exhaust the Claude account's rate limit. The unit-layer coverage lives
//! in `ah-lib/tests/review-fan-out.test.ts` (`resolveReviewExecution` — the
//! review loop decides concurrency since M2 of
//! `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`, with
//! the agent's cap handed to the loop in the run plan by `ah review`'s
//! dispatcher); the cells here
//! drive the actual `ah` binary in dry-run mode and assert that the
//! concurrency value printed to stdout matches the cap (or the override).
//!
//! Dry-run is used because it goes through the loop's concurrency decision and
//! prints the resolved concurrency before any reviewer would be launched,
//! so no real or fake `claude` binary is required.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

use ah_credentials::account_limits::{WindowKind, rate_limit_observation};
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialsConfig, RateLimitInfo,
    storage::save_registry, types::AccountRegistry,
};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};

fn ah_bin() -> std::path::PathBuf {
    std::path::PathBuf::from(option_env!("CARGO_BIN_EXE_ah").unwrap_or("target/debug/ah"))
}

/// Build a minimal tempdir git repo with a tracked `platform/` subtree so
/// `ah review codebase --path platform` has at least one file to inventory.
fn seed_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path();
    run_git(path, &["init", "-q"]);
    run_git(path, &["config", "user.email", "reviewer@test.invalid"]);
    run_git(path, &["config", "user.name", "Test"]);
    run_git(path, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(path.join("platform/src")).expect("mkdir platform/src");
    std::fs::write(path.join("platform/src/lib.rs"), "// review me\n").expect("write source");
    run_git(path, &["add", "."]);
    run_git(path, &["commit", "-q", "-m", "seed"]);
    dir
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .reliable_output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_dry_run(repo: &Path, extra: &[&str]) -> String {
    run_dry_run_with_env(repo, extra, &[])
}

fn run_dry_run_with_env(repo: &Path, extra: &[&str], envs: &[(&str, &Path)]) -> String {
    let mut cmd = Command::new(ah_bin());
    cmd.current_dir(repo);
    cmd.args([
        "review",
        "codebase",
        "--security-suite",
        "--agent",
        "claude",
        "--working-copy",
        "isolated",
        "--fs-snapshots",
        "git",
        "--path",
        "platform",
        "--dry-run",
    ]);
    cmd.args(extra);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd.reliable_output().expect("spawn ah");
    // Combined stream — the "Running … concurrency …" line goes to stdout
    // but tracing diagnostics may land on stderr; concatenate both for
    // robustness against future log reroutings.
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "ah review codebase --dry-run failed (status={:?}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    combined
}

fn run_codebase_dry_run_with_env(repo: &Path, args: &[&str], envs: &[(&str, &Path)]) -> String {
    let mut cmd = Command::new(ah_bin());
    cmd.current_dir(repo);
    cmd.args(["review", "codebase"]);
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd.reliable_output().expect("spawn ah");
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "ah review codebase --dry-run failed (status={:?}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    combined
}

/// Two Claude accounts with equal headroom whose usage windows differ only in
/// how soon they reset, saved to the registry under `home`, their windows
/// recorded in the account limits store of the daemon database under `home`
/// (`daemon_db`), where `ah review` reads them (Account Limits Dashboard
/// AL9). Each reading is seeded as the weekly and the rolling 5-hour window:
/// before AL9 one merged `accounts.toml` snapshot fed both.
fn save_claude_accounts_with_window_pressure(home: &TempDir) {
    let config = CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        ..CredentialsConfig::default()
    };
    let now = chrono::Utc::now();
    let mut urgent = Account::new("urgent-window".to_string(), AgentSoftware::Claude);
    urgent.status = AccountStatus::Active;
    urgent.last_used = now;
    urgent.created = now - chrono::Duration::hours(1);
    let urgent_reading = RateLimitInfo {
        requests_used: Some(10),
        requests_limit: Some(100),
        requests_remaining: Some(90),
        reset_at: Some(now + chrono::Duration::hours(6)),
        window_seconds: Some(7 * 24 * 60 * 60),
        observed_at: now,
        usage_percent: Some(10),
        ..Default::default()
    };

    let mut relaxed = Account::new("relaxed-window".to_string(), AgentSoftware::Claude);
    relaxed.status = AccountStatus::Active;
    relaxed.last_used = now - chrono::Duration::minutes(1);
    relaxed.created = now - chrono::Duration::hours(1);
    let relaxed_reading = RateLimitInfo {
        requests_used: Some(10),
        requests_limit: Some(100),
        requests_remaining: Some(90),
        reset_at: Some(now + chrono::Duration::days(6)),
        window_seconds: Some(7 * 24 * 60 * 60),
        observed_at: now,
        usage_percent: Some(10),
        ..Default::default()
    };

    let mut observations = Vec::new();
    for (account, reading) in [(&urgent, &urgent_reading), (&relaxed, &relaxed_reading)] {
        for kind in [WindowKind::Weekly, WindowKind::Rolling5h] {
            observations.push(rate_limit_observation(
                account,
                kind,
                "",
                reading,
                ah_account_limits::LimitSource::ProxyHeader,
                "dev-review-fixture",
            ));
        }
    }

    let mut registry = AccountRegistry::new();
    registry.add_account(urgent);
    registry.add_account(relaxed);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        save_registry(&config, &registry).await.expect("save account registry");
        let database = Database::open_sqlite_path(&daemon_db(home), &PoolConfig::default())
            .await
            .expect("daemon database");
        let store = AccountLimitStore::new(database.pool());
        for observation in &observations {
            store
                .record_observation(DEFAULT_TENANT_ID, observation, None, now.timestamp_millis())
                .await
                .expect("record a usage window");
        }
        database.close().await;
    });
}

/// The daemon database `ah` reads under `home`.
fn daemon_db(home: &TempDir) -> std::path::PathBuf {
    home.path().join("daemon.sqlite")
}

fn extract_concurrency(output: &str) -> u64 {
    let line = output
        .lines()
        .find(|line| line.contains("Running") && line.contains("concurrency"))
        .unwrap_or_else(|| {
            panic!("could not find 'Running ... concurrency ...' line in dry-run output:\n{output}")
        });
    // Expected shape:
    // "Running 6 reviewer(s) with concurrency 2 via ah claude: ..."
    let tail = line.split("concurrency").nth(1).expect("split concurrency");
    tail.split_whitespace()
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("could not parse concurrency from line: {line:?}"))
}

/// Bug F (default cap): `--agent claude --working-copy isolated` without
/// `--jobs` must resolve to at most 2 concurrent reviewers, even though 6
/// security reviewers are scheduled. Pre-fix this would have resolved to
/// 6, exhausting the Claude account rate limit.
#[test]
fn dry_run_caps_default_concurrency_for_claude_isolated() {
    let repo = seed_repo();
    let output = run_dry_run(repo.path(), &[]);
    let concurrency = extract_concurrency(&output);
    assert!(
        concurrency <= 2,
        "Bug F: default concurrency for --agent claude --working-copy isolated \
         must be capped (<=2); got {concurrency} from dry-run output:\n{output}"
    );
    assert!(
        concurrency >= 1,
        "concurrency must always be at least 1; got {concurrency}"
    );
}

/// Bug F (override): an explicit `--jobs N` must win over the per-agent
/// cap so users with quota headroom can opt back in to full parallelism.
#[test]
fn dry_run_explicit_jobs_override_bypasses_claude_cap() {
    let repo = seed_repo();
    let output = run_dry_run(repo.path(), &["--jobs", "6"]);
    let concurrency = extract_concurrency(&output);
    assert_eq!(
        concurrency, 6,
        "Bug F: explicit --jobs 6 must override the per-agent cap; \
         got {concurrency} from dry-run output:\n{output}"
    );
}

/// Negative parity: a non-Claude agent (codex) on the same working-copy
/// mode must NOT be capped, so the per-agent cap doesn't regress to a
/// global default that hurts agents without rate-limit issues.
#[test]
fn dry_run_default_concurrency_for_codex_is_not_capped() {
    let repo = seed_repo();
    let mut cmd = Command::new(ah_bin());
    cmd.current_dir(repo.path());
    cmd.args([
        "review",
        "codebase",
        "--security-suite",
        "--agent",
        "codex",
        "--working-copy",
        "isolated",
        "--fs-snapshots",
        "git",
        "--path",
        "platform",
        "--dry-run",
    ]);
    let output = cmd.reliable_output().expect("spawn ah");
    assert!(
        output.status.success(),
        "ah review codebase --dry-run (codex) failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    let concurrency = extract_concurrency(&combined);
    assert!(
        concurrency >= 6,
        "Bug F parity: --agent codex must not inherit the Claude cap; \
         got {concurrency} from dry-run output:\n{combined}"
    );
}

#[test]
fn e2e_review_codebase_default_strategy_auto() {
    let repo = seed_repo();
    let home = TempDir::new().expect("tempdir");
    save_claude_accounts_with_window_pressure(&home);

    let output = run_codebase_dry_run_with_env(
        repo.path(),
        &[
            "--agent",
            "claude",
            "--path",
            "platform",
            "--reviewers",
            "goal-adherence,test-integrity",
            "--jobs",
            "2",
            "--fs-snapshots",
            "git",
            "--dry-run",
        ],
        &[
            ("AH_HOME", home.path()),
            ("AH_DAEMON_DB_PATH", daemon_db(&home).as_path()),
        ],
    );

    let goal_line = output
        .lines()
        .find(|line| line.starts_with("goal-adherence: "))
        .unwrap_or_else(|| panic!("missing goal-adherence dry-run command:\n{output}"));
    let test_line = output
        .lines()
        .find(|line| line.starts_with("test-integrity: "))
        .unwrap_or_else(|| panic!("missing test-integrity dry-run command:\n{output}"));

    // The fan-out's plan reaches each reviewer as `--account-hint`, which the
    // reviewer's launcher re-checks at its own bind; never as a named
    // `--account` (`specs/Credentials-Management.md` § Five-hour admission,
    // "Every binding path").
    assert!(
        goal_line.contains("--account-hint urgent-window"),
        "codebase review should default to Auto and assign the higher-pressure account first: \
         goal_line={goal_line:?}\nfull output:\n{output}"
    );
    assert!(
        test_line.contains("--account-hint relaxed-window"),
        "multi-account fan-out should use the lower-pressure account for the next slot instead \
         of doubling up immediately: test_line={test_line:?}\nfull output:\n{output}"
    );
    assert!(
        !output.contains("--account "),
        "a planned account is no named --account:\n{output}"
    );
    assert!(
        !output.contains("--accounts-strategy auto"),
        "the test must exercise the codebase default, not an explicit Auto flag:\n{output}"
    );
}
