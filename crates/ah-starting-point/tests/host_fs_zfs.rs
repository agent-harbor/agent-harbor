// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live integration tests for `HostFsStartingPointProvider` with ZFS.
//!
//! These tests require ZFS tooling and a current privileged
//! filesystem-snapshots daemon. Missing capabilities, setup failures, protocol
//! failures, and cleanup residue are all hard test failures.
//!
//! # Running
//!
//! ```text
//! # With ZFS tools and either root or the privileged daemon available:
//! cargo test -p ah-starting-point --test host_fs_zfs
//! ```

// ZFS provider is only available on Unix.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind};
use ah_fs_snapshots::ZfsProvider;
use ah_local_db::{Database, TenantContext};
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use anyhow::{Context, Result};
use fs_snapshots_test_harness::zfs;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

static TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct ZfsTestLog {
    path: PathBuf,
    file: File,
}

impl ZfsTestLog {
    fn new(test_name: &str) -> Result<Self> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .context("ah-starting-point crate must be nested below the workspace root")?;
        let directory = workspace.join("target/test-logs/ah-starting-point-host-fs-zfs");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create test log directory {}", directory.display()))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before the Unix epoch")?
            .as_nanos();
        let sequence = TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "{test_name}-{}-{nanos}-{sequence}.log",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create unique test log {}", path.display()))?;
        let mut log = Self { path, file };
        log.record(format!("test={test_name}"))?;
        Ok(log)
    }

    fn record(&mut self, message: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", message.as_ref())
            .with_context(|| format!("write test log {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush test log {}", self.path.display()))
    }

    fn failure_hint(&self) -> String {
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={size} bytes", self.path.display())
    }

    fn report_result(&self, result: &Result<()>) {
        if result.is_err() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "ZFS integration test failed; {}",
                self.failure_hint()
            );
        }
    }
}

impl Drop for ZfsTestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "ZFS integration test panicked; {}",
                self.failure_hint()
            );
        }
    }
}

macro_rules! logged_zfs_test {
    ($name:literal, $log:ident, $body:block) => {{
        let mut $log = ZfsTestLog::new($name)?;
        let result: Result<()> = async { $body }.await;
        $log.report_result(&result);
        result
    }};
}

/// Initialise a git repository in `dir` with tracked files and return the
/// HEAD commit hash.
///
/// The repo contains:
/// - `README.md`
/// - `src/main.rs`
fn init_git_repo(dir: &Path, log: &mut ZfsTestLog) -> Result<String> {
    run_git(dir, &["init"], log)?;
    run_git(dir, &["config", "user.email", "test@test.com"], log)?;
    run_git(dir, &["config", "user.name", "Test"], log)?;
    // Disable GPG signing to avoid failures in environments where a
    // signing key is configured globally but requires TTY interaction.
    run_git(dir, &["config", "commit.gpgSign", "false"], log)?;

    std::fs::write(dir.join("README.md"), "# ZFS Test Repo\n").context("write test README")?;
    std::fs::create_dir_all(dir.join("src")).context("create test src directory")?;
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").context("write test Rust source")?;

    run_git(dir, &["add", "."], log)?;
    run_git(dir, &["commit", "-m", "initial commit"], log)?;

    let output = run_git(dir, &["rev-parse", "HEAD"], log)?;
    Ok(String::from_utf8(output.stdout)
        .context("git rev-parse emitted non-UTF-8 output")?
        .trim()
        .to_string())
}

/// Run a git command and retain its complete output in the per-test log.
fn run_git(dir: &Path, args: &[&str], log: &mut ZfsTestLog) -> Result<std::process::Output> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .with_context(|| format!("execute git {}", args.join(" ")))?;
    log.record(format!(
        "$ git {}\nstatus={}\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))?;
    if !output.status.success() {
        anyhow::bail!("git {} failed", args.join(" "));
    }
    Ok(output)
}

macro_rules! zfs_child {
    ($name:literal) => {
        zfs::TestZfsChildDataset::new($name)?
    };
}

async fn durable_zfs_provider() -> Result<HostFsStartingPointProvider> {
    let database = Database::open_daemon_default()
        .await
        .context("open shared durable starting-point test database")?;
    let tenant = TenantContext::default();
    Ok(HostFsStartingPointProvider::persistent(
        Box::new(ZfsProvider::new()),
        &database,
        &tenant,
    ))
}

async fn delete_repo_starting_points(
    provider: &HostFsStartingPointProvider,
    repo_url: &str,
    log: &mut ZfsTestLog,
) -> Result<()> {
    let starting_points = provider.list(repo_url).await?;
    for starting_point in starting_points {
        log.record(format!("delete starting_point={}", starting_point.id))?;
        provider.delete(&starting_point.id).await?;
    }
    let remaining = provider.list(repo_url).await?;
    anyhow::ensure!(
        remaining.is_empty(),
        "starting-point metadata remains after explicit deletion: {:?}",
        remaining.iter().map(|sp| sp.id.as_str()).collect::<Vec<_>>()
    );
    Ok(())
}

fn zfs_resources_with_prefix(prefix: &str) -> Result<Vec<String>> {
    let output = Command::new("zfs")
        .args(["list", "-H", "-t", "filesystem,snapshot", "-o", "name"])
        .reliable_output()
        .context("list ZFS resources for exact residue assertion")?;
    anyhow::ensure!(
        output.status.success(),
        "zfs inventory failed during residue assertion: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)
        .context("ZFS inventory emitted non-UTF-8 names")?
        .lines()
        .map(str::trim)
        .filter(|name| name.starts_with(prefix))
        .map(str::to_string)
        .collect())
}

fn assert_zfs_prefix_absent(prefix: &str, log: &mut ZfsTestLog) -> Result<()> {
    let residue = zfs_resources_with_prefix(prefix)?;
    log.record(format!("final_prefix_inventory={residue:?}"))?;
    anyhow::ensure!(
        residue.is_empty(),
        "exact ZFS residue remains for prefix '{prefix}': {residue:?}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Verify that `list()` starts empty and reflects a newly created clean clone.
#[tokio::test]
async fn test_host_fs_provider_list_zfs() -> Result<()> {
    logged_zfs_test!("host-fs-provider-list-zfs", log, {
        let child = zfs_child!("sp_zfs_list");
        let resource_prefix = child.dataset.clone();
        let mount_point = child.mount_point.clone();
        log.record(format!(
            "dataset={} mountpoint={}",
            child.dataset,
            mount_point.display()
        ))?;

        let commit = init_git_repo(&mount_point, &mut log)?;
        let repo_url = mount_point.to_str().context("ZFS test mountpoint is not valid UTF-8")?;
        let provider = durable_zfs_provider().await?;

        // Empty at first.
        let list = provider.list(repo_url).await?;
        assert!(list.is_empty(), "list should be empty before any creation");

        // Create a starting point, then list again.
        provider.create_clean_clone(repo_url, &commit).await?;

        let list = provider.list(repo_url).await?;
        assert_eq!(list.len(), 1, "list should contain exactly one entry");
        assert_eq!(list[0].kind, StartingPointKind::CleanClone);
        log.record("verified one clean-clone starting point")?;
        delete_repo_starting_points(&provider, repo_url, &mut log).await?;
        child.cleanup().context("exact ZFS list-test teardown left residue")?;
        assert_zfs_prefix_absent(&resource_prefix, &mut log)?;
        Ok(())
    })
}

/// Create a clean clone starting point backed by ZFS and verify metadata.
#[tokio::test]
async fn test_host_fs_provider_create_clean_clone_zfs() -> Result<()> {
    logged_zfs_test!("host-fs-provider-create-clean-clone-zfs", log, {
        let child = zfs_child!("sp_zfs_clone");
        let resource_prefix = child.dataset.clone();
        let mount_point = child.mount_point.clone();
        log.record(format!(
            "dataset={} mountpoint={}",
            child.dataset,
            mount_point.display()
        ))?;

        let commit = init_git_repo(&mount_point, &mut log)?;
        let repo_url = mount_point.to_str().context("ZFS test mountpoint is not valid UTF-8")?;
        let provider = durable_zfs_provider().await?;

        let sp = provider.create_clean_clone(repo_url, &commit).await?;

        assert_eq!(sp.kind, StartingPointKind::CleanClone);
        assert_eq!(sp.base_commit, commit);
        assert!(
            sp.creation_duration.as_millis() > 0,
            "should have non-zero creation duration"
        );

        // Should be findable by repo URL and commit.
        let found = provider.find(repo_url, &commit, None).await?;
        assert!(found.is_some(), "should find the created starting point");
        log.record(format!("verified clean clone {}", sp.id))?;
        delete_repo_starting_points(&provider, repo_url, &mut log).await?;
        child.cleanup().context("exact ZFS clone-test teardown left residue")?;
        assert_zfs_prefix_absent(&resource_prefix, &mut log)?;
        Ok(())
    })
}

/// Create a clean build starting point backed by ZFS and verify the build
/// command was executed.
#[tokio::test]
async fn test_host_fs_provider_create_clean_build_zfs() -> Result<()> {
    logged_zfs_test!("host-fs-provider-create-clean-build-zfs", log, {
        let child = zfs_child!("sp_zfs_build");
        let resource_prefix = child.dataset.clone();
        let mount_point = child.mount_point.clone();
        log.record(format!(
            "dataset={} mountpoint={}",
            child.dataset,
            mount_point.display()
        ))?;

        let commit = init_git_repo(&mount_point, &mut log)?;
        let repo_url = mount_point.to_str().context("ZFS test mountpoint is not valid UTF-8")?;
        let provider = durable_zfs_provider().await?;

        let build_config = BuildConfig {
            build_command: "echo built > build_flag.txt".to_string(),
            env: Default::default(),
            timeout: None,
        };

        let sp = provider.create_clean_build(repo_url, &commit, &build_config).await?;

        assert_eq!(sp.kind, StartingPointKind::CleanBuild);
        assert_eq!(sp.base_commit, commit);
        let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::CowOverlay).await?;
        let build_flag = std::fs::read_to_string(workspace.exec_path.join("build_flag.txt"))
            .context("clean-build snapshot did not retain the build command output")?;
        assert_eq!(
            build_flag, "built\n",
            "restored clean-build workspace must contain the build artifact"
        );
        log.record(format!(
            "verified clean build {} restored_workspace={} build_flag={build_flag:?}",
            sp.id,
            workspace.exec_path.display()
        ))?;
        provider.cleanup_workspace(&workspace).await?;
        delete_repo_starting_points(&provider, repo_url, &mut log).await?;
        child.cleanup().context("exact ZFS build-test teardown left residue")?;
        assert_zfs_prefix_absent(&resource_prefix, &mut log)?;
        Ok(())
    })
}

/// Prepare a workspace from a ZFS-backed clean clone and verify the on-disk
/// state contains the original tracked files.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace_zfs() -> Result<()> {
    logged_zfs_test!("host-fs-provider-prepare-workspace-zfs", log, {
        let child = zfs_child!("sp_zfs_ws");
        let resource_prefix = child.dataset.clone();
        let mount_point = child.mount_point.clone();
        log.record(format!(
            "dataset={} mountpoint={}",
            child.dataset,
            mount_point.display()
        ))?;

        let commit = init_git_repo(&mount_point, &mut log)?;
        let repo_url = mount_point.to_str().context("ZFS test mountpoint is not valid UTF-8")?;
        let provider = durable_zfs_provider().await?;

        let sp = provider.create_clean_clone(repo_url, &commit).await?;
        let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::CowOverlay).await?;

        assert!(
            workspace.exec_path.exists(),
            "workspace directory should exist on disk"
        );
        assert!(
            workspace.exec_path.join("README.md").exists(),
            "tracked file README.md should exist in workspace"
        );
        assert!(
            workspace.exec_path.join("src/main.rs").exists(),
            "tracked file src/main.rs should exist in workspace"
        );
        assert!(
            !workspace.cleanup_token.is_empty(),
            "should have a cleanup token"
        );
        log.record(format!(
            "workspace={} cleanup_token={}",
            workspace.exec_path.display(),
            workspace.cleanup_token
        ))?;
        provider.cleanup_workspace(&workspace).await?;
        delete_repo_starting_points(&provider, repo_url, &mut log).await?;
        child.cleanup().context("exact ZFS workspace-test teardown left residue")?;
        assert_zfs_prefix_absent(&resource_prefix, &mut log)?;
        Ok(())
    })
}

/// A panic or caller crash can bypass `cleanup_workspace`. The outer
/// test-dataset guard must still reclaim every owned clone and origin snapshot
/// in the abandoned workspace closure.
#[tokio::test]
async fn test_abandoned_prepared_workspace_is_reclaimed_zfs() -> Result<()> {
    logged_zfs_test!("abandoned-prepared-workspace-is-reclaimed-zfs", log, {
        let child = zfs_child!("sp_zfs_abandoned_ws");
        let resource_prefix = child.dataset.clone();
        let mount_point = child.mount_point.clone();
        log.record(format!(
            "dataset={} mountpoint={}",
            child.dataset,
            mount_point.display()
        ))?;
        let commit = init_git_repo(&mount_point, &mut log)?;
        let repo_url = mount_point.to_str().context("ZFS test mountpoint is not valid UTF-8")?;
        let provider = durable_zfs_provider().await?;
        let starting_point = provider.create_clean_clone(repo_url, &commit).await?;
        let workspace =
            provider.prepare_workspace(&starting_point, WorkingCopyMode::CowOverlay).await?;
        let abandoned_path = workspace.exec_path.clone();
        log.record(format!(
            "intentionally abandoning workspace={}",
            abandoned_path.display()
        ))?;

        child
            .cleanup()
            .context("fallback guard failed to reclaim an abandoned ZFS workspace closure")?;
        assert!(
            !abandoned_path.exists(),
            "abandoned ZFS workspace mountpoint still exists after exact closure cleanup"
        );
        provider
            .delete(&starting_point.id)
            .await
            .context("finalize metadata after exact abandoned-closure recovery")?;
        assert_zfs_prefix_absent(&resource_prefix, &mut log)?;
        Ok(())
    })
}
