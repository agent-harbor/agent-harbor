// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::Command;
use tokio::sync::Mutex;

use ah_cli::tui::FsSnapshotsType;
use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
#[cfg(all(feature = "agentfs", any(target_os = "linux", target_os = "macos")))]
use ah_fs_snapshots_traits::SnapshotProviderKind;
use ah_fs_snapshots_traits::SnapshotRef;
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

    /// Record `du` on an AgentFS backstore root (apparent bytes).
    #[arg(long = "du-backstore", alias = "backstore-root")]
    du_backstore: Option<PathBuf>,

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

    /// Additional workspace package(s) to force-include in the prime step selection.
    ///
    /// Useful when the workload command is not a `cargo test ...` invocation (e.g. `bash -lc ...`)
    /// so WorkspaceBench cannot infer packages from `-p/--package` flags.
    #[arg(long = "prime-include-package")]
    prime_include_packages: Vec<String>,

    /// Extra args to append to priming `cargo test --no-run` invocations.
    ///
    /// Parsed with shell-words. Example:
    ///   --prime-cargo-args "--locked --features agentfs --lib"
    #[arg(long = "prime-cargo-args", allow_hyphen_values = true)]
    prime_cargo_args: Option<String>,

    /// Extra commands to run during priming (after `cargo test --no-run`), before instances start.
    ///
    /// Each value is parsed with shell-words. Example:
    ///   --prime-extra-cmd "cargo build --locked -p ah-cli --bin ah --features agentfs -j 1"
    #[arg(long = "prime-extra-cmd")]
    prime_extra_cmd: Vec<String>,

    /// Command to run in each workspace (pass after `--`).
    #[arg(last = true, required = true)]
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
    backstore_path: Option<PathBuf>,
    backstore_apparent_bytes_before: Option<u64>,
    backstore_apparent_bytes_after_prime: Option<u64>,
    backstore_apparent_bytes_before_cleanup: Option<u64>,
    backstore_apparent_bytes_after_cleanup: Option<u64>,
    backstore_apparent_bytes_delta_before_cleanup: Option<i64>,
    backstore_apparent_bytes_delta_after_cleanup: Option<i64>,
    backstore_apparent_bytes_delta_before_cleanup_since_prime: Option<i64>,
    backstore_apparent_bytes_delta_after_cleanup_since_prime: Option<i64>,
    git_worktrees_path: Option<PathBuf>,
    git_worktrees_apparent_bytes_after_prime: Option<u64>,
    git_worktrees_apparent_bytes_before_cleanup: Option<u64>,
    git_worktrees_apparent_bytes_after_cleanup: Option<u64>,
    git_worktrees_apparent_bytes_delta_before_cleanup_since_prime: Option<i64>,
    git_worktrees_apparent_bytes_delta_after_cleanup_since_prime: Option<i64>,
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
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    agentfs_branch_ids: Arc<Mutex<Vec<Option<String>>>>,
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    agentfs_interpose_shim: Option<PathBuf>,
    python_shim_dir: Option<PathBuf>,
    tmp_root: PathBuf,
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
    backstore_path: Option<PathBuf>,
    backstore_bytes_before: Option<u64>,
}

#[derive(Clone)]
struct InstancePaths {
    repo: PathBuf,
    out_dir: PathBuf,
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
struct CommandRunParams<'a> {
    log_path: &'a Path,
    instance_start: Instant,
    temp_dir: Option<&'a Path>,
    ctx: &'a RunnerCtx,
    instance_index: Option<usize>,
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
    let repo = repo.canonicalize().unwrap_or(repo);

    let backstore_path = if let Some(path) = args.du_backstore.clone() {
        let resolved = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .context("Failed to resolve current directory")?
                .join(path)
        };
        if !resolved.exists() {
            return Err(anyhow!(
                "--du-backstore path does not exist: {}",
                resolved.display()
            ));
        }
        Some(resolved)
    } else {
        None
    };

    if let Some(backstore_root) = backstore_path.as_ref() {
        match std::env::var_os("AGENTFS_BACKSTORE_ROOT") {
            Some(existing) => {
                if existing.as_os_str() != backstore_root.as_os_str() {
                    tracing::warn!(
                        backstore_root = %backstore_root.display(),
                        env_backstore_root = %Path::new(&existing).display(),
                        "--du-backstore path differs from AGENTFS_BACKSTORE_ROOT; disk accounting may be wrong"
                    );
                }
            }
            None => {
                std::env::set_var("AGENTFS_BACKSTORE_ROOT", backstore_root);
            }
        }

        if std::env::var_os("AGENTFS_BACKSTORE_MODE").is_none() {
            std::env::set_var("AGENTFS_BACKSTORE_MODE", "HostFs");
        } else if std::env::var("AGENTFS_BACKSTORE_MODE").as_deref() == Ok("InMemory") {
            tracing::warn!(
                "--du-backstore requested but AGENTFS_BACKSTORE_MODE=InMemory; backstore usage will remain zero"
            );
        }
    }

    if args.instances == 0 && !args.prime_only {
        return Err(anyhow!("--instances must be >= 1"));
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
    let cleanup_tokens = Arc::new(Mutex::new(vec![None; instances.saturating_add(1)]));
    let tmp_root = create_short_tmp_root(&out_dir, started_at).await?;

    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    let agentfs_branch_ids = Arc::new(Mutex::new(vec![None; instances]));

    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    let agentfs_interpose_shim =
        if args.strategy == Strategy::Ah && args.fs_snapshots == FsSnapshotsType::Agentfs {
            Some(ensure_agentfs_interpose_env(&repo, &tmp_root)?)
        } else {
            None
        };

    let ctx = RunnerCtx {
        running_process_groups: running_process_groups.clone(),
        progress: progress.clone(),
        cleanup_tokens: cleanup_tokens.clone(),
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        agentfs_branch_ids: agentfs_branch_ids.clone(),
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        agentfs_interpose_shim,
        python_shim_dir: ensure_python_shim_dir(&tmp_root)?,
        tmp_root,
    };

    let git_head = git_rev_parse_head(&repo);
    let fs_used_before = statvfs_used_bytes(&repo);
    let zfs_dataset = zfs_dataset_for_path(&out_dir);
    let (zfs_used_bytes_before, zfs_logicalused_bytes_before) = zfs_dataset
        .as_deref()
        .and_then(zfs_used_bytes)
        .map(|(used, logicalused)| (Some(used), Some(logicalused)))
        .unwrap_or((None, None));
    let hostfs_root = if args.strategy == Strategy::Ah
        && args.fs_snapshots == FsSnapshotsType::Agentfs
        && !args.no_du
    {
        hostfs_root_for_disk_accounting()
    } else {
        None
    };
    let hostfs_used_before = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));
    let backstore_bytes_before = backstore_path.as_ref().and_then(|path| du_bytes(path));

    let provider: Option<Arc<dyn FsSnapshotProvider>> = if !args.prime_only
        && args.strategy == Strategy::Ah
        && args.fs_snapshots != FsSnapshotsType::Disable
    {
        Some(Arc::from(provider_from_args(
            args.fs_snapshots.clone(),
            &repo,
        )?))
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
            backstore_path: backstore_path.clone(),
            backstore_bytes_before,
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
    let backstore_path = run.backstore_path;
    let backstore_bytes_before = run.backstore_bytes_before;

    let command = maybe_force_cargo_locked_for_bench(
        &args.command,
        args.strategy,
        &args.fs_snapshots,
        instances,
    );

    let prime_tmp_dir = ctx.tmp_root.join("prime");

    let git_worktrees_path = match args.strategy {
        Strategy::GitWorktree => Some(out_dir.join("worktrees")),
        Strategy::Ah => None,
    };
    let mut git_worktrees_bytes_after_prime: Option<u64> = None;

    let mut prime_packages = prime_packages_from_command(&command);
    prime_packages.extend(args.prime_include_packages.iter().cloned());

    let mut prime_args = prime_args_from_command(&command);
    if let Some(explicit) = args.prime_cargo_args.as_deref().filter(|val| !val.trim().is_empty()) {
        let parsed = shell_words::split(explicit).with_context(|| {
            format!(
                "Failed to parse --prime-cargo-args (shell-words): {:?}",
                explicit
            )
        })?;
        prime_args.extend(parsed);
    }

    let mut prime_extra_commands: Vec<Vec<String>> = Vec::new();
    for raw in &args.prime_extra_cmd {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(anyhow!("--prime-extra-cmd cannot be empty"));
        }
        let parsed = shell_words::split(raw).with_context(|| {
            format!("Failed to parse --prime-extra-cmd (shell-words): {:?}", raw)
        })?;
        if parsed.is_empty() {
            return Err(anyhow!(
                "--prime-extra-cmd parsed to an empty command: {:?}",
                raw
            ));
        }
        prime_extra_commands.push(parsed);
    }

    let prime_enabled = args.prime_base || args.prime_only;

    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    let mut agentfs_seed_snapshot: Option<SnapshotRef> = None;
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    let mut agentfs_seed_cleanup_token: Option<String> = None;

    let mut prime: Option<PrimeResult> = None;
    if prime_enabled {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let agentfs_prime_snapshot_enabled =
                std::env::var_os("AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT")
                    .filter(|val| !val.is_empty())
                    .is_some();

            if !args.prime_only
                && args.strategy == Strategy::Ah
                && args.fs_snapshots == FsSnapshotsType::Agentfs
                && agentfs_prime_snapshot_enabled
            {
                let provider = provider
                    .as_ref()
                    .ok_or_else(|| anyhow!("Missing provider for --strategy ah"))?
                    .clone();

                match prime_agentfs_base_snapshot_once(
                    provider.clone(),
                    &ctx,
                    PrimeAgentFsBaseSnapshotArgs {
                        repo,
                        out_dir,
                        working_copy: args.working_copy,
                        fraction: args.prime_fraction,
                        include_packages: &prime_packages,
                        prime_args: &prime_args,
                        extra_commands: &prime_extra_commands,
                        command: &command,
                        temp_dir: &prime_tmp_dir,
                    },
                )
                .await
                {
                    Ok((prime_result, snapshot, cleanup_token)) => {
                        if prime_result.success {
                            prime = Some(prime_result);
                            agentfs_seed_snapshot = Some(snapshot);
                            agentfs_seed_cleanup_token = Some(cleanup_token);

                            if let Some(token) = agentfs_seed_cleanup_token.as_ref() {
                                let mut tokens = ctx.cleanup_tokens.lock().await;
                                if tokens.len() <= instances {
                                    tokens.resize(instances + 1, None);
                                }
                                if let Some(slot) = tokens.get_mut(instances) {
                                    *slot = Some(token.clone());
                                }
                            }
                        } else {
                            tracing::warn!(
                                log_path = %prime_result.log_path.display(),
                                exit_code = ?prime_result.exit_code,
                                "AgentFS priming via snapshot failed; falling back to hostfs priming only"
                            );

                            let provider = provider.clone();
                            let token = cleanup_token.clone();
                            let _ =
                                tokio::task::spawn_blocking(move || provider.cleanup(&token)).await;

                            prime = Some(
                                prime_base_once(
                                    repo,
                                    out_dir,
                                    PrimeBaseOnceArgs {
                                        fraction: args.prime_fraction,
                                        include_packages: &prime_packages,
                                        prime_args: &prime_args,
                                        extra_commands: &prime_extra_commands,
                                        temp_dir: &prime_tmp_dir,
                                    },
                                    &ctx,
                                )
                                .await
                                .context("Prime step failed")?,
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "AgentFS priming via snapshot failed; falling back to hostfs priming only"
                        );
                        prime = Some(
                            prime_base_once(
                                repo,
                                out_dir,
                                PrimeBaseOnceArgs {
                                    fraction: args.prime_fraction,
                                    include_packages: &prime_packages,
                                    prime_args: &prime_args,
                                    extra_commands: &prime_extra_commands,
                                    temp_dir: &prime_tmp_dir,
                                },
                                &ctx,
                            )
                            .await
                            .context("Prime step failed")?,
                        );
                    }
                }
            } else {
                prime = Some(
                    prime_base_once(
                        repo,
                        out_dir,
                        PrimeBaseOnceArgs {
                            fraction: args.prime_fraction,
                            include_packages: &prime_packages,
                            prime_args: &prime_args,
                            extra_commands: &prime_extra_commands,
                            temp_dir: &prime_tmp_dir,
                        },
                        &ctx,
                    )
                    .await
                    .context("Prime step failed")?,
                );
            }
        }

        #[cfg(not(all(feature = "agentfs", target_os = "macos")))]
        {
            prime = Some(
                prime_base_once(
                    repo,
                    out_dir,
                    PrimeBaseOnceArgs {
                        fraction: args.prime_fraction,
                        include_packages: &prime_packages,
                        prime_args: &prime_args,
                        extra_commands: &prime_extra_commands,
                        temp_dir: &prime_tmp_dir,
                    },
                    &ctx,
                )
                .await
                .context("Prime step failed")?,
            );
        }
    }

    if prime_enabled {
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

    if prime_enabled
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

    #[cfg(target_os = "macos")]
    if !args.prime_only && command_runs_rust_tests(&command) {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        let skip_prebuild = args.strategy == Strategy::Ah
            && args.fs_snapshots == FsSnapshotsType::Agentfs
            && agentfs_seed_snapshot.is_some();
        #[cfg(not(all(feature = "agentfs", target_os = "macos")))]
        let skip_prebuild = false;

        if !skip_prebuild {
            let tmp_dir = ctx.tmp_root.join("stackable-hooks-prebuild");
            prebuild_ah_cli_binary(repo, out_dir, &command, &ctx, &tmp_dir)
                .await
                .context("Failed to prebuild ah-cli binary")?;
            prebuild_stackable_hooks_test_artifacts(repo, out_dir, &command, &ctx, &tmp_dir)
                .await
                .context("Failed to prebuild stackable-hooks test artifacts")?;
        }
    }

    let fs_used_after_prime = statvfs_used_bytes(repo);
    let (zfs_used_after_prime, zfs_logicalused_after_prime) = zfs_dataset
        .as_deref()
        .and_then(zfs_used_bytes)
        .map(|(used, logicalused)| (Some(used), Some(logicalused)))
        .unwrap_or((None, None));
    let hostfs_used_after_prime = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));
    let backstore_bytes_after_prime = backstore_path.as_ref().and_then(|path| du_bytes(path));

    let mut cleanup_errors: Vec<String> = Vec::new();
    let mut instance_results: Vec<InstanceResult> = Vec::new();
    let mut cleanup_plan: CleanupPlan = CleanupPlan::None;

    if !args.prime_only {
        match args.strategy {
            Strategy::Ah => {
                if args.fs_snapshots == FsSnapshotsType::Disable {
                    // In-place mode is only supported with a single instance (validated earlier).
                    instance_results.push(
                        run_instance_in_place(0, repo, out_dir, &command, args.no_du, ctx.clone())
                            .await,
                    );
                } else {
                    let provider = provider
                        .as_ref()
                        .ok_or_else(|| anyhow!("Missing provider for --strategy ah"))?
                        .clone();
                    #[cfg(all(feature = "agentfs", target_os = "macos"))]
                    let agentfs_seed_snapshot = agentfs_seed_snapshot.clone();

                    let tasks = (0..instances)
                        .map(|index| {
                            let paths = InstancePaths {
                                repo: repo.to_path_buf(),
                                out_dir: out_dir.to_path_buf(),
                            };
                            let command = command.clone();
                            let provider = provider.clone();
                            let working_copy = args.working_copy;
                            let no_du = args.no_du;
                            let ctx = ctx.clone();
                            #[cfg(all(feature = "agentfs", target_os = "macos"))]
                            let seed_snapshot = agentfs_seed_snapshot.clone();
                            async move {
                                run_instance_ah(
                                    index,
                                    &paths,
                                    RunInstanceAhArgs {
                                        command: &command,
                                        provider,
                                        working_copy,
                                        seed_snapshot: {
                                            #[cfg(all(feature = "agentfs", target_os = "macos"))]
                                            {
                                                seed_snapshot
                                            }
                                            #[cfg(not(all(
                                                feature = "agentfs",
                                                target_os = "macos"
                                            )))]
                                            {
                                                None
                                            }
                                        },
                                        no_du,
                                        ctx,
                                    },
                                )
                                .await
                            }
                        })
                        .collect::<Vec<_>>();

                    let results = futures_util::future::join_all(tasks).await;
                    for r in results {
                        instance_results.push(r);
                    }

                    let mut tokens: Vec<String> =
                        instance_results.iter().filter_map(|r| r.cleanup_token.clone()).collect();
                    #[cfg(all(feature = "agentfs", target_os = "macos"))]
                    if let Some(token) = agentfs_seed_cleanup_token.as_ref() {
                        tokens.push(token.clone());
                    }

                    cleanup_plan = CleanupPlan::Ah { provider, tokens };
                }
            }
            Strategy::GitWorktree => {
                let worktrees_dir = git_worktrees_path.as_ref().ok_or_else(|| {
                    anyhow!("Missing worktrees dir path for --strategy git-worktree")
                })?;
                tokio::fs::create_dir_all(worktrees_dir).await.with_context(|| {
                    format!("Failed to create worktrees dir under {}", out_dir.display())
                })?;
                git_worktrees_bytes_after_prime = du_bytes(worktrees_dir);

                let tasks = (0..instances)
                    .map(|index| {
                        let repo = repo.to_path_buf();
                        let out_dir = out_dir.to_path_buf();
                        let command = command.clone();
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
    let (zfs_used_before_cleanup, zfs_logicalused_before_cleanup) = zfs_dataset
        .as_deref()
        .and_then(zfs_used_bytes)
        .map(|(used, logicalused)| (Some(used), Some(logicalused)))
        .unwrap_or((None, None));
    let hostfs_used_before_cleanup = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));
    let backstore_bytes_before_cleanup = backstore_path.as_ref().and_then(|path| du_bytes(path));
    let git_worktrees_bytes_before_cleanup =
        git_worktrees_path.as_ref().and_then(|path| du_bytes(path));

    if !args.keep_workspaces {
        cleanup_errors.extend(execute_cleanup_plan(&cleanup_plan)?);
    }

    let fs_used_after_cleanup = statvfs_used_bytes(repo);
    let (zfs_used_after_cleanup, zfs_logicalused_after_cleanup) = zfs_dataset
        .as_deref()
        .and_then(zfs_used_bytes)
        .map(|(used, logicalused)| (Some(used), Some(logicalused)))
        .unwrap_or((None, None));
    let hostfs_used_after_cleanup = hostfs_root.as_ref().and_then(|path| du_disk_used_bytes(path));
    let backstore_bytes_after_cleanup = backstore_path.as_ref().and_then(|path| du_bytes(path));
    let git_worktrees_bytes_after_cleanup =
        git_worktrees_path.as_ref().and_then(|path| du_bytes(path));

    let fs_used_delta_before_cleanup = match (fs_used_before, fs_used_before_cleanup) {
        (Some(before), Some(before_cleanup)) => Some(before_cleanup as i64 - before as i64),
        _ => None,
    };

    let fs_used_delta_after_cleanup = match (fs_used_before, fs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let fs_used_delta_before_cleanup_since_prime =
        match (fs_used_after_prime, fs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some(before_cleanup as i64 - after_prime as i64)
            }
            _ => None,
        };

    let fs_used_delta_after_cleanup_since_prime = match (fs_used_after_prime, fs_used_after_cleanup)
    {
        (Some(after_prime), Some(after_cleanup)) => Some(after_cleanup as i64 - after_prime as i64),
        _ => None,
    };

    let zfs_used_delta_before_cleanup = match (zfs_used_before, zfs_used_before_cleanup) {
        (Some(before), Some(before_cleanup)) => Some(before_cleanup as i64 - before as i64),
        _ => None,
    };

    let zfs_used_delta_after_cleanup = match (zfs_used_before, zfs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let zfs_used_delta_before_cleanup_since_prime =
        match (zfs_used_after_prime, zfs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some(before_cleanup as i64 - after_prime as i64)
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
        (Some(before), Some(before_cleanup)) => Some(before_cleanup as i64 - before as i64),
        _ => None,
    };

    let hostfs_used_delta_after_cleanup = match (hostfs_used_before, hostfs_used_after_cleanup) {
        (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
        _ => None,
    };

    let hostfs_used_delta_before_cleanup_since_prime =
        match (hostfs_used_after_prime, hostfs_used_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some(before_cleanup as i64 - after_prime as i64)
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

    let backstore_bytes_delta_before_cleanup =
        match (backstore_bytes_before, backstore_bytes_before_cleanup) {
            (Some(before), Some(before_cleanup)) => Some(before_cleanup as i64 - before as i64),
            _ => None,
        };

    let backstore_bytes_delta_after_cleanup =
        match (backstore_bytes_before, backstore_bytes_after_cleanup) {
            (Some(before), Some(after_cleanup)) => Some(after_cleanup as i64 - before as i64),
            _ => None,
        };

    let backstore_bytes_delta_before_cleanup_since_prime =
        match (backstore_bytes_after_prime, backstore_bytes_before_cleanup) {
            (Some(after_prime), Some(before_cleanup)) => {
                Some(before_cleanup as i64 - after_prime as i64)
            }
            _ => None,
        };

    let backstore_bytes_delta_after_cleanup_since_prime =
        match (backstore_bytes_after_prime, backstore_bytes_after_cleanup) {
            (Some(after_prime), Some(after_cleanup)) => {
                Some(after_cleanup as i64 - after_prime as i64)
            }
            _ => None,
        };

    let git_worktrees_bytes_delta_before_cleanup_since_prime = match (
        git_worktrees_bytes_after_prime,
        git_worktrees_bytes_before_cleanup,
    ) {
        (Some(after_prime), Some(before_cleanup)) => {
            Some(before_cleanup as i64 - after_prime as i64)
        }
        _ => None,
    };

    let git_worktrees_bytes_delta_after_cleanup_since_prime = match (
        git_worktrees_bytes_after_prime,
        git_worktrees_bytes_after_cleanup,
    ) {
        (Some(after_prime), Some(after_cleanup)) => Some(after_cleanup as i64 - after_prime as i64),
        _ => None,
    };

    let run = RunResult {
        started_at_rfc3339: started_at.to_rfc3339(),
        repo: repo.to_path_buf(),
        git_head,
        strategy: args.strategy,
        fs_snapshots: match args.strategy {
            Strategy::Ah => Some(args.fs_snapshots.clone()),
            Strategy::GitWorktree => None,
        },
        working_copy: match args.strategy {
            Strategy::Ah => Some(working_copy_config_str(args.working_copy).to_string()),
            Strategy::GitWorktree => None,
        },
        instances,
        prime,
        prime_only: args.prime_only,
        command,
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
        backstore_path,
        backstore_apparent_bytes_before: backstore_bytes_before,
        backstore_apparent_bytes_after_prime: backstore_bytes_after_prime,
        backstore_apparent_bytes_before_cleanup: backstore_bytes_before_cleanup,
        backstore_apparent_bytes_after_cleanup: backstore_bytes_after_cleanup,
        backstore_apparent_bytes_delta_before_cleanup: backstore_bytes_delta_before_cleanup,
        backstore_apparent_bytes_delta_after_cleanup: backstore_bytes_delta_after_cleanup,
        backstore_apparent_bytes_delta_before_cleanup_since_prime:
            backstore_bytes_delta_before_cleanup_since_prime,
        backstore_apparent_bytes_delta_after_cleanup_since_prime:
            backstore_bytes_delta_after_cleanup_since_prime,
        git_worktrees_path,
        git_worktrees_apparent_bytes_after_prime: git_worktrees_bytes_after_prime,
        git_worktrees_apparent_bytes_before_cleanup: git_worktrees_bytes_before_cleanup,
        git_worktrees_apparent_bytes_after_cleanup: git_worktrees_bytes_after_cleanup,
        git_worktrees_apparent_bytes_delta_before_cleanup_since_prime:
            git_worktrees_bytes_delta_before_cleanup_since_prime,
        git_worktrees_apparent_bytes_delta_after_cleanup_since_prime:
            git_worktrees_bytes_delta_after_cleanup_since_prime,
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

struct PrimeBaseOnceArgs<'a> {
    fraction: f64,
    include_packages: &'a [String],
    prime_args: &'a [String],
    extra_commands: &'a [Vec<String>],
    temp_dir: &'a Path,
}

async fn prime_base_once(
    repo: &Path,
    out_dir: &Path,
    prime: PrimeBaseOnceArgs<'_>,
    ctx: &RunnerCtx,
) -> Result<PrimeResult> {
    let PrimeBaseOnceArgs {
        fraction,
        include_packages,
        prime_args,
        extra_commands,
        temp_dir,
    } = prime;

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
        CommandRunArgs {
            command: &cmd,
            cwd: repo,
            log_path: &log_path,
            instance_start: Instant::now(),
            temp_dir: Some(temp_dir),
            extra_env: &[],
            instance_index: None,
        },
        ctx,
    )
    .await;

    let (mut exit_code, mut success, mut error) = match run {
        Ok(r) => (r.exit_code, r.success, None),
        Err(e) => (None, false, Some(e.to_string())),
    };

    if success && !extra_packages.is_empty() {
        let extra_cmd = build_prime_command(&extra_packages, prime_args);
        let extra_run = run_command_in_workspace(
            CommandRunArgs {
                command: &extra_cmd,
                cwd: repo,
                log_path: &extra_log_path,
                instance_start: Instant::now(),
                temp_dir: Some(temp_dir),
                extra_env: &[],
                instance_index: None,
            },
            ctx,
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

    if success && !extra_commands.is_empty() {
        for (idx, extra_cmd) in extra_commands.iter().enumerate() {
            let extra_cmd_log_path = out_dir.join(format!("prime-extra-cmd-{}.log", idx));
            let extra_run = run_command_in_workspace(
                CommandRunArgs {
                    command: extra_cmd,
                    cwd: repo,
                    log_path: &extra_cmd_log_path,
                    instance_start: Instant::now(),
                    temp_dir: Some(temp_dir),
                    extra_env: &[],
                    instance_index: None,
                },
                ctx,
            )
            .await;

            match extra_run {
                Ok(r) => {
                    if !r.success {
                        exit_code = r.exit_code;
                        success = false;
                        error = Some(format!(
                            "Prime step failed while running --prime-extra-cmd (see {} for details)",
                            extra_cmd_log_path.display()
                        ));
                        break;
                    }
                }
                Err(e) => {
                    exit_code = None;
                    success = false;
                    error = Some(format!(
                        "Prime step failed while running --prime-extra-cmd: {}",
                        e
                    ));
                    break;
                }
            }

            if let Err(err) = append_prime_log(&log_path, &extra_cmd_log_path, extra_cmd).await {
                tracing::warn!(
                    extra_log = %extra_cmd_log_path.display(),
                    ?err,
                    "Failed to append extra prime log"
                );
            }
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

#[cfg(all(feature = "agentfs", target_os = "macos"))]
struct PrimeAgentFsBaseSnapshotArgs<'a> {
    repo: &'a Path,
    out_dir: &'a Path,
    working_copy: WorkingCopyMode,
    fraction: f64,
    include_packages: &'a [String],
    prime_args: &'a [String],
    extra_commands: &'a [Vec<String>],
    command: &'a [String],
    temp_dir: &'a Path,
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
struct PrimeAgentFsBaseSnapshotInnerArgs<'a> {
    repo: &'a Path,
    out_dir: &'a Path,
    workspace: ah_fs_snapshots_traits::PreparedWorkspace,
    fraction: f64,
    include_packages: &'a [String],
    prime_args: &'a [String],
    extra_commands: &'a [Vec<String>],
    command: &'a [String],
    temp_dir: &'a Path,
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
async fn prime_agentfs_base_snapshot_once(
    provider: Arc<dyn FsSnapshotProvider>,
    ctx: &RunnerCtx,
    args: PrimeAgentFsBaseSnapshotArgs<'_>,
) -> Result<(PrimeResult, SnapshotRef, String)> {
    let PrimeAgentFsBaseSnapshotArgs {
        repo,
        out_dir,
        working_copy,
        fraction,
        include_packages,
        prime_args,
        extra_commands,
        command,
        temp_dir,
    } = args;

    let workspace = tokio::task::spawn_blocking({
        let repo = repo.to_path_buf();
        let provider = provider.clone();
        move || provider.prepare_writable_workspace(&repo, working_copy)
    })
    .await
    .map_err(|e| anyhow!("prime workspace provision task panicked: {}", e))
    .and_then(|r| r.map_err(|e| anyhow!("prime workspace provision failed: {}", e)))?;

    if workspace.provider != SnapshotProviderKind::AgentFs {
        return Err(anyhow!(
            "prime_agentfs_base_snapshot_once expected AgentFS provider, got {:?}",
            workspace.provider
        ));
    }

    let cleanup_token = workspace.cleanup_token.clone();

    let result = prime_agentfs_base_snapshot_inner(
        provider.clone(),
        ctx,
        PrimeAgentFsBaseSnapshotInnerArgs {
            repo,
            out_dir,
            workspace,
            fraction,
            include_packages,
            prime_args,
            extra_commands,
            command,
            temp_dir,
        },
    )
    .await;

    if result.is_err() {
        let provider = provider.clone();
        let token = cleanup_token.clone();
        let _ = tokio::task::spawn_blocking(move || provider.cleanup(&token)).await;
    }

    result.map(|(prime, snapshot)| (prime, snapshot, cleanup_token))
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
async fn prime_agentfs_base_snapshot_inner(
    provider: Arc<dyn FsSnapshotProvider>,
    ctx: &RunnerCtx,
    args: PrimeAgentFsBaseSnapshotInnerArgs<'_>,
) -> Result<(PrimeResult, SnapshotRef)> {
    let PrimeAgentFsBaseSnapshotInnerArgs {
        repo,
        out_dir,
        workspace,
        fraction,
        include_packages,
        prime_args,
        extra_commands,
        command,
        temp_dir,
    } = args;

    let started = Instant::now();
    // Keep AgentFS snapshot priming logs separate from hostfs priming logs. If snapshot priming
    // fails, we fall back to hostfs priming and would otherwise overwrite the logs needed to
    // diagnose the failure.
    let log_path = out_dir.join("prime-agentfs.log");
    let extra_log_path = out_dir.join("prime-agentfs-extra.log");

    tokio::fs::create_dir_all(temp_dir)
        .await
        .with_context(|| format!("Failed to create prime tmp dir {}", temp_dir.display()))?;

    let branch_id =
        agentfs_branch_id_from_cleanup_token(&workspace.cleanup_token).ok_or_else(|| {
            anyhow!(
                "AgentFS cleanup token missing branch id (expected agentfs:<branch_id>:...): {}",
                workspace.cleanup_token
            )
        })?;

    let per_instance_target_dir = std::env::var_os("AH_WS_BENCH_TARGET_DIR_PER_INSTANCE")
        .filter(|val| !val.is_empty())
        .map(|_| temp_dir.join("target"));

    let in_workspace_target = std::env::var_os("AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE")
        .filter(|val| !val.is_empty())
        .is_some();

    let cargo_target_dir = if per_instance_target_dir.is_some() {
        per_instance_target_dir
    } else if in_workspace_target {
        Some(workspace.exec_path.join("target"))
    } else {
        std::env::var_os("AGENTFS_BACKSTORE_ROOT").filter(|val| !val.is_empty()).map(
            |backstore_root| PathBuf::from(backstore_root).join("wsbench-target").join(branch_id),
        )
    };

    let mut extra_env: Vec<(OsString, OsString)> = Vec::new();

    extra_env.push((
        OsString::from("AGENTFS_BRANCH_ID"),
        OsString::from(branch_id),
    ));
    extra_env.push((
        OsString::from("AGENTFS_REPO_ROOT"),
        OsString::from(repo.as_os_str()),
    ));
    extra_env.push((
        OsString::from("AGENTFS_INTERPOSE_SPAWN_BIND"),
        OsString::from("1"),
    ));

    if let Some(cargo_target_dir) = cargo_target_dir.as_ref() {
        extra_env.push((
            OsString::from("CARGO_TARGET_DIR"),
            OsString::from(cargo_target_dir.as_os_str()),
        ));
        extra_env.push((
            OsString::from("AGENTFS_CARGO_TARGET_DIR"),
            OsString::from(cargo_target_dir.as_os_str()),
        ));
    }

    if let Some(shim) = ctx.agentfs_interpose_shim.as_ref() {
        let shim_str = shim.to_string_lossy();
        let mut value = OsString::from(shim.as_os_str());
        if let Some(existing) = std::env::var_os("DYLD_INSERT_LIBRARIES") {
            let existing_str = existing.to_string_lossy();
            if !existing_str.split(':').any(|entry| entry == shim_str) {
                value.push(":");
                value.push(existing);
            } else {
                value = existing;
            }
        }
        extra_env.push((OsString::from("DYLD_INSERT_LIBRARIES"), value));
    }

    extra_env.push((
        OsString::from("AH_AGENTFS_LOCK_DIR"),
        OsString::from(ctx.tmp_root.as_os_str()),
    ));
    extra_env.push((
        OsString::from("AH_AGENTFS_DISABLE_GLOBAL_LOCK"),
        OsString::from("0"),
    ));

    if let Some(backstore_root) = std::env::var_os("AGENTFS_BACKSTORE_ROOT") {
        extra_env.push((OsString::from("AGENTFS_BACKSTORE_ROOT"), backstore_root));
    }
    if let Some(backstore_mode) = std::env::var_os("AGENTFS_BACKSTORE_MODE") {
        extra_env.push((OsString::from("AGENTFS_BACKSTORE_MODE"), backstore_mode));
    }
    if let Some(prefer_native) = std::env::var_os("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS") {
        extra_env.push((
            OsString::from("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS"),
            prefer_native,
        ));
    }

    let (candidates, selected_packages) =
        select_prime_packages(&workspace.exec_path, fraction, include_packages)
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

    let cmd = build_prime_command(&main_packages, prime_args);
    let run = run_command_in_agentfs_interpose_workspace(
        AgentfsInterposeRunArgs {
            cleanup_token: &workspace.cleanup_token,
            run: CommandRunArgs {
                command: &cmd,
                cwd: &workspace.exec_path,
                log_path: &log_path,
                instance_start: Instant::now(),
                temp_dir: Some(temp_dir),
                extra_env: &extra_env,
                instance_index: None,
            },
        },
        ctx,
    )
    .await;

    let (mut exit_code, mut success, mut error) = match run {
        Ok(r) => (r.exit_code, r.success, None),
        Err(e) => (None, false, Some(e.to_string())),
    };

    if success && !extra_packages.is_empty() {
        let extra_cmd = build_prime_command(&extra_packages, prime_args);
        let extra_run = run_command_in_agentfs_interpose_workspace(
            AgentfsInterposeRunArgs {
                cleanup_token: &workspace.cleanup_token,
                run: CommandRunArgs {
                    command: &extra_cmd,
                    cwd: &workspace.exec_path,
                    log_path: &extra_log_path,
                    instance_start: Instant::now(),
                    temp_dir: Some(temp_dir),
                    extra_env: &extra_env,
                    instance_index: None,
                },
            },
            ctx,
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

    if success && !extra_commands.is_empty() {
        for (idx, extra_cmd) in extra_commands.iter().enumerate() {
            let extra_cmd_log_path = out_dir.join(format!("prime-agentfs-extra-cmd-{}.log", idx));
            let extra_run = run_command_in_agentfs_interpose_workspace(
                AgentfsInterposeRunArgs {
                    cleanup_token: &workspace.cleanup_token,
                    run: CommandRunArgs {
                        command: extra_cmd,
                        cwd: &workspace.exec_path,
                        log_path: &extra_cmd_log_path,
                        instance_start: Instant::now(),
                        temp_dir: Some(temp_dir),
                        extra_env: &extra_env,
                        instance_index: None,
                    },
                },
                ctx,
            )
            .await;

            match extra_run {
                Ok(r) => {
                    if !r.success {
                        exit_code = r.exit_code;
                        success = false;
                        error = Some(format!(
                            "Prime step failed while running --prime-extra-cmd (see {} for details)",
                            extra_cmd_log_path.display()
                        ));
                        break;
                    }
                }
                Err(e) => {
                    exit_code = None;
                    success = false;
                    error = Some(format!(
                        "Prime step failed while running --prime-extra-cmd: {}",
                        e
                    ));
                    break;
                }
            }

            if let Err(err) = append_prime_log(&log_path, &extra_cmd_log_path, extra_cmd).await {
                tracing::warn!(
                    extra_log = %extra_cmd_log_path.display(),
                    ?err,
                    "Failed to append extra prime log"
                );
            }
        }
    }

    if command_runs_rust_tests(command) {
        let (profile, profile_args) = cargo_build_profile_from_command(command);
        let mut build_cmd: Vec<String> = vec![
            "cargo".to_string(),
            "build".to_string(),
            "-j".to_string(),
            "1".to_string(),
        ];
        build_cmd.extend(profile_args.iter().cloned());
        build_cmd.extend([
            "-p".to_string(),
            "ah-cli".to_string(),
            "--bin".to_string(),
            "ah".to_string(),
            "--features".to_string(),
            "agentfs".to_string(),
        ]);

        let ah_build_log = out_dir.join(format!("ah-cli-prime-build-{profile}.log"));
        if let Err(err) = run_command_in_agentfs_interpose_workspace(
            AgentfsInterposeRunArgs {
                cleanup_token: &workspace.cleanup_token,
                run: CommandRunArgs {
                    command: &build_cmd,
                    cwd: &workspace.exec_path,
                    log_path: &ah_build_log,
                    instance_start: Instant::now(),
                    temp_dir: Some(temp_dir),
                    extra_env: &extra_env,
                    instance_index: None,
                },
            },
            ctx,
        )
        .await
        {
            tracing::warn!(
                error = %err,
                log_path = %ah_build_log.display(),
                "Failed to build ah-cli binary during AgentFS prime"
            );
        }
    }

    let prime_result = PrimeResult {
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
    };

    let snapshot = tokio::task::spawn_blocking({
        let provider = provider.clone();
        let workspace = workspace.clone();
        move || provider.snapshot_now(&workspace, Some("wsbench-prime"))
    })
    .await
    .map_err(|e| anyhow!("AgentFS snapshot task panicked: {}", e))
    .and_then(|r| r.map_err(|e| anyhow!("AgentFS snapshot failed: {}", e)))?;

    Ok((prime_result, snapshot))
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
    let jobs_explicit = extra_args.iter().any(|arg| {
        arg == "-j"
            || arg == "--jobs"
            || arg.starts_with("--jobs=")
            || (arg.starts_with("-j") && arg.len() > 2)
    });

    let mut cmd: Vec<String> = vec![
        "cargo".to_string(),
        "test".to_string(),
        "--no-run".to_string(),
    ];
    if !jobs_explicit {
        cmd.push("-j".to_string());
        cmd.push("1".to_string());
    }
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
        CommandRunArgs {
            command,
            cwd: repo,
            log_path: &log_path,
            instance_start,
            temp_dir: Some(&temp_dir),
            extra_env: &[],
            instance_index: Some(index),
        },
        &ctx,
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

struct RunInstanceAhArgs<'a> {
    command: &'a [String],
    provider: Arc<dyn FsSnapshotProvider>,
    working_copy: WorkingCopyMode,
    seed_snapshot: Option<SnapshotRef>,
    no_du: bool,
    ctx: RunnerCtx,
}

async fn run_instance_ah(
    index: usize,
    paths: &InstancePaths,
    args: RunInstanceAhArgs<'_>,
) -> InstanceResult {
    let RunInstanceAhArgs {
        command,
        provider,
        working_copy,
        seed_snapshot,
        no_du,
        ctx,
    } = args;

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

    let workspace = tokio::task::spawn_blocking({
        let repo = paths.repo.clone();
        let provider = provider.clone();
        let seed_snapshot = seed_snapshot.clone();
        move || {
            if let Some(seed_snapshot) = seed_snapshot.as_ref() {
                provider.branch_from_snapshot(seed_snapshot, working_copy)
            } else {
                provider.prepare_writable_workspace(&repo, working_copy)
            }
        }
    })
    .await
    .map_err(|e| anyhow!("workspace provision task panicked: {}", e))
    .and_then(|r| r.map_err(|e| anyhow!("workspace provision failed: {}", e)));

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
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    if let Some(ws) = &workspace {
        if ws.provider == SnapshotProviderKind::AgentFs {
            if let Some(branch_id) = agentfs_branch_id_from_cleanup_token(&ws.cleanup_token) {
                let mut ids = ctx.agentfs_branch_ids.lock().await;
                if let Some(slot) = ids.get_mut(index) {
                    *slot = Some(branch_id.to_string());
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    let per_instance_target_dir = std::env::var_os("AH_WS_BENCH_TARGET_DIR_PER_INSTANCE")
        .filter(|val| !val.is_empty())
        .map(|_| temp_dir.join("target"));

    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    let agentfs_cargo_target_dir = if per_instance_target_dir.is_none() {
        let in_workspace_target = std::env::var_os("AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE")
            .filter(|val| !val.is_empty())
            .is_some();

        let ws = workspace.as_ref().filter(|ws| ws.provider == SnapshotProviderKind::AgentFs);
        if in_workspace_target {
            ws.map(|ws| ws.exec_path.join("target"))
        } else {
            let backstore_root =
                std::env::var_os("AGENTFS_BACKSTORE_ROOT").filter(|val| !val.is_empty());
            let branch_id = {
                let ids = ctx.agentfs_branch_ids.lock().await;
                ids.get(index).and_then(|id| id.clone())
            };
            backstore_root.zip(ws).map(|(backstore_root, _ws)| {
                let branch_id = branch_id.unwrap_or_else(|| "unknown-branch".to_string());
                PathBuf::from(backstore_root).join("wsbench-target").join(branch_id)
            })
        }
    } else {
        None
    };
    #[cfg(not(all(feature = "agentfs", target_os = "macos")))]
    let agentfs_cargo_target_dir: Option<PathBuf> = None;

    #[cfg(target_os = "macos")]
    let cargo_target_dir =
        per_instance_target_dir.clone().or_else(|| agentfs_cargo_target_dir.clone());

    #[cfg(target_os = "macos")]
    if let Some(ws) = &workspace {
        let repo = paths.repo.clone();
        let exec_path = ws.exec_path.clone();
        let cargo_target_dir = cargo_target_dir.clone();
        match tokio::task::spawn_blocking(move || {
            ensure_interpose_test_helper(&repo, &exec_path, cargo_target_dir.as_deref())?;
            ensure_agentfs_interpose_shim_dylib(&repo, &exec_path, cargo_target_dir.as_deref())?;
            Ok::<(), String>(())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to ensure agentfs interpose test helper in workspace"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to run interpose test helper copy task"
                );
            }
        }
    }

    if let Some(ws) = &workspace {
        let repo = paths.repo.clone();
        let exec_path = ws.exec_path.clone();
        match tokio::task::spawn_blocking(move || ensure_nix_env_script(&repo, &exec_path)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to ensure nix-env.sh override in workspace"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to run nix-env.sh copy task for workspace"
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    if command_runs_rust_tests(command) {
        if let Some(ws) = &workspace {
            let repo = paths.repo.clone();
            let exec_path = ws.exec_path.clone();
            let cargo_target_dir = cargo_target_dir.clone();
            let (profile, profile_args) = cargo_build_profile_from_command(command);
            match tokio::task::spawn_blocking(move || {
                ensure_stackable_hooks_test_artifacts(
                    &repo,
                    &exec_path,
                    &profile,
                    cargo_target_dir.as_deref(),
                )?;
                ensure_command_trace_shim_dylib(
                    &exec_path,
                    &profile,
                    &profile_args,
                    cargo_target_dir.as_deref(),
                )?;
                ensure_agentfs_daemon_binary(
                    &repo,
                    &exec_path,
                    &profile,
                    cargo_target_dir.as_deref(),
                )?;
                ensure_ah_cli_binary(&repo, &exec_path, &profile, cargo_target_dir.as_deref())?;
                Ok::<(), String>(())
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        "Failed to ensure stackable-hooks test artifacts in workspace"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Failed to run stackable-hooks artifact copy task"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    if command_runs_rust_tests(command) {
        if let Some(ws) = &workspace {
            let exec_path = ws.exec_path.clone();
            let temp_dir = temp_dir.clone();
            let (profile, profile_args) = cargo_build_profile_from_command(command);
            let cargo_target_dir = cargo_target_dir.clone();
            match tokio::task::spawn_blocking(move || {
                prewarm_passthrough_controlled(
                    &exec_path,
                    &temp_dir,
                    &profile,
                    &profile_args,
                    cargo_target_dir.as_deref(),
                )
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        "Failed to prewarm passthrough_controlled helper binary"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Failed to run passthrough_controlled prewarm task"
                    );
                }
            }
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
        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        let run = if ws.provider == SnapshotProviderKind::AgentFs {
            run_command_in_agentfs_workspace(
                command,
                &ws.exec_path,
                &ws.cleanup_token,
                CommandRunParams {
                    log_path: &log_path,
                    instance_start,
                    temp_dir: Some(&temp_dir),
                    ctx: &ctx,
                    instance_index: Some(index),
                },
            )
            .await
        } else {
            run_command_in_workspace(
                CommandRunArgs {
                    command,
                    cwd: &ws.exec_path,
                    log_path: &log_path,
                    instance_start,
                    temp_dir: Some(&temp_dir),
                    extra_env: &[],
                    instance_index: Some(index),
                },
                &ctx,
            )
            .await
        };

        #[cfg(not(all(feature = "agentfs", target_os = "linux")))]
        let run = {
            let extra_env: Vec<(OsString, OsString)> = {
                #[cfg(all(feature = "agentfs", target_os = "macos"))]
                {
                    let mut extra_env: Vec<(OsString, OsString)> = Vec::new();
                    if let Some(cargo_target_dir) = cargo_target_dir.as_ref() {
                        extra_env.push((
                            OsString::from("CARGO_TARGET_DIR"),
                            OsString::from(cargo_target_dir.as_os_str()),
                        ));
                    }
                    if ws.provider == SnapshotProviderKind::AgentFs {
                        let branch_id = {
                            let ids = ctx.agentfs_branch_ids.lock().await;
                            ids.get(index).and_then(|id| id.clone())
                        };
                        if let Some(branch_id) = branch_id.as_ref() {
                            extra_env.push((
                                OsString::from("AGENTFS_BRANCH_ID"),
                                OsString::from(branch_id),
                            ));
                        }
                        extra_env.push((
                            OsString::from("AGENTFS_INTERPOSE_SPAWN_BIND"),
                            OsString::from("1"),
                        ));
                        if let Some(shim) = ctx.agentfs_interpose_shim.as_ref() {
                            let shim_str = shim.to_string_lossy();
                            let mut value = OsString::from(shim.as_os_str());
                            if let Some(existing) = std::env::var_os("DYLD_INSERT_LIBRARIES") {
                                let existing_str = existing.to_string_lossy();
                                if !existing_str.split(':').any(|entry| entry == shim_str) {
                                    value.push(":");
                                    value.push(existing);
                                } else {
                                    value = existing;
                                }
                            }
                            extra_env.push((OsString::from("DYLD_INSERT_LIBRARIES"), value));
                        }
                        if std::env::var_os("AH_WS_BENCH_TMPDIR_IN_TARGET").is_some() {
                            let tmp_override = ws.exec_path.join("target");
                            if tmp_override.exists() {
                                let tmp_os = OsString::from(tmp_override.as_os_str());
                                extra_env.push((OsString::from("TMPDIR"), tmp_os.clone()));
                                extra_env.push((OsString::from("TMP"), tmp_os.clone()));
                                extra_env.push((OsString::from("TEMP"), tmp_os));
                            }
                        }
                        extra_env.push((
                            OsString::from("AGENTFS_REPO_ROOT"),
                            OsString::from(paths.repo.as_os_str()),
                        ));
                        if let Some(cargo_target_dir) = cargo_target_dir.as_ref() {
                            extra_env.push((
                                OsString::from("AGENTFS_CARGO_TARGET_DIR"),
                                OsString::from(cargo_target_dir.as_os_str()),
                            ));
                        }
                        // Keep AgentFS harness startup serialized within this workspacebench
                        // instance (prevents interpose socket clobbering across test binaries),
                        // but avoid deadlocking with the workspacebench parent harness lock by
                        // using a run-scoped lock directory shared by all instances.
                        extra_env.push((
                            OsString::from("AH_AGENTFS_LOCK_DIR"),
                            OsString::from(ctx.tmp_root.as_os_str()),
                        ));
                        extra_env.push((
                            OsString::from("AH_AGENTFS_DISABLE_GLOBAL_LOCK"),
                            OsString::from("0"),
                        ));
                        if let Some(backstore_root) = std::env::var_os("AGENTFS_BACKSTORE_ROOT") {
                            extra_env
                                .push((OsString::from("AGENTFS_BACKSTORE_ROOT"), backstore_root));
                        }
                        if let Some(backstore_mode) = std::env::var_os("AGENTFS_BACKSTORE_MODE") {
                            extra_env
                                .push((OsString::from("AGENTFS_BACKSTORE_MODE"), backstore_mode));
                        }
                        if let Some(prefer_native) =
                            std::env::var_os("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS")
                        {
                            extra_env.push((
                                OsString::from("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS"),
                                prefer_native,
                            ));
                        }
                    }

                    extra_env
                }
                #[cfg(not(all(feature = "agentfs", target_os = "macos")))]
                {
                    Vec::new()
                }
            };

            #[cfg(all(feature = "agentfs", target_os = "macos"))]
            {
                if ws.provider == SnapshotProviderKind::AgentFs {
                    run_command_in_agentfs_interpose_workspace(
                        AgentfsInterposeRunArgs {
                            cleanup_token: &ws.cleanup_token,
                            run: CommandRunArgs {
                                command,
                                cwd: &ws.exec_path,
                                log_path: &log_path,
                                instance_start,
                                temp_dir: Some(&temp_dir),
                                extra_env: &extra_env,
                                instance_index: Some(index),
                            },
                        },
                        &ctx,
                    )
                    .await
                } else {
                    run_command_in_workspace(
                        CommandRunArgs {
                            command,
                            cwd: &ws.exec_path,
                            log_path: &log_path,
                            instance_start,
                            temp_dir: Some(&temp_dir),
                            extra_env: &extra_env,
                            instance_index: Some(index),
                        },
                        &ctx,
                    )
                    .await
                }
            }
            #[cfg(not(all(feature = "agentfs", target_os = "macos")))]
            {
                run_command_in_workspace(
                    CommandRunArgs {
                        command,
                        cwd: &ws.exec_path,
                        log_path: &log_path,
                        instance_start,
                        temp_dir: Some(&temp_dir),
                        extra_env: &extra_env,
                        instance_index: Some(index),
                    },
                    &ctx,
                )
                .await
            }
        };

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

    #[cfg(target_os = "macos")]
    if !setup_failed {
        let repo = repo.to_path_buf();
        let exec_path = workspace_exec_path.clone();
        match tokio::task::spawn_blocking(move || {
            ensure_interpose_test_helper(&repo, &exec_path, None)?;
            ensure_agentfs_interpose_shim_dylib(&repo, &exec_path, None)?;
            Ok::<(), String>(())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to ensure agentfs interpose test helper in git worktree"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to run interpose test helper copy task for git worktree"
                );
            }
        }
    }

    if !setup_failed {
        let repo = repo.to_path_buf();
        let exec_path = workspace_exec_path.clone();
        match tokio::task::spawn_blocking(move || ensure_nix_env_script(&repo, &exec_path)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to ensure nix-env.sh override in git worktree"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to run nix-env.sh copy task for git worktree"
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    if !setup_failed && command_runs_rust_tests(command) {
        let repo = repo.to_path_buf();
        let exec_path = workspace_exec_path.clone();
        let (profile, _profile_args) = cargo_build_profile_from_command(command);
        match tokio::task::spawn_blocking(move || {
            ensure_stackable_hooks_test_artifacts(&repo, &exec_path, &profile, None)?;
            ensure_agentfs_daemon_binary(&repo, &exec_path, &profile, None)?;
            Ok::<(), String>(())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to ensure stackable-hooks test artifacts in git worktree"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to run stackable-hooks artifact copy task for git worktree"
                );
            }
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
            CommandRunArgs {
                command,
                cwd: &workspace_exec_path,
                log_path: &log_path,
                instance_start,
                temp_dir: Some(&temp_dir),
                extra_env: &[],
                instance_index: Some(index),
            },
            &ctx,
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

struct CommandRunArgs<'a> {
    command: &'a [String],
    cwd: &'a Path,
    log_path: &'a Path,
    instance_start: Instant,
    temp_dir: Option<&'a Path>,
    extra_env: &'a [(OsString, OsString)],
    instance_index: Option<usize>,
}

async fn run_command_in_workspace(
    args: CommandRunArgs<'_>,
    ctx: &RunnerCtx,
) -> Result<CommandRunMetrics> {
    let CommandRunArgs {
        command,
        cwd,
        log_path,
        instance_start,
        temp_dir,
        extra_env,
        instance_index,
    } = args;

    if command.is_empty() {
        return Err(anyhow!("missing command"));
    }

    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(cwd)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if std::env::var_os("IN_NIX_SHELL").is_none() {
        cmd.env("AH_SKIP_NIX_DEV_SHELL", "1");
    }

    let in_workspace_target_dir = std::env::var_os("AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE")
        .filter(|val| !val.is_empty())
        .is_some();
    let per_instance_target_dir = std::env::var_os("AH_WS_BENCH_TARGET_DIR_PER_INSTANCE")
        .filter(|val| !val.is_empty())
        .is_some();
    let disable_clt_toolchain = std::env::var_os("AH_WS_BENCH_DISABLE_CLT_TOOLCHAIN")
        .filter(|val| !val.is_empty())
        .is_some();
    let should_prepend_clt_toolchain =
        in_workspace_target_dir && !per_instance_target_dir && !disable_clt_toolchain;

    let mut path_prefix = OsString::new();
    let mut has_prefix = false;
    if let Some(shim_dir) = ctx.python_shim_dir.as_ref() {
        path_prefix.push(shim_dir.as_os_str());
        has_prefix = true;
    }

    if should_prepend_clt_toolchain {
        let clt_bin = Path::new("/Library/Developer/CommandLineTools/usr/bin");
        if clt_bin.is_dir() {
            if has_prefix {
                path_prefix.push(":");
            }
            path_prefix.push(clt_bin.as_os_str());
            has_prefix = true;

            if std::env::var_os("SDKROOT").is_none() {
                let clt_sdk = Path::new("/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk");
                if clt_sdk.is_dir() {
                    cmd.env("SDKROOT", clt_sdk);
                } else {
                    tracing::warn!(
                        clt_sdk = %clt_sdk.display(),
                        "CommandLineTools toolchain found but SDKROOT missing; C builds may fail to find system headers"
                    );
                }
            }
        } else {
            tracing::warn!(
                clt_bin = %clt_bin.display(),
                "AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1 but CommandLineTools not found; builds may invoke SIP-protected /usr/bin wrappers and fail"
            );
        }
    }

    if has_prefix {
        let mut path = path_prefix.clone();
        if let Some(existing) = std::env::var_os("PATH") {
            path.push(":");
            path.push(existing);
        }
        cmd.env("PATH", path);

        // macOS login shells rewrite PATH via /usr/libexec/path_helper, which can move SIP-protected
        // /usr/bin tools back in front of CommandLineTools. When the workload is `bash -lc ...`,
        // use BASH_ENV to re-prepend our path prefix after the login scripts run.
        if command
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .and_then(|name| name.to_str())
            == Some("bash")
            && command.iter().any(|arg| arg == "-l" || arg == "-lc")
        {
            let bash_env_dir = temp_dir.unwrap_or(&ctx.tmp_root);
            let bash_env_path = bash_env_dir.join("wsbench-bash-env.sh");
            let bash_env_contents =
                format!("export PATH=\"{}:$PATH\"\n", path_prefix.to_string_lossy());
            tokio::fs::write(&bash_env_path, bash_env_contents)
                .await
                .with_context(|| format!("Failed to write {}", bash_env_path.display()))?;
            cmd.env("BASH_ENV", bash_env_path);
        }
    }

    if let Some(temp_dir) = temp_dir {
        cmd.env("TMPDIR", temp_dir).env("TMP", temp_dir).env("TEMP", temp_dir);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }

    // AH_ENABLE_AGENTFS_PROVIDER controls provider selection inside ah-fs-snapshots. We only need
    // it in the workspace_bench parent to provision AgentFS workspaces; keep the child test
    // environment deterministic so Git fallback selection tests behave consistently.
    let agentfs_branch_key = OsString::from("AGENTFS_BRANCH_ID");
    if extra_env.iter().any(|(key, _)| key == &agentfs_branch_key) {
        cmd.env_remove("AH_ENABLE_AGENTFS_PROVIDER");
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

#[cfg(all(feature = "agentfs", target_os = "macos"))]
struct AgentfsInterposeRunArgs<'a> {
    cleanup_token: &'a str,
    run: CommandRunArgs<'a>,
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
async fn run_command_in_agentfs_interpose_workspace(
    args: AgentfsInterposeRunArgs<'_>,
    ctx: &RunnerCtx,
) -> Result<CommandRunMetrics> {
    let AgentfsInterposeRunArgs { cleanup_token, run } = args;
    let CommandRunArgs {
        command,
        cwd,
        log_path,
        instance_start,
        temp_dir,
        extra_env,
        instance_index,
    } = run;

    use std::time::Duration;

    let branch_id = agentfs_branch_id_from_cleanup_token(cleanup_token).ok_or_else(|| {
        anyhow!(
            "AgentFS cleanup token missing branch id (expected agentfs:<branch_id>:...): {}",
            cleanup_token
        )
    })?;

    if command.is_empty() {
        return Err(anyhow!("missing command"));
    }

    let shim_path = wsbench_stop_exec_binary().context("locating wsbench_stop_exec shim")?;

    // Spawn a small shim binary that stops itself after exec. This avoids the
    // std::process::Command "exec error pipe" deadlock that happens if we SIGSTOP in pre_exec.
    // The parent binds this shim PID to the AgentFS branch, then SIGCONT's it; PID is preserved
    // across exec into the target command.
    let mut cmd = Command::new(&shim_path);
    cmd.arg(cwd)
        .args(command)
        .current_dir("/")
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if std::env::var_os("IN_NIX_SHELL").is_none() {
        cmd.env("AH_SKIP_NIX_DEV_SHELL", "1");
    }

    let in_workspace_target_dir = std::env::var_os("AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE")
        .filter(|val| !val.is_empty())
        .is_some();
    let per_instance_target_dir = std::env::var_os("AH_WS_BENCH_TARGET_DIR_PER_INSTANCE")
        .filter(|val| !val.is_empty())
        .is_some();
    let disable_clt_toolchain = std::env::var_os("AH_WS_BENCH_DISABLE_CLT_TOOLCHAIN")
        .filter(|val| !val.is_empty())
        .is_some();
    let should_prepend_clt_toolchain =
        in_workspace_target_dir && !per_instance_target_dir && !disable_clt_toolchain;

    let mut path_prefix = OsString::new();
    let mut has_prefix = false;
    if let Some(shim_dir) = ctx.python_shim_dir.as_ref() {
        path_prefix.push(shim_dir.as_os_str());
        has_prefix = true;
    }

    if should_prepend_clt_toolchain {
        let clt_bin = Path::new("/Library/Developer/CommandLineTools/usr/bin");
        if clt_bin.is_dir() {
            if has_prefix {
                path_prefix.push(":");
            }
            path_prefix.push(clt_bin.as_os_str());
            has_prefix = true;

            if std::env::var_os("SDKROOT").is_none() {
                let clt_sdk = Path::new("/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk");
                if clt_sdk.is_dir() {
                    cmd.env("SDKROOT", clt_sdk);
                } else {
                    tracing::warn!(
                        clt_sdk = %clt_sdk.display(),
                        "CommandLineTools toolchain found but SDKROOT missing; C builds may fail to find system headers"
                    );
                }
            }
        } else {
            tracing::warn!(
                clt_bin = %clt_bin.display(),
                "AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1 but CommandLineTools not found; builds may invoke SIP-protected /usr/bin wrappers and fail"
            );
        }
    }

    if has_prefix {
        let mut path = path_prefix.clone();
        if let Some(existing) = std::env::var_os("PATH") {
            path.push(":");
            path.push(existing);
        }
        cmd.env("PATH", path);

        // Same PATH behavior as run_command_in_workspace: ensure login shells don't reintroduce
        // SIP-protected /usr/bin tools ahead of our prefix.
        if command
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .and_then(|name| name.to_str())
            == Some("bash")
            && command.iter().any(|arg| arg == "-l" || arg == "-lc")
        {
            let bash_env_dir = temp_dir.unwrap_or(ctx.tmp_root.as_path());
            let bash_env_path = bash_env_dir.join("wsbench-bash-env.sh");
            let bash_env_contents =
                format!("export PATH=\"{}:$PATH\"\n", path_prefix.to_string_lossy());
            tokio::fs::write(&bash_env_path, bash_env_contents)
                .await
                .with_context(|| format!("Failed to write {}", bash_env_path.display()))?;
            cmd.env("BASH_ENV", bash_env_path);
        }
    }

    if let Some(temp_dir) = temp_dir {
        cmd.env("TMPDIR", temp_dir).env("TMP", temp_dir).env("TEMP", temp_dir);
    }

    let mut dyld_insert: Option<OsString> = None;
    for (key, value) in extra_env {
        if key == std::ffi::OsStr::new("DYLD_INSERT_LIBRARIES") {
            dyld_insert = Some(value.clone());
            continue;
        }
        cmd.env(key, value);
    }

    // Keep child tests deterministic: AgentFS provider selection is only needed in the parent to
    // provision workspaces.
    cmd.env_remove("AH_ENABLE_AGENTFS_PROVIDER");

    // Keep AGENTFS_BRANCH_ID so child processes can self-bind; we still branch_bind(pid) for the
    // root shim to avoid pre-bind races.

    // Ensure AgentFS interpose doesn't start before we bind(pid): DYLD_INSERT_LIBRARIES is read by
    // the dynamic loader before main(), so passing it directly would allow the shim dylib to
    // connect to the daemon and pick a default branch before the STOP handshake completes.
    cmd.env_remove("DYLD_INSERT_LIBRARIES");
    if let Some(value) = dyld_insert {
        cmd.env("WSBENCH_DYLD_INSERT_LIBRARIES", value);
    }

    configure_git_identity_env(&mut cmd);
    configure_spawned_process(&mut cmd);

    let child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn wsbench_stop_exec shim for {:?} in {} (AgentFS interpose)",
            command,
            cwd.display()
        )
    })?;
    let pid = child.id().ok_or_else(|| {
        anyhow!(
            "Failed to get PID for command {:?} in {} (AgentFS interpose)",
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

    wait_for_macos_pid_stop(pid, Duration::from_secs(5)).await?;
    bind_agentfs_branch_to_pid(branch_id.to_string(), pid).await?;

    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGCONT) };
    if rc != 0 {
        return Err(anyhow!(
            "Failed to SIGCONT AgentFS shim PID {}: {}",
            pid,
            std::io::Error::last_os_error()
        ));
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
        // Wait in a separate task so we never poll a completed Child::wait future.
        let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let status = child.wait().await;
            let _ = exit_tx.send(status);
        });
        let mut exit_code: Option<i32> = None;
        let mut success = false;
        let mut t_exit_ms: Option<u128> = None;
        let mut drain_deadline: Option<Instant> = None;

        let cargo_start_ms = instance_start.elapsed().as_millis();

        let mut first_output_ms: Option<u128> = None;
        let mut first_test_ms: Option<u128> = None;
        let mut last_flush_at = Instant::now();

        while !(stdout_done && stderr_done) {
            if let Some(deadline) = drain_deadline {
                if Instant::now() >= deadline {
                    break;
                }
            }
            let drain_sleep = drain_deadline.map(|deadline| {
                tokio::time::sleep(deadline.saturating_duration_since(Instant::now()))
            });

            tokio::select! {
                status = &mut exit_rx, if exit_code.is_none() => {
                    let status = status.context("child wait channel dropped")??;
                    exit_code = status.code();
                    success = status.success();
                    t_exit_ms = Some(instance_start.elapsed().as_millis());
                    #[cfg(unix)]
                    {
                        let pid = child_pid as libc::pid_t;
                        let _ = unsafe { libc::kill(-pid, libc::SIGTERM) };
                        let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
                    }
                    if !(stdout_done && stderr_done) {
                        drain_deadline = Some(Instant::now() + std::time::Duration::from_secs(2));
                    }
                }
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
                _ = async {
                    if let Some(sleep) = drain_sleep {
                        sleep.await;
                    }
                }, if drain_deadline.is_some() => {
                    break;
                }
            }

            if last_flush_at.elapsed() >= std::time::Duration::from_secs(1) {
                log.flush().await?;
                last_flush_at = Instant::now();
            }
        }

        if exit_code.is_none() {
            let status = exit_rx.await.context("child wait channel dropped")??;
            exit_code = status.code();
            success = status.success();
            t_exit_ms = Some(instance_start.elapsed().as_millis());
        }

        log.flush().await?;

        let t_exit_ms = t_exit_ms.unwrap_or_else(|| instance_start.elapsed().as_millis());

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
async fn run_command_in_agentfs_workspace(
    command: &[String],
    workspace_path: &Path,
    cleanup_token: &str,
    params: CommandRunParams<'_>,
) -> Result<CommandRunMetrics> {
    use std::time::Duration;

    use agentfs_proto::Response;
    use ah_cli::transport::{ControlTransport, build_branch_bind_request, send_control_request};

    let log_path = params.log_path;
    let instance_start = params.instance_start;
    let temp_dir = params.temp_dir;
    let ctx = params.ctx;

    let branch_id = agentfs_branch_id_from_cleanup_token(cleanup_token).ok_or_else(|| {
        anyhow!(
            "AgentFS cleanup token missing branch id (expected agentfs:<branch_id>:...): {}",
            cleanup_token
        )
    })?;
    let mount_root = agentfs_mount_root_for_path(workspace_path).ok_or_else(|| {
        anyhow!(
            "AgentFS mount root not found for {} (missing .agentfs/control)",
            workspace_path.display()
        )
    })?;

    if command.is_empty() {
        return Err(anyhow!("missing command"));
    }

    // To avoid any repo I/O before branch binding is applied, spawn a tiny shell shim that
    // SIGSTOPs itself immediately, then `cd`s to the workspace and `exec`s the target command.
    // The parent binds this PID to the branch and SIGCONT's it; the PID is preserved across exec.
    let mut cmd = Command::new("bash");
    cmd.arg("-lc")
        .arg("kill -STOP $$; cd \"$1\"; shift; exec \"$@\"")
        .arg("--")
        .arg(workspace_path)
        .args(command)
        .current_dir("/")
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(temp_dir) = temp_dir {
        cmd.env("TMPDIR", temp_dir).env("TMP", temp_dir).env("TEMP", temp_dir);
    }

    configure_git_identity_env(&mut cmd);
    configure_spawned_process(&mut cmd);

    let child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn AgentFS shim for {:?} (workspace {})",
            command,
            workspace_path.display()
        )
    })?;

    let pid = child
        .id()
        .ok_or_else(|| anyhow!("Failed to get PID for AgentFS shim process"))?;

    {
        let mut running = ctx.running_process_groups.lock().await;
        running.insert(pid);
    }

    if let Some(instance_index) = params.instance_index {
        let mut progress = ctx.progress.lock().await;
        if let Some(p) = progress.get_mut(instance_index) {
            p.pid = Some(pid);
        }
    }

    wait_for_linux_pid_stop(pid, Duration::from_secs(5)).await?;

    let transport = ControlTransport::new(mount_root)?;
    match send_control_request(
        transport,
        build_branch_bind_request(branch_id.to_string(), Some(pid)),
    )
    .await?
    {
        Response::BranchBind(_) => {}
        Response::Error(err) => {
            return Err(anyhow!(
                "AgentFS branch_bind failed: {} (errno={})",
                String::from_utf8_lossy(&err.error),
                err.code.unwrap_or_default()
            ));
        }
        other => {
            return Err(anyhow!(
                "unexpected response to AgentFS branch_bind: {:?}",
                other
            ));
        }
    }

    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGCONT) };
    if rc != 0 {
        return Err(anyhow!(
            "Failed to SIGCONT AgentFS shim PID {}: {}",
            pid,
            std::io::Error::last_os_error()
        ));
    }

    run_spawned_child_with_logging(
        child,
        pid,
        log_path,
        instance_start,
        ctx,
        params.instance_index,
    )
    .await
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

#[cfg(all(feature = "agentfs", any(target_os = "linux", target_os = "macos")))]
fn agentfs_branch_id_from_cleanup_token(token: &str) -> Option<&str> {
    let mut parts = token.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("agentfs"), Some(branch_id), Some(_)) if !branch_id.is_empty() => Some(branch_id),
        _ => None,
    }
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn wsbench_stop_exec_binary() -> Result<PathBuf> {
    let current_exe = std::env::current_exe().context("read current_exe")?;
    let dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("current_exe has no parent: {}", current_exe.display()))?;
    let candidate = dir.join("wsbench_stop_exec");
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(anyhow!(
        "wsbench_stop_exec binary not found at {} (build it with `cargo build -p ah-cli --bin wsbench_stop_exec`)",
        candidate.display()
    ))
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn agentfs_interpose_socket_from_env() -> Result<PathBuf> {
    std::env::var_os("AGENTFS_INTERPOSE_SOCKET")
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("AGENTFS_INTERPOSE_SOCKET is not set"))
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
async fn wait_for_linux_pid_stop(pid: u32, timeout: std::time::Duration) -> Result<()> {
    let started = Instant::now();
    let status_path = format!("/proc/{}/status", pid);

    loop {
        let status = match tokio::fs::read_to_string(&status_path).await {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(anyhow!("PID {} exited before STOP handshake", pid));
            }
            Err(err) => return Err(anyhow!("Failed to read {}: {}", status_path, err)),
        };

        if let Some(state) = status
            .lines()
            .find_map(|line| line.strip_prefix("State:").map(str::trim))
            .and_then(|rest| rest.chars().next())
        {
            // 'T' = stopped (job control), 't' = stopped by debugger.
            if state == 'T' || state == 't' {
                return Ok(());
            }
        }

        if started.elapsed() >= timeout {
            return Err(anyhow!(
                "Timed out waiting for PID {} to reach STOP state",
                pid
            ));
        }

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
async fn wait_for_macos_pid_stop(pid: u32, timeout: std::time::Duration) -> Result<()> {
    let started = Instant::now();

    loop {
        let mut status: libc::c_int = 0;
        let rc = unsafe {
            libc::waitpid(
                pid as libc::pid_t,
                &mut status as *mut _,
                libc::WUNTRACED | libc::WNOHANG,
            )
        };

        if rc == -1 {
            return Err(anyhow!(
                "waitpid({}, WUNTRACED) failed: {}",
                pid,
                std::io::Error::last_os_error()
            ));
        }

        if rc == pid as libc::pid_t {
            if libc::WIFSTOPPED(status) {
                return Ok(());
            }

            if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
                return Err(anyhow!("PID {} exited before STOP handshake", pid));
            }
        }

        if started.elapsed() >= timeout {
            return Err(anyhow!(
                "Timed out waiting for PID {} to reach STOP state",
                pid
            ));
        }

        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
async fn bind_agentfs_branch_to_pid(branch_id: String, pid: u32) -> Result<()> {
    use agentfs_client::{AgentFsClient, ClientConfig};

    let socket_path = agentfs_interpose_socket_from_env()?;
    tokio::task::spawn_blocking(move || {
        let client_config = ClientConfig::builder("workspace-bench", env!("CARGO_PKG_VERSION"))
            .feature("branch-bind")
            .build()
            .context("failed to construct AgentFS client configuration")?;
        let mut client =
            AgentFsClient::connect(&socket_path, &client_config).with_context(|| {
                format!(
                    "failed to connect to AgentFS socket {}",
                    socket_path.display()
                )
            })?;
        client
            .branch_bind(&branch_id, Some(pid))
            .with_context(|| format!("AgentFS branch_bind({branch_id}, {pid}) failed"))?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("AgentFS branch_bind task panicked")??;

    Ok(())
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

fn maybe_force_cargo_locked_for_bench(
    command: &[String],
    strategy: Strategy,
    fs_snapshots: &FsSnapshotsType,
    instances: usize,
) -> Vec<String> {
    if instances <= 1 {
        return command.to_vec();
    }

    #[cfg(target_os = "macos")]
    {
        if strategy != Strategy::Ah || fs_snapshots != &FsSnapshotsType::Agentfs {
            return command.to_vec();
        }

        if std::env::var_os("AH_WS_BENCH_ALLOW_CARGO_LOCKFILE_UPDATE")
            .filter(|val| !val.is_empty())
            .is_some()
        {
            return command.to_vec();
        }

        if command.len() < 2 || command[0] != "cargo" {
            return command.to_vec();
        }

        let separator = command.iter().position(|arg| arg == "--").unwrap_or(command.len());
        let cargo_args = &command[..separator];

        if cargo_args.iter().any(|arg| arg == "--locked" || arg == "--frozen") {
            return command.to_vec();
        }

        let mut subcommand_index = None;
        for (idx, arg) in cargo_args.iter().enumerate().skip(1) {
            if arg.starts_with('-') || arg.starts_with('+') {
                continue;
            }
            subcommand_index = Some(idx);
            break;
        }

        let Some(subcommand_index) = subcommand_index else {
            return command.to_vec();
        };

        if cargo_args[subcommand_index] != "test" {
            return command.to_vec();
        }

        let mut updated = command.to_vec();
        updated.insert(subcommand_index + 1, "--locked".to_string());
        tracing::info!(
            "workspace_bench: added `--locked` to cargo command (set AH_WS_BENCH_ALLOW_CARGO_LOCKFILE_UPDATE=1 to disable)"
        );
        updated
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (strategy, fs_snapshots);
        command.to_vec()
    }
}

fn command_runs_rust_tests(command: &[String]) -> bool {
    matches!(
        (
            command.first().map(String::as_str),
            command.get(1).map(String::as_str),
        ),
        (Some("cargo"), Some("test"))
            | (Some("cargo"), Some("nextest"))
            | (Some("cargo-nextest"), _)
    )
}

fn cargo_build_profile_from_command(command: &[String]) -> (String, Vec<String>) {
    let mut profile: Option<String> = None;
    let mut release = false;
    let mut it = command.iter();
    while let Some(arg) = it.next() {
        if arg == "--release" || arg == "-r" {
            release = true;
        } else if let Some(name) = arg.strip_prefix("--profile=") {
            profile = Some(name.to_string());
        } else if arg == "--profile" {
            if let Some(name) = it.next() {
                profile = Some(name.clone());
            }
        }
    }

    let Some(profile) = profile else {
        if release {
            return ("release".to_string(), vec!["--release".to_string()]);
        }
        return ("debug".to_string(), Vec::new());
    };

    if profile == "release" {
        return ("release".to_string(), vec!["--release".to_string()]);
    }

    (
        profile.clone(),
        vec!["--profile".to_string(), profile.to_string()],
    )
}

#[cfg(target_os = "macos")]
fn ensure_interpose_test_helper(
    repo: &Path,
    workspace_exec_path: &Path,
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let source = repo.join("target").join(&profile).join("agentfs-interpose-test-helper");
    if !source.exists() {
        return Ok(());
    }

    let mut dest_roots: Vec<PathBuf> = vec![workspace_exec_path.join("target")];
    if let Some(dir) = cargo_target_dir {
        dest_roots.push(dir.to_path_buf());
    }

    for dest_root in dest_roots {
        let dest_dir = dest_root.join(&profile);
        let dest = dest_dir.join("agentfs-interpose-test-helper");
        if dest.exists() {
            continue;
        }

        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create helper dir {}: {}", dest_dir.display(), e))?;
        std::fs::copy(&source, &dest)
            .map_err(|e| format!("copy helper to {}: {}", dest.display(), e))?;
        let perms = std::fs::metadata(&source)
            .map_err(|e| format!("stat helper {}: {}", source.display(), e))?
            .permissions();
        std::fs::set_permissions(&dest, perms)
            .map_err(|e| format!("chmod helper {}: {}", dest.display(), e))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_agentfs_interpose_shim_dylib(
    repo: &Path,
    workspace_exec_path: &Path,
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let source = repo.join("target").join(&profile).join("libagentfs_interpose_shim.dylib");
    if !source.exists() {
        return Ok(());
    }

    let mut dest_roots: Vec<PathBuf> = vec![workspace_exec_path.join("target")];
    if let Some(dir) = cargo_target_dir {
        dest_roots.push(dir.to_path_buf());
    }

    for dest_root in dest_roots {
        let dest_dir = dest_root.join(&profile);
        let dest = dest_dir.join("libagentfs_interpose_shim.dylib");
        if dest.exists() {
            continue;
        }

        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create shim dir {}: {}", dest_dir.display(), e))?;
        std::fs::copy(&source, &dest)
            .map_err(|e| format!("copy shim to {}: {}", dest.display(), e))?;
        let perms = std::fs::metadata(&source)
            .map_err(|e| format!("stat shim {}: {}", source.display(), e))?
            .permissions();
        std::fs::set_permissions(&dest, perms)
            .map_err(|e| format!("chmod shim {}: {}", dest.display(), e))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_agentfs_daemon_binary(
    repo: &Path,
    workspace_exec_path: &Path,
    profile: &str,
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let source = repo.join("target").join(profile).join("agentfs-daemon");
    if !source.exists() {
        return Ok(());
    }

    let mut dest_roots: Vec<PathBuf> = vec![workspace_exec_path.join("target")];
    if let Some(dir) = cargo_target_dir {
        dest_roots.push(dir.to_path_buf());
    }

    for dest_root in dest_roots {
        let dest_dir = dest_root.join(profile);
        let dest = dest_dir.join("agentfs-daemon");
        if dest.exists() {
            continue;
        }

        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create agentfs-daemon dir {}: {}", dest_dir.display(), e))?;
        std::fs::copy(&source, &dest)
            .map_err(|e| format!("copy agentfs-daemon to {}: {}", dest.display(), e))?;
        let perms = std::fs::metadata(&source)
            .map_err(|e| format!("stat agentfs-daemon {}: {}", source.display(), e))?
            .permissions();
        std::fs::set_permissions(&dest, perms)
            .map_err(|e| format!("chmod agentfs-daemon {}: {}", dest.display(), e))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_ah_cli_binary(
    repo: &Path,
    workspace_exec_path: &Path,
    profile: &str,
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let source = repo.join("target").join(profile).join("ah");
    if !source.exists() {
        return Ok(());
    }

    let mut dest_roots: Vec<PathBuf> = vec![workspace_exec_path.join("target")];
    if let Some(dir) = cargo_target_dir {
        dest_roots.push(dir.to_path_buf());
    }

    for dest_root in dest_roots {
        let dest_dir = dest_root.join(profile);
        let dest = dest_dir.join("ah");
        if dest.exists() {
            continue;
        }

        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create ah bin dir {}: {}", dest_dir.display(), e))?;
        std::fs::copy(&source, &dest)
            .map_err(|e| format!("copy ah bin to {}: {}", dest.display(), e))?;
        let perms = std::fs::metadata(&source)
            .map_err(|e| format!("stat ah bin {}: {}", source.display(), e))?
            .permissions();
        std::fs::set_permissions(&dest, perms)
            .map_err(|e| format!("chmod ah bin {}: {}", dest.display(), e))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn stackable_hooks_test_artifact_names() -> [&'static str; 7] {
    [
        "libauto_propagation_shim.dylib",
        "libcall_real_shim.dylib",
        "libshim_library_a.dylib",
        "libshim_library_b.dylib",
        "call_real_demo",
        "propagation-test",
        "test-program",
    ]
}

#[cfg(target_os = "macos")]
async fn prebuild_stackable_hooks_test_artifacts(
    repo: &Path,
    out_dir: &Path,
    command: &[String],
    ctx: &RunnerCtx,
    temp_dir: &Path,
) -> Result<()> {
    if !repo.join("tests").join("e2e-stackable-hooks").exists() {
        return Ok(());
    }

    let (profile, profile_args) = cargo_build_profile_from_command(command);
    let target_dir = repo.join("target").join(&profile);
    let all_present = stackable_hooks_test_artifact_names()
        .iter()
        .all(|name| target_dir.join(name).exists());
    if all_present {
        return Ok(());
    }

    tokio::fs::create_dir_all(temp_dir)
        .await
        .with_context(|| format!("Failed to create prebuild tmp dir {}", temp_dir.display()))?;

    let mut profile_args_str = String::new();
    for arg in &profile_args {
        if !profile_args_str.is_empty() {
            profile_args_str.push(' ');
        }
        profile_args_str.push_str(arg);
    }

    let script = format!(
        "set -euo pipefail\n\
cargo build -j 1 {profile_args} -p e2e-call-real-shim -p e2e-shim-a -p e2e-stackable-hooks-b -p e2e-auto-propagation-shim\n\
cargo build -j 1 {profile_args} -p e2e-stackable-hooks --bins\n",
        profile_args = profile_args_str
    );
    let command = vec!["bash".to_string(), "-lc".to_string(), script];
    let log_path = out_dir.join("stackable-hooks-prebuild.log");
    run_command_in_workspace(
        CommandRunArgs {
            command: &command,
            cwd: repo,
            log_path: &log_path,
            instance_start: Instant::now(),
            temp_dir: Some(temp_dir),
            extra_env: &[],
            instance_index: None,
        },
        ctx,
    )
    .await?;

    let mut missing = Vec::new();
    for name in stackable_hooks_test_artifact_names() {
        let path = target_dir.join(name);
        if !path.exists() {
            missing.push(path);
        }
    }
    if !missing.is_empty() {
        return Err(anyhow!(
            "Stackable-hooks test artifacts missing after prebuild (see {}): {}",
            log_path.display(),
            missing.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }

    Ok(())
}

#[cfg(target_os = "macos")]
async fn prebuild_ah_cli_binary(
    repo: &Path,
    out_dir: &Path,
    command: &[String],
    ctx: &RunnerCtx,
    temp_dir: &Path,
) -> Result<()> {
    let (profile, profile_args) = cargo_build_profile_from_command(command);
    let ah_bin = repo.join("target").join(&profile).join("ah");
    if ah_bin.exists() {
        return Ok(());
    }

    tokio::fs::create_dir_all(temp_dir)
        .await
        .with_context(|| format!("Failed to create prebuild tmp dir {}", temp_dir.display()))?;

    let mut profile_args_str = String::new();
    for arg in &profile_args {
        if !profile_args_str.is_empty() {
            profile_args_str.push(' ');
        }
        profile_args_str.push_str(arg);
    }

    let script = format!(
        "set -euo pipefail\n\
cargo build -j 1 {profile_args} -p ah-cli --bin ah --features agentfs\n",
        profile_args = profile_args_str
    );
    let command = vec!["bash".to_string(), "-lc".to_string(), script];
    let log_path = out_dir.join("ah-cli-prebuild.log");
    run_command_in_workspace(
        CommandRunArgs {
            command: &command,
            cwd: repo,
            log_path: &log_path,
            instance_start: Instant::now(),
            temp_dir: Some(temp_dir),
            extra_env: &[],
            instance_index: None,
        },
        ctx,
    )
    .await?;

    if !ah_bin.exists() {
        return Err(anyhow!(
            "ah-cli binary missing after prebuild (see {}): {}",
            log_path.display(),
            ah_bin.display()
        ));
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_stackable_hooks_test_artifacts(
    repo: &Path,
    workspace_exec_path: &Path,
    profile: &str,
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let source_dir = repo.join("target").join(profile);
    if !source_dir.exists() {
        return Err(format!(
            "source stackable-hooks artifact dir missing: {}",
            source_dir.display()
        ));
    }

    let mut dest_roots: Vec<PathBuf> = vec![workspace_exec_path.join("target")];
    if let Some(dir) = cargo_target_dir {
        dest_roots.push(dir.to_path_buf());
    }

    for dest_root in dest_roots {
        let dest_dir = dest_root.join(profile);
        std::fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("create target dir {}: {}", dest_dir.display(), e))?;

        for name in stackable_hooks_test_artifact_names() {
            let source = source_dir.join(name);
            if !source.exists() {
                return Err(format!(
                    "missing stackable-hooks artifact: {}",
                    source.display()
                ));
            }

            let dest = dest_dir.join(name);
            if dest.exists() {
                continue;
            }

            std::fs::copy(&source, &dest)
                .map_err(|e| format!("copy {} to {}: {}", source.display(), dest.display(), e))?;
            let perms = std::fs::metadata(&source)
                .map_err(|e| format!("stat {}: {}", source.display(), e))?
                .permissions();
            std::fs::set_permissions(&dest, perms)
                .map_err(|e| format!("chmod {}: {}", dest.display(), e))?;
        }
    }

    Ok(())
}

#[cfg(target_os = "macos")]
const AH_COMMAND_TRACE_SHIM_DYLIB_NAME: &str = "libah_command_trace_shim.dylib";

#[cfg(target_os = "linux")]
const AH_COMMAND_TRACE_SHIM_DYLIB_NAME: &str = "libah_command_trace_shim.so";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn ensure_command_trace_shim_dylib(
    workspace_exec_path: &Path,
    profile: &str,
    profile_args: &[String],
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let target_root = cargo_target_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_exec_path.join("target"));
    let expected = target_root.join(profile).join("deps").join(AH_COMMAND_TRACE_SHIM_DYLIB_NAME);
    if expected.is_file() {
        return Ok(());
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = std::process::Command::new(cargo);
    cmd.current_dir(workspace_exec_path)
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TARGET_DIR", &target_root)
        .args(["build", "-j", "1", "--quiet"])
        .args(profile_args)
        .args(["-p", "ah-command-trace-shim"]);

    let status = cmd.status().map_err(|e| format!("spawn cargo build: {e}"))?;
    if !status.success() {
        return Err(format!(
            "cargo build ah-command-trace-shim failed (status={})",
            status
        ));
    }

    if !expected.is_file() {
        return Err(format!(
            "ah-command-trace shim dylib missing after build: {}",
            expected.display()
        ));
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn prewarm_passthrough_controlled(
    workspace_exec_path: &Path,
    temp_dir: &Path,
    profile: &str,
    profile_args: &[String],
    cargo_target_dir: Option<&Path>,
) -> Result<(), String> {
    let helper_bin = cargo_target_dir
        .map(|dir| dir.join(profile).join("passthrough_controlled"))
        .unwrap_or_else(|| {
            workspace_exec_path.join("target").join(profile).join("passthrough_controlled")
        });

    if !helper_bin.exists() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut cmd = std::process::Command::new(cargo);
        cmd.current_dir(workspace_exec_path)
            .env("CARGO_TERM_COLOR", "never")
            .args(["build", "-j", "1"])
            .args(profile_args)
            .args([
                "-p",
                "ah-command-trace-e2e-tests",
                "--bin",
                "passthrough_controlled",
            ]);
        if let Some(cargo_target_dir) = cargo_target_dir {
            cmd.env("CARGO_TARGET_DIR", cargo_target_dir);
        }
        let output = cmd.output().map_err(|e| format!("spawn cargo build: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo build passthrough_controlled failed (status={})",
                output.status
            ));
        }
    }
    if !helper_bin.exists() {
        return Err(format!(
            "passthrough_controlled missing after cargo build: {}",
            helper_bin.display()
        ));
    }

    let socket_path = temp_dir.join("wsbench-prewarm-passthrough.sock");
    let _ = std::fs::remove_file(&socket_path);

    let mut child = std::process::Command::new(&helper_bin)
        .current_dir(workspace_exec_path)
        .env("CONTROL_SOCKET", &socket_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn passthrough_controlled: {e}"))?;

    let start = std::time::Instant::now();
    while !socket_path.exists() && start.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if !socket_path.exists() {
        let _ = child.kill();
        let _ = child.wait();
        return Err("passthrough_controlled did not create control socket in time".to_string());
    }

    use std::io::Write as _;
    let connect_start = std::time::Instant::now();
    let mut connected = None;
    while connected.is_none() && connect_start.elapsed() < std::time::Duration::from_secs(2) {
        match std::os::unix::net::UnixStream::connect(&socket_path) {
            Ok(stream) => connected = Some(stream),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
    let Some(mut stream) = connected else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("passthrough_controlled prewarm failed to connect".to_string());
    };
    let _ = stream.write_all(b"EXIT\n");
    let _ = stream.flush();

    let wait_start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if wait_start.elapsed() > std::time::Duration::from_secs(5) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("passthrough_controlled did not exit after prewarm".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }

    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}

fn ensure_nix_env_script(repo: &Path, workspace_exec_path: &Path) -> Result<(), String> {
    let source = repo.join("scripts").join("nix-env.sh");
    if !source.exists() {
        return Ok(());
    }

    let dest_dir = workspace_exec_path.join("scripts");
    let dest = dest_dir.join("nix-env.sh");
    if !dest.exists() {
        return Ok(());
    }
    if dest == source {
        return Ok(());
    }

    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("create dir {}: {}", dest_dir.display(), e))?;
    std::fs::copy(&source, &dest)
        .map_err(|e| format!("copy {} to {}: {}", source.display(), dest.display(), e))?;
    let perms = std::fs::metadata(&source)
        .map_err(|e| format!("stat {}: {}", source.display(), e))?
        .permissions();
    std::fs::set_permissions(&dest, perms)
        .map_err(|e| format!("chmod {}: {}", dest.display(), e))?;

    Ok(())
}

fn parse_du_bytes(stdout: &[u8]) -> Option<u64> {
    let s = String::from_utf8_lossy(stdout);
    let first = s.split_whitespace().next()?;
    first.parse::<u64>().ok()
}

fn parse_du_kib(stdout: &[u8]) -> Option<u64> {
    parse_du_bytes(stdout)
}

fn ensure_python_shim_dir(tmp_root: &Path) -> Result<Option<PathBuf>> {
    if find_executable_in_path("python").is_some() {
        return Ok(None);
    }
    let python3 = find_executable_in_path("python3");
    let Some(python3) = python3 else {
        return Ok(None);
    };

    let shim_dir = tmp_root.join("shims");
    std::fs::create_dir_all(&shim_dir)
        .with_context(|| format!("Failed to create shim dir {}", shim_dir.display()))?;
    let shim_path = shim_dir.join("python");
    if shim_path.exists() {
        return Ok(Some(shim_dir));
    }

    let script = format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", python3.to_string_lossy());
    std::fs::write(&shim_path, script)
        .with_context(|| format!("Failed to write python shim {}", shim_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("Failed to chmod python shim {}", shim_path.display()))?;
    }

    Ok(Some(shim_dir))
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let name = Path::new(name);
    if name.components().count() > 1 {
        if name.exists() {
            return Some(name.to_path_buf());
        }
        return None;
    }

    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
    if let Some(path) = &run.backstore_path {
        lines.push(format!("backstore_path={}\n", path.display()));
    }
    if let Some(delta) = run.backstore_apparent_bytes_delta_before_cleanup {
        lines.push(format!(
            "backstore_apparent_bytes_delta_before_cleanup={}\n",
            delta
        ));
    }
    if let Some(delta) = run.backstore_apparent_bytes_delta_after_cleanup {
        lines.push(format!(
            "backstore_apparent_bytes_delta_after_cleanup={}\n",
            delta
        ));
    }
    if let Some(delta) = run.backstore_apparent_bytes_delta_before_cleanup_since_prime {
        lines.push(format!(
            "backstore_apparent_bytes_delta_before_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(delta) = run.backstore_apparent_bytes_delta_after_cleanup_since_prime {
        lines.push(format!(
            "backstore_apparent_bytes_delta_after_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(path) = &run.git_worktrees_path {
        lines.push(format!("git_worktrees_path={}\n", path.display()));
    }
    if let Some(delta) = run.git_worktrees_apparent_bytes_delta_before_cleanup_since_prime {
        lines.push(format!(
            "git_worktrees_apparent_bytes_delta_before_cleanup_since_prime={}\n",
            delta
        ));
    }
    if let Some(delta) = run.git_worktrees_apparent_bytes_delta_after_cleanup_since_prime {
        lines.push(format!(
            "git_worktrees_apparent_bytes_delta_after_cleanup_since_prime={}\n",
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
    let candidate = PathBuf::from("/tmp").join(format!("ah-wsbench-{run_id}-{pid}"));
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

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn ensure_agentfs_interpose_env(repo: &Path, tmp_root: &Path) -> Result<PathBuf> {
    let socket_env = std::env::var_os("AGENTFS_INTERPOSE_SOCKET").filter(|val| !val.is_empty());
    let runtime_env =
        std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR").filter(|val| !val.is_empty());

    let (socket_path, runtime_dir) = match (socket_env, runtime_env) {
        (Some(socket), Some(runtime)) => (PathBuf::from(socket), PathBuf::from(runtime)),
        (Some(socket), None) => {
            let socket_path = PathBuf::from(socket);
            let runtime_dir = socket_path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| tmp_root.join("agentfs-interpose"));
            (socket_path, runtime_dir)
        }
        (None, Some(runtime)) => {
            let runtime_dir = PathBuf::from(runtime);
            let socket_path = runtime_dir.join("agentfs.sock");
            (socket_path, runtime_dir)
        }
        (None, None) => {
            let runtime_dir = tmp_root.join("agentfs-interpose");
            let socket_path = runtime_dir.join("agentfs.sock");
            (socket_path, runtime_dir)
        }
    };

    std::fs::create_dir_all(&runtime_dir).with_context(|| {
        format!(
            "Failed to create AgentFS runtime dir {}",
            runtime_dir.display()
        )
    })?;
    std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &socket_path);
    std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", &runtime_dir);
    if std::env::var_os("AGENTFS_INTERPOSE_LOG").is_none() {
        std::env::set_var("AGENTFS_INTERPOSE_LOG", "0");
    }
    if std::env::var_os("STACKABLE_HOOKS_LOG").is_none() {
        std::env::set_var("STACKABLE_HOOKS_LOG", "0");
    }

    resolve_agentfs_interpose_shim(repo)
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn resolve_agentfs_interpose_shim(repo: &Path) -> Result<PathBuf> {
    if let Ok(path) = std::env::var("AH_WS_BENCH_INTERPOSE_SHIM") {
        let candidate = PathBuf::from(path);
        if candidate.exists() {
            return Ok(candidate);
        }
        return Err(anyhow!(
            "AH_WS_BENCH_INTERPOSE_SHIM points to missing file: {}",
            candidate.display()
        ));
    }

    let candidate = repo.join("target/debug/libagentfs_interpose_shim.dylib");
    if candidate.exists() {
        return Ok(candidate);
    }

    let candidate = repo.join("target/release/libagentfs_interpose_shim.dylib");
    if candidate.exists() {
        return Ok(candidate);
    }

    Err(anyhow!(
        "agentfs interpose shim not found; build with `cargo build -p agentfs-interpose-shim` or set AH_WS_BENCH_INTERPOSE_SHIM"
    ))
}

fn working_copy_config_str(mode: WorkingCopyMode) -> &'static str {
    match mode {
        WorkingCopyMode::Auto => "auto",
        WorkingCopyMode::CowOverlay => "cow-overlay",
        WorkingCopyMode::Worktree => "worktree",
        WorkingCopyMode::InPlace => "in-place",
    }
}
