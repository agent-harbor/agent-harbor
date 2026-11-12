// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario helpers that exercise snapshot providers exactly as our legacy
//! integration tests did. These routines are used both by the external harness
//! driver binary and by Rust tests so we keep coverage identical across both
//! code paths.

use ah_fs_snapshots_traits::{FsSnapshotProvider, SnapshotProviderKind, WorkingCopyMode};
#[cfg(any(feature = "git", feature = "zfs"))]
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(all(unix, any(feature = "btrfs", feature = "zfs")))]
use std::ffi::CString;
#[cfg(all(unix, any(feature = "btrfs", feature = "zfs")))]
use std::os::unix::ffi::OsStrExt;

#[cfg(all(unix, any(feature = "btrfs", feature = "zfs")))]
use libc::{EDQUOT, ENOSPC};
#[cfg(not(all(unix, any(feature = "btrfs", feature = "zfs"))))]
#[allow(dead_code)]
const ENOSPC: i32 = -1;
#[cfg(not(all(unix, any(feature = "btrfs", feature = "zfs"))))]
#[allow(dead_code)]
const EDQUOT: i32 = -1;

#[cfg(any(feature = "btrfs", feature = "zfs"))]
use std::process::Command;

#[cfg(feature = "git")]
use ah_fs_snapshots::GitProvider;

#[cfg(feature = "git")]
use ah_repo::test_helpers::{git_available, initialize_git_repo};

#[cfg(feature = "zfs")]
use crate::zfs::TestZfsChildDataset;
#[cfg(feature = "zfs")]
use crate::{zfs_available, zfs_is_root};

#[cfg(feature = "zfs")]
use ah_fs_snapshots::ZfsProvider;

#[cfg(feature = "btrfs")]
use crate::btrfs::TestBtrfsChildSubvol;
#[cfg(feature = "btrfs")]
use crate::{btrfs_available, btrfs_is_root};

#[cfg(feature = "btrfs")]
use ah_fs_snapshots::BtrfsProvider;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use ah_fs_snapshots::AgentHarborFsProvider;
// `AgentHarborFsMode` selection is only referenced by the Linux/macOS matrix
// (interpose / fuse dispatch). Windows uses a dedicated `AgentHarborFsMode::Auto`
// path that constructs the provider without inspecting the enum value.
#[cfg(any(target_os = "linux", target_os = "macos"))]
use ah_fs_snapshots::AgentHarborFsMode;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::agentharborfs;

// Used by macOS-only matrix code at line 355 and by a Linux+macOS unit test;
// in the Linux lib build (without `#[test]`) the call at 355 is gated out, so
// this is dead from the lib's perspective. The allow keeps clippy happy
// without losing the helper.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
fn agentharborfs_mode_for_transport(transport: agentharborfs::Transport) -> AgentHarborFsMode {
    match transport {
        agentharborfs::Transport::Fuse => AgentHarborFsMode::Fuse,
        agentharborfs::Transport::Interpose => AgentHarborFsMode::Interpose,
        agentharborfs::Transport::FSKit => AgentHarborFsMode::FSKit,
        // WinFSP is handled by a dedicated Windows code path rather than the
        // AgentHarborFsProvider mode enum used by Unix transports.
        agentharborfs::Transport::WinFsp => AgentHarborFsMode::Auto,
    }
}

struct MatrixOutcome {
    creation_time: Duration,
    cleanup_time: Duration,
    repo_path: PathBuf,
}

struct WorkspaceCleanupGuard<'a, P: FsSnapshotProvider + ?Sized> {
    provider: &'a P,
    provider_name: String,
    token: Option<String>,
}

struct SnapshotCleanupGuard<'a, P: FsSnapshotProvider + ?Sized> {
    provider: &'a P,
    provider_name: String,
    snapshot: Option<ah_fs_snapshots_traits::SnapshotRef>,
}

impl<'a, P: FsSnapshotProvider + ?Sized> SnapshotCleanupGuard<'a, P> {
    fn new(
        provider: &'a P,
        provider_name: &str,
        snapshot: ah_fs_snapshots_traits::SnapshotRef,
    ) -> Self {
        Self {
            provider,
            provider_name: provider_name.to_string(),
            snapshot: Some(snapshot),
        }
    }

    fn cleanup(mut self) -> Result<()> {
        if let Some(snapshot) = self.snapshot.take() {
            match self.provider.delete_snapshot(&snapshot) {
                Ok(()) => Ok(()),
                Err(err) => {
                    self.snapshot = Some(snapshot);
                    Err(err.into())
                }
            }
        } else {
            Ok(())
        }
    }
}

impl<P: FsSnapshotProvider + ?Sized> Drop for SnapshotCleanupGuard<'_, P> {
    fn drop(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            if let Err(err) = self.provider.delete_snapshot(&snapshot) {
                tracing::warn!(
                    provider = %self.provider_name,
                    snapshot_id = %snapshot.id,
                    error = %err,
                    "Failed to cleanup provider snapshot from guard drop"
                );
            }
        }
    }
}

fn snapshot_cleanup_is_supported(snapshot: &ah_fs_snapshots_traits::SnapshotRef) -> bool {
    // Btrfs and ZFS implement FsSnapshotProvider::delete_snapshot. AgentHarborFS
    // creates durable core snapshots, but its provider/control protocol does
    // not yet expose individual snapshot deletion; calling the trait default
    // would turn every successful matrix run into an error. Git snapshots are
    // commits, for which individual deletion is intentionally unsupported.
    matches!(
        snapshot.provider,
        SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs
    )
}

impl<'a, P: FsSnapshotProvider + ?Sized> WorkspaceCleanupGuard<'a, P> {
    fn new(provider: &'a P, provider_name: &str, token: String) -> Self {
        Self {
            provider,
            provider_name: provider_name.to_string(),
            token: Some(token),
        }
    }

    fn cleanup(mut self) -> Result<()> {
        if let Some(token) = self.token.as_deref() {
            self.provider.cleanup(token)?;
        }
        self.token = None;
        Ok(())
    }
}

impl<P: FsSnapshotProvider + ?Sized> Drop for WorkspaceCleanupGuard<'_, P> {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            if let Err(err) = self.provider.cleanup(&token) {
                tracing::warn!(
                    provider = %self.provider_name,
                    cleanup_token = %token,
                    error = %err,
                    "Failed to cleanup provider workspace from guard drop"
                );
            }
        }
    }
}

pub fn provider_matrix(provider: &str) -> Result<()> {
    match provider {
        "git" => {
            #[cfg(feature = "git")]
            {
                let outcome = provider_matrix_git()?;
                verify_performance(
                    "Git",
                    &outcome,
                    Duration::from_secs_f32(2.0),
                    Duration::from_secs_f32(2.0),
                )?;
                run_concurrency_test(
                    "Git",
                    outcome.repo_path.as_path(),
                    WorkingCopyMode::Worktree,
                    1,
                    GitProvider::new,
                )?;
                run_error_handling_test("Git", WorkingCopyMode::Worktree, GitProvider::new)?;
                // Git branch reuse test needs its own repository since the matrix test
                // cleans up its temp directory. Create a fresh one for this test.
                {
                    let reuse_temp = tempfile::tempdir()
                        .context("failed to create Git branch reuse test directory")?;
                    populate_test_repo(reuse_temp.path())?;
                    initialize_git_repo(reuse_temp.path())
                        .map_err(|err| anyhow!("failed to init git repo for reuse test: {err}"))?;
                    run_branch_reuse_test(
                        "Git",
                        reuse_temp.path(),
                        WorkingCopyMode::Worktree,
                        GitProvider::new,
                    )?;
                    run_branch_reuse_error_test(
                        "Git",
                        reuse_temp.path(),
                        WorkingCopyMode::Worktree,
                        GitProvider::new,
                    )?;
                }
                Ok(())
            }
            #[cfg(not(feature = "git"))]
            {
                tracing::info!("Skipping Git provider matrix: git feature disabled");
                Ok(())
            }
        }
        #[cfg(feature = "btrfs")]
        "btrfs" => {
            if !btrfs_available() {
                tracing::info!("Skipping Btrfs provider matrix: Btrfs tooling not available");
                return Ok(());
            }

            let child = match TestBtrfsChildSubvol::new("btrfs_matrix") {
                Ok(c) => c,
                Err(err) => {
                    tracing::info!(error = ?err, "Skipping Btrfs provider matrix: shared test filesystem not available. Run 'just create-test-filesystems'");
                    return Ok(());
                }
            };
            let repo_path = child.path.clone();

            populate_test_repo(&repo_path)?;

            let provider = BtrfsProvider::new();
            let outcome = run_matrix_common(
                "Btrfs",
                &provider,
                &repo_path,
                WorkingCopyMode::CowOverlay,
                Some(WorkingCopyMode::CowOverlay),
            )?;
            verify_performance(
                "Btrfs",
                &outcome,
                Duration::from_secs_f32(3.0),
                Duration::from_secs_f32(2.0),
            )?;
            run_concurrency_test(
                "Btrfs",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                3,
                BtrfsProvider::new,
            )?;
            run_space_efficiency_test(
                "Btrfs",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                512 * 1024,
                BtrfsProvider::new,
            )?;
            run_btrfs_quota_test(outcome.repo_path.as_path(), WorkingCopyMode::CowOverlay)?;
            run_error_handling_test("Btrfs", WorkingCopyMode::CowOverlay, BtrfsProvider::new)?;
            run_branch_reuse_test(
                "Btrfs",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                BtrfsProvider::new,
            )?;
            run_branch_reuse_error_test(
                "Btrfs",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                BtrfsProvider::new,
            )?;
            Ok(())
        }
        #[cfg(not(feature = "btrfs"))]
        "btrfs" => {
            tracing::info!("Skipping Btrfs provider matrix: btrfs feature disabled");
            Ok(())
        }
        #[cfg(feature = "zfs")]
        "zfs" => {
            if !zfs_available() {
                tracing::info!("Skipping ZFS provider matrix: ZFS tooling not available");
                return Ok(());
            }

            let child = match TestZfsChildDataset::new("matrix_zfs") {
                Ok(c) => c,
                Err(err) => {
                    tracing::info!(error = ?err, "Skipping ZFS provider matrix: shared test filesystem not available. Run 'just create-test-filesystems'");
                    return Ok(());
                }
            };
            let mount_point = child.mount_point.clone();

            populate_test_repo(&mount_point)?;

            let provider = ZfsProvider::new();
            let outcome = run_matrix_common(
                "ZFS",
                &provider,
                &mount_point,
                WorkingCopyMode::Worktree,
                Some(WorkingCopyMode::Worktree),
            )?;
            verify_performance(
                "ZFS",
                &outcome,
                Duration::from_secs_f32(5.0),
                Duration::from_secs_f32(3.0),
            )?;
            run_concurrency_test(
                "ZFS",
                outcome.repo_path.as_path(),
                WorkingCopyMode::Worktree,
                4,
                ZfsProvider::new,
            )?;
            run_space_efficiency_test(
                "ZFS",
                outcome.repo_path.as_path(),
                WorkingCopyMode::Worktree,
                1024 * 1024,
                ZfsProvider::new,
            )?;
            run_zfs_quota_test(outcome.repo_path.as_path(), WorkingCopyMode::Worktree)?;
            run_error_handling_test("ZFS", WorkingCopyMode::Worktree, ZfsProvider::new)?;
            run_branch_reuse_test(
                "ZFS",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                ZfsProvider::new,
            )?;
            run_branch_reuse_error_test(
                "ZFS",
                outcome.repo_path.as_path(),
                WorkingCopyMode::CowOverlay,
                ZfsProvider::new,
            )?;
            Ok(())
        }
        #[cfg(not(feature = "zfs"))]
        "zfs" => {
            tracing::info!("Skipping ZFS provider matrix: zfs feature disabled");
            Ok(())
        }

        "agentharborfs" => {
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            {
                // Check if we're running in FUSE mode (transport=fuse)
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    let transport = agentharborfs::requested_transport();
                    if matches!(transport, agentharborfs::Transport::Fuse) {
                        // FUSE mode: repo must be inside the FUSE mount point
                        agentharborfs_provider_matrix_fuse()
                    } else {
                        // Interpose mode: temp directories must be inside the workspace because
                        // the interpose shim intercepts ALL filesystem operations and restricts
                        // them to the workspace root.
                        #[cfg(target_os = "macos")]
                        {
                            // Check if we have the repo root from the daemon (set by the test harness).
                            // If so, create temp directories inside the workspace.
                            let temp_dir = match transport {
                                agentharborfs::Transport::Interpose => {
                                    if let Ok(repo_root) =
                                        std::env::var("AGENTHARBORFS_INTERPOSE_REPO_ROOT")
                                    {
                                        let workspace_tmp =
                                            std::path::Path::new(&repo_root).join("tmp");
                                        // Ensure the tmp directory exists inside the interposed workspace.
                                        std::fs::create_dir_all(&workspace_tmp)
                                            .context("failed to create workspace tmp directory")?;
                                        tempfile::Builder::new()
                                            .prefix("agentharborfs-matrix-")
                                            .tempdir_in(&workspace_tmp)
                                            .context(
                                                "failed to create AgentHarborFS matrix repository in workspace",
                                            )?
                                    } else {
                                        // Fallback to system temp (this will fail under interpose mode but
                                        // might work in standalone scenarios without the shim active).
                                        tempfile::tempdir().context(
                                            "failed to create AgentHarborFS matrix repository",
                                        )?
                                    }
                                }
                                agentharborfs::Transport::FSKit
                                | agentharborfs::Transport::WinFsp => tempfile::tempdir()
                                    .context("failed to create AgentHarborFS matrix repository")?,
                                agentharborfs::Transport::Fuse => unreachable!("handled above"),
                            };
                            populate_test_repo(temp_dir.path())?;

                            let provider_mode = agentharborfs_mode_for_transport(transport);
                            tracing::info!(
                                transport = ?transport,
                                mode = ?provider_mode,
                                "AgentHarborFS provider matrix selected transport mode"
                            );
                            let provider = AgentHarborFsProvider::with_mode(provider_mode);

                            // Run full matrix test. Scoped export is now automatic via META_EXPORT_SCOPE
                            // metadata set in snapshot_now, which tells mount_readonly to export only
                            // the workspace subtree instead of the entire repo.
                            let outcome = run_matrix_common(
                                "AgentHarborFS",
                                &provider,
                                temp_dir.path(),
                                WorkingCopyMode::CowOverlay,
                                Some(WorkingCopyMode::CowOverlay),
                            )?;

                            // FSKit transport involves disk image creation + kernel mount,
                            // which is inherently slower than interpose (IPC to existing daemon).
                            let creation_budget =
                                if matches!(transport, agentharborfs::Transport::FSKit) {
                                    Duration::from_secs(10)
                                } else {
                                    Duration::from_secs(5)
                                };
                            verify_performance(
                                "AgentHarborFS",
                                &outcome,
                                creation_budget,
                                Duration::from_secs(5),
                            )?;

                            // Run additional tests
                            run_concurrency_test(
                                "AgentHarborFS",
                                outcome.repo_path.as_path(),
                                WorkingCopyMode::CowOverlay,
                                3,
                                move || AgentHarborFsProvider::with_mode(provider_mode),
                            )?;
                            run_error_handling_test(
                                "AgentHarborFS",
                                WorkingCopyMode::CowOverlay,
                                move || AgentHarborFsProvider::with_mode(provider_mode),
                            )?;
                            run_branch_reuse_error_test(
                                "AgentHarborFS",
                                outcome.repo_path.as_path(),
                                WorkingCopyMode::CowOverlay,
                                move || AgentHarborFsProvider::with_mode(provider_mode),
                            )?;

                            // Prevent TempDir's Drop from calling remove_dir_all through the
                            // interpose shim. The shim's directory traversal (fdopendir returning
                            // a fake DIR* handle) causes SIGSEGV when libc tries to use the
                            // pointer. The workspace is ephemeral (managed by the daemon) so
                            // leaking the path is safe.
                            let _ = temp_dir.keep();

                            Ok(())
                        }
                        #[cfg(target_os = "linux")]
                        {
                            // Linux non-FUSE: use the FUSE harness anyway for consistency
                            agentharborfs_provider_matrix_fuse()
                        }
                    }
                }

                #[cfg(target_os = "windows")]
                {
                    agentharborfs_provider_matrix_winfsp()
                }
            }

            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                tracing::info!("AgentHarborFS provider matrix is only supported on this platform");
                Ok(())
            }
        }
        other => bail!("unsupported provider '{}' for matrix run", other),
    }
}

/// AgentHarborFS provider matrix for WinFSP mode (Windows).
/// Requires AGENTHARBORFS control path to point at a live WinFSP mount control file.
#[cfg(target_os = "windows")]
fn agentharborfs_provider_matrix_winfsp() -> Result<()> {
    use ah_fs_snapshots::FsSnapshotProvider;

    let cwd = std::env::current_dir().context("failed to resolve current directory")?;
    let control_path = std::env::var("AGENTHARBORFS_CONTROL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| cwd.join(".agentharborfs").join("control"));

    if !control_path.exists() {
        tracing::info!(
            control = %control_path.display(),
            "Skipping AgentHarborFS WinFSP provider matrix: control file is missing"
        );
        return Ok(());
    }

    let mount_root = match control_path.parent().and_then(|p| p.parent()) {
        Some(path) => path.to_path_buf(),
        None => {
            tracing::info!(
                control = %control_path.display(),
                "Skipping AgentHarborFS WinFSP provider matrix: invalid control file layout"
            );
            return Ok(());
        }
    };

    // On WinFSP mounts the root may be read-only for directory creation.
    // Keep the test repository on host FS and reach AgentHarborFS through the explicit control path.
    let repo = tempfile::tempdir().context("failed to create AgentHarborFS WinFSP matrix repo")?;
    populate_test_repo(repo.path())?;
    let provider = AgentHarborFsProvider::new();
    let workspace = provider.prepare_writable_workspace_with_socket(
        repo.path(),
        WorkingCopyMode::CowOverlay,
        &control_path,
    )?;
    ensure!(
        workspace.exec_path.starts_with(&mount_root),
        "expected WinFSP exec path inside mount root {}, got {}",
        mount_root.display(),
        workspace.exec_path.display()
    );

    // CoW-isolation canary: write a sentinel through `workspace.exec_path`
    // and assert it does NOT appear at the same relative path inside the
    // host source repo. The earlier WinFSP-passthrough regression that
    // shipped (overlay advertised `CowOverlay` mode but the WinFSP host
    // forwarded writes straight to the lower_root) would have been caught
    // at this step. Use a uniquely-named canary so a stale leftover from a
    // previous run never gives a false negative.
    let canary_rel = format!(
        "winfsp_isolation_canary_{}.txt",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let canary_in_workspace = workspace.exec_path.join(&canary_rel);
    std::fs::write(&canary_in_workspace, "wrote-from-inside-WinFSP-overlay")
        .context("failed to write isolation canary through WinFSP workspace")?;
    ensure!(
        canary_in_workspace.exists(),
        "canary not visible inside the WinFSP workspace at {}",
        canary_in_workspace.display()
    );
    let canary_at_host = repo.path().join(&canary_rel);
    ensure!(
        !canary_at_host.exists(),
        "WinFSP AgentHarborFS overlay leaked write to host source repo: \
         canary written through {} appeared at host path {}. \
         The advertised `CowOverlay` mode is currently passthrough.",
        canary_in_workspace.display(),
        canary_at_host.display()
    );

    let snapshot = provider
        .snapshot_now(&workspace, Some("agentharborfs-matrix"))
        .context("failed to snapshot AgentHarborFS WinFSP workspace")?;
    let readonly = provider
        .mount_readonly(&snapshot)
        .context("failed to mount AgentHarborFS WinFSP snapshot readonly")?;
    ensure!(
        readonly.exists(),
        "readonly export path does not exist: {}",
        readonly.display()
    );
    let branch = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        .context("failed to branch from AgentHarborFS snapshot")?;
    ensure!(
        branch.exec_path.exists(),
        "branch workspace path does not exist: {}",
        branch.exec_path.display()
    );

    provider.cleanup(&branch.cleanup_token)?;
    provider.cleanup(&workspace.cleanup_token)?;
    if readonly.exists() {
        ensure!(
            is_directory_empty(&readonly)?,
            "readonly export should be empty after cleanup: {}",
            readonly.display()
        );
    }

    tracing::info!("AgentHarborFS provider matrix completed successfully");

    Ok(())
}

#[cfg(feature = "git")]
fn commit_git_fixture_file(
    repo_path: &Path,
    relative_path: &str,
    commit_message: &str,
) -> Result<()> {
    let run_git = |operation: &str, args: &[&str]| -> Result<()> {
        let output = std::process::Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(repo_path)
            .reliable_output()
            .with_context(|| {
                format!(
                    "failed to run git while attempting to {operation} fixture file \
                     `{relative_path}` in {}",
                    repo_path.display()
                )
            })?;

        if !output.status.success() {
            bail!(
                "failed to {operation} Git fixture file `{relative_path}` in {} \
                 (status {})\nstdout:\n{}\nstderr:\n{}",
                repo_path.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok(())
    };

    run_git("stage", &["add", "--", relative_path])?;
    run_git(
        "commit",
        &[
            "commit",
            "--only",
            "-m",
            commit_message,
            "--",
            relative_path,
        ],
    )
}

#[cfg(feature = "git")]
fn provider_matrix_git() -> Result<MatrixOutcome> {
    if !git_available() {
        bail!("git command not available on PATH");
    }

    let temp_dir = tempfile::tempdir().context("failed to create matrix repository directory")?;
    populate_test_repo(temp_dir.path())?;
    initialize_git_repo(temp_dir.path())
        .map_err(|err| anyhow::anyhow!("failed to initialise git repository: {err}"))?;
    let marker_name = "git_matrix_marker.txt";
    fs::write(
        temp_dir.path().join(marker_name),
        "Initial Git matrix marker content",
    )
    .context("failed to write initial Git matrix marker")?;
    commit_git_fixture_file(
        temp_dir.path(),
        marker_name,
        "Track Git matrix marker fixture",
    )?;

    let provider = GitProvider::new();
    run_matrix_common(
        "Git",
        &provider,
        temp_dir.path(),
        WorkingCopyMode::Worktree,
        Some(WorkingCopyMode::Worktree),
    )
}

/// AgentHarborFS provider matrix for FUSE mode (Linux and macOS).
/// Creates the test repo inside the FUSE mount point.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn agentharborfs_provider_matrix_fuse() -> Result<()> {
    use std::env;

    let harness = match agentharborfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            tracing::info!("Skipping AgentHarborFS FUSE provider matrix: {err}");
            return Ok(());
        }
    };
    let repo = match harness.prepare_repo("agentharborfs-matrix") {
        Ok(repo) => repo,
        Err(err) => {
            tracing::info!(
                "Skipping AgentHarborFS FUSE provider matrix: unable to create repo ({err})"
            );
            return Ok(());
        }
    };
    tracing::info!(
        repo = %repo.path().display(),
        backstore = env::var("AGENTHARBORFS_FUSE_BACKSTORE").ok(),
        "AgentHarborFS FUSE matrix workspace prepared"
    );
    populate_test_repo(repo.path())?;

    // Use FUSE mode explicitly since we're in the FUSE code path.
    // AgentHarborFsProvider::new() defaults to Auto which becomes Interpose on macOS.
    let provider = AgentHarborFsProvider::with_mode(ah_fs_snapshots::AgentHarborFsMode::Fuse);
    let outcome = run_matrix_common(
        "AgentHarborFS",
        &provider,
        repo.path(),
        WorkingCopyMode::CowOverlay,
        Some(WorkingCopyMode::CowOverlay),
    )?;
    verify_performance(
        "AgentHarborFS",
        &outcome,
        Duration::from_secs_f32(5.0),
        Duration::from_secs_f32(5.0),
    )?;
    // Use FUSE mode factory for all tests in the FUSE path
    fn fuse_provider_factory() -> AgentHarborFsProvider {
        AgentHarborFsProvider::with_mode(ah_fs_snapshots::AgentHarborFsMode::Fuse)
    }
    run_concurrency_test(
        "AgentHarborFS",
        outcome.repo_path.as_path(),
        WorkingCopyMode::CowOverlay,
        3,
        fuse_provider_factory,
    )?;
    run_error_handling_test(
        "AgentHarborFS",
        WorkingCopyMode::CowOverlay,
        fuse_provider_factory,
    )?;
    // AgentHarborFS branch reuse is tested via the CLI in test-agentharborfs-sandbox.sh (T16.3)
    // The AgentHarborFsProvider.prepare_writable_workspace_with_branch is called there
    run_branch_reuse_error_test(
        "AgentHarborFS",
        outcome.repo_path.as_path(),
        WorkingCopyMode::CowOverlay,
        fuse_provider_factory,
    )?;
    Ok(())
}

fn run_matrix_common<P>(
    provider_name: &str,
    provider: &P,
    repo_path: &Path,
    workspace_mode: WorkingCopyMode,
    branch_mode: Option<WorkingCopyMode>,
) -> Result<MatrixOutcome>
where
    P: FsSnapshotProvider,
{
    let capabilities = provider.detect_capabilities(repo_path);
    tracing::info!(
        "{} matrix capabilities: kind={:?}, score={}, supports_cow={}",
        provider_name,
        capabilities.kind,
        capabilities.score,
        capabilities.supports_cow_overlay
    );
    ensure!(
        capabilities.score > 0,
        "{} provider reported zero capability score for repo {}",
        provider_name,
        repo_path.display()
    );

    let marker_name = format!("{}_matrix_marker.txt", provider_name.to_lowercase());
    let marker_content = format!("Matrix marker generated by {}", provider_name);
    let base_repo_marker_path = std::env::var_os("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| repo_path.to_path_buf())
        .join(&marker_name);
    let base_repo_marker_before = match fs::read(&base_repo_marker_path) {
        Ok(contents) => Some(contents),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "failed to read base repository marker at {} before workspace preparation",
                    base_repo_marker_path.display()
                )
            });
        }
    };

    let creation_start = Instant::now();
    let workspace = provider
        .prepare_writable_workspace(repo_path, workspace_mode)
        .with_context(|| format!("failed to prepare {} writable workspace", provider_name))?;
    let workspace_cleanup =
        WorkspaceCleanupGuard::new(provider, provider_name, workspace.cleanup_token.clone());
    let creation_time = creation_start.elapsed();
    tracing::info!(
        "{} matrix workspace: {}",
        provider_name,
        workspace.exec_path.display()
    );
    if std::env::var("FS_SNAPSHOTS_HARNESS_DEBUG").is_ok() {
        tracing::info!(
            "{} matrix env AGENTHARBORFS_INTERPOSE_SOCKET={:?}",
            provider_name,
            std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET")
        );
    }
    ensure!(
        workspace.exec_path.exists(),
        "{} workspace path should exist",
        provider_name
    );

    ensure!(
        workspace.exec_path.join("README.md").exists(),
        "{} workspace missing README.md",
        provider_name
    );

    let marker_path = workspace.exec_path.join(&marker_name);
    fs::write(&marker_path, &marker_content)
        .context("failed to write matrix marker into workspace")?;
    tracing::info!(
        marker_path = %marker_path.display(),
        marker_exists = marker_path.exists(),
        "wrote matrix marker"
    );
    ensure!(
        marker_path.exists(),
        "matrix marker not created inside workspace"
    );
    // CoW-isolation invariant: any write through `workspace.exec_path` MUST
    // NOT mutate the underlying host source tree at `repo_path`. The Git
    // matrix deliberately starts with a tracked marker, so preserve its exact
    // source content; providers whose source marker was absent must keep it
    // absent. A passthrough provider violates either form of the assertion.
    if base_repo_marker_path == marker_path {
        tracing::info!(
            provider = provider_name,
            marker_path = %marker_path.display(),
            "skipping base repository marker check because this harness did not expose a distinct AgentHarborFS backstore path"
        );
    } else {
        match base_repo_marker_before {
            Some(expected_contents) => {
                let observed_contents = fs::read(&base_repo_marker_path).with_context(|| {
                    format!(
                        "base repository marker at {} disappeared after workspace write",
                        base_repo_marker_path.display()
                    )
                })?;
                ensure!(
                    observed_contents == expected_contents,
                    "{} matrix marker content changed in the base repository at {} \
                     (CoW isolation violated — writes through the workspace overlay \
                     leaked through to the underlying source tree, indicating the \
                     provider is passthrough instead of CoW)",
                    provider_name,
                    base_repo_marker_path.display()
                );
            }
            None => {
                ensure!(
                    !base_repo_marker_path.try_exists().with_context(|| format!(
                        "failed to inspect base repository marker at {} after workspace write",
                        base_repo_marker_path.display()
                    ))?,
                    "{} matrix marker should not appear in the base repository at {} \
                     (CoW isolation violated — writes through the workspace overlay \
                     leaked through to the underlying source tree, indicating the \
                     provider is passthrough instead of CoW)",
                    provider_name,
                    base_repo_marker_path.display()
                );
            }
        }
    }

    let snapshot = provider
        .snapshot_now(&workspace, Some("matrix-snapshot"))
        .with_context(|| format!("failed to create {} matrix snapshot", provider_name))?;
    tracing::info!("{} matrix snapshot created: {}", provider_name, snapshot.id);
    // ZFS and Btrfs snapshots must stay owned by this scope until their
    // descendants are gone. Git has no individually reclaimable snapshot, and
    // AgentHarborFS does not currently expose individual deletion through this trait.
    let snapshot_cleanup = snapshot_cleanup_is_supported(&snapshot)
        .then(|| SnapshotCleanupGuard::new(provider, provider_name, snapshot.clone()));
    tracing::info!(
        marker_still_exists = marker_path.exists(),
        "after snapshot creation"
    );

    let mut readonly_export: Option<PathBuf> = None;
    match provider.mount_readonly(&snapshot) {
        Ok(readonly_path) => {
            tracing::info!(
                "{} matrix readonly mount: {}",
                provider_name,
                readonly_path.display()
            );
            let readonly_marker = readonly_path.join(&marker_name);
            ensure!(
                readonly_marker.exists(),
                "matrix readonly mount missing workspace marker"
            );
            let readonly_marker_content = fs::read_to_string(&readonly_marker)
                .context("failed to read matrix marker from readonly mount")?;
            ensure!(
                readonly_marker_content == marker_content,
                "matrix readonly mount contained stale workspace marker content"
            );
            readonly_export = Some(readonly_path);
        }
        Err(err) => {
            tracing::info!(
                "{} matrix readonly mount unavailable: {}",
                provider_name,
                err
            );
        }
    }
    tracing::info!(
        "{} matrix recorded readonly export: {}",
        provider_name,
        readonly_export.is_some()
    );

    if let Some(mode) = branch_mode {
        match provider.branch_from_snapshot(&snapshot, mode) {
            Ok(branch_ws) => {
                let branch_cleanup = WorkspaceCleanupGuard::new(
                    provider,
                    provider_name,
                    branch_ws.cleanup_token.clone(),
                );
                tracing::info!(
                    "{} matrix branch workspace: {}",
                    provider_name,
                    branch_ws.exec_path.display()
                );
                let branch_marker = branch_ws.exec_path.join(&marker_name);
                tracing::info!(
                    branch_marker_path = %branch_marker.display(),
                    branch_marker_exists = branch_marker.exists(),
                    "checking branch marker"
                );
                let branch_result = (|| -> Result<()> {
                    ensure!(
                        branch_ws.exec_path.join(&marker_name).exists(),
                        "matrix branch workspace missing workspace marker"
                    );
                    let branch_marker_content = fs::read_to_string(&branch_marker)
                        .context("failed to read matrix marker from branch workspace")?;
                    ensure!(
                        branch_marker_content == marker_content,
                        "matrix branch workspace contained stale workspace marker content"
                    );
                    Ok(())
                })();

                branch_cleanup.cleanup().with_context(|| {
                    format!(
                        "failed to cleanup {} matrix branch workspace",
                        provider_name
                    )
                })?;

                branch_result?;
            }
            Err(err) => {
                tracing::info!(
                    "{} matrix branch creation unavailable: {}",
                    provider_name,
                    err
                );
            }
        }
    } else {
        tracing::info!(
            "{} matrix branch step skipped because branch mode is not supported",
            provider_name
        );
    }

    if let Some(snapshot_cleanup) = snapshot_cleanup {
        snapshot_cleanup.cleanup().with_context(|| {
            format!(
                "failed to cleanup {} matrix snapshot {}",
                provider_name, snapshot.id
            )
        })?;
    }

    let cleanup_start = Instant::now();
    workspace_cleanup.cleanup().with_context(|| {
        format!(
            "failed to cleanup {} matrix writable workspace",
            provider_name
        )
    })?;
    let cleanup_time = cleanup_start.elapsed();
    if let Some(readonly_path) = readonly_export {
        if readonly_path.exists() {
            ensure!(
                is_directory_empty(&readonly_path)?,
                "{} readonly export at {} should be removed or empty after cleanup",
                provider_name,
                readonly_path.display()
            );
            tracing::info!(
                "{} matrix readonly export cleaned: {}",
                provider_name,
                readonly_path.display()
            );
        } else {
            tracing::info!(
                "{} matrix readonly export removed: {}",
                provider_name,
                readonly_path.display()
            );
        }
    } else {
        tracing::info!(
            "{} matrix readonly export not produced; skipping cleanup assertion",
            provider_name
        );
    }
    tracing::info!("{} provider matrix completed successfully", provider_name);
    tracing::info!(
        "SESSION_ID_LOGGING: Provider matrix completed for {}",
        provider_name
    );
    Ok(MatrixOutcome {
        creation_time,
        cleanup_time,
        repo_path: repo_path.to_path_buf(),
    })
}

fn is_directory_empty(path: &Path) -> Result<bool> {
    match fs::read_dir(path) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err.into()),
    }
}

fn verify_performance(
    provider_name: &str,
    outcome: &MatrixOutcome,
    max_creation: Duration,
    max_cleanup: Duration,
) -> Result<()> {
    tracing::info!(
        "{} performance metrics: creation {:?}, cleanup {:?}",
        provider_name,
        outcome.creation_time,
        outcome.cleanup_time
    );
    ensure!(
        outcome.creation_time <= max_creation,
        "{} workspace creation exceeded budget {:?} (observed {:?})",
        provider_name,
        max_creation,
        outcome.creation_time
    );
    ensure!(
        outcome.cleanup_time <= max_cleanup,
        "{} workspace cleanup exceeded budget {:?} (observed {:?})",
        provider_name,
        max_cleanup,
        outcome.cleanup_time
    );
    Ok(())
}

fn run_concurrency_test<P, F>(
    provider_name: &str,
    repo_path: &Path,
    mode: WorkingCopyMode,
    concurrency: usize,
    factory: F,
) -> Result<()>
where
    P: FsSnapshotProvider + Send + 'static,
    F: Fn() -> P + Send + Sync + Clone + 'static,
{
    if concurrency <= 1 {
        return Ok(());
    }
    tracing::info!(
        "{} concurrency test: launching {} workers",
        provider_name,
        concurrency
    );

    let mut handles = Vec::with_capacity(concurrency);
    for index in 0..concurrency {
        let repo = repo_path.to_path_buf();
        let factory = factory.clone();
        let provider_label = provider_name.to_string();
        handles.push(thread::spawn(move || -> Result<()> {
            let provider = factory();
            let workspace = provider
                .prepare_writable_workspace(&repo, mode)
                .context("concurrency worker failed to prepare workspace")?;
            let cleanup = WorkspaceCleanupGuard::new(
                &provider,
                &provider_label,
                workspace.cleanup_token.clone(),
            );
            let worker_result = (|| -> Result<()> {
                let thread_file = workspace.exec_path.join(format!("thread_{index}.txt"));
                fs::write(&thread_file, format!("content from worker {index}"))
                    .context("failed to write thread file inside workspace")?;
                ensure!(
                    workspace.exec_path.join("README.md").exists(),
                    "workspace missing README after concurrency preparation"
                );
                Ok(())
            })();

            cleanup.cleanup().context("concurrency worker failed to cleanup workspace")?;
            worker_result?;
            Ok(())
        }));
    }

    for handle in handles {
        handle
            .join()
            .map_err(|_| anyhow!("{} concurrency worker panicked", provider_name))??;
    }
    tracing::info!("{} concurrency test completed", provider_name);
    Ok(())
}

#[cfg(any(feature = "btrfs", feature = "zfs"))]
fn run_space_efficiency_test<P, F>(
    provider_name: &str,
    repo_path: &Path,
    mode: WorkingCopyMode,
    max_delta_bytes: u64,
    factory: F,
) -> Result<()>
where
    P: FsSnapshotProvider,
    F: Fn() -> P,
{
    tracing::info!(
        "{} space efficiency test: max additional usage {} bytes",
        provider_name,
        max_delta_bytes
    );

    let baseline = filesystem_used_bytes(repo_path)
        .with_context(|| format!("failed to measure baseline usage for {}", provider_name))?;

    let provider = factory();
    let workspace = provider.prepare_writable_workspace(repo_path, mode).with_context(|| {
        format!(
            "{} failed to prepare workspace for space test",
            provider_name
        )
    })?;

    let after = filesystem_used_bytes(repo_path).with_context(|| {
        format!(
            "failed to measure post-creation usage for {}",
            provider_name
        )
    })?;
    let delta = after.saturating_sub(baseline);
    tracing::info!(
        "{} space efficiency delta: {} bytes (baseline {}, after {})",
        provider_name,
        delta,
        baseline,
        after
    );

    let cleanup_token = workspace.cleanup_token.clone();
    provider
        .cleanup(&cleanup_token)
        .with_context(|| format!("{} failed to cleanup space test workspace", provider_name))?;

    ensure!(
        delta <= max_delta_bytes,
        "{} workspace inflated backing store by {} bytes (budget {})",
        provider_name,
        delta,
        max_delta_bytes
    );

    Ok(())
}

#[cfg(any(feature = "btrfs", feature = "zfs"))]
fn filesystem_used_bytes(path: &Path) -> Result<u64> {
    #[cfg(unix)]
    {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .context("failed to convert path to C string")?;

        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(io::Error::last_os_error().into());
        }

        let block_size = stat.f_bsize as u128;
        let used_blocks = (stat.f_blocks - stat.f_bfree) as u128;
        let bytes_used = block_size * used_blocks;
        Ok(bytes_used as u64)
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        anyhow::bail!("filesystem usage measurement not implemented on this platform");
    }
}

#[cfg(feature = "btrfs")]
fn run_btrfs_quota_test(repo_path: &Path, mode: WorkingCopyMode) -> Result<()> {
    if !btrfs_available() || !btrfs_is_root() {
        return Ok(());
    }
    tracing::info!("Btrfs quota enforcement test starting");
    let enable_status = Command::new("btrfs")
        .args(["quota", "enable"])
        .arg(repo_path)
        .status()
        .context("failed to enable btrfs quota")?;
    if !enable_status.success() {
        tracing::info!("Btrfs quota enable failed, skipping quota test");
        return Ok(());
    }

    let provider = BtrfsProvider::new();
    let workspace = provider.prepare_writable_workspace(repo_path, mode)?;
    let quota_limit = "10M";
    let limit_status = Command::new("btrfs")
        .args(["qgroup", "limit", quota_limit])
        .arg(&workspace.exec_path)
        .status()
        .context("failed to set btrfs qgroup limit")?;
    if !limit_status.success() {
        tracing::info!("Btrfs qgroup limit failed, skipping quota test");
        provider.cleanup(&workspace.cleanup_token)?;
        return Ok(());
    }

    let large_file = workspace.exec_path.join("quota_stress.bin");
    let payload = vec![0u8; 15 * 1024 * 1024];
    let write_result = fs::write(&large_file, payload);
    let quota_enforced = matches!(&write_result, Err(err) if matches!(err.raw_os_error(), Some(code) if code == ENOSPC || code == EDQUOT));

    let _ = fs::remove_file(&large_file);
    let _ = Command::new("btrfs")
        .args(["qgroup", "limit", "none"])
        .arg(&workspace.exec_path)
        .status();
    provider.cleanup(&workspace.cleanup_token)?;

    ensure!(
        quota_enforced,
        "Btrfs quota test expected ENOSPC/EDQUOT but got {:?}",
        write_result
    );
    tracing::info!("Btrfs quota enforcement test completed");
    Ok(())
}

#[cfg(feature = "zfs")]
fn run_zfs_quota_test(repo_path: &Path, mode: WorkingCopyMode) -> Result<()> {
    tracing::info!("ZFS quota enforcement test starting");

    let provider = ZfsProvider::new();
    let workspace = provider.prepare_writable_workspace(repo_path, mode)?;
    let dataset = match find_zfs_dataset_for_path(&workspace.exec_path)? {
        Some(name) => name,
        None => {
            tracing::info!(
                "ZFS quota test skipping: no dataset found for {}",
                workspace.exec_path.display()
            );
            provider.cleanup(&workspace.cleanup_token)?;
            return Ok(());
        }
    };

    let limit_status = Command::new("zfs")
        .args(["set", "quota=10M", &dataset])
        .status()
        .context("failed to set ZFS quota")?;
    if !limit_status.success() {
        tracing::info!("ZFS quota set failed, skipping quota test");
        provider.cleanup(&workspace.cleanup_token)?;
        return Ok(());
    }

    let large_file = workspace.exec_path.join("quota_stress.bin");
    let payload = vec![0u8; 15 * 1024 * 1024];
    let write_result = fs::write(&large_file, payload);
    let quota_enforced = matches!(&write_result, Err(err) if matches!(err.raw_os_error(), Some(code) if code == ENOSPC || code == EDQUOT));

    let _ = fs::remove_file(&large_file);
    let _ = Command::new("zfs").args(["set", "quota=none", &dataset]).status();
    provider.cleanup(&workspace.cleanup_token)?;
    ensure!(
        quota_enforced,
        "ZFS quota test expected ENOSPC/EDQUOT but got {:?}",
        write_result
    );
    tracing::info!("ZFS quota enforcement test completed");
    Ok(())
}

#[cfg(feature = "zfs")]
fn find_zfs_dataset_for_path(path: &Path) -> Result<Option<String>> {
    let output = Command::new("zfs")
        .args(["list", "-H", "-o", "name,mountpoint"])
        .reliable_output()
        .context("failed to invoke zfs list")?;
    if !output.status.success() {
        return Ok(None);
    }

    let stdout = String::from_utf8(output.stdout).context("zfs list output not utf-8")?;
    let wanted = path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).display().to_string();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(name), Some(mount)) = (parts.next(), parts.next()) {
            if mount == wanted {
                return Ok(Some(name.to_string()));
            }
        }
    }
    Ok(None)
}

fn run_error_handling_test<P, F>(
    provider_name: &str,
    mode: WorkingCopyMode,
    factory: F,
) -> Result<()>
where
    P: FsSnapshotProvider,
    F: Fn() -> P,
{
    let invalid_repo = invalid_repo_path();
    let provider = factory();
    let result = provider.prepare_writable_workspace(invalid_repo, mode);
    ensure!(
        result.is_err(),
        "{} provider unexpectedly succeeded when given invalid repository path {}",
        provider_name,
        invalid_repo.display()
    );
    tracing::info!(
        "{} error handling test confirmed invalid path is rejected",
        provider_name
    );
    Ok(())
}

fn invalid_repo_path() -> &'static Path {
    Path::new("/nonexistent/provider-matrix-invalid-repo")
}

/// Run the Git snapshot scenario mirroring the original integration test.
#[cfg(feature = "git")]
pub fn git_snapshot_scenario() -> Result<()> {
    if !git_available() {
        bail!("git command not available on PATH");
    }

    let temp_dir =
        tempfile::tempdir().context("failed to create temporary repository directory")?;
    populate_test_repo(temp_dir.path())?;
    initialize_git_repo(temp_dir.path())
        .map_err(|err| anyhow::anyhow!("failed to initialise git repository: {err}"))?;
    commit_git_fixture_file(
        temp_dir.path(),
        "test_file.txt",
        "Track Git snapshot fixture",
    )?;

    let provider = GitProvider::new();
    let capabilities = provider.detect_capabilities(temp_dir.path());
    tracing::info!(
        "Provider: {:?}, capability score: {}",
        capabilities.kind,
        capabilities.score
    );
    tracing::info!(
        "Supports CoW overlay: {}",
        capabilities.supports_cow_overlay
    );
    ensure!(
        capabilities.score > 0,
        "Git provider should be available for git repositories"
    );

    let workspace = provider
        .prepare_writable_workspace(temp_dir.path(), WorkingCopyMode::Worktree)
        .context("failed to prepare writable workspace")?;
    tracing::info!("Git workspace created: {}", workspace.exec_path.display());
    ensure!(
        workspace.exec_path.exists(),
        "workspace directory must exist"
    );

    let test_file = workspace.exec_path.join("test_file.txt");
    fs::write(&test_file, "Modified content for snapshot")
        .context("failed to update test file inside workspace")?;

    let snapshot = provider
        .snapshot_now(&workspace, Some("integration_test"))
        .context("failed to create snapshot")?;
    tracing::info!("Git snapshot created: {}", snapshot.id);

    let readonly_path = provider
        .mount_readonly(&snapshot)
        .context("failed to mount snapshot readonly")?;
    tracing::info!("Readonly mount: {}", readonly_path.display());
    ensure!(
        readonly_path.join("README.md").exists(),
        "readonly mount missing README.md"
    );
    ensure!(
        readonly_path.join("test_file.txt").exists(),
        "readonly mount missing modified test file"
    );

    let readonly_content = fs::read_to_string(readonly_path.join("test_file.txt"))
        .context("failed to read readonly test file")?;
    ensure!(
        readonly_content == "Modified content for snapshot",
        "readonly snapshot did not contain expected test file content"
    );

    let branch_ws = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::Worktree)
        .context("failed to create branch from snapshot")?;
    tracing::info!("Git branch workspace: {}", branch_ws.exec_path.display());

    let branch_content = fs::read_to_string(branch_ws.exec_path.join("test_file.txt"))
        .context("failed to read test file from branch workspace")?;
    ensure!(
        branch_content == "Modified content for snapshot",
        "branch workspace missing expected file contents"
    );

    provider
        .cleanup(&branch_ws.cleanup_token)
        .context("failed to cleanup Git branch workspace")?;
    provider
        .cleanup(&workspace.cleanup_token)
        .context("failed to cleanup Git workspace")?;

    tracing::info!("Git snapshot scenario completed successfully");
    Ok(())
}

/// Fallback when the `git` feature is disabled.
#[cfg(not(feature = "git"))]
pub fn git_snapshot_scenario() -> Result<()> {
    bail!(
        "fs-snapshots-test-harness built without `git` feature; enable it to run git provider scenarios"
    )
}

#[cfg(feature = "btrfs")]
pub fn btrfs_snapshot_scenario() -> Result<()> {
    if !btrfs_is_root() {
        tracing::info!("Skipping Btrfs snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !btrfs_available() {
        tracing::info!("Skipping Btrfs snapshot scenario: Btrfs tooling not available");
        return Ok(());
    }

    let child = TestBtrfsChildSubvol::new("btrfs_harness")
        .context("failed to create Btrfs child subvolume in test filesystem")?;
    let repo_path = child.path.clone();

    populate_test_repo(&repo_path)?;

    let provider = BtrfsProvider::new();
    let capabilities = provider.detect_capabilities(&repo_path);
    tracing::info!(
        "Provider: {:?}, capability score: {}",
        capabilities.kind,
        capabilities.score
    );
    tracing::info!(
        "Supports CoW overlay: {}",
        capabilities.supports_cow_overlay
    );
    ensure!(
        capabilities.score > 0,
        "Btrfs provider should be available for the test subvolume"
    );

    let workspace = provider
        .prepare_writable_workspace(&repo_path, WorkingCopyMode::CowOverlay)
        .context("failed to prepare Btrfs writable workspace")?;
    tracing::info!("Btrfs workspace created: {}", workspace.exec_path.display());
    ensure!(
        workspace.exec_path.exists(),
        "Btrfs workspace path should exist"
    );

    let workspace_only_file = workspace.exec_path.join("workspace_only.txt");
    fs::write(
        &workspace_only_file,
        "Btrfs workspace content written by harness",
    )
    .context("failed to write test data into Btrfs workspace")?;
    tracing::info!(
        "Btrfs workspace write succeeded: {}",
        workspace_only_file.display()
    );
    ensure!(
        workspace_only_file.exists(),
        "expected workspace-only file to exist"
    );
    ensure!(
        !repo_path.join("workspace_only.txt").exists(),
        "base repo should not contain workspace-only file"
    );

    let snapshot = provider
        .snapshot_now(&workspace, Some("harness_btrfs_snapshot"))
        .context("failed to create Btrfs snapshot")?;
    tracing::info!("Btrfs snapshot created: {}", snapshot.id);

    let readonly_path = provider
        .mount_readonly(&snapshot)
        .context("failed to mount Btrfs snapshot readonly")?;
    tracing::info!("Readonly mount: {}", readonly_path.display());
    for entry in ["README.md", "test_file.txt"] {
        ensure!(
            readonly_path.join(entry).exists(),
            format!("expected file {entry} in readonly Btrfs snapshot")
        );
    }
    ensure!(
        readonly_path.join("workspace_only.txt").exists(),
        "readonly snapshot missing workspace-only file"
    );

    match provider.branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay) {
        Ok(branch_ws) => {
            tracing::info!("Btrfs branch workspace: {}", branch_ws.exec_path.display());
            ensure!(
                branch_ws.exec_path.join("test_file.txt").exists(),
                "Btrfs branch workspace missing expected file contents"
            );
            ensure!(
                branch_ws.exec_path.join("workspace_only.txt").exists(),
                "Btrfs branch workspace missing workspace-only file"
            );
            provider
                .cleanup(&branch_ws.cleanup_token)
                .context("failed to cleanup Btrfs branch workspace")?;
        }
        Err(err) => {
            tracing::info!("Branch creation unavailable for Btrfs snapshot: {err}");
        }
    }

    provider
        .cleanup(&workspace.cleanup_token)
        .context("failed to cleanup Btrfs workspace")?;

    tracing::info!("Btrfs snapshot scenario completed successfully");
    Ok(())
}

/// Run the ZFS snapshot scenario mirroring the original integration test.
#[cfg(feature = "zfs")]
pub fn zfs_snapshot_scenario() -> Result<()> {
    if !zfs_is_root() {
        tracing::info!("Skipping ZFS snapshot scenario: requires root privileges");
        return Ok(());
    }

    if !zfs_available() {
        tracing::info!("Skipping ZFS snapshot scenario: ZFS tooling not available");
        return Ok(());
    }

    let child = TestZfsChildDataset::new("integration_zfs")
        .context("failed to create ZFS child dataset in test filesystem")?;
    let mount_point = child.mount_point.clone();
    tracing::info!(
        "Successfully created ZFS child dataset at {}",
        mount_point.display()
    );
    populate_test_repo(&mount_point)?;

    let provider = ZfsProvider::new();
    let capabilities = provider.detect_capabilities(&mount_point);
    tracing::info!(
        "ZFS provider capabilities: score={}, supports_cow={}",
        capabilities.score,
        capabilities.supports_cow_overlay
    );
    ensure!(
        matches!(capabilities.kind, SnapshotProviderKind::Zfs),
        "expected ZFS provider for ZFS dataset"
    );

    let workspace = provider
        .prepare_writable_workspace(&mount_point, WorkingCopyMode::Worktree)
        .context("failed to prepare ZFS writable workspace")?;
    let workspace_cleanup =
        WorkspaceCleanupGuard::new(&provider, "ZFS", workspace.cleanup_token.clone());
    tracing::info!("ZFS workspace created: {}", workspace.exec_path.display());
    ensure!(
        workspace.exec_path.exists(),
        "ZFS workspace should exist after preparation"
    );

    let workspace_file = workspace.exec_path.join("integration_test.txt");
    fs::write(
        &workspace_file,
        "ZFS integration content written by harness",
    )
    .context("failed to write test data into ZFS workspace")?;

    let snapshot = provider
        .snapshot_now(&workspace, Some("integration_test"))
        .context("failed to create ZFS snapshot")?;
    tracing::info!("ZFS snapshot created: {}", snapshot.id);
    let snapshot_cleanup = SnapshotCleanupGuard::new(&provider, "ZFS", snapshot.clone());

    match provider.mount_readonly(&snapshot) {
        Ok(readonly_path) => {
            tracing::info!("ZFS readonly mount: {}", readonly_path.display());
            for entry in ["README.md", "test_file.txt", "integration_test.txt"] {
                ensure!(
                    readonly_path.join(entry).exists(),
                    "readonly ZFS mount missing expected file: {entry}"
                );
            }
        }
        Err(err) => {
            tracing::info!("Readonly mount unavailable for ZFS snapshot: {err}");
        }
    }

    match provider.branch_from_snapshot(&snapshot, WorkingCopyMode::Worktree) {
        Ok(branch_ws) => {
            let branch_cleanup =
                WorkspaceCleanupGuard::new(&provider, "ZFS", branch_ws.cleanup_token.clone());
            tracing::info!("ZFS branch workspace: {}", branch_ws.exec_path.display());
            ensure!(
                branch_ws.exec_path.join("integration_test.txt").exists(),
                "ZFS branch workspace missing integration test file"
            );
            branch_cleanup.cleanup().context("failed to cleanup ZFS branch workspace")?;
        }
        Err(err) => {
            tracing::info!("Branch creation unavailable for ZFS snapshot: {err}");
        }
    }

    let used_space = child.get_used_space().unwrap_or(0);
    tracing::info!("ZFS dataset used space (bytes): {}", used_space);

    snapshot_cleanup.cleanup().context("failed to cleanup ZFS snapshot")?;
    workspace_cleanup.cleanup().context("failed to cleanup ZFS workspace")?;

    tracing::info!("ZFS snapshot scenario completed successfully");
    Ok(())
}

/// Fallback when the `zfs` feature is disabled.
#[cfg(not(feature = "zfs"))]
pub fn zfs_snapshot_scenario() -> Result<()> {
    tracing::info!("Skipping ZFS snapshot scenario: zfs feature disabled");
    Ok(())
}

fn populate_test_repo(root: &Path) -> Result<()> {
    fs::write(root.join("README.md"), "Integration test repository")
        .context("failed to write README.md")?;
    fs::write(root.join("test_file.txt"), "Test content before snapshot")
        .context("failed to write test file")?;

    let subdir = root.join("subdir");
    fs::create_dir_all(&subdir).context("failed to create subdir")?;
    fs::write(subdir.join("nested_file.txt"), "Nested content")
        .context("failed to write nested file")?;

    Ok(())
}

/// Test branch reuse functionality for a provider.
///
/// This test verifies that `prepare_writable_workspace_with_branch` correctly
/// reuses an existing branch/worktree/clone, allowing files to persist across
/// sandbox invocations.
pub fn run_branch_reuse_test<P, F>(
    provider_name: &str,
    repo_path: &Path,
    mode: WorkingCopyMode,
    factory: F,
) -> Result<()>
where
    P: FsSnapshotProvider,
    F: Fn() -> P,
{
    tracing::info!(
        "{} branch reuse test: verifying persistence across invocations",
        provider_name
    );

    let provider = factory();

    // Step 1: Create an initial workspace (this creates a new branch)
    let workspace = provider
        .prepare_writable_workspace(repo_path, mode)
        .with_context(|| format!("{} failed to prepare initial workspace", provider_name))?;

    let branch_id = workspace.exec_path.to_string_lossy().to_string();
    tracing::info!(
        "{} branch reuse test: created initial workspace at {}",
        provider_name,
        branch_id
    );

    // Step 2: Write a persistence marker file
    let marker_content = format!("persistence_marker_{}", std::process::id());
    let marker_path = workspace.exec_path.join("persistence_marker.txt");
    fs::write(&marker_path, &marker_content)
        .with_context(|| format!("{} failed to write persistence marker", provider_name))?;

    ensure!(
        marker_path.exists(),
        "{} marker file should exist after write",
        provider_name
    );

    // Step 3: Cleanup the workspace (simulating sandbox exit)
    // Note: For reusable workspaces, we don't actually clean up
    // We just drop the reference and will re-bind later

    // Step 4: Reuse the same branch with prepare_writable_workspace_with_branch
    let reused_provider = factory();
    let reused_workspace = reused_provider
        .prepare_writable_workspace_with_branch(repo_path, mode, &branch_id)
        .with_context(|| format!("{} failed to reuse existing branch", provider_name))?;

    tracing::info!(
        "{} branch reuse test: reused workspace at {}",
        provider_name,
        reused_workspace.exec_path.display()
    );

    // Step 5: Verify the marker file persists
    let reused_marker_path = reused_workspace.exec_path.join("persistence_marker.txt");
    ensure!(
        reused_marker_path.exists(),
        "{} marker file should persist after branch reuse",
        provider_name
    );

    let reused_content = fs::read_to_string(&reused_marker_path).with_context(|| {
        format!(
            "{} failed to read marker from reused workspace",
            provider_name
        )
    })?;
    ensure!(
        reused_content == marker_content,
        "{} marker content mismatch: expected '{}', got '{}'",
        provider_name,
        marker_content,
        reused_content
    );

    tracing::info!(
        "{} branch reuse test: successfully verified file persistence",
        provider_name
    );

    // Cleanup
    // Note: reused workspaces with "reuse" tokens don't get destroyed
    provider.cleanup(&workspace.cleanup_token).ok();
    reused_provider.cleanup(&reused_workspace.cleanup_token).ok();

    tracing::info!("{} branch reuse test completed successfully", provider_name);
    Ok(())
}

/// Test that branch reuse correctly rejects invalid branch IDs.
pub fn run_branch_reuse_error_test<P, F>(
    provider_name: &str,
    repo_path: &Path,
    mode: WorkingCopyMode,
    factory: F,
) -> Result<()>
where
    P: FsSnapshotProvider,
    F: Fn() -> P,
{
    tracing::info!(
        "{} branch reuse error test: verifying invalid branch ID is rejected",
        provider_name
    );

    let provider = factory();

    // Try to reuse a non-existent branch
    let result = provider.prepare_writable_workspace_with_branch(
        repo_path,
        mode,
        "/nonexistent/branch/path/that/should/not/exist",
    );

    ensure!(
        result.is_err(),
        "{} should reject invalid branch ID",
        provider_name
    );

    tracing::info!(
        "{} branch reuse error test: correctly rejected invalid branch ID",
        provider_name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_fs_snapshots_traits::{
        Error, PreparedWorkspace, ProviderCapabilities, SnapshotInfo, SnapshotRef,
    };
    use std::collections::HashMap;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    struct TestLog {
        file: File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            static NEXT_LOG_ID: AtomicU64 = AtomicU64::new(0);

            let directory = std::env::temp_dir().join("agent-harbor-fs-snapshots-test-logs");
            std::fs::create_dir_all(&directory).expect("create test log directory");
            let id = NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed);
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("test log timestamp should be after Unix epoch")
                .as_nanos();
            let path = directory.join(format!(
                "{test_name}-{}-{timestamp}-{id}.log",
                std::process::id()
            ));
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique test log");
            Self { file, path }
        }

        fn record(&mut self, line: impl std::fmt::Display) {
            writeln!(self.file, "{line}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let bytes = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({bytes} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[derive(Clone)]
    struct RecordingProvider {
        cleaned: Arc<Mutex<Vec<String>>>,
        events: Arc<Mutex<Vec<String>>>,
        fail_delete_once: Arc<AtomicBool>,
        branch_contains_marker: Option<bool>,
    }

    impl Default for RecordingProvider {
        fn default() -> Self {
            Self {
                cleaned: Arc::default(),
                events: Arc::default(),
                fail_delete_once: Arc::default(),
                branch_contains_marker: Some(true),
            }
        }
    }

    impl RecordingProvider {
        fn with_delete_failure() -> Self {
            Self {
                fail_delete_once: Arc::new(AtomicBool::new(true)),
                ..Self::default()
            }
        }

        fn with_missing_branch_marker() -> Self {
            Self {
                branch_contains_marker: Some(false),
                ..Self::default()
            }
        }

        fn with_unavailable_branch() -> Self {
            Self {
                branch_contains_marker: None,
                ..Self::default()
            }
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().expect("recording provider mutex poisoned").clone()
        }
    }

    impl FsSnapshotProvider for RecordingProvider {
        fn kind(&self) -> ah_fs_snapshots_traits::SnapshotProviderKind {
            ah_fs_snapshots_traits::SnapshotProviderKind::Zfs
        }

        fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
            ProviderCapabilities {
                kind: self.kind(),
                score: 1,
                supports_cow_overlay: false,
                notes: Vec::new(),
                metadata: HashMap::new(),
            }
        }

        fn prepare_writable_workspace(
            &self,
            repo: &Path,
            mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            Ok(PreparedWorkspace {
                exec_path: repo.to_path_buf(),
                working_copy: mode,
                provider: self.kind(),
                cleanup_token: "workspace-token".to_string(),
            })
        }

        fn snapshot_now(
            &self,
            ws: &PreparedWorkspace,
            _label: Option<&str>,
        ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
            let mut snapshot = test_snapshot(self.kind());
            snapshot.meta.insert(
                "workspace_path".to_string(),
                ws.exec_path.to_string_lossy().into_owned(),
            );
            Ok(snapshot)
        }

        fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
            Err(Error::provider("not implemented for recording provider"))
        }

        fn branch_from_snapshot(
            &self,
            snap: &SnapshotRef,
            mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            let workspace_path = snap
                .meta
                .get("workspace_path")
                .ok_or_else(|| Error::provider("recorded snapshot missing workspace path"))?;
            let exec_path = match self.branch_contains_marker {
                Some(true) => PathBuf::from(workspace_path),
                Some(false) => PathBuf::from(workspace_path).join("branch-without-marker"),
                None => return Err(Error::provider("branching is unavailable")),
            };
            Ok(PreparedWorkspace {
                exec_path,
                working_copy: mode,
                provider: self.kind(),
                cleanup_token: "branch-token".to_string(),
            })
        }

        fn list_snapshots(
            &self,
            _directory: &Path,
        ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
            Err(Error::provider("not implemented for recording provider"))
        }

        fn cleanup(&self, token: &str) -> ah_fs_snapshots_traits::Result<()> {
            self.cleaned
                .lock()
                .expect("recording provider mutex poisoned")
                .push(token.to_string());
            self.events
                .lock()
                .expect("recording provider mutex poisoned")
                .push(format!("cleanup:{token}"));
            Ok(())
        }

        fn delete_snapshot(&self, snapshot: &SnapshotRef) -> ah_fs_snapshots_traits::Result<()> {
            self.events
                .lock()
                .expect("recording provider mutex poisoned")
                .push(format!("delete_snapshot:{}", snapshot.id));
            if self.fail_delete_once.swap(false, Ordering::SeqCst) {
                return Err(Error::snapshot_cleanup(
                    "injected snapshot deletion failure",
                ));
            }
            Ok(())
        }
    }

    fn test_snapshot(provider: SnapshotProviderKind) -> SnapshotRef {
        SnapshotRef {
            id: "snapshot-token".to_string(),
            label: Some("test".to_string()),
            provider,
            meta: HashMap::new(),
        }
    }

    #[test]
    fn workspace_cleanup_guard_cleans_on_drop() {
        let mut log = TestLog::new("workspace_cleanup_guard_cleans_on_drop");
        log.record("test started");
        let provider = RecordingProvider::default();

        {
            let _guard =
                WorkspaceCleanupGuard::new(&provider, "Recording", "workspace-token".to_string());
        }

        assert_eq!(
            provider.cleaned.lock().expect("recording provider mutex poisoned").as_slice(),
            ["workspace-token"]
        );
        log.record(format!("events={:?}", provider.events()));
    }

    #[test]
    fn workspace_cleanup_guard_disarms_after_explicit_cleanup() {
        let mut log = TestLog::new("workspace_cleanup_guard_disarms_after_explicit_cleanup");
        log.record("test started");
        let provider = RecordingProvider::default();

        {
            let guard =
                WorkspaceCleanupGuard::new(&provider, "Recording", "workspace-token".to_string());
            guard.cleanup().expect("explicit cleanup should succeed");
        }

        assert_eq!(
            provider.cleaned.lock().expect("recording provider mutex poisoned").as_slice(),
            ["workspace-token"]
        );
        log.record(format!("events={:?}", provider.events()));
    }

    #[test]
    fn run_matrix_common_cleans_branch_snapshot_and_workspace_on_success() {
        let mut log =
            TestLog::new("run_matrix_common_cleans_branch_snapshot_and_workspace_on_success");
        log.record("test started");
        let provider = RecordingProvider::default();
        let repo = tempfile::tempdir().expect("create matrix test repository");
        populate_test_repo(repo.path()).expect("populate matrix test repository");

        run_matrix_common(
            "RecordingZfs",
            &provider,
            repo.path(),
            WorkingCopyMode::CowOverlay,
            Some(WorkingCopyMode::Worktree),
        )
        .expect("matrix scenario should succeed");

        let events = provider.events();
        log.record(format!("events={events:?}"));
        assert_eq!(
            events,
            [
                "cleanup:branch-token",
                "delete_snapshot:snapshot-token",
                "cleanup:workspace-token"
            ],
            "normal cleanup order or coverage differs; full test log: {}",
            log.path.display()
        );
    }

    #[test]
    fn snapshot_cleanup_guard_surfaces_delete_failure_and_retries_on_drop() {
        let mut log =
            TestLog::new("snapshot_cleanup_guard_surfaces_delete_failure_and_retries_on_drop");
        log.record("test started");
        let provider = RecordingProvider::with_delete_failure();

        let cleanup_result = SnapshotCleanupGuard::new(
            &provider,
            "Recording",
            test_snapshot(SnapshotProviderKind::Zfs),
        )
        .cleanup();

        let events = provider.events();
        log.record(format!("cleanup_result={cleanup_result:?}"));
        log.record(format!("events={events:?}"));
        assert!(
            cleanup_result.is_err(),
            "injected delete failure should be surfaced; full test log: {}",
            log.path.display()
        );
        assert_eq!(
            events,
            [
                "delete_snapshot:snapshot-token",
                "delete_snapshot:snapshot-token"
            ],
            "full test log: {}",
            log.path.display()
        );
    }

    #[test]
    fn run_matrix_common_cleans_after_injected_branch_validation_failure() {
        let mut log =
            TestLog::new("run_matrix_common_cleans_after_injected_branch_validation_failure");
        log.record("test started");
        let provider = RecordingProvider::with_missing_branch_marker();
        let repo = tempfile::tempdir().expect("create matrix test repository");
        populate_test_repo(repo.path()).expect("populate matrix test repository");

        let operation_result = run_matrix_common(
            "RecordingZfs",
            &provider,
            repo.path(),
            WorkingCopyMode::CowOverlay,
            Some(WorkingCopyMode::Worktree),
        );

        let events = provider.events();
        match &operation_result {
            Ok(_) => log.record("operation_result=Ok"),
            Err(err) => log.record(format!("operation_result=Err({err:#})")),
        }
        log.record(format!("events={events:?}"));
        assert!(
            operation_result.is_err(),
            "missing branch marker should fail the scenario; full test log: {}",
            log.path.display()
        );
        assert_eq!(
            events,
            [
                "cleanup:branch-token",
                "delete_snapshot:snapshot-token",
                "cleanup:workspace-token"
            ],
            "early-error cleanup order or coverage differs; full test log: {}",
            log.path.display()
        );
    }

    #[test]
    fn run_matrix_common_cleans_when_branching_is_unavailable() {
        let mut log = TestLog::new("run_matrix_common_cleans_when_branching_is_unavailable");
        log.record("test started");
        let provider = RecordingProvider::with_unavailable_branch();
        let repo = tempfile::tempdir().expect("create matrix test repository");
        populate_test_repo(repo.path()).expect("populate matrix test repository");

        run_matrix_common(
            "RecordingZfs",
            &provider,
            repo.path(),
            WorkingCopyMode::CowOverlay,
            Some(WorkingCopyMode::Worktree),
        )
        .expect("unavailable branch should not prevent cleanup");

        let events = provider.events();
        log.record(format!("events={events:?}"));
        assert_eq!(
            events,
            ["delete_snapshot:snapshot-token", "cleanup:workspace-token"],
            "branch-unavailable cleanup order or coverage differs; full test log: {}",
            log.path.display()
        );
    }

    #[test]
    fn snapshot_cleanup_is_limited_to_implemented_provider_deletes() {
        let mut log = TestLog::new("snapshot_cleanup_is_limited_to_implemented_provider_deletes");
        log.record("test started");

        for provider in [SnapshotProviderKind::Btrfs, SnapshotProviderKind::Zfs] {
            assert!(
                snapshot_cleanup_is_supported(&test_snapshot(provider.clone())),
                "{provider:?} must be explicitly reclaimed"
            );
        }
        for provider in [
            SnapshotProviderKind::AgentHarborFs,
            SnapshotProviderKind::Git,
        ] {
            assert!(
                !snapshot_cleanup_is_supported(&test_snapshot(provider.clone())),
                "{provider:?} has no FsSnapshotProvider::delete_snapshot implementation"
            );
        }
        log.record("provider cleanup capability selection verified");
    }

    #[test]
    fn cleanup_guards_preserve_dependency_order_during_unwind() {
        let mut log = TestLog::new("cleanup_guards_preserve_dependency_order_during_unwind");
        log.record("test started");
        let provider = RecordingProvider::default();

        let unwind_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _workspace_cleanup =
                WorkspaceCleanupGuard::new(&provider, "Recording", "workspace-token".into());
            let _snapshot_cleanup = SnapshotCleanupGuard::new(
                &provider,
                "Recording",
                test_snapshot(SnapshotProviderKind::Zfs),
            );
            let _branch_cleanup =
                WorkspaceCleanupGuard::new(&provider, "Recording", "branch-token".into());

            panic!("injected unwind after branch creation");
        }));

        let events = provider.events();
        log.record(format!("unwind_result={unwind_result:?}"));
        log.record(format!("events={events:?}"));
        assert!(
            unwind_result.is_err(),
            "injected panic should unwind through the guards; full test log: {}",
            log.path.display()
        );
        assert_eq!(
            events,
            [
                "cleanup:branch-token",
                "delete_snapshot:snapshot-token",
                "cleanup:workspace-token"
            ],
            "unwind cleanup order or coverage differs; full test log: {}",
            log.path.display()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn agentharborfs_transport_selection_uses_explicit_provider_modes() {
        let mut log =
            TestLog::new("agentharborfs_transport_selection_uses_explicit_provider_modes");
        log.record("test started");
        assert_eq!(
            agentharborfs_mode_for_transport(agentharborfs::Transport::Interpose),
            AgentHarborFsMode::Interpose
        );
        assert_eq!(
            agentharborfs_mode_for_transport(agentharborfs::Transport::Fuse),
            AgentHarborFsMode::Fuse
        );
        assert_eq!(
            agentharborfs_mode_for_transport(agentharborfs::Transport::FSKit),
            AgentHarborFsMode::FSKit
        );
        log.record("transport modes verified");
    }
}
