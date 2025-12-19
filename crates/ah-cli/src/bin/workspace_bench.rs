// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::Command;
use tokio::sync::Mutex;

use ah_cli::tui::FsSnapshotsType;
use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
use ah_logging::{CliLogLevel, CliLoggingArgs};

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

    /// Fraction of workspace packages to include in the prime step (only used with --prime-base).
    #[arg(long, default_value_t = 0.5)]
    prime_fraction: f64,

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
    command: Vec<String>,
    out_dir: PathBuf,
    fs_used_bytes_before: Option<u64>,
    fs_used_bytes_after_prime: Option<u64>,
    fs_used_bytes_before_cleanup: Option<u64>,
    fs_used_bytes_after_cleanup: Option<u64>,
    fs_used_bytes_delta_before_cleanup: Option<i64>,
    fs_used_bytes_delta_after_cleanup: Option<i64>,
    fs_used_bytes_delta_before_cleanup_since_prime: Option<i64>,
    fs_used_bytes_delta_after_cleanup_since_prime: Option<i64>,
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

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    args.logging
        .clone()
        .init_with_default_level("workspace-bench", false, CliLogLevel::Info)?;

    let repo = args
        .repo
        .clone()
        .unwrap_or(std::env::current_dir().context("Failed to resolve current directory")?);

    if args.instances == 0 {
        return Err(anyhow!("--instances must be >= 1"));
    }

    if args.strategy == Strategy::Ah
        && args.fs_snapshots == FsSnapshotsType::Disable
        && args.instances > 1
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
    tokio::fs::create_dir_all(out_dir.join("instances"))
        .await
        .with_context(|| format!("Failed to create output directory {}", out_dir.display()))?;

    let git_head = git_rev_parse_head(&repo);

    let fs_used_before = statvfs_used_bytes(&repo);

    let prime = if args.prime_base {
        Some(
            prime_base_once(&repo, &out_dir, args.prime_fraction)
                .await
                .context("Prime step failed")?,
        )
    } else {
        None
    };

    let fs_used_after_prime = statvfs_used_bytes(&repo);

    let git_worktree_lock = Arc::new(Mutex::new(()));

    let mut cleanup_errors: Vec<String> = Vec::new();
    let mut instance_results: Vec<InstanceResult> = Vec::new();
    let mut cleanup_plan: CleanupPlan = CleanupPlan::None;

    match args.strategy {
        Strategy::Ah => {
            if args.fs_snapshots == FsSnapshotsType::Disable {
                // In-place mode is only supported with a single instance (validated earlier).
                instance_results.push(
                    run_instance_in_place(0, &repo, &out_dir, &args.command, args.no_du).await,
                );
            } else {
                let provider = provider_from_args(args.fs_snapshots.clone(), &repo)?;
                let provider: Arc<dyn FsSnapshotProvider> = Arc::from(provider);

                let tasks = (0..args.instances)
                    .map(|index| {
                        let repo = repo.clone();
                        let out_dir = out_dir.clone();
                        let command = args.command.clone();
                        let provider = provider.clone();
                        let working_copy = args.working_copy;
                        let no_du = args.no_du;
                        async move {
                            run_instance_ah(
                                index,
                                &repo,
                                &out_dir,
                                &command,
                                provider,
                                working_copy,
                                no_du,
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

            let tasks = (0..args.instances)
                .map(|index| {
                    let repo = repo.clone();
                    let out_dir = out_dir.clone();
                    let command = args.command.clone();
                    let no_du = args.no_du;
                    let lock = git_worktree_lock.clone();
                    async move {
                        run_instance_git_worktree(index, &repo, &out_dir, &command, lock, no_du)
                            .await
                    }
                })
                .collect::<Vec<_>>();

            let results = futures_util::future::join_all(tasks).await;
            for r in results {
                instance_results.push(r);
            }

            cleanup_plan = CleanupPlan::GitWorktree {
                repo: repo.clone(),
                paths: instance_results
                    .iter()
                    .filter_map(|r| r.cleanup_token.as_ref().map(PathBuf::from))
                    .collect(),
            };
        }
    }

    let fs_used_before_cleanup = statvfs_used_bytes(&repo);

    if !args.keep_workspaces {
        cleanup_errors.extend(execute_cleanup_plan(&cleanup_plan)?);
    }

    let fs_used_after_cleanup = statvfs_used_bytes(&repo);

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

    let run = RunResult {
        started_at_rfc3339: started_at.to_rfc3339(),
        repo: repo.clone(),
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
        instances: args.instances,
        prime,
        command: args.command.clone(),
        out_dir: out_dir.clone(),
        fs_used_bytes_before: fs_used_before,
        fs_used_bytes_after_prime: fs_used_after_prime,
        fs_used_bytes_before_cleanup: fs_used_before_cleanup,
        fs_used_bytes_after_cleanup: fs_used_after_cleanup,
        fs_used_bytes_delta_before_cleanup: fs_used_delta_before_cleanup,
        fs_used_bytes_delta_after_cleanup: fs_used_delta_after_cleanup,
        fs_used_bytes_delta_before_cleanup_since_prime: fs_used_delta_before_cleanup_since_prime,
        fs_used_bytes_delta_after_cleanup_since_prime: fs_used_delta_after_cleanup_since_prime,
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

async fn prime_base_once(repo: &Path, out_dir: &Path, fraction: f64) -> Result<PrimeResult> {
    let started = Instant::now();
    let log_path = out_dir.join("prime.log");

    let (candidates, selected_packages) = select_prime_packages(repo, fraction)
        .await
        .context("Failed to select prime packages")?;

    let mut cmd: Vec<String> = vec![
        "cargo".to_string(),
        "test".to_string(),
        "--no-run".to_string(),
        "-j".to_string(),
        "1".to_string(),
    ];
    for pkg in &selected_packages {
        cmd.push("-p".to_string());
        cmd.push(pkg.clone());
    }

    let run = run_command_in_workspace(&cmd, repo, &log_path, Instant::now()).await;

    let (exit_code, success, error) = match run {
        Ok(r) => (r.exit_code, r.success, None),
        Err(e) => (None, false, Some(e.to_string())),
    };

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

async fn select_prime_packages(repo: &Path, fraction: f64) -> Result<(usize, Vec<String>)> {
    let names = cargo_workspace_member_names(repo).await?;
    let candidates: Vec<String> =
        names.into_iter().filter(|name| is_prime_candidate(name)).collect();

    if candidates.is_empty() {
        return Err(anyhow!("No prime candidates found"));
    }

    let mut sorted = candidates;
    sorted.sort();
    let candidates_count = sorted.len();

    let target = ((sorted.len() as f64) * fraction).round() as usize;
    let target = target.clamp(1, sorted.len());

    let selected = sorted.into_iter().take(target).collect::<Vec<_>>();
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
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = out_dir.join("instances").join(format!("instance-{}.log", index));

    let workspace_bytes_before = if no_du { None } else { du_bytes(repo) };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();
    let run_result = run_command_in_workspace(command, repo, &log_path, instance_start).await;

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
    repo: &Path,
    out_dir: &Path,
    command: &[String],
    provider: Arc<dyn FsSnapshotProvider>,
    working_copy: WorkingCopyMode,
    no_du: bool,
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = out_dir.join("instances").join(format!("instance-{}.log", index));

    let workspace = tokio::task::spawn_blocking({
        let repo = repo.to_path_buf();
        let provider = provider.clone();
        move || provider.prepare_writable_workspace(&repo, working_copy)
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

    let workspace_bytes_before = if no_du || workspace.is_none() {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();

    let run_result: std::result::Result<CommandRunMetrics, String> = if let Some(ws) = &workspace {
        run_command_in_workspace(command, &ws.exec_path, &log_path, instance_start)
            .await
            .map_err(|e| e.to_string())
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
) -> InstanceResult {
    let instance_start = Instant::now();
    let log_path = out_dir.join("instances").join(format!("instance-{}.log", index));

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

    let workspace_bytes_before = if no_du || setup_failed {
        None
    } else {
        du_bytes(&workspace_exec_path)
    };

    let t_cargo_start_ms = instance_start.elapsed().as_millis();

    let run_result: std::result::Result<CommandRunMetrics, String> = if !setup_failed {
        run_command_in_workspace(command, &workspace_exec_path, &log_path, instance_start)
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

async fn run_command_in_workspace(
    command: &[String],
    cwd: &Path,
    log_path: &Path,
    instance_start: Instant,
) -> Result<CommandRunMetrics> {
    if command.is_empty() {
        return Err(anyhow!("missing command"));
    }

    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .current_dir(cwd)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Failed to spawn command {:?} in {}", command, cwd.display()))?;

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
                        log.write_all(format!("{:>8}ms [stderr] {}\n", now_ms, text).as_bytes()).await?;
                    }
                    None => stderr_done = true,
                }
            }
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

fn working_copy_config_str(mode: WorkingCopyMode) -> &'static str {
    match mode {
        WorkingCopyMode::Auto => "auto",
        WorkingCopyMode::CowOverlay => "cow-overlay",
        WorkingCopyMode::Worktree => "worktree",
        WorkingCopyMode::InPlace => "in-place",
    }
}
