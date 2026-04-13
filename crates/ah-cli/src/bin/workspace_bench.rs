// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::Command;
use tokio::sync::Mutex;

use ah_cli::tui::FsSnapshotsType;
#[cfg(feature = "agentfs")]
use ah_fs_snapshots::AgentFsMode;
use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
#[cfg(all(feature = "agentfs", target_os = "linux"))]
use ah_fs_snapshots_traits::SnapshotProviderKind;
use ah_logging::{CliLogLevel, CliLoggingArgs};

#[cfg(target_os = "linux")]
fn syncfs_path(path: &Path) -> Result<()> {
    use std::os::unix::io::AsRawFd;

    let file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open {} for syncfs", path.display()))?;
    let rc = unsafe { libc::syncfs(file.as_raw_fd()) };
    if rc != 0 {
        return Err(anyhow!(
            "syncfs({}) failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn syncfs_path(_path: &Path) -> Result<()> {
    Ok(())
}

enum CleanupPlan {
    None,
    Ah {
        provider: Arc<dyn FsSnapshotProvider>,
        tokens: Vec<String>,
    },
    GitWorktree {
        repo: PathBuf,
        paths: Vec<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Strategy {
    /// Use Agent Harbor fs snapshot providers (AgentFS/ZFS/Btrfs/Git).
    Ah,
    /// Use `git worktree add`/`remove` directly (competitor-style baseline).
    GitWorktree,
}

#[derive(Parser, Debug)]
#[command(
    name = "workspace_bench",
    about = "Benchmark parallel workspace provisioning + `cargo test`"
)]
struct Args {
    /// Workspace strategy to benchmark.
    #[arg(long, value_enum, default_value_t = Strategy::Ah)]
    strategy: Strategy,

    /// FS snapshot provider to use (AH strategy only).
    #[arg(long, value_enum, default_value_t = FsSnapshotsType::Auto)]
    fs_snapshots: FsSnapshotsType,

    /// Working copy mode to use (AH strategy only).
    #[arg(long, value_enum, default_value_t = WorkingCopyMode::Auto)]
    working_copy: WorkingCopyMode,

    /// Number of parallel instances.
    #[arg(long, default_value_t = 5)]
    instances: usize,

    /// Repository root (defaults to current working directory).
    #[arg(long)]
    repo: Option<PathBuf>,

    /// Output directory for logs/results (defaults to `test-runs/workspacebench/<timestamp>` under repo).
    #[arg(long)]
    out_dir: Option<PathBuf>,

    #[command(flatten)]
    logging: CliLoggingArgs,

    /// Keep workspaces after completion (skips cleanup).
    #[arg(long, default_value_t = false)]
    keep_workspaces: bool,

    /// Disable `du` measurements (reduces overhead).
    #[arg(long, default_value_t = false)]
    no_du: bool,

    /// Prime the base repo once (simulates a developer with a partially-warm `target/`).
    ///
    /// Priming runs `cargo test --no-run` for a subset of workspace packages in the base repo
    /// before creating per-instance workspaces.
    #[arg(long, default_value_t = false)]
    prime_base: bool,

    /// Run the prime step and exit without creating any workspaces.
    ///
    /// Implies --prime-base. The command after `--` is ignored in this mode.
    #[arg(long, default_value_t = false)]
    prime_only: bool,

    /// Fraction of workspace packages to include in the prime step (only used with --prime-base).
    #[arg(long, default_value_t = 0.5)]
    prime_fraction: f64,

    /// Command to run in each workspace (pass after `--`).
    #[arg(last = true)]
    command: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RunResult {
    started_at_rfc3339: String,
    repo: PathBuf,
    git_head: Option<String>,
    strategy: Strategy,
    fs_snapshots: Option<FsSnapshotsType>,
    working_copy: Option<String>,
    instances: usize,
    prime: Option<PrimeResult>,
    prime_only: bool,
    command: Vec<String>,
    out_dir: PathBuf,
    tmp_root: PathBuf,
    fs_used_bytes_before: Option<u64>,
    fs_used_bytes_after_prime: Option<u64>,
    fs_used_bytes_before_cleanup: Option<u64>,
    fs_used_bytes_after_cleanup: Option<u64>,
    fs_used_bytes_delta_before_cleanup: Option<i64>,
    fs_used_bytes_delta_after_cleanup: Option<i64>,
    fs_used_bytes_delta_before_cleanup_since_prime: Option<i64>,
    fs_used_bytes_delta_after_cleanup_since_prime: Option<i64>,
    zfs_dataset: Option<String>,
    zfs_used_bytes_before: Option<u64>,
    zfs_used_bytes_after_prime: Option<u64>,
    zfs_used_bytes_before_cleanup: Option<u64>,
    zfs_used_bytes_after_cleanup: Option<u64>,
    zfs_used_bytes_delta_before_cleanup: Option<i64>,
    zfs_used_bytes_delta_after_cleanup: Option<i64>,
    zfs_used_bytes_delta_before_cleanup_since_prime: Option<i64>,
    zfs_used_bytes_delta_after_cleanup_since_prime: Option<i64>,
    zfs_logicalused_bytes_before: Option<u64>,
    zfs_logicalused_bytes_after_prime: Option<u64>,
    zfs_logicalused_bytes_before_cleanup: Option<u64>,
    zfs_logicalused_bytes_after_cleanup: Option<u64>,
    hostfs_root: Option<PathBuf>,
    hostfs_used_bytes_before: Option<u64>,
    hostfs_used_bytes_after_prime: Option<u64>,
    hostfs_used_bytes_before_cleanup: Option<u64>,
    hostfs_used_bytes_after_cleanup: Option<u64>,
    hostfs_used_bytes_delta_before_cleanup: Option<i64>,
    hostfs_used_bytes_delta_after_cleanup: Option<i64>,
    hostfs_used_bytes_delta_before_cleanup_since_prime: Option<i64>,
    hostfs_used_bytes_delta_after_cleanup_since_prime: Option<i64>,
    instance_results: Vec<InstanceResult>,
    cleanup_errors: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PrimeResult {
    fraction: f64,
    candidates: usize,
    selected: usize,
    selected_packages: Vec<String>,
    command: Vec<String>,
    t_ms: u128,
    exit_code: Option<i32>,
    success: bool,
    log_path: PathBuf,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct InstanceResult {
    index: usize,

    workspace_exec_path: PathBuf,
    provider: String,
    working_copy: String,
    cleanup_token: Option<String>,

    t_setup_ms: u128,
    t_cargo_start_ms: u128,
    t_first_output_ms: Option<u128>,
    t_first_test_ms: Option<u128>,
    t_first_test_since_cargo_ms: Option<u128>,
    t_exit_ms: u128,

    exit_code: Option<i32>,
    success: bool,
    error: Option<String>,

    workspace_apparent_bytes_before: Option<u64>,
    workspace_apparent_bytes_after: Option<u64>,
    log_path: PathBuf,
}

#[derive(Clone, Debug)]
struct InstanceRuntimeProgress {
    phase: &'static str,
    pid: Option<u32>,
    temp_dir: Option<PathBuf>,
    last_output_at: Option<Instant>,
    last_test_at: Option<Instant>,
}

impl Default for InstanceRuntimeProgress {
    fn default() -> Self {
        Self {
            phase: "pending",
            pid: None,
            temp_dir: None,
            last_output_at: None,
            last_test_at: None,
        }
    }
}

#[derive(Clone)]
struct RunnerCtx {
    running_process_groups: Arc<Mutex<HashSet<u32>>>,
    progress: Arc<Mutex<Vec<InstanceRuntimeProgress>>>,
    cleanup_tokens: Arc<Mutex<Vec<Option<String>>>>,
    tmp_root: PathBuf,
    agentfs_spawn_lock: Option<Arc<Mutex<()>>>,
}

struct BenchmarkRun<'a> {
    args: &'a Args,
    instances: usize,
    repo: &'a Path,
    out_dir: &'a Path,
    ctx: RunnerCtx,
    provider: Option<Arc<dyn FsSnapshotProvider>>,
    git_worktree_lock: Arc<Mutex<()>>,
    started_at: chrono::DateTime<chrono::Utc>,
    git_head: Option<String>,
    fs_used_before: Option<u64>,
    zfs_dataset: Option<String>,
    zfs_used_bytes_before: Option<u64>,
    zfs_logicalused_bytes_before: Option<u64>,
    hostfs_root: Option<PathBuf>,
    hostfs_used_before: Option<u64>,
}

#[derive(Clone)]
struct InstancePaths {
    repo: PathBuf,
    out_dir: PathBuf,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    args.logging
        .clone()
        .init_with_default_level("workspace-bench", false, CliLogLevel::Info)?;

    #[cfg(target_os = "linux")]
    install_linux_parent_death_signal()?;

    let repo = args
        .repo
        .clone()
        .unwrap_or(std::env::current_dir().context("Failed to resolve current directory")?);

    if !args.prime_only && args.instances == 0 {
        return Err(anyhow!(
            "--instances must be >= 1 (use --prime-only to skip instances)"
        ));
    }
    if !args.prime_only && args.command.is_empty() {
        return Err(anyhow!(
            "missing command: pass workload command after `--`, or use --prime-only"
        ));
    }

    let instances = if args.prime_only { 0 } else { args.instances };

    if args.strategy == Strategy::Ah
        && args.fs_snapshots == FsSnapshotsType::Disable
        && instances > 1
    {
        return Err(anyhow!(
            "--fs-snapshots disable implies in-place execution; cannot run in-place with --instances > 1"
        ));
    }

    if args.prime_fraction <= 0.0 || args.prime_fraction > 1.0 {
        return Err(anyhow!("--prime-fraction must be in (0.0, 1.0]"));
    }

    let started_at = chrono::Utc::now();
    let default_out_dir = repo
        .join("test-runs")
        .join("workspacebench")
        .join(started_at.format("%Y%m%d-%H%M%S").to_string());
    let out_dir = args.out_dir.clone().unwrap_or(default_out_dir);
    let out_dir = if out_dir.is_absolute() {
        out_dir
    } else {
        std::env::current_dir()
            .context("Failed to resolve current directory")?
            .join(out_dir)
    };
    tokio::fs::create_dir_all(out_dir.join("instances"))
        .await
        .with_context(|| format!("Failed to create output directory {}", out_dir.display()))?;

    let running_process_groups = Arc::new(Mutex::new(HashSet::<u32>::new()));
    let progress = Arc::new(Mutex::new(vec![
        InstanceRuntimeProgress::default();
        instances
    ]));
    let cleanup_tokens = Arc::new(Mutex::new(vec![None; instances]));
    let tmp_root = create_short_tmp_root(&out_dir, started_at).await?;
    let agentfs_spawn_lock = if args.strategy == Strategy::Ah && args.fs_snapshots.is_agentfs() {
        Some(Arc::new(Mutex::new(())))
    } else {
        None
    };

    let ctx = RunnerCtx {
        running_process_groups: running_process_groups.clone(),
        progress: progress.clone(),
        cleanup_tokens: cleanup_tokens.clone(),
        tmp_root,
        agentfs_spawn_lock,
    };

    let git_head = git_rev_parse_head(&repo);
    let fs_used_before = statvfs_used_bytes(&repo);
    let zfs_dataset = zfs_dataset_for_path(&out_dir);
    let (zfs_used_bytes_before, zfs_logicalused_bytes_before) =
        zfs_used_bytes_with_settle(zfs_dataset.as_deref(), "before").await;
    let hostfs_root =
        if args.strategy == Strategy::Ah && args.fs_snapshots.is_agentfs() && !args.no_du {
            hostfs_root_for_disk_accounting()
        } else {
            None
        };
    let hostfs_used_before = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));

    let provider: Option<Arc<dyn FsSnapshotProvider>> = if !args.prime_only
        && args.strategy == Strategy::Ah
        && args.fs_snapshots != FsSnapshotsType::Disable
    {
        Some(Arc::from(provider_from_args(args.fs_snapshots, &repo)?))
    } else {
        None
    };

    let git_worktree_lock = Arc::new(Mutex::new(()));
    let bench_start = Instant::now();

    let heartbeat_handle = if instances > 0 {
        Some(tokio::spawn(heartbeat_loop(
            progress.clone(),
            bench_start,
            instances,
        )))
    } else {
        None
    };

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    let result: Result<()> = tokio::select! {
        res = run_benchmark(BenchmarkRun{
            args: &args,
            instances,
            repo: repo.as_path(),
            out_dir: out_dir.as_path(),
            ctx: ctx.clone(),
            provider: provider.clone(),
            git_worktree_lock: git_worktree_lock.clone(),
            started_at,
            git_head: git_head.clone(),
            fs_used_before,
            zfs_dataset: zfs_dataset.clone(),
            zfs_used_bytes_before,
            zfs_logicalused_bytes_before,
            hostfs_root: hostfs_root.clone(),
            hostfs_used_before,
        }) => res,
        _ = &mut shutdown => {
            tracing::warn!("WorkspaceBench interrupted; terminating child processes");
            terminate_running_process_groups(&ctx.running_process_groups).await;
            if !args.keep_workspaces {
                let tokens = cleanup_tokens.lock().await.clone();
                if let Some(provider) = provider.as_ref() {
                    for token in tokens.iter().flatten() {
                        if let Err(e) = provider.cleanup(token) {
                            tracing::warn!("cleanup failed token {}: {}", token, e);
                        }
                    }
                } else if args.strategy == Strategy::GitWorktree {
                    for token in tokens.iter().flatten() {
                        let path = PathBuf::from(token);
                        if let Err(e) = git_worktree_remove(&repo, &path) {
                            tracing::warn!("git worktree remove failed path {}: {}", path.display(), e);
                        }
                    }
                    if let Err(e) = git_worktree_prune(&repo) {
                        tracing::warn!("git worktree prune failed: {}", e);
                    }
                }
            }
            Err(anyhow!("Interrupted"))
        }
    };

    if let Some(handle) = heartbeat_handle {
        handle.abort();
        let _ = handle.await;
    }

    result
}

async fn run_benchmark(run: BenchmarkRun<'_>) -> Result<()> {
    let args = run.args;
    let instances = run.instances;
    let repo = run.repo;
    let out_dir = run.out_dir;
    let ctx = run.ctx;
    let provider = run.provider;
    let git_worktree_lock = run.git_worktree_lock;
    let started_at = run.started_at;
    let git_head = run.git_head;
    let fs_used_before = run.fs_used_before;
    let zfs_dataset = run.zfs_dataset;
    let zfs_used_before = run.zfs_used_bytes_before;
    let zfs_logicalused_before = run.zfs_logicalused_bytes_before;
    let hostfs_root = run.hostfs_root;
    let hostfs_used_before = run.hostfs_used_before;

    let prime_tmp_dir = ctx.tmp_root.join("prime");

    let prime_packages = prime_packages_from_command(&args.command);
    let prime_args = prime_args_from_command(&args.command);
    let prime = if args.prime_base || args.prime_only {
        Some(
            prime_base_once(
                repo,
                out_dir,
                args.prime_fraction,
                &prime_packages,
                &prime_args,
                &ctx,
                &prime_tmp_dir,
            )
            .await
            .context("Prime step failed")?,
        )
    } else {
        None
    };

    // Cargo uses `target/.cargo-lock` to serialize access to the build directory. When the
    // repository is executed through an overlay filesystem (e.g. AgentFS cow-overlay), this lock
    // file can be inherited from the base snapshot and cause unintended cross-workspace
    // serialization. Removing it after priming ensures each workspace creates its own lock file.
    if args.prime_base || args.prime_only {
        let lock_path = repo.join("target").join(".cargo-lock");
        if let Err(err) = tokio::fs::remove_file(&lock_path).await {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    lock_path = %lock_path.display(),
                    "Failed to remove cargo lock after priming: {}",
                    err
                );
            }
        }
    }

    // ZFS snapshots/clones can observe recently-written Cargo artifacts before they are durable at a
    // TXG boundary, which can yield corrupted (all-zero) executables in clones (observed as
    // `Exec format error (os error 8)` when running tests). syncfs() ensures the primed artifacts
    // are durable before we snapshot/clone for workspace provisioning.
    if (args.prime_base || args.prime_only)
        && args.strategy == Strategy::Ah
        && matches!(
            args.fs_snapshots,
            FsSnapshotsType::Zfs | FsSnapshotsType::Auto
        )
    {
        if let Err(err) = syncfs_path(repo) {
            tracing::warn!(repo = %repo.display(), "syncfs after priming failed: {}", err);
        }
    }

    let fs_used_after_prime = statvfs_used_bytes(repo);
    let (zfs_used_after_prime, zfs_logicalused_after_prime) =
        zfs_used_bytes_with_settle(zfs_dataset.as_deref(), "after_prime").await;
    let hostfs_used_after_prime = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));

    let mut cleanup_errors: Vec<String> = Vec::new();
    let mut instance_results: Vec<InstanceResult> = Vec::new();
    let mut cleanup_plan: CleanupPlan = CleanupPlan::None;

    if !args.prime_only {
        match args.strategy {
            Strategy::Ah => {
                if args.fs_snapshots == FsSnapshotsType::Disable {
                    // In-place mode is only supported with a single instance (validated earlier).
                    instance_results.push(
                        run_instance_in_place(
                            0,
                            repo,
                            out_dir,
                            &args.command,
                            args.no_du,
                            ctx.clone(),
                        )
                        .await,
                    );
                } else {
                    let provider = provider
                        .as_ref()
                        .ok_or_else(|| anyhow!("Missing provider for --strategy ah"))?
                        .clone();

                    let tasks = (0..instances)
                        .map(|index| {
                            let paths = InstancePaths {
                                repo: repo.to_path_buf(),
                                out_dir: out_dir.to_path_buf(),
                            };
                            let command = args.command.clone();
                            let provider = provider.clone();
                            let working_copy = args.working_copy;
                            let no_du = args.no_du;
                            let ctx = ctx.clone();
                            async move {
                                run_instance_ah(
                                    index,
                                    &paths,
                                    &command,
                                    provider,
                                    working_copy,
                                    no_du,
                                    ctx,
                                )
                                .await
                            }
                        })
                        .collect::<Vec<_>>();

                    let results = futures_util::future::join_all(tasks).await;
                    for r in results {
                        instance_results.push(r);
                    }

                    cleanup_plan = CleanupPlan::Ah {
                        provider,
                        tokens: instance_results
                            .iter()
                            .filter_map(|r| r.cleanup_token.clone())
                            .collect(),
                    };
                }
            }
            Strategy::GitWorktree => {
                tokio::fs::create_dir_all(out_dir.join("worktrees")).await.with_context(|| {
                    format!("Failed to create worktrees dir under {}", out_dir.display())
                })?;

                let tasks = (0..instances)
                    .map(|index| {
                        let repo = repo.to_path_buf();
                        let out_dir = out_dir.to_path_buf();
                        let command = args.command.clone();
                        let no_du = args.no_du;
                        let lock = git_worktree_lock.clone();
                        let ctx = ctx.clone();
                        async move {
                            run_instance_git_worktree(
                                index, &repo, &out_dir, &command, lock, no_du, ctx,
                            )
                            .await
                        }
                    })
                    .collect::<Vec<_>>();

                let results = futures_util::future::join_all(tasks).await;
                for r in results {
                    instance_results.push(r);
                }

                cleanup_plan = CleanupPlan::GitWorktree {
                    repo: repo.to_path_buf(),
                    paths: instance_results
                        .iter()
                        .filter_map(|r| r.cleanup_token.as_ref().map(PathBuf::from))
                        .collect(),
                };
            }
        }
    }

    let fs_used_before_cleanup = statvfs_used_bytes(repo);
    let (zfs_used_before_cleanup, zfs_logicalused_before_cleanup) =
        zfs_used_bytes_with_settle(zfs_dataset.as_deref(), "before_cleanup").await;
    let hostfs_used_before_cleanup = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));

    if !args.keep_workspaces {
        cleanup_errors.extend(execute_cleanup_plan(&cleanup_plan)?);
    }

    let fs_used_after_cleanup = statvfs_used_bytes(repo);
    let (zfs_used_after_cleanup, zfs_logicalused_after_cleanup) =
        zfs_used_bytes_with_settle(zfs_dataset.as_deref(), "after_cleanup").await;
    let hostfs_used_after_cleanup = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));

    let fs_used_delta_before_cleanup = match (fs_used_before, fs_used_before_cleanup) {
        (Some(before), Some(before_cleanup)) => {
            Some((before_cleanup as i64 - before as i64).max(0))
        }
        _ => None,
    };

    let fs_used_delta_after_cleanup = match (fs_used_before, fs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let fs_used_delta_before_cleanup_since_prime =
        match (fs_used_after_prime, fs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some((before_cleanup as i64 - after_prime as i64).max(0))
            }
            _ => None,
        };

    let fs_used_delta_after_cleanup_since_prime = match (fs_used_after_prime, fs_used_after_cleanup)
    {
        (Some(after_prime), Some(after_cleanup)) => Some(after_cleanup as i64 - after_prime as i64),
        _ => None,
    };

    let zfs_used_delta_before_cleanup = match (zfs_used_before, zfs_used_before_cleanup) {
        (Some(before), Some(before_cleanup)) => {
            Some((before_cleanup as i64 - before as i64).max(0))
        }
        _ => None,
    };

    let zfs_used_delta_after_cleanup = match (zfs_used_before, zfs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let zfs_used_delta_before_cleanup_since_prime =
        match (zfs_used_after_prime, zfs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some((before_cleanup as i64 - after_prime as i64).max(0))
            }
            _ => None,
        };

    let zfs_used_delta_after_cleanup_since_prime =
        match (zfs_used_after_prime, zfs_used_after_cleanup) {
            (Some(after_prime), Some(after_cleanup)) => {
                Some(after_cleanup as i64 - after_prime as i64)
            }
            _ => None,
        };

    let hostfs_used_delta_before_cleanup = match (hostfs_used_before, hostfs_used_before_cleanup) {
        (Some(before), Some(before_cleanup)) => {
            Some((before_cleanup as i64 - before as i64).max(0))
        }
        _ => None,
    };

    let hostfs_used_delta_after_cleanup = match (hostfs_used_before, hostfs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let hostfs_used_delta_before_cleanup_since_prime =
        match (hostfs_used_after_prime, hostfs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some((before_cleanup as i64 - after_prime as i64).max(0))
            }
            _ => None,
        };

    let hostfs_used_delta_after_cleanup_since_prime =
        match (hostfs_used_after_prime, hostfs_used_after_cleanup) {
            (Some(after_prime), Some(after_cleanup)) => {
                Some(after_cleanup as i64 - after_prime as i64)
            }
            _ => None,
        };

    let run = RunResult {
        started_at_rfc3339: started_at.to_rfc3339(),
        repo: repo.to_path_buf(),
        git_head,
        strategy: args.strategy,
        fs_snapshots: match args.strategy {
            Strategy::Ah => Some(args.fs_snapshots),
            Strategy::GitWorktree => None,
        },
        working_copy: match args.strategy {
            Strategy::Ah => Some(working_copy_config_str(args.working_copy).to_string()),
            Strategy::GitWorktree => None,
        },
        instances,
        prime,
        prime_only: args.prime_only,
        command: args.command.clone(),
        out_dir: out_dir.to_path_buf(),
        tmp_root: ctx.tmp_root.clone(),
        fs_used_bytes_before: fs_used_before,
        fs_used_bytes_after_prime: fs_used_after_prime,
        fs_used_bytes_before_cleanup: fs_used_before_cleanup,
        fs_used_bytes_after_cleanup: fs_used_after_cleanup,
        fs_used_bytes_delta_before_cleanup: fs_used_delta_before_cleanup,
        fs_used_bytes_delta_after_cleanup: fs_used_delta_after_cleanup,
        fs_used_bytes_delta_before_cleanup_since_prime: fs_used_delta_before_cleanup_since_prime,
        fs_used_bytes_delta_after_cleanup_since_prime: fs_used_delta_after_cleanup_since_prime,
        zfs_dataset,
        zfs_used_bytes_before: zfs_used_before,
        zfs_used_bytes_after_prime: zfs_used_after_prime,
        zfs_used_bytes_before_cleanup: zfs_used_before_cleanup,
        zfs_used_bytes_after_cleanup: zfs_used_after_cleanup,
        zfs_used_bytes_delta_before_cleanup: zfs_used_delta_before_cleanup,
        zfs_used_bytes_delta_after_cleanup: zfs_used_delta_after_cleanup,
        zfs_used_bytes_delta_before_cleanup_since_prime: zfs_used_delta_before_cleanup_since_prime,
        zfs_used_bytes_delta_after_cleanup_since_prime: zfs_used_delta_after_cleanup_since_prime,
        zfs_logicalused_bytes_before: zfs_logicalused_before,
        zfs_logicalused_bytes_after_prime: zfs_logicalused_after_prime,
        zfs_logicalused_bytes_before_cleanup: zfs_logicalused_before_cleanup,
        zfs_logicalused_bytes_after_cleanup: zfs_logicalused_after_cleanup,
        hostfs_root,
        hostfs_used_bytes_before: hostfs_used_before,
        hostfs_used_bytes_after_prime: hostfs_used_after_prime,
        hostfs_used_bytes_before_cleanup: hostfs_used_before_cleanup,
        hostfs_used_bytes_after_cleanup: hostfs_used_after_cleanup,
        hostfs_used_bytes_delta_before_cleanup: hostfs_used_delta_before_cleanup,
        hostfs_used_bytes_delta_after_cleanup: hostfs_used_delta_after_cleanup,
        hostfs_used_bytes_delta_before_cleanup_since_prime:
            hostfs_used_delta_before_cleanup_since_prime,
        hostfs_used_bytes_delta_after_cleanup_since_prime:
            hostfs_used_delta_after_cleanup_since_prime,
        instance_results,
        cleanup_errors,
    };

    let run_json_path = out_dir.join("run.json");
    tokio::fs::write(
        &run_json_path,
        serde_json::to_vec_pretty(&run).context("Failed to serialize run.json")?,
    )
    .await
    .with_context(|| format!("Failed to write {}", run_json_path.display()))?;

    let summary_path = out_dir.join("summary.txt");
    tokio::fs::write(&summary_path, build_summary(&run))
        .await
        .with_context(|| format!("Failed to write {}", summary_path.display()))?;

    tracing::info!("Wrote {}", run_json_path.display());
    tracing::info!("Wrote {}", summary_path.display());

    Ok(())
}

async fn heartbeat_loop(
    progress: Arc<Mutex<Vec<InstanceRuntimeProgress>>>,
    bench_start: Instant,
    instances: usize,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        interval.tick().await;
        let snapshot = progress.lock().await.clone();
        let completed = snapshot.iter().filter(|p| p.phase == "done").count();
        let elapsed = bench_start.elapsed();
        let now = Instant::now();

        let mut details = Vec::new();
        for (idx, p) in snapshot.iter().enumerate().take(instances) {
            let since_last_out = p
                .last_output_at
                .map(|at| now.duration_since(at).as_secs())
                .map(|secs| format!("last_out={}s", secs))
                .unwrap_or_else(|| "last_out=-".to_string());
            let since_last_test = p
                .last_test_at
                .map(|at| now.duration_since(at).as_secs())
                .map(|secs| format!("last_test={}s", secs))
                .unwrap_or_else(|| "last_test=-".to_string());
            let pid = p.pid.map(|pid| pid.to_string()).unwrap_or_else(|| "-".to_string());
            details.push(format!(
                "#{idx} phase={} pid={} {} {}",
                p.phase, pid, since_last_out, since_last_test
            ));
        }

        tracing::info!(
            "heartbeat elapsed={}s completed={}/{} {}",
            elapsed.as_secs(),
            completed,
            instances,
            details.join(" | ")
        );

        if instances > 0 && completed >= instances {
            break;
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = sigterm.recv() => {},
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn terminate_running_process_groups(running: &Arc<Mutex<HashSet<u32>>>) {
    #[cfg(unix)]
    {
        let pids = running.lock().await.iter().copied().collect::<Vec<_>>();
        for pid in &pids {
            let _ = unsafe { libc::kill(-(*pid as libc::pid_t), libc::SIGTERM) };
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        for pid in &pids {
            let _ = unsafe { libc::kill(-(*pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

async fn prime_base_once(
    repo: &Path,
    out_dir: &Path,
    fraction: f64,
    include_packages: &[String],
    prime_args: &[String],
    ctx: &RunnerCtx,
    temp_dir: &Path,
) -> Result<PrimeResult> {
    let started = Instant::now();
    let log_path = out_dir.join("prime.log");
    let extra_log_path = out_dir.join("prime-extra.log");

    tokio::fs::create_dir_all(temp_dir)
        .await
        .with_context(|| format!("Failed to create prime tmp dir {}", temp_dir.display()))?;

    let (candidates, selected_packages) = select_prime_packages(repo, fraction, include_packages)
        .await
        .context("Failed to select prime packages")?;

    let (main_packages, extra_packages) = if include_packages.is_empty() {
        (selected_packages.clone(), Vec::new())
    } else {
        let include_set: HashSet<String> = include_packages.iter().cloned().collect();
        let mut main = Vec::new();
        let mut extra = Vec::new();
        for pkg in &selected_packages {
            if include_set.contains(pkg) {
                main.push(pkg.clone());
            } else {
                extra.push(pkg.clone());
            }
        }
        if main.is_empty() {
            (selected_packages.clone(), Vec::new())
        } else {
            (main, extra)
        }
    };

    // Prime command packages first to avoid feature unification with extra packages.
    let cmd = build_prime_command(&main_packages, prime_args);

    let run = run_command_in_workspace(
        &cmd,
        repo,
        &log_path,
        Instant::now(),
        Some(temp_dir),
        ctx,
        None,
    )
    .await;

    let (mut exit_code, mut success, mut error) = match run {
        Ok(r) => (r.exit_code, r.success, None),
        Err(e) => (None, false, Some(e.to_string())),
    };

    if success && !extra_packages.is_empty() {
        let extra_cmd = build_prime_command(&extra_packages, prime_args);
        let extra_run = run_command_in_workspace(
            &extra_cmd,
            repo,
            &extra_log_path,
            Instant::now(),
            Some(temp_dir),
            ctx,
            None,
        )
        .await;

        match extra_run {
            Ok(r) => {
                if !r.success {
                    exit_code = r.exit_code;
                    success = false;
                    error = Some(format!(
                        "Prime step failed while building extra packages (see {} for details)",
                        extra_log_path.display()
                    ));
                }
            }
            Err(e) => {
                exit_code = None;
                success = false;
                error = Some(format!(
                    "Prime step failed while building extra packages: {}",
                    e
                ));
            }
        }

        if let Err(err) = append_prime_log(&log_path, &extra_log_path, &extra_cmd).await {
            tracing::warn!(
                extra_log = %extra_log_path.display(),
                ?err,
                "Failed to append extra prime log"
            );
        }
    }

    Ok(PrimeResult {
        fraction,
        candidates,
        selected: selected_packages.len(),
        selected_packages,
        command: cmd,
        t_ms: started.elapsed().as_millis(),
        exit_code,
        success,
        log_path,
        error,
    })
}

async fn select_prime_packages(
    repo: &Path,
    fraction: f64,
    include_packages: &[String],
) -> Result<(usize, Vec<String>)> {
    let names = cargo_workspace_member_names(repo).await?;
    let name_set = names.iter().cloned().collect::<HashSet<_>>();
    let candidates: Vec<String> =
        names.into_iter().filter(|name| is_prime_candidate(name)).collect();

    if candidates.is_empty() {
        return Err(anyhow!("No prime candidates found"));
    }

    let mut sorted = candidates;
    sorted.sort();
    let candidates_count = sorted.len();

    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in include_packages {
        if name_set.contains(name) && seen.insert(name.clone()) {
            selected.push(name.clone());
        }
    }

    let target = ((sorted.len() as f64) * fraction).round() as usize;
    let target = target.clamp(1, sorted.len()).max(selected.len());

    for name in sorted {
        if selected.len() >= target {
            break;
        }
        if seen.insert(name.clone()) {
            selected.push(name);
        }
    }

    Ok((candidates_count, selected))
}

fn is_prime_candidate(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    match std::env::consts::OS {
        "linux" => {
            !(lower.contains("macos")
                || lower.contains("fskit")
                || lower.contains("winfsp")
                || lower.contains("windows"))
        }
        "macos" => {
            !(lower.contains("winfsp") || lower.contains("windows") || lower.contains("linux"))
        }
        "windows" => {
            !(lower.contains("macos") || lower.contains("fskit") || lower.contains("linux"))
        }
        _ => true,
    }
}

async fn cargo_workspace_member_names(repo: &Path) -> Result<Vec<String>> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to run cargo metadata in {}", repo.display()))?;

    if !output.status.success() {
        return Err(anyhow!(
            "cargo metadata failed (status {}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("Failed to parse cargo metadata JSON")?;

    let workspace_members = json
        .get("workspace_members")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("cargo metadata missing workspace_members"))?;

    let packages = json
        .get("packages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("cargo metadata missing packages"))?;

    let mut id_to_name = std::collections::HashMap::<String, String>::new();
    for p in packages {
        let id = p.get("id").and_then(|v| v.as_str());
        let name = p.get("name").and_then(|v| v.as_str());
        if let (Some(id), Some(name)) = (id, name) {
            id_to_name.insert(id.to_string(), name.to_string());
        }
    }

    let mut names = Vec::new();
    for member in workspace_members {
        let id = member.as_str().ok_or_else(|| anyhow!("workspace member id was not a string"))?;
        if let Some(name) = id_to_name.get(id) {
            names.push(name.clone());
        }
    }

    if names.is_empty() {
        return Err(anyhow!("No workspace member package names resolved"));
    }

    Ok(names)
}

fn prime_packages_from_command(command: &[String]) -> Vec<String> {
    let Some(first) = command.first() else {
        return Vec::new();
    };
    if first != "cargo" {
        return Vec::new();
    }

    let mut packages = Vec::new();
    let mut iter = command.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "-p" || arg == "--package" {
            if let Some(pkg) = iter.next() {
                packages.push(pkg.clone());
            }
            continue;
        }
        if let Some(pkg) = arg.strip_prefix("--package=") {
            packages.push(pkg.to_string());
        }
    }

    packages
}

fn prime_args_from_command(command: &[String]) -> Vec<String> {
    let mut iter = command.iter();
    let Some(first) = iter.next() else {
        return Vec::new();
    };
    if first != "cargo" {
        return Vec::new();
    }
    let Some(subcommand) = iter.next() else {
        return Vec::new();
    };
    if subcommand != "test" {
        return Vec::new();
    }

    let mut args = Vec::new();
    let mut skip_next = false;
    for arg in iter {
        if arg == "--" {
            break;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "-p" || arg == "--package" || arg == "-j" || arg == "--jobs" || arg == "--exclude"
        {
            skip_next = true;
            continue;
        }
        if arg == "--workspace" || arg == "--all" || arg == "--no-run" {
            continue;
        }
        if arg.starts_with("--package=") || arg.starts_with("--jobs=") {
            continue;
        }
        if arg.starts_with("-j") && arg.len() > 2 {
            continue;
        }
        args.push(arg.clone());
    }

    args
}

fn build_prime_command(packages: &[String], extra_args: &[String]) -> Vec<String> {
    let mut cmd: Vec<String> = vec![
        "cargo".to_string(),
        "test".to_string(),
        "--no-run".to_string(),
        "-j".to_string(),
        "1".to_string(),
    ];
    cmd.extend(extra_args.iter().cloned());
    for pkg in packages {
        cmd.push("-p".to_string());
        cmd.push(pkg.clone());
    }
    cmd
}

async fn append_prime_log(primary: &Path, extra: &Path, extra_cmd: &[String]) -> Result<()> {
    if tokio::fs::metadata(extra).await.is_err() {
        return Ok(());
    }

    let mut dst = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(primary)
        .await
        .with_context(|| format!("Failed to open prime log {}", primary.display()))?;
    dst.write_all(b"\n==== prime extra command ====\n").await?;
    dst.write_all(format!("{:?}\n", extra_cmd).as_bytes()).await?;
    let mut src = tokio::fs::File::open(extra)
        .await
        .with_context(|| format!("Failed to open extra prime log {}", extra.display()))?;
    io::copy(&mut src, &mut dst).await?;
    dst.write_all(b"\n==== end prime extra ====\n").await?;
    Ok(())
}

fn execute_cleanup_plan(plan: &CleanupPlan) -> Result<Vec<String>> {
    let mut errors = Vec::new();
    match plan {
        CleanupPlan::None => {}
        CleanupPlan::Ah { provider, tokens } => {
            for token in tokens {
                if let Err(e) = provider.cleanup(token) {
                    errors.push(format!("cleanup failed token {}: {}", token, e));
                }
            }
        }
        CleanupPlan::GitWorktree { repo, paths } => {
            for path in paths {
                if let Err(e) = git_worktree_remove(repo, path) {
                    errors.push(format!(
                        "git worktree remove failed path {}: {}",
                        path.display(),
                        e
                    ));
                }
            }
            if let Err(e) = git_worktree_prune(repo) {
                errors.push(format!("git worktree prune failed: {}", e));
            }
        }
    }
    Ok(errors)
}

fn provider_from_args(
    fs_snapshots: FsSnapshotsType,
    repo: &Path,
) -> Result<Box<dyn FsSnapshotProvider>> {
    match fs_snapshots {
        FsSnapshotsType::Auto => ah_fs_snapshots::provider_for(repo)
            .map_err(|e| anyhow!("provider auto-detection failed: {}", e)),
        FsSnapshotsType::Git => {
            #[cfg(feature = "git")]
            {
                Ok(Box::new(ah_fs_snapshots::GitProvider::new()))
            }
            #[cfg(not(feature = "git"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "Git provider requested but not compiled (enable feature 'git')"
                ))
            }
        }
        FsSnapshotsType::Zfs => {
            #[cfg(feature = "zfs")]
            {
                Ok(Box::new(ah_fs_snapshots::ZfsProvider::new()))
            }
            #[cfg(not(feature = "zfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "ZFS provider requested but not compiled (enable feature 'zfs')"
                ))
            }
        }
        FsSnapshotsType::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                Ok(Box::new(ah_fs_snapshots::BtrfsProvider::new()))
            }
            #[cfg(not(feature = "btrfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "Btrfs provider requested but not compiled (enable feature 'btrfs')"
                ))
            }
        }
        FsSnapshotsType::Agentfs => {
            #[cfg(feature = "agentfs")]
            {
                Ok(Box::new(ah_fs_snapshots::AgentFsProvider::new()))
            }
            #[cfg(not(feature = "agentfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "AgentFS provider requested but not compiled (enable feature 'agentfs')"
                ))
            }
        }
        FsSnapshotsType::AgentfsFuse => {
            #[cfg(feature = "agentfs")]
            {
                Ok(Box::new(ah_fs_snapshots::AgentFsProvider::with_mode(
                    AgentFsMode::Fuse,
                )))
            }
            #[cfg(not(feature = "agentfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "AgentFS provider requested but not compiled (enable feature 'agentfs')"
                ))
            }
        }
        FsSnapshotsType::AgentfsInterpose => {
            #[cfg(feature = "agentfs")]
            {
                Ok(Box::new(ah_fs_snapshots::AgentFsProvider::with_mode(
                    AgentFsMode::Interpose,
                )))
            }
            #[cfg(not(feature = "agentfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "AgentFS provider requested but not compiled (enable feature 'agentfs')"
                ))
            }
        }
        FsSnapshotsType::AgentfsFskit => {
            #[cfg(feature = "agentfs")]
            {
                Ok(Box::new(ah_fs_snapshots::AgentFsProvider::with_mode(
                    AgentFsMode::FSKit,
                )))
            }
            #[cfg(not(feature = "agentfs"))]
            {
                let _ = repo;
                Err(anyhow!(
                    "AgentFS provider requested but not compiled (enable feature 'agentfs')"
                ))
            }
        }
        FsSnapshotsType::Disable => Err(anyhow!(
            "Snapshots disabled: no provider available (use --strategy git-worktree for isolation)"
        )),
    }
}

async fn run_instance_in_place(
    index: usize,
    repo: &Path,
    out_dir: &Path,
    command: &[String],
    no_du: bool,
    ctx: RunnerCtx,
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = out_dir.join("instances").join(format!("instance-{}.log", index));
    let temp_dir = ctx.tmp_root.join(format!("instance-{}", index));

    if let Err(err) = tokio::fs::create_dir_all(&temp_dir).await {
        return InstanceResult {
            index,
            workspace_exec_path: repo.to_path_buf(),
            provider: "disable".to_string(),
            working_copy: "in-place".to_string(),
            cleanup_token: None,
            t_setup_ms: 0,
            t_cargo_start_ms: 0,
            t_first_output_ms: None,
            t_first_test_ms: None,
            t_first_test_since_cargo_ms: None,
            t_exit_ms: 0,
            exit_code: None,
            success: false,
            error: Some(format!(
                "Failed to create temp dir {}: {}",
                temp_dir.display(),
                err
            )),
            workspace_apparent_bytes_before: None,
            workspace_apparent_bytes_after: None,
            log_path,
        };
    }

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "running";
            p.temp_dir = Some(temp_dir.clone());
        }
    }

    let workspace_bytes_before = if no_du { None } else { du_bytes(repo) };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();
    let run_result = run_command_in_workspace(
        command,
        repo,
        &log_path,
        instance_start,
        Some(&temp_dir),
        &ctx,
        Some(index),
    )
    .await;

    let (
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
    ) = match run_result {
        Ok(r) => (
            r.t_first_output_ms,
            r.t_first_test_ms,
            r.t_first_test_since_cargo_ms,
            r.t_exit_ms,
            r.exit_code,
            r.success,
            None,
        ),
        Err(e) => (
            None,
            None,
            None,
            instance_start.elapsed().as_millis(),
            None,
            false,
            Some(e.to_string()),
        ),
    };

    let workspace_bytes_after = if no_du { None } else { du_bytes(repo) };

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "done";
            p.pid = None;
        }
    }

    InstanceResult {
        index,
        workspace_exec_path: repo.to_path_buf(),
        provider: "disable".to_string(),
        working_copy: "in-place".to_string(),
        cleanup_token: None,
        t_setup_ms: 0,
        t_cargo_start_ms,
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
        workspace_apparent_bytes_before: workspace_bytes_before,
        workspace_apparent_bytes_after: workspace_bytes_after,
        log_path,
    }
}

async fn run_instance_ah(
    index: usize,
    paths: &InstancePaths,
    command: &[String],
    provider: Arc<dyn FsSnapshotProvider>,
    working_copy: WorkingCopyMode,
    no_du: bool,
    ctx: RunnerCtx,
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = paths.out_dir.join("instances").join(format!("instance-{}.log", index));
    let temp_dir = ctx.tmp_root.join(format!("instance-{}", index));

    if let Err(err) = tokio::fs::create_dir_all(&temp_dir).await {
        return InstanceResult {
            index,
            workspace_exec_path: PathBuf::from("<no-workspace>"),
            provider: "<none>".to_string(),
            working_copy: "<none>".to_string(),
            cleanup_token: None,
            t_setup_ms: 0,
            t_cargo_start_ms: 0,
            t_first_output_ms: None,
            t_first_test_ms: None,
            t_first_test_since_cargo_ms: None,
            t_exit_ms: 0,
            exit_code: None,
            success: false,
            error: Some(format!(
                "Failed to create temp dir {}: {}",
                temp_dir.display(),
                err
            )),
            workspace_apparent_bytes_before: None,
            workspace_apparent_bytes_after: None,
            log_path,
        };
    }

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "provisioning";
            p.temp_dir = Some(temp_dir.clone());
        }
    }

    let workspace = {
        // AgentFS provider binds the calling PID during provisioning; serialize provisioning so
        // we don't race parent-branch bindings across instances.
        let _agentfs_guard = match ctx.agentfs_spawn_lock.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };

        let workspace = tokio::task::spawn_blocking({
            let repo = paths.repo.clone();
            let provider = provider.clone();
            move || provider.prepare_writable_workspace(&repo, working_copy)
        })
        .await
        .map_err(|e| anyhow!("workspace provision task panicked: {}", e))
        .and_then(|r| r.map_err(|e| anyhow!("workspace provision failed: {}", e)));

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            // Ensure the orchestrator PID is unbound so child processes don't inherit an
            // unrelated branch binding when they are spawned.
            if let Ok(ws) = workspace.as_ref() {
                if ws.provider == SnapshotProviderKind::AgentFs {
                    if let Some(mount_root) = agentfs_mount_root_for_path(&ws.exec_path) {
                        if let Err(err) = agentfs_unbind_pid(&mount_root, std::process::id()).await
                        {
                            tracing::warn!("AgentFS branch_unbind failed: {}", err);
                        }
                    }
                }
            }
        }

        workspace
    };

    let (workspace, workspace_error) = match workspace {
        Ok(ws) => (Some(ws), None),
        Err(e) => (None, Some(e.to_string())),
    };

    let (workspace_exec_path, provider_name, working_copy_name, cleanup_token) = match &workspace {
        Some(ws) => (
            ws.exec_path.clone(),
            format!("{:?}", ws.provider),
            format!("{:?}", ws.working_copy),
            Some(ws.cleanup_token.clone()),
        ),
        None => (
            PathBuf::from("<no-workspace>"),
            "<none>".to_string(),
            "<none>".to_string(),
            None,
        ),
    };

    let t_setup_ms = instance_start.elapsed().as_millis();

    if let Some(token) = cleanup_token.as_ref() {
        let mut tokens = ctx.cleanup_tokens.lock().await;
        if let Some(slot) = tokens.get_mut(index) {
            *slot = Some(token.clone());
        }
    }

    let workspace_bytes_before = if no_du || workspace.is_none() {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "running";
        }
    }

    let run_result: std::result::Result<CommandRunMetrics, String> = if let Some(ws) = &workspace {
        let run = run_command_in_workspace(
            command,
            &ws.exec_path,
            &log_path,
            instance_start,
            Some(&temp_dir),
            &ctx,
            Some(index),
        )
        .await;

        run.map_err(|e| e.to_string())
    } else {
        Err("workspace provisioning failed".to_string())
    };

    let (
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
    ) = match run_result {
        Ok(r) => (
            r.t_first_output_ms,
            r.t_first_test_ms,
            r.t_first_test_since_cargo_ms,
            r.t_exit_ms,
            r.exit_code,
            r.success,
            workspace_error,
        ),
        Err(run_error) => {
            let mut parts = Vec::new();
            if let Some(e) = workspace_error {
                parts.push(e);
            }
            parts.push(run_error);
            (
                None,
                None,
                None,
                instance_start.elapsed().as_millis(),
                None,
                false,
                Some(parts.join("; ")),
            )
        }
    };

    let workspace_bytes_after = if no_du || workspace.is_none() {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "done";
            p.pid = None;
        }
    }

    InstanceResult {
        index,
        workspace_exec_path,
        provider: provider_name,
        working_copy: working_copy_name,
        cleanup_token,
        t_setup_ms,
        t_cargo_start_ms,
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
        workspace_apparent_bytes_before: workspace_bytes_before,
        workspace_apparent_bytes_after: workspace_bytes_after,
        log_path,
    }
}

async fn run_instance_git_worktree(
    index: usize,
    repo: &Path,
    out_dir: &Path,
    command: &[String],
    lock: Arc<Mutex<()>>,
    no_du: bool,
    ctx: RunnerCtx,
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = out_dir.join("instances").join(format!("instance-{}.log", index));
    let temp_dir = ctx.tmp_root.join(format!("instance-{}", index));

    if let Err(err) = tokio::fs::create_dir_all(&temp_dir).await {
        return InstanceResult {
            index,
            workspace_exec_path: PathBuf::from("<no-worktree>"),
            provider: "manual-git-worktree".to_string(),
            working_copy: "worktree".to_string(),
            cleanup_token: None,
            t_setup_ms: 0,
            t_cargo_start_ms: 0,
            t_first_output_ms: None,
            t_first_test_ms: None,
            t_first_test_since_cargo_ms: None,
            t_exit_ms: 0,
            exit_code: None,
            success: false,
            error: Some(format!(
                "Failed to create temp dir {}: {}",
                temp_dir.display(),
                err
            )),
            workspace_apparent_bytes_before: None,
            workspace_apparent_bytes_after: None,
            log_path,
        };
    }

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "provisioning";
            p.temp_dir = Some(temp_dir.clone());
        }
    }

    let worktree_path = out_dir.join("worktrees").join(format!("wt-{}", index));

    let setup_result: Result<()> = {
        let _guard = lock.lock().await;
        git_worktree_add(repo, &worktree_path)
    };

    let setup_error = setup_result.err().map(|e| e.to_string());
    let setup_failed = setup_error.is_some();

    let workspace_exec_path = if setup_failed {
        PathBuf::from("<no-worktree>")
    } else {
        worktree_path.clone()
    };

    let t_setup_ms = instance_start.elapsed().as_millis();

    if !setup_failed {
        let mut tokens = ctx.cleanup_tokens.lock().await;
        if let Some(slot) = tokens.get_mut(index) {
            *slot = Some(worktree_path.to_string_lossy().to_string());
        }
    }

    let workspace_bytes_before = if no_du || setup_failed {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "running";
        }
    }

    let run_result: std::result::Result<CommandRunMetrics, String> = if !setup_failed {
        run_command_in_workspace(
            command,
            &workspace_exec_path,
            &log_path,
            instance_start,
            Some(&temp_dir),
            &ctx,
            Some(index),
        )
        .await
        .map_err(|e| e.to_string())
    } else {
        Err("git worktree setup failed".to_string())
    };

    let (
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
    ) = match run_result {
        Ok(r) => (
            r.t_first_output_ms,
            r.t_first_test_ms,
            r.t_first_test_since_cargo_ms,
            r.t_exit_ms,
            r.exit_code,
            r.success,
            setup_error,
        ),
        Err(run_error) => {
            let mut parts = Vec::new();
            if let Some(e) = setup_error {
                parts.push(e);
            }
            parts.push(run_error);
            (
                None,
                None,
                None,
                instance_start.elapsed().as_millis(),
                None,
                false,
                Some(parts.join("; ")),
            )
        }
    };

    let workspace_bytes_after = if no_du || setup_failed {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.phase = "done";
            p.pid = None;
        }
    }

    InstanceResult {
        index,
        workspace_exec_path: workspace_exec_path.clone(),
        provider: "manual-git-worktree".to_string(),
        working_copy: "worktree".to_string(),
        cleanup_token: if !setup_failed {
            Some(worktree_path.to_string_lossy().to_string())
        } else {
            None
        },
        t_setup_ms,
        t_cargo_start_ms,
        t_first_output_ms,
        t_first_test_ms,
        t_first_test_since_cargo_ms,
        t_exit_ms,
        exit_code,
        success,
        error,
        workspace_apparent_bytes_before: workspace_bytes_before,
        workspace_apparent_bytes_after: workspace_bytes_after,
        log_path,
    }
}

#[derive(Debug)]
struct CommandRunMetrics {
    t_first_output_ms: Option<u128>,
    t_first_test_ms: Option<u128>,
    t_first_test_since_cargo_ms: Option<u128>,
    t_exit_ms: u128,
    exit_code: Option<i32>,
    success: bool,
}

fn configure_spawned_process(cmd: &mut Command) {
    cmd.stdin(Stdio::null()).kill_on_drop(true);

    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }

            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }

            Ok(())
        });
    }
}

fn configure_git_identity_env(cmd: &mut Command) {
    // Some tests create git commits and expect an author identity to be present.
    // Make benchmark runs deterministic across machines that may not have global git config set.
    const DEFAULT_NAME: &str = "Agent Harbor WorkspaceBench";
    const DEFAULT_EMAIL: &str = "workspacebench@agentharbor.invalid";

    if std::env::var_os("GIT_AUTHOR_NAME").is_none() {
        cmd.env("GIT_AUTHOR_NAME", DEFAULT_NAME);
    }
    if std::env::var_os("GIT_AUTHOR_EMAIL").is_none() {
        cmd.env("GIT_AUTHOR_EMAIL", DEFAULT_EMAIL);
    }
    if std::env::var_os("GIT_COMMITTER_NAME").is_none() {
        cmd.env("GIT_COMMITTER_NAME", DEFAULT_NAME);
    }
    if std::env::var_os("GIT_COMMITTER_EMAIL").is_none() {
        cmd.env("GIT_COMMITTER_EMAIL", DEFAULT_EMAIL);
    }
}

async fn run_command_in_workspace(
    command: &[String],
    cwd: &Path,
    log_path: &Path,
    instance_start: Instant,
    temp_dir: Option<&Path>,
    ctx: &RunnerCtx,
    instance_index: Option<usize>,
) -> Result<CommandRunMetrics> {
    if command.is_empty() {
        return Err(anyhow!("missing command"));
    }

    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(cwd)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(temp_dir) = temp_dir {
        cmd.env("TMPDIR", temp_dir).env("TMP", temp_dir).env("TEMP", temp_dir);
    }

    if let Some(index) = instance_index {
        cmd.env("WSBENCH_INSTANCE_INDEX", index.to_string());
    }

    configure_git_identity_env(&mut cmd);
    configure_spawned_process(&mut cmd);

    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn command {:?} in {}", command, cwd.display()))?;
    let pid = child.id().ok_or_else(|| {
        anyhow!(
            "Failed to get PID for command {:?} in {}",
            command,
            cwd.display()
        )
    })?;

    {
        let mut running = ctx.running_process_groups.lock().await;
        running.insert(pid);
    }

    if let Some(index) = instance_index {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(index) {
            p.pid = Some(pid);
        }
    }

    run_spawned_child_with_logging(child, pid, log_path, instance_start, ctx, instance_index).await
}

async fn run_spawned_child_with_logging(
    mut child: tokio::process::Child,
    child_pid: u32,
    log_path: &Path,
    instance_start: Instant,
    ctx: &RunnerCtx,
    instance_index: Option<usize>,
) -> Result<CommandRunMetrics> {
    let result = async {
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("Failed to capture stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("Failed to capture stderr"))?;

        let log_file = tokio::fs::File::create(log_path)
            .await
            .with_context(|| format!("Failed to create log file {}", log_path.display()))?;
        let mut log = BufWriter::new(log_file);

        let mut stdout_lines = BufReader::new(stdout).lines();
        let mut stderr_lines = BufReader::new(stderr).lines();
        let mut stdout_done = false;
        let mut stderr_done = false;

        let cargo_start_ms = instance_start.elapsed().as_millis();

        let mut first_output_ms: Option<u128> = None;
        let mut first_test_ms: Option<u128> = None;
        let mut last_flush_at = Instant::now();

        while !(stdout_done && stderr_done) {
            tokio::select! {
                line = stdout_lines.next_line(), if !stdout_done => {
                    match line? {
                        Some(text) => {
                            let now_ms = instance_start.elapsed().as_millis();
                            if first_output_ms.is_none() {
                                first_output_ms = Some(now_ms);
                            }
                            if first_test_ms.is_none() && line_looks_like_tests_started(&text) {
                                first_test_ms = Some(now_ms);
                            }
                            if let Some(index) = instance_index {
                                let mut progress = ctx.progress.lock().await;
                                if let Some(p) = progress.get_mut(index) {
                                    p.last_output_at = Some(Instant::now());
                                    if line_looks_like_tests_started(&text) {
                                        p.last_test_at = Some(Instant::now());
                                    }
                                }
                            }
                            log.write_all(format!("{:>8}ms [stdout] {}\n", now_ms, text).as_bytes()).await?;
                        }
                        None => stdout_done = true,
                    }
                }
                line = stderr_lines.next_line(), if !stderr_done => {
                    match line? {
                        Some(text) => {
                            let now_ms = instance_start.elapsed().as_millis();
                            if first_output_ms.is_none() {
                                first_output_ms = Some(now_ms);
                            }
                            if first_test_ms.is_none() && line_looks_like_tests_started(&text) {
                                first_test_ms = Some(now_ms);
                            }
                            if let Some(index) = instance_index {
                                let mut progress = ctx.progress.lock().await;
                                if let Some(p) = progress.get_mut(index) {
                                    p.last_output_at = Some(Instant::now());
                                    if line_looks_like_tests_started(&text) {
                                        p.last_test_at = Some(Instant::now());
                                    }
                                }
                            }
                            log.write_all(format!("{:>8}ms [stderr] {}\n", now_ms, text).as_bytes()).await?;
                        }
                        None => stderr_done = true,
                    }
                }
            }

            if last_flush_at.elapsed() >= std::time::Duration::from_secs(1) {
                log.flush().await?;
                last_flush_at = Instant::now();
            }
        }

        let status = child.wait().await?;
        let exit_code = status.code();
        let success = status.success();

        log.flush().await?;

        let t_exit_ms = instance_start.elapsed().as_millis();

        Ok(CommandRunMetrics {
            t_first_output_ms: first_output_ms,
            t_first_test_ms: first_test_ms,
            t_first_test_since_cargo_ms: first_test_ms.map(|t| t.saturating_sub(cargo_start_ms)),
            t_exit_ms,
            exit_code,
            success,
        })
    }
    .await;

    {
        let mut running = ctx.running_process_groups.lock().await;
        running.remove(&child_pid);
    }

    result
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
async fn agentfs_unbind_pid(mount_root: &Path, pid: u32) -> Result<()> {
    use agentfs_proto::Response;
    use ah_cli::transport::{ControlTransport, send_control_request};

    let transport = ControlTransport::new(mount_root.to_path_buf())?;
    match send_control_request(transport, agentfs_proto::Request::branch_unbind(Some(pid))).await? {
        Response::BranchUnbind(_) => Ok(()),
        Response::Error(err) => Err(anyhow!(
            "AgentFS branch_unbind failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        other => Err(anyhow!(
            "unexpected response to AgentFS branch_unbind: {:?}",
            other
        )),
    }
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
fn agentfs_mount_root_for_path(start_path: &Path) -> Option<PathBuf> {
    let mut cursor = start_path;
    loop {
        if cursor.join(".agentfs").join("control").exists() {
            return Some(cursor.to_path_buf());
        }
        cursor = cursor.parent()?;
    }
}

fn line_looks_like_tests_started(line: &str) -> bool {
    let s = line.trim_start();
    s.starts_with("running ") && s.contains(" tests")
        || s.starts_with("Running unittests ")
        || s.starts_with("Running tests ")
}

fn du_bytes(path: &Path) -> Option<u64> {
    let output = std::process::Command::new("du").arg("-sb").arg(path).output().ok()?;
    if output.status.success() {
        return parse_du_bytes(&output.stdout);
    }

    // Portable fallback (e.g., macOS): du -sk returns KiB blocks.
    let output = std::process::Command::new("du").arg("-sk").arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_du_kib(&output.stdout).map(|kib| kib.saturating_mul(1024))
}

fn du_disk_used_bytes(path: &Path) -> Option<u64> {
    let output = std::process::Command::new("du")
        .args(["-s", "--block-size=1"])
        .arg(path)
        .output()
        .ok()?;
    if output.status.success() {
        return parse_du_bytes(&output.stdout);
    }

    // Portable fallback (e.g., macOS): du -sk returns KiB blocks.
    let output = std::process::Command::new("du").arg("-sk").arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_du_kib(&output.stdout).map(|kib| kib.saturating_mul(1024))
}

fn hostfs_root_for_disk_accounting() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("AGENTFS_FUSE_HOSTFS_ROOT") {
        let root = PathBuf::from(root);
        if root.is_dir() {
            return Some(root);
        }
    }

    let cwd = std::env::current_dir().ok()?;
    let root = cwd.join("tmp").join("agentfs-hostfs");
    if root.is_dir() { Some(root) } else { None }
}

fn parse_du_bytes(stdout: &[u8]) -> Option<u64> {
    let s = String::from_utf8_lossy(stdout);
    let first = s.split_whitespace().next()?;
    first.parse::<u64>().ok()
}

fn parse_du_kib(stdout: &[u8]) -> Option<u64> {
    parse_du_bytes(stdout)
}

fn git_rev_parse_head(repo: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_worktree_add(repo: &Path, worktree_path: &Path) -> Result<()> {
    if worktree_path.exists() {
        // Best-effort cleanup; treat as fresh target.
        let _ = std::fs::remove_dir_all(worktree_path);
    }

    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(worktree_path)
        .arg("HEAD")
        .status()
        .with_context(|| format!("Failed to run git worktree add in {}", repo.display()))?;

    if !status.success() {
        return Err(anyhow!("git worktree add failed with status {}", status));
    }
    Ok(())
}

fn git_worktree_remove(repo: &Path, worktree_path: &Path) -> Result<()> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "remove", "--force"])
        .arg(worktree_path)
        .status()
        .with_context(|| format!("Failed to run git worktree remove in {}", repo.display()))?;

    if !status.success() {
        return Err(anyhow!("git worktree remove failed with status {}", status));
    }
    Ok(())
}

fn git_worktree_prune(repo: &Path) -> Result<()> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "prune"])
        .status()
        .with_context(|| format!("Failed to run git worktree prune in {}", repo.display()))?;

    if !status.success() {
        return Err(anyhow!("git worktree prune failed with status {}", status));
    }
    Ok(())
}

fn statvfs_used_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use nix::sys::statvfs::statvfs;
        let vfs = statvfs(path).ok()?;
        let frsize = vfs.fragment_size() as u64;
        let blocks = vfs.blocks() as u64;
        let bfree = vfs.blocks_free() as u64;
        Some((blocks.saturating_sub(bfree)).saturating_mul(frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn zfs_dataset_for_path(path: &Path) -> Option<String> {
    let output = std::process::Command::new("df").args(["-P", "-T"]).arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().skip(1).find(|l| !l.trim().is_empty())?;
    let mut parts = line.split_whitespace();
    let filesystem = parts.next()?;
    let fstype = parts.next()?;
    if fstype != "zfs" {
        return None;
    }
    Some(filesystem.to_string())
}

fn zfs_used_bytes(dataset: &str) -> Option<(u64, u64)> {
    let output = std::process::Command::new("zfs")
        .args(["list", "-Hp", "-o", "used,logicalused"])
        .arg(dataset)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut parts = stdout.split_whitespace();
    let used = parts.next()?.parse::<u64>().ok()?;
    let logicalused = parts.next()?.parse::<u64>().ok()?;
    Some((used, logicalused))
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum CommandTimeoutResult {
    Exited(std::process::ExitStatus),
    TimedOut,
}

async fn run_command_status_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<CommandTimeoutResult> {
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let mut child = cmd.spawn().context("Failed to spawn child process")?;

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => Ok(CommandTimeoutResult::Exited(
            status.context("Failed to wait for child process")?,
        )),
        Err(_) => {
            // Best-effort kill; still reap to avoid zombies.
            let _ = child.kill().await;
            let _ = child.wait().await;
            Ok(CommandTimeoutResult::TimedOut)
        }
    }
}

fn env_bool(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "1" | "true" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

fn env_u64(name: &str) -> Option<u64> {
    let raw = std::env::var(name).ok()?;
    raw.trim().parse::<u64>().ok()
}

async fn zfs_wait_deleteq_best_effort(dataset: &str, stage: &str) {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dataset, stage);
        return;
    }

    // ZFS `used` accounting can decrease asynchronously after large deletes (deleteq drain / TXG
    // timing). Without a settle step, `used_delta_*` can go negative, making disk metrics
    // meaningless. `zfs wait -t deleteq` provides a principled way to wait for the delete queue.
    //
    // Docs: `man zfs-wait` / `zfs help wait`
    // Default off: waiting for deleteq to *fully* drain can take a long time when there are open
    // handles to unlinked files, and it can dominate short benchmarks.
    let enabled = env_bool("WSBENCH_ZFS_WAIT_DELETEQ").unwrap_or(false);
    if !enabled {
        return;
    }

    // Only useful for baseline/final accounting points.
    if stage != "before" && stage != "after_cleanup" {
        return;
    }

    let timeout_seconds = env_u64("WSBENCH_ZFS_WAIT_DELETEQ_TIMEOUT_SECONDS").unwrap_or(10);
    let timeout = Duration::from_secs(timeout_seconds);

    let mut cmd = Command::new("zfs");
    cmd.args(["wait", "-t", "deleteq"]).arg(dataset);

    match run_command_status_with_timeout(cmd, timeout).await {
        Ok(CommandTimeoutResult::Exited(status)) => {
            if !status.success() {
                tracing::warn!(
                    dataset,
                    stage,
                    status = %status,
                    "zfs wait -t deleteq failed; ZFS disk usage metrics may be noisy"
                );
            }
        }
        Ok(CommandTimeoutResult::TimedOut) => {
            tracing::warn!(
                dataset,
                stage,
                timeout_seconds,
                "zfs wait -t deleteq timed out; ZFS disk usage metrics may be noisy"
            );
        }
        Err(err) => {
            tracing::warn!(
                dataset,
                stage,
                "zfs wait -t deleteq failed to run; ZFS disk usage metrics may be noisy: {}",
                err
            );
        }
    }
}

async fn zfs_used_bytes_with_settle(
    dataset: Option<&str>,
    stage: &str,
) -> (Option<u64>, Option<u64>) {
    let Some(dataset) = dataset else {
        return (None, None);
    };

    zfs_wait_deleteq_best_effort(dataset, stage).await;

    // Best-effort stability poll (handles TXG/propagation timing even when deleteq is empty).
    let polls = env_u64("WSBENCH_ZFS_USED_STABILITY_POLLS").unwrap_or(5).min(50) as usize;
    let sleep_ms = env_u64("WSBENCH_ZFS_USED_STABILITY_SLEEP_MS").unwrap_or(200).clamp(0, 5_000);
    if polls > 1 && sleep_ms > 0 {
        let mut last = zfs_used_bytes(dataset);
        for _ in 0..polls {
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
            let cur = zfs_used_bytes(dataset);
            if cur.is_some() && cur == last {
                break;
            }
            last = cur;
        }
    }

    zfs_used_bytes(dataset)
        .map(|(used, logicalused)| (Some(used), Some(logicalused)))
        .unwrap_or((None, None))
}

#[cfg(target_os = "linux")]
fn install_linux_parent_death_signal() -> Result<()> {
    // Ensure we are terminated if our parent (e.g. `cargo run`) is killed, so we don't
    // leave orphaned `cargo test` processes behind.
    let rc = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    if rc != 0 {
        return Err(anyhow!(
            "prctl(PR_SET_PDEATHSIG) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn build_summary(run: &RunResult) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "WorkspaceBench summary\nstarted_at={}\nrepo={}\nhead={}\nstrategy={:?}\ninstances={}\ncommand={}\n",
        run.started_at_rfc3339,
        run.repo.display(),
        run.git_head.clone().unwrap_or_else(|| "<unknown>".to_string()),
        run.strategy,
        run.instances,
        run.command.join(" "),
    ));
    lines.push(format!("tmp_root={}\n", run.tmp_root.display()));

    if let Some(prime) = &run.prime {
        lines.push(format!(
            "prime=enabled success={} selected={} candidates={} fraction={} t_ms={} log={}\n",
            prime.success,
            prime.selected,
            prime.candidates,
            prime.fraction,
            prime.t_ms,
            prime.log_path.display()
        ));
    } else {
        lines.push("prime=disabled\n".to_string());
    }
    lines.push(format!("prime_only={}\n", run.prime_only));

    if let Some(delta) = run.fs_used_bytes_delta_before_cleanup {
        lines.push(format!("fs_used_bytes_delta_before_cleanup={}\n", delta));
    }
    if let Some(delta) = run.fs_used_bytes_delta_after_cleanup {
        lines.push(format!("fs_used_bytes_delta_after_cleanup={}\n", delta));
    }
    if let Some(delta) = run.fs_used_bytes_delta_before_cleanup_since_prime {
        lines.push(format!(
            "fs_used_bytes_delta_before_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(delta) = run.fs_used_bytes_delta_after_cleanup_since_prime {
        lines.push(format!(
            "fs_used_bytes_delta_after_cleanup_since_prime={}\n",
            delta
        ));
    }

    if let Some(dataset) = run.zfs_dataset.as_ref() {
        lines.push(format!("zfs_dataset={}\n", dataset));
    }
    if let Some(delta) = run.zfs_used_bytes_delta_before_cleanup {
        lines.push(format!("zfs_used_bytes_delta_before_cleanup={}\n", delta));
    }
    if let Some(delta) = run.zfs_used_bytes_delta_after_cleanup {
        lines.push(format!("zfs_used_bytes_delta_after_cleanup={}\n", delta));
    }
    if let Some(delta) = run.zfs_used_bytes_delta_before_cleanup_since_prime {
        lines.push(format!(
            "zfs_used_bytes_delta_before_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(delta) = run.zfs_used_bytes_delta_after_cleanup_since_prime {
        lines.push(format!(
            "zfs_used_bytes_delta_after_cleanup_since_prime={}\n",
            delta
        ));
    }

    if let Some(root) = run.hostfs_root.as_ref() {
        lines.push(format!("hostfs_root={}\n", root.display()));
    }
    if let Some(delta) = run.hostfs_used_bytes_delta_before_cleanup {
        lines.push(format!(
            "hostfs_used_bytes_delta_before_cleanup={}\n",
            delta
        ));
    }
    if let Some(delta) = run.hostfs_used_bytes_delta_after_cleanup {
        lines.push(format!("hostfs_used_bytes_delta_after_cleanup={}\n", delta));
    }
    if let Some(delta) = run.hostfs_used_bytes_delta_before_cleanup_since_prime {
        lines.push(format!(
            "hostfs_used_bytes_delta_before_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(delta) = run.hostfs_used_bytes_delta_after_cleanup_since_prime {
        lines.push(format!(
            "hostfs_used_bytes_delta_after_cleanup_since_prime={}\n",
            delta
        ));
    }

    lines.push(format!(
        "{:<10} {:>10} {:>12} {:>10} {:>8} {:>14}\n",
        "instance", "setup_ms", "first_test_ms", "exit_ms", "ok", "ws_bytes_after"
    ));

    let mut results: Vec<&InstanceResult> = run.instance_results.iter().collect();
    results.sort_by_key(|r| r.index);
    for r in results {
        let first_test =
            r.t_first_test_ms.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string());
        let ws_bytes_after = r
            .workspace_apparent_bytes_after
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        lines.push(format!(
            "{:<10} {:>10} {:>12} {:>10} {:>8} {:>14}\n",
            r.index,
            r.t_setup_ms,
            first_test,
            r.t_exit_ms,
            if r.success { "yes" } else { "no" },
            ws_bytes_after
        ));
    }

    if !run.cleanup_errors.is_empty() {
        lines.push("\ncleanup_errors:\n".to_string());
        for e in &run.cleanup_errors {
            lines.push(format!("- {}\n", e));
        }
    }

    lines.concat()
}

async fn create_short_tmp_root(
    out_dir: &Path,
    started_at: chrono::DateTime<chrono::Utc>,
) -> Result<PathBuf> {
    let run_id = started_at.format("%Y%m%d-%H%M%S").to_string();
    let pid = std::process::id();

    #[cfg(unix)]
    let candidate = {
        use std::os::unix::fs::MetadataExt;

        fn same_device(a: &Path, b: &Path) -> bool {
            let a_dev = std::fs::metadata(a).ok().map(|m| m.dev());
            let b_dev = std::fs::metadata(b).ok().map(|m| m.dev());
            matches!((a_dev, b_dev), (Some(a), Some(b)) if a == b)
        }

        // Prefer `/tmp` for short paths (avoids long socket paths on some systems),
        // but keep all benchmark workspaces on the same filesystem as `--out-dir` so
        // ZFS/Btrfs accounting remains correct and we avoid accidentally writing to
        // a small tmpfs-backed `/tmp`.
        let root = if same_device(Path::new("/tmp"), out_dir) {
            PathBuf::from("/tmp")
        } else {
            out_dir.join("tmp")
        };
        root.join(format!("ah-wsbench-{run_id}-{pid}"))
    };
    #[cfg(not(unix))]
    let candidate = std::env::temp_dir().join(format!("ah-wsbench-{run_id}-{pid}"));

    if tokio::fs::create_dir_all(&candidate).await.is_ok() {
        return Ok(candidate);
    }

    let fallback = out_dir.join("tmp");
    tokio::fs::create_dir_all(&fallback)
        .await
        .with_context(|| format!("Failed to create tmp dir {}", fallback.display()))?;
    Ok(fallback)
}

fn working_copy_config_str(mode: WorkingCopyMode) -> &'static str {
    match mode {
        WorkingCopyMode::Auto => "auto",
        WorkingCopyMode::CowOverlay => "cow-overlay",
        WorkingCopyMode::Worktree => "worktree",
        WorkingCopyMode::InPlace => "in-place",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use clap::Parser;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path =
            std::env::temp_dir().join(format!("workspace-bench-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    #[test]
    fn parse_prime_only_allows_missing_command() {
        let _log_path = write_log("parse_prime_only_allows_missing_command");
        let args =
            Args::try_parse_from(["workspace_bench", "--prime-only"]).expect("parse should work");
        assert!(args.prime_only);
        assert!(args.command.is_empty());
    }

    #[tokio::test]
    async fn run_command_status_with_timeout_exits_successfully() {
        let _log_path = write_log("run_command_status_with_timeout_exits_successfully");
        let cmd = Command::new("true");
        let result =
            run_command_status_with_timeout(cmd, Duration::from_secs(5)).await.expect("run");
        match result {
            CommandTimeoutResult::Exited(status) => assert!(status.success()),
            CommandTimeoutResult::TimedOut => panic!("expected exited, got timed out"),
        }
    }

    #[tokio::test]
    async fn run_command_status_with_timeout_times_out() {
        let _log_path = write_log("run_command_status_with_timeout_times_out");
        let mut cmd = Command::new("bash");
        cmd.args(["-lc", "sleep 5"]);
        let result = run_command_status_with_timeout(cmd, Duration::from_millis(50))
            .await
            .expect("run");
        assert_eq!(result, CommandTimeoutResult::TimedOut);
    }

    #[tokio::test]
    async fn run_command_in_workspace_sets_instance_index_env() {
        let _log_path = write_log("run_command_in_workspace_sets_instance_index_env");
        let scratch = tempdir().expect("tempdir");
        let cwd = scratch.path();
        let temp_dir = cwd.join("instance-7");
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        let log_path = cwd.join("command.log");

        let ctx = RunnerCtx {
            running_process_groups: Arc::new(Mutex::new(HashSet::new())),
            progress: Arc::new(Mutex::new(vec![InstanceRuntimeProgress::default(); 8])),
            cleanup_tokens: Arc::new(Mutex::new(vec![None; 8])),
            tmp_root: cwd.to_path_buf(),
            agentfs_spawn_lock: None,
        };

        let command = vec![
            "bash".to_string(),
            "-lc".to_string(),
            "test \"$WSBENCH_INSTANCE_INDEX\" = \"7\" && test \"$(basename \"$TMPDIR\")\" = \"instance-7\""
                .to_string(),
        ];

        let result = run_command_in_workspace(
            &command,
            cwd,
            &log_path,
            Instant::now(),
            Some(&temp_dir),
            &ctx,
            Some(7),
        )
        .await
        .expect("command should run");

        assert!(result.success, "command should observe instance-scoped env");
    }

    #[test]
    fn env_bool_parses_expected_values() {
        let _log_path = write_log("env_bool_parses_expected_values");

        std::env::set_var("WSBENCH_TEST_BOOL", "1");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(true));
        std::env::set_var("WSBENCH_TEST_BOOL", "0");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(false));
        std::env::set_var("WSBENCH_TEST_BOOL", "true");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(true));
        std::env::set_var("WSBENCH_TEST_BOOL", "false");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(false));
        std::env::set_var("WSBENCH_TEST_BOOL", "yes");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(true));
        std::env::set_var("WSBENCH_TEST_BOOL", "no");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), Some(false));

        std::env::remove_var("WSBENCH_TEST_BOOL");
        assert_eq!(env_bool("WSBENCH_TEST_BOOL"), None);
    }
}
