// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points status`.
//!
//! These tests exercise the status command against real temp git repos using
//! the Git-backed `FsSnapshotProvider`, and also test the warning generation
//! logic with manually constructed `StorageStats`.
//!
//! ## Test matrix
//!
//! 1. `test_cli_starting_points_status` — Creates starting points, verifies
//!    that `storage_stats()` returns correct statistics and that both text
//!    and JSON output formats are valid.
//! 2. `test_cli_starting_points_status_warnings` — Tests warning generation
//!    for stale entries, oversized cache, and healthy cache.
//! 3. `status_handles_persisted_image_artifact_storage_and_rejects_malformed_rows`
//!    — Runs the real CLI against valid, malformed, and inconsistent image metadata.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_process_output::ReliableOutput;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_cli::starting_points::{
    StatusArgs, format_bytes, format_status_json, format_status_text, generate_warnings,
};
use ah_domain_types::starting_point::{
    RepoStorageStats, StartingPointArchitecture, StartingPointArtifact, StartingPointArtifactKind,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind, StorageStats,
};
use ah_fs_snapshots::GitProvider;
use ah_local_db::{
    Database, PoolConfig, RecordLayer4BranchStartingPointArtifactParams, StartingPointStore,
    TenantContext,
};
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let directory = Path::new("target")
            .join("test-logs")
            .join("ah-cli")
            .join("starting-points-status");
        std::fs::create_dir_all(&directory).expect("create starting-point status log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create unique test log {}: {error}", path.display()));
        Self { path, file }
    }

    fn record(&mut self, value: impl AsRef<str>) {
        writeln!(self.file, "{}", value.as_ref()).expect("write starting-point status test log");
    }

    fn record_output(&mut self, label: &str, output: &Output) {
        writeln!(self.file, "\n=== {label} ===").expect("write command output header");
        writeln!(self.file, "status={}", output.status).expect("write command status");
        self.file.write_all(b"--- stdout ---\n").expect("write stdout header");
        self.file.write_all(&output.stdout).expect("write complete command stdout");
        self.file.write_all(b"\n--- stderr ---\n").expect("write stderr header");
        self.file.write_all(&output.stderr).expect("write complete command stderr");
        self.file.write_all(b"\n--- end output ---\n").expect("write output footer");
    }

    fn context(&mut self) -> String {
        self.file.flush().expect("flush starting-point status test log");
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            eprintln!("test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

async fn open_status_catalog(path: &Path) -> Database {
    Database::open(
        &format!("sqlite:{}", path.display()),
        &PoolConfig::default(),
    )
    .await
    .expect("open migrated starting-point status catalog")
}

fn run_status_binary(home: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["starting-points", "status", "--json"])
        .env("AH_HOME", home)
        .env_remove("AH_DEV_MODE")
        .env_remove("AH_DAEMON_DB_PATH")
        .reliable_output()
        .expect("run ah starting-points status")
}

/// Create a temp git repo with an initial commit containing tracked files.
/// Returns the (`TempDir`, commit_hash) pair.
///
/// The repo contains:
/// - `README.md`
/// - `src/main.rs`
fn create_test_repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("create temp dir");
    let repo = dir.path();

    // Initialise the repository.
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@test.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(repo, &["config", "commit.gpgSign", "false"]);

    // Create tracked files.
    std::fs::write(repo.join("README.md"), "# Test\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Commit.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let commit = get_head_commit(repo);

    (dir, commit)
}

/// A production Layer-4 image record must be reported by the real status
/// command, while missing ownership fields and non-canonical artifact identity
/// metadata must still fail closed.
///
/// @tag starting-points
/// @tag cli
/// @spec milestones/Session-Starting-Points.plan.org#M65
#[tokio::test]
async fn status_handles_persisted_image_artifact_storage_and_rejects_malformed_rows() {
    let mut log = TestLog::create(
        "status_handles_persisted_image_artifact_storage_and_rejects_malformed_rows",
    );
    let home = TempDir::new().expect("create isolated AH home");
    let database_path = home.path().join("state.db");
    let db = open_status_catalog(&database_path).await;
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&db, &tenant);
    let created_at = chrono::DateTime::parse_from_rfc3339("2026-08-19T16:32:44Z")
        .expect("parse fixed artifact timestamp")
        .with_timezone(&chrono::Utc);
    let record = store
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: "/workspace/agent-harbor".to_string(),
                resolved_source_commit: "0e0390650a8e0085cd3cf1835e84821111b70459".to_string(),
                source_ref: Some("refs/heads/dev".to_string()),
                recipe_cache_key: "9ebd0ec228f2".to_string(),
                recipe_name: "agent-harbor".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity:
                    "sp-artifact-sha256-71fc65d5019edc6550269f8caa2253cb692c1e9fd86bc00097b2bf7b921909a1"
                        .to_string(),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                provider: "qemu".to_string(),
                provider_reference:
                    "ah-linux-nixos-24.11-agent-harbor-startingpoint-0e0390650a-9ebd0ec228f2"
                        .to_string(),
                provider_metadata: std::collections::BTreeMap::from([(
                    "targetSshUser".to_string(),
                    "agent".to_string(),
                )]),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::LocalVm,
                    name: "qemu".to_string(),
                },
                architecture: StartingPointArchitecture {
                    os: "linux".to_string(),
                    arch: "x86_64".to_string(),
                    variant: None,
                },
                size_bytes: 139_351_490_560,
                actual_size_bytes: Some(18_000),
                logical_size_bytes: Some(30_000),
                build_duration: std::time::Duration::from_millis(644_175),
                created_at,
            },
        )
        .await
        .expect("persist realistic Layer-4 image artifact");
    log.record(format!("database={}", database_path.display()));
    log.record(format!("record_id={}", record.id));
    log.record(format!("storage_json={}", record.storage_json));
    log.record(format!(
        "artifact_json={}",
        record.artifact_json.as_deref().expect("artifact JSON persisted")
    ));
    drop(store);
    drop(db);

    let valid_output = run_status_binary(home.path());
    log.record_output("valid image-backed catalog", &valid_output);
    let valid_context = log.context();
    assert!(
        valid_output.status.success(),
        "status must accept production image-artifact storage; {valid_context}"
    );
    let status: serde_json::Value = serde_json::from_slice(&valid_output.stdout)
        .unwrap_or_else(|error| panic!("parse status JSON: {error}; {valid_context}"));
    assert_eq!(
        status["starting_point_count"], 0,
        "filesystem totals must not claim image artifacts are branchable snapshots; {valid_context}"
    );
    assert_eq!(
        status["total_size_bytes"], 0,
        "filesystem size must not include image artifacts; {valid_context}"
    );
    assert_eq!(
        status["image_artifacts"]["artifact_count"], 1,
        "status must count the persisted image artifact; {valid_context}"
    );
    assert_eq!(
        status["image_artifacts"]["actual_size_bytes"], 18_000,
        "status must report provider actual storage; {valid_context}"
    );
    assert_eq!(
        status["image_artifacts"]["logical_size_bytes"], 30_000,
        "status must report logical image size independently; {valid_context}"
    );

    let db = open_status_catalog(&database_path).await;
    let mut malformed_storage: serde_json::Value =
        serde_json::from_str(&record.storage_json).expect("parse fixture storage JSON");
    malformed_storage
        .as_object_mut()
        .expect("storage metadata is an object")
        .remove("reference");
    let update = sqlx::query("UPDATE starting_points SET storage_json = ? WHERE id = ?")
        .bind(malformed_storage.to_string())
        .bind(&record.id)
        .execute(db.pool())
        .await
        .expect("persist malformed storage fixture");
    assert_eq!(update.rows_affected(), 1, "{valid_context}");
    drop(db);

    let malformed_output = run_status_binary(home.path());
    log.record(format!("malformed_storage_json={malformed_storage}"));
    log.record_output("malformed image-backed catalog", &malformed_output);
    let malformed_context = log.context();
    assert!(
        !malformed_output.status.success(),
        "status must reject malformed image ownership metadata; {malformed_context}"
    );
    let stderr = String::from_utf8_lossy(&malformed_output.stderr);
    assert!(
        stderr.contains("Failed to retrieve storage statistics")
            && stderr.contains("missing field `reference`"),
        "status must identify the malformed required field; {malformed_context}"
    );

    // Keep every duplicated ownership field mutually consistent while
    // changing one immutable selector. Only recomputing the deterministic
    // identity can detect this coordinated catalog corruption.
    let mut inconsistent_artifact: StartingPointArtifact =
        serde_json::from_str(record.artifact_json.as_deref().expect("artifact JSON persisted"))
            .expect("parse persisted artifact");
    inconsistent_artifact
        .provider_native_artifact_ref
        .metadata
        .insert("tamperedSelector".to_string(), "true".to_string());
    let canonical_identity = inconsistent_artifact.expected_identity();
    let inconsistent_artifact_json =
        serde_json::to_string(&inconsistent_artifact).expect("serialize inconsistent artifact");
    let inconsistent_provider_ref_json =
        serde_json::to_string(&inconsistent_artifact.provider_native_artifact_ref)
            .expect("serialize inconsistent provider reference");
    log.record(format!(
        "inconsistent_artifact_json={inconsistent_artifact_json}"
    ));
    log.record(format!("canonical_identity={canonical_identity}"));

    let db = open_status_catalog(&database_path).await;
    let update = sqlx::query(
        "UPDATE starting_points \
         SET storage_json = ?, artifact_json = ?, provider_artifact_ref_json = ? \
         WHERE id = ?",
    )
    .bind(&record.storage_json)
    .bind(&inconsistent_artifact_json)
    .bind(&inconsistent_provider_ref_json)
    .bind(&record.id)
    .execute(db.pool())
    .await
    .expect("persist internally inconsistent artifact fixture");
    assert_eq!(update.rows_affected(), 1, "{malformed_context}");
    drop(db);

    let inconsistent_output = run_status_binary(home.path());
    log.record_output(
        "internally inconsistent image-backed catalog",
        &inconsistent_output,
    );
    let inconsistent_context = log.context();
    assert!(
        !inconsistent_output.status.success(),
        "status must reject a non-canonical image artifact identity; {inconsistent_context}"
    );
    let stderr = String::from_utf8_lossy(&inconsistent_output.stderr);
    assert!(
        stderr.contains("Failed to retrieve storage statistics")
            && stderr.contains("does not match its canonical identity"),
        "status must identify the non-canonical artifact identity; {inconsistent_context}"
    );
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Get the HEAD commit hash of a git repository.
fn get_head_commit(repo: &Path) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .expect("git rev-parse");
    assert!(output.status.success(), "git rev-parse HEAD failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

/// Build a `HostFsStartingPointProvider` backed by a `GitProvider` using
/// the given temp directory for storage.
fn create_provider(temp_base: &Path) -> HostFsStartingPointProvider {
    let git = create_git_provider(temp_base);
    HostFsStartingPointProvider::new(Box::new(git))
}

/// The `repo_url` key the starting-point commands are expected to record for
/// `path`.
///
/// `dunce::canonicalize` is used as an INDEPENDENT ORACLE rather than calling
/// the product's own `canonical_repo_key`: it performs the same resolution as
/// `std::fs::canonicalize` and then strips the Windows `\\?\` verbatim prefix,
/// so the assertion still pins an exact string and is not tautological. On
/// non-Windows targets it is a re-export of `std::fs::canonicalize`, so this
/// is byte-identical to what the tests asserted before.
fn canonical_repo_key(path: &Path) -> String {
    let canonical = dunce::canonicalize(path).expect("canonicalize repo path");
    assert!(
        !canonical.to_string_lossy().starts_with(r"\\?\"),
        "the repo_url key must never carry a Windows verbatim prefix, got {}",
        canonical.display()
    );
    canonical.to_str().expect("repo path is valid UTF-8").to_string()
}

// ---------------------------------------------------------------------------
// Test 1: Status displays cache statistics
// ---------------------------------------------------------------------------

/// Create starting points via the provider layer, then verify that
/// `storage_stats()` returns the expected aggregate metrics and that both
/// text and JSON output formats contain the expected information.
#[tokio::test]
async fn test_cli_starting_points_status() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create two starting points (clone + build) to populate the cache.
    provider
        .create_clean_clone(&repo_str, &commit)
        .await
        .expect("create clean clone should succeed");

    let build_config = ah_domain_types::starting_point::BuildConfig::default();
    provider
        .create_clean_build(&repo_str, &commit, &build_config)
        .await
        .expect("create clean build should succeed");

    // Retrieve stats directly from the provider.
    let stats = provider.storage_stats().await.expect("storage_stats should succeed");

    // Verify aggregate statistics.
    assert!(
        stats.starting_point_count >= 2,
        "should have at least 2 starting points, got {}",
        stats.starting_point_count
    );
    // Note: disk_usage_bytes is currently set to 0 at creation time in the
    // HostFsStartingPointProvider (will be populated by Layer 1 queries in
    // a future milestone). We verify the count is correct rather than the
    // size being non-zero.
    assert!(
        !stats.per_repo.is_empty(),
        "per_repo breakdown should be non-empty"
    );

    // Verify per-repo breakdown references our repository.
    let repo_entry = stats.per_repo.iter().find(|r| r.repo_url == repo_str);
    assert!(
        repo_entry.is_some(),
        "per_repo should contain our test repo URL"
    );
    let repo_entry = repo_entry.unwrap();
    assert!(
        repo_entry.count >= 2,
        "repo should have at least 2 entries, got {}",
        repo_entry.count
    );

    // Verify the status command runs without errors (text mode).
    StatusArgs { json: false }
        .run_with_provider(&provider)
        .await
        .expect("status command (text) should succeed");

    // Verify the status command runs without errors (JSON mode).
    StatusArgs { json: true }
        .run_with_provider(&provider)
        .await
        .expect("status command (JSON) should succeed");

    // Verify text output contains expected information.
    let warnings = generate_warnings(&stats);
    let text = format_status_text(&stats, &warnings);
    assert!(
        text.contains("Starting Points Cache Status"),
        "text should contain the header"
    );
    assert!(
        text.contains("Total entries:"),
        "text should contain total entries label"
    );
    assert!(
        text.contains("Total size:"),
        "text should contain total size label"
    );
    assert!(
        text.contains(&repo_str),
        "text should contain the repository URL"
    );

    // Verify JSON output is valid and contains expected fields.
    let json_str = format_status_json(&stats, &warnings).expect("JSON formatting should succeed");
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("JSON should be parseable");

    assert!(
        parsed["total_size_bytes"].is_number(),
        "JSON should contain total_size_bytes"
    );
    assert!(
        parsed["total_size_human"].is_string(),
        "JSON should contain total_size_human"
    );
    assert!(
        parsed["starting_point_count"].is_number(),
        "JSON should contain starting_point_count"
    );
    assert!(
        parsed["per_repo"].is_array(),
        "JSON should contain per_repo array"
    );
    assert!(
        parsed["warnings"].is_array(),
        "JSON should contain warnings array"
    );

    // Verify the per_repo JSON entries have expected fields.
    let per_repo = parsed["per_repo"].as_array().unwrap();
    assert!(!per_repo.is_empty(), "per_repo should be non-empty in JSON");
    let first_repo = &per_repo[0];
    assert!(
        first_repo["repo_url"].is_string(),
        "per_repo entry should have repo_url"
    );
    assert!(
        first_repo["size_bytes"].is_number(),
        "per_repo entry should have size_bytes"
    );
    assert!(
        first_repo["size_human"].is_string(),
        "per_repo entry should have size_human"
    );
    assert!(
        first_repo["count"].is_number(),
        "per_repo entry should have count"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Status warnings for stale or oversized cache
// ---------------------------------------------------------------------------

/// Tests the warning generation logic with manually constructed `StorageStats`
/// values. Verifies:
/// - Stale entries (oldest > 30 days) produce a warning.
/// - Large cache (> 10 GiB) produces a warning.
/// - Healthy cache produces no warnings.
/// - Warnings appear in both text and JSON output formats.
#[test]
fn test_cli_starting_points_status_warnings() {
    // Case 1: Stale entries — oldest age exceeds 30 days.
    let stale_stats = StorageStats {
        total_size_bytes: 1024,
        starting_point_count: 1,
        oldest_age: Some(chrono::TimeDelta::try_days(60).unwrap()),
        per_repo: vec![RepoStorageStats {
            repo_url: "https://example.com/repo.git".to_string(),
            size_bytes: 1024,
            count: 1,
        }],
    };
    let warnings = generate_warnings(&stale_stats);
    assert!(
        !warnings.is_empty(),
        "should warn about stale entries when oldest is 60 days"
    );
    assert!(
        warnings.iter().any(|w| w.contains("days old")),
        "stale warning should mention 'days old': {warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("60")),
        "stale warning should mention the number of days (60): {warnings:?}"
    );

    // Case 2: Large cache — total size exceeds 10 GiB threshold.
    let large_stats = StorageStats {
        total_size_bytes: 20 * 1024 * 1024 * 1024, // 20 GiB
        starting_point_count: 100,
        oldest_age: Some(chrono::TimeDelta::try_days(1).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&large_stats);
    assert!(
        !warnings.is_empty(),
        "should warn about large cache when size is 20 GiB"
    );
    assert!(
        warnings.iter().any(|w| w.contains("exceeds")),
        "large cache warning should mention 'exceeds': {warnings:?}"
    );

    // Case 3: Both stale and large — should generate two warnings.
    let both_stats = StorageStats {
        total_size_bytes: 20 * 1024 * 1024 * 1024, // 20 GiB
        starting_point_count: 100,
        oldest_age: Some(chrono::TimeDelta::try_days(60).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&both_stats);
    assert_eq!(
        warnings.len(),
        2,
        "both stale and large should produce 2 warnings: {warnings:?}"
    );

    // Case 4: Healthy cache — no warnings expected.
    let ok_stats = StorageStats {
        total_size_bytes: 1024,
        starting_point_count: 1,
        oldest_age: Some(chrono::TimeDelta::try_days(1).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&ok_stats);
    assert!(
        warnings.is_empty(),
        "healthy cache should have no warnings: {warnings:?}"
    );

    // Case 5: Empty cache — no warnings expected.
    let empty_stats = StorageStats {
        total_size_bytes: 0,
        starting_point_count: 0,
        oldest_age: None,
        per_repo: vec![],
    };
    let warnings = generate_warnings(&empty_stats);
    assert!(
        warnings.is_empty(),
        "empty cache should have no warnings: {warnings:?}"
    );

    // Verify text output includes stale warning text.
    let stale_warnings = generate_warnings(&stale_stats);
    let text = format_status_text(&stale_stats, &stale_warnings);
    assert!(
        text.contains("days old"),
        "text output should include stale warning: {text}"
    );
    assert!(
        text.contains("Warnings:"),
        "text output should include Warnings section: {text}"
    );

    // Verify JSON output includes warnings array with entries.
    let large_warnings = generate_warnings(&large_stats);
    let json_str =
        format_status_json(&large_stats, &large_warnings).expect("JSON formatting should succeed");
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("JSON should be parseable");
    let json_warnings = parsed["warnings"].as_array().expect("warnings should be an array");
    assert!(
        !json_warnings.is_empty(),
        "JSON warnings array should be non-empty for large cache"
    );
    assert!(
        json_warnings.iter().any(|w| w.as_str().unwrap_or("").contains("exceeds")),
        "JSON warnings should contain a message about exceeding threshold"
    );

    // Verify format_bytes helper produces expected output for common values.
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
    assert_eq!(format_bytes(10 * 1024 * 1024 * 1024), "10.0 GiB");
}
