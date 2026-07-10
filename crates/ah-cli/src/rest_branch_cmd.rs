// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed AgentFS branch commands.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use ah_config_types::branch::{BranchConfig, CommandHook};
use ah_fs_snapshots::cleanup::{BranchActivity, branch_listing, reap_branch_closure};
use ah_fs_snapshots::resource_provider::local_resource_providers;
use ah_local_db::{Database, ResourceIntentStore};
use ah_rest_api_contract::{
    CreateAgentFsBranchRequest, CreateAgentFsShareRequest, ListAgentFsBranchesQuery,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use config_core::provenance::Scope;
use serde_json::json;

use crate::agent::workspace::WorkspacePrepareArgs;
use crate::config::{Config, ConfigResult};
use crate::rest_cli::{
    RestTargetArgs, encode_path_segment_path, print_json, write_stdout, write_stdout_line,
};
use crate::tui::FsSnapshotsType;
use ah_domain_types::WorkspacePrepareOutput;
use ah_fs_snapshots::WorkingCopyMode;

#[derive(Debug, Clone, Args)]
pub struct RestBranchArgs {
    #[command(subcommand)]
    pub command: RestBranchCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum RestBranchCommands {
    /// List task-management AgentFS branches.
    List(RestBranchListArgs),
    /// Create a task-management AgentFS branch from a snapshot.
    Create(RestBranchCreateArgs),
    /// Show branch metadata.
    Show(RestBranchShowArgs),
    /// Delete a branch.
    Delete(RestBranchDeleteArgs),
    /// Diff a branch from its base snapshot to its head snapshot.
    Diff(RestBranchDiffArgs),
    /// Preview a file from the branch head snapshot.
    File(RestBranchFileArgs),
    /// Issue a short-lived public share URL for a branch.
    Share(RestBranchShareArgs),
    /// List resource-owning branches with age/last-activity, flagging abandoned
    /// ones (Task-Resource-Management §6). Reads the local resource-intent ledger.
    Resources(BranchResourcesArgs),
    /// Reap a branch's transitive resource closure across every local provider
    /// (children before parents) — the local `ah branch rm` (§6).
    Rm(BranchRmArgs),
}

/// Arguments for `ah branch resources` (the resource-ownership branch listing).
#[derive(Debug, Clone, Args)]
pub struct BranchResourcesArgs {
    /// Flag branches idle longer than this many days as abandoned.
    #[arg(long, default_value_t = 7)]
    pub abandoned_after_days: u32,
}

/// Arguments for `ah branch rm` (reap a branch's local resource closure).
#[derive(Debug, Clone, Args)]
pub struct BranchRmArgs {
    /// The branch (ownership root) id whose resource closure to reap.
    pub branch_id: String,
    /// Skip the confirmation prompt.
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Branch from a specific snapshot/starting-point instead of the live
    /// working copy. With `--remote-server`, this is the AgentFS snapshot id and
    /// routes to `POST /api/v1/branches`; locally it selects a starting point
    /// (`clean`, `dirty`, or a starting-point id).
    #[arg(long = "from-snapshot")]
    pub from_snapshot: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,

    // ---- Provider-agnostic local provisioning (M17; supersedes the removed
    // `ah agent workspace prepare`). Active when no `--remote-server` is given. ----
    /// Working-copy isolation mode.
    #[arg(long = "working-copy", value_enum)]
    pub working_copy: Option<WorkingCopyMode>,
    /// Filesystem snapshot provider selection.
    #[arg(long = "fs-snapshots", value_enum)]
    pub fs_snapshots: Option<FsSnapshotsType>,
    /// Source repository/directory to branch from (default: current directory).
    #[arg(long = "cwd")]
    pub cwd: Option<PathBuf>,
    /// Create/check-out a git task branch of this name in the prepared branch.
    #[arg(long = "task-id")]
    pub task_id: Option<String>,
    /// Base branch to create the task branch from (with `--task-id`).
    #[arg(long = "base-branch")]
    pub base_branch: Option<String>,
    /// Run a command inside the freshly created branch (cwd = exec_path) instead
    /// of just reporting the path. Everything after `--exec` is the command.
    #[arg(long = "exec", num_args = 1.., value_name = "CMD", allow_hyphen_values = true)]
    pub exec: Vec<String>,
    /// Override the `[branch] pre-create` hook for this invocation (shell form).
    #[arg(long = "branch-pre-create")]
    pub branch_pre_create: Option<String>,
    /// Override the `[branch] post-create` hook for this invocation (shell form).
    #[arg(long = "branch-post-create")]
    pub branch_post_create: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchDeleteArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchDiffArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchFileArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchShareArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
    /// Token lifetime, e.g. 30s, 15m, 2h, or 1d.
    #[arg(long = "expires")]
    pub expires: Option<String>,
    /// Include the bearer token in the share URL. Accepted for compatibility; branch shares are tokenized by default.
    #[arg(long = "token")]
    pub token: bool,
}

impl RestBranchArgs {
    pub async fn run(self, config_result: &ConfigResult, json: bool) -> Result<()> {
        let config = &config_result.config;
        match self.command {
            RestBranchCommands::List(args) => args.run(config, json).await,
            RestBranchCommands::Create(args) => args.run(config_result, json).await,
            RestBranchCommands::Show(args) => args.run(config, json).await,
            RestBranchCommands::Delete(args) => args.run(config, json).await,
            RestBranchCommands::Diff(args) => args.run(config, json).await,
            RestBranchCommands::File(args) => args.run(config, json).await,
            RestBranchCommands::Share(args) => args.run(config, json).await,
            RestBranchCommands::Resources(args) => args.run(json).await,
            RestBranchCommands::Rm(args) => args.run(json).await,
        }
    }
}

fn parse_rfc3339_to_system_time(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc).into())
}

impl BranchResourcesArgs {
    /// List resource-owning branches from the local ledger, computing per-branch
    /// age/idle and flagging abandoned ones. Pure classification lives in
    /// `ah_fs_snapshots::cleanup::branch_listing`.
    async fn run(self, json_output: bool) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open local database")?;
        let store = ResourceIntentStore::new(db.pool());
        let branches = store.list_branches().await.context("Failed to list resource branches")?;
        let now = SystemTime::now();
        let threshold =
            std::time::Duration::from_secs(u64::from(self.abandoned_after_days) * 24 * 3600);

        let listings: Vec<_> = branches
            .iter()
            .map(|b| {
                let created = parse_rfc3339_to_system_time(&b.created_at).unwrap_or(now);
                let last_seen = parse_rfc3339_to_system_time(&b.last_seen).unwrap_or(now);
                branch_listing(&b.id, created, last_seen, now, threshold)
            })
            .collect();

        if json_output {
            let rows: Vec<_> = listings
                .iter()
                .map(|l| {
                    json!({
                        "branch_id": l.branch_id,
                        "age_secs": l.age.as_secs(),
                        "idle_secs": l.idle.as_secs(),
                        "abandoned": l.activity == BranchActivity::Abandoned,
                    })
                })
                .collect();
            print_json(&json!({ "branches": rows, "count": rows.len() }))?;
        } else if listings.is_empty() {
            write_stdout_line("No resource-owning branches found.")?;
        } else {
            write_stdout_line("Resource branches:")?;
            for l in &listings {
                let flag = if l.activity == BranchActivity::Abandoned {
                    " [ABANDONED]"
                } else {
                    ""
                };
                write_stdout_line(format!(
                    "  {} — age {}d, idle {}d{flag}",
                    l.branch_id,
                    l.age.as_secs() / 86400,
                    l.idle.as_secs() / 86400,
                ))?;
            }
        }
        Ok(())
    }
}

impl BranchRmArgs {
    /// Reap the branch's transitive resource closure across every local
    /// provider, children before parents (composing a confirm-before-terminal
    /// prompt at the UX layer).
    async fn run(self, json_output: bool) -> Result<()> {
        if !self.yes && !json_output {
            write_stdout(format!(
                "Reap ALL resources owned by branch '{}'? [y/N] ",
                self.branch_id
            ))?;
            io::stdout().flush()?;
            let mut response = String::new();
            io::stdin().read_line(&mut response)?;
            if !response.trim().eq_ignore_ascii_case("y") {
                write_stdout_line("Cancelled.")?;
                return Ok(());
            }
        }

        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "local".to_string());
        let providers = local_resource_providers();
        let executed = reap_branch_closure(&self.branch_id, &deployment_id, &providers)
            .await
            .with_context(|| format!("Failed to reap resource closure for {}", self.branch_id))?;

        if json_output {
            let rows: Vec<_> = executed
                .iter()
                .map(|e| {
                    json!({
                        "provider": e.provider.as_tag(),
                        "identity": e.identity,
                        "outcome": format!("{:?}", e.outcome),
                    })
                })
                .collect();
            print_json(&json!({
                "branch_id": self.branch_id,
                "reaped": rows,
                "count": executed.len(),
            }))?;
        } else if executed.is_empty() {
            write_stdout_line(format!(
                "No resources found for branch '{}'.",
                self.branch_id
            ))?;
        } else {
            write_stdout_line(format!(
                "Reaped {} resource(s) for branch '{}' (children before parents):",
                executed.len(),
                self.branch_id
            ))?;
            for e in &executed {
                write_stdout_line(format!(
                    "  [{}] {} — {:?}",
                    e.provider.as_tag(),
                    e.identity,
                    e.outcome
                ))?;
            }
        }
        Ok(())
    }
}

impl RestBranchListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .list_agentfs_branches(Some(&ListAgentFsBranchesQuery {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
            }))
            .await?;
        if json {
            print_json(&response)
        } else {
            for branch in response.branches {
                write_stdout_line(format!("{}\t{}", branch.id, branch.workspace_path))?;
            }
            Ok(())
        }
    }
}

impl RestBranchCreateArgs {
    async fn run(self, config_result: &ConfigResult, json: bool) -> Result<()> {
        // Route to the REST AgentFS branch-from-snapshot endpoint only when an
        // explicit `--remote-server` target is given (per CLI.md: "when
        // --remote-server is given, against a server's /api/v1/branches
        // endpoints"). Otherwise this is the provider-agnostic local
        // provisioning primitive that supersedes `ah agent workspace prepare`.
        if self.rest.remote_server.is_some() {
            return self.run_remote(&config_result.config, json).await;
        }
        self.run_local(config_result, json).await
    }

    /// REST path: `POST /api/v1/branches` (create a task-management AgentFS
    /// branch from a snapshot). Preserves the pre-M17 behavior.
    async fn run_remote(self, config: &Config, json: bool) -> Result<()> {
        let from_snapshot = self.from_snapshot.clone().ok_or_else(|| {
            anyhow::anyhow!("--from-snapshot is required when creating a branch on a remote server")
        })?;
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_agentfs_branch(&CreateAgentFsBranchRequest {
                from_snapshot,
                name: self.name,
                session_id: self.session_id,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(response.id)
        }
    }

    /// Local, provider-agnostic path (M17): run the `[branch] pre-create` hook,
    /// provision the workspace via the same core the removed `ah agent workspace
    /// prepare` used, record the durable resource obligation, run `post-create`
    /// inside the branch, and emit the JSON/human contract (+ `branch_id`).
    async fn run_local(self, config_result: &ConfigResult, json: bool) -> Result<()> {
        let config = &config_result.config;
        let source_dir = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("Failed to get current directory")?,
        };

        // Resolve the two lifecycle hooks with trust-tiering. Flag/env overrides
        // are explicit at invocation and therefore trusted; config-file hooks are
        // gated on their introducing scope.
        let pre_hook = resolve_branch_hook(
            HookKind::PreCreate,
            self.branch_pre_create.as_deref(),
            config.branch(),
            &config_result.provenance,
        )?;
        let post_hook = resolve_branch_hook(
            HookKind::PostCreate,
            self.branch_post_create.as_deref(),
            config.branch(),
            &config_result.provenance,
        )?;

        // Mint the provider-agnostic ownership-root id up front so it is
        // available to both hooks and the JSON contract.
        let branch_id = crate::agent::branch::new_branch_owner_id();

        // Decide the effective provider BEFORE allocating, so an AgentFS branch
        // can record its obligation through the M13/M16 ledger path with genuine
        // record-before-allocate ordering.
        let working_copy = self.working_copy.unwrap_or(WorkingCopyMode::Isolated);
        let fs_snapshots = self.fs_snapshots.unwrap_or(FsSnapshotsType::Auto);
        let uses_agentfs = create_uses_agentfs(fs_snapshots, working_copy, &source_dir);

        let prepare_args = WorkspacePrepareArgs {
            working_copy,
            fs_snapshots,
            cwd: Some(source_dir.clone()),
            from_snapshot: self.from_snapshot.clone(),
            json: false,
            task_id: self.task_id.clone(),
            base_branch: self.base_branch.clone(),
        };

        // --- pre-create hook (host, source workspace, BEFORE allocation) ---
        // The obligation is recorded only after pre-create succeeds, so a failing
        // pre-hook aborts with nothing allocated (R1).
        if let Some(hook) = &pre_hook {
            let ctx = BranchHookEnv {
                branch_id: &branch_id,
                exec_path: None,
                provider: "pending",
                task_id: self.task_id.as_deref(),
            };
            run_branch_hook("pre-create", hook, &source_dir, &ctx)
                .context("branch pre-create hook failed; nothing allocated")?;
        }

        // --- allocation ---
        let mut output = if uses_agentfs {
            provision_agentfs_branch_with_obligation(&branch_id, prepare_args).await?
        } else {
            prepare_args.prepare().await.context("Failed to prepare branch workspace")?
        };
        output.branch_id = Some(branch_id.clone());

        // --- post-create hook (INSIDE the new branch, AFTER allocation) ---
        if let Some(hook) = &post_hook {
            let ctx = BranchHookEnv {
                branch_id: &branch_id,
                exec_path: Some(&output.exec_path),
                provider: &output.provider,
                task_id: output.task_branch.as_deref().or(self.task_id.as_deref()),
            };
            if let Err(err) = run_branch_hook("post-create", hook, &output.exec_path, &ctx) {
                // A failed bootstrap must not leave a half-prepared branch behind:
                // discharge the obligation by tearing the branch down.
                cleanup_created_branch(&output);
                return Err(err.context("branch post-create hook failed; branch cleaned up"));
            }
        }

        // --- run inside, or report ---
        if !self.exec.is_empty() {
            let ctx = BranchHookEnv {
                branch_id: &branch_id,
                exec_path: Some(&output.exec_path),
                provider: &output.provider,
                task_id: output.task_branch.as_deref().or(self.task_id.as_deref()),
            };
            let status = run_exec_in_branch(&self.exec, &output.exec_path, &ctx)?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
            return Ok(());
        }

        emit_branch_create_output(&output, json)
    }
}

/// Which lifecycle hook is being resolved (for error/audit messages).
#[derive(Clone, Copy)]
enum HookKind {
    PreCreate,
    PostCreate,
}

impl HookKind {
    fn provenance_key(self) -> &'static str {
        match self {
            HookKind::PreCreate => "branch.pre-create",
            HookKind::PostCreate => "branch.post-create",
        }
    }
    fn label(self) -> &'static str {
        match self {
            HookKind::PreCreate => "pre-create",
            HookKind::PostCreate => "post-create",
        }
    }
}

/// Environment exported to `[branch]` hooks and `--exec`.
struct BranchHookEnv<'a> {
    branch_id: &'a str,
    exec_path: Option<&'a Path>,
    provider: &'a str,
    task_id: Option<&'a str>,
}

/// Resolve a `[branch]` hook value, applying the security trust-tiering from
/// Configuration.md §"[branch] Section".
///
/// **Enforced here (M17 enforcement skeleton):**
/// - A flag override (`--branch-pre/post-create`) or the `AH_BRANCH_*` env var is
///   an explicit, per-invocation instruction from the running user and is
///   TRUSTED — it runs without a prompt.
/// - A config-file hook whose winning scope is `repo` or `repo-user` is
///   UNTRUSTED: it is **refused (fail-closed)** unless the running user has
///   granted consent via `AH_BRANCH_TRUST_REPO_HOOKS=1`. When consent is granted
///   the consented command text + introducing scope are recorded to the audit
///   log (provenance). Hooks from `user`/`org`/`system` (and env/flag/CLI) scope
///   are trusted.
///
/// **Deferred (documented, not implemented in M17):** the interactive consent
/// UI, persisted per-command consent records keyed by command text, sandbox
/// confinement of an untrusted `post-create` inside the active session sandbox,
/// and the third-party BYOS grant-floor refusal. See the milestone note.
fn resolve_branch_hook(
    kind: HookKind,
    flag_override: Option<&str>,
    branch_config: Option<&BranchConfig>,
    provenance: &config_core::provenance::Provenance,
) -> Result<Option<CommandHook>> {
    // 1) Explicit flag override — trusted.
    if let Some(cmd) = flag_override {
        if !cmd.trim().is_empty() {
            return Ok(Some(CommandHook::Shell(cmd.to_string())));
        }
    }
    // 2) Explicit env override — trusted.
    let env_key = match kind {
        HookKind::PreCreate => "AH_BRANCH_PRE_CREATE",
        HookKind::PostCreate => "AH_BRANCH_POST_CREATE",
    };
    if let Ok(cmd) = std::env::var(env_key) {
        if !cmd.trim().is_empty() {
            return Ok(Some(CommandHook::Shell(cmd)));
        }
    }
    // 3) Config-file hook — trust-tiered by introducing scope.
    let hook = branch_config.and_then(|b| match kind {
        HookKind::PreCreate => b.pre_create.clone(),
        HookKind::PostCreate => b.post_create.clone(),
    });
    let Some(hook) = hook else {
        return Ok(None);
    };
    if hook.is_effectively_empty() {
        return Ok(None);
    }

    let scope = provenance.winner.get(kind.provenance_key()).copied();
    let untrusted = matches!(scope, Some(Scope::Repo) | Some(Scope::RepoUser));
    if untrusted {
        let consented = std::env::var("AH_BRANCH_TRUST_REPO_HOOKS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if !consented {
            bail!(
                "refusing to run untrusted `branch.{}` hook introduced by {:?} scope \
                 (arbitrary code execution). Review the command, then re-run with \
                 AH_BRANCH_TRUST_REPO_HOOKS=1 to consent. Value: {}",
                kind.label(),
                scope.expect("checked untrusted"),
                hook.audit_repr()
            );
        }
        // Consent granted: record the consented value + provenance to the audit
        // log (the durable provenance-audit field is deferred to the consent-UI
        // milestone).
        tracing::warn!(
            target: "ah::branch::hooks",
            hook = kind.label(),
            scope = ?scope,
            command = %hook.audit_repr(),
            "consented to run repo-scope branch hook via AH_BRANCH_TRUST_REPO_HOOKS"
        );
    }
    Ok(Some(hook))
}

/// Run a `[branch]` lifecycle hook, exporting the `AH_BRANCH_*` environment.
fn run_branch_hook(
    label: &str,
    hook: &CommandHook,
    cwd: &Path,
    ctx: &BranchHookEnv<'_>,
) -> Result<()> {
    let mut command = build_hook_command(hook);
    command.current_dir(cwd);
    apply_branch_env(&mut command, ctx);
    let status = command
        .status()
        .with_context(|| format!("failed to spawn branch {label} hook"))?;
    if !status.success() {
        bail!("branch {label} hook exited with status {status}");
    }
    Ok(())
}

/// Run the `--exec` command inside the branch, inheriting stdio.
fn run_exec_in_branch(
    exec: &[String],
    exec_path: &Path,
    ctx: &BranchHookEnv<'_>,
) -> Result<std::process::ExitStatus> {
    let mut command = Command::new(&exec[0]);
    command.args(&exec[1..]);
    command.current_dir(exec_path);
    apply_branch_env(&mut command, ctx);
    command.status().with_context(|| {
        format!(
            "failed to run --exec command in branch at {}",
            exec_path.display()
        )
    })
}

fn build_hook_command(hook: &CommandHook) -> Command {
    match hook {
        CommandHook::Shell(script) => {
            if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.arg("/C").arg(script);
                c
            } else {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
                let mut c = Command::new(shell);
                c.arg("-c").arg(script);
                c
            }
        }
        CommandHook::Argv(argv) => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
    }
}

fn apply_branch_env(command: &mut Command, ctx: &BranchHookEnv<'_>) {
    command.env("AH_BRANCH_ID", ctx.branch_id);
    command.env("AH_BRANCH_PROVIDER", ctx.provider);
    if let Some(path) = ctx.exec_path {
        command.env("AH_BRANCH_EXEC_PATH", path);
    }
    if let Some(task) = ctx.task_id {
        command.env("AH_BRANCH_TASK_ID", task);
    }
}

/// Whether `ah branch create` will end up using the AgentFS provider, computed
/// without touching/mutating the filesystem so the obligation can be recorded
/// before allocation.
fn create_uses_agentfs(
    fs_snapshots: FsSnapshotsType,
    working_copy: WorkingCopyMode,
    source_dir: &Path,
) -> bool {
    let (effective, _diag) = crate::agent::workspace::resolve_workspace_prepare_fs_snapshots(
        fs_snapshots,
        working_copy,
        crate::agent::workspace::detect_best_cow_provider(source_dir),
    );
    matches!(
        effective,
        FsSnapshotsType::Agentfs
            | FsSnapshotsType::AgentfsFuse
            | FsSnapshotsType::AgentfsInterpose
            | FsSnapshotsType::AgentfsFskit
    )
}

/// Provision an AgentFS-backed branch, recording the R1/R2 obligation through
/// the M13/M16 resource-intent ledger (the `AgentfsBranch` bucket) with genuine
/// record-before-allocate ordering: the intent is committed first, then the
/// workspace is prepared inside the provision closure, and the prepared
/// `cleanup_token` (or `exec_path`) is written back as the resource identity.
///
/// NOTE: durable-ledger recording for the *non-AgentFS* providers (git/zfs/
/// btrfs) is intentionally out of M17 scope — those keep the `cleanup_token`
/// contract only. See the milestone.
async fn provision_agentfs_branch_with_obligation(
    owner_id: &str,
    prepare_args: WorkspacePrepareArgs,
) -> Result<WorkspacePrepareOutput> {
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = ResourceIntentStore::new(db.pool());
    let provider = crate::agent::branch::branch_ledger_provider();

    let out_slot: std::sync::Arc<std::sync::Mutex<Option<WorkspacePrepareOutput>>> =
        Default::default();
    let out_capture = out_slot.clone();

    crate::agent::branch::provision_branch_intent(&store, owner_id, provider, move |_intent| {
        async move {
            let output = prepare_args.prepare().await?;
            // The concrete resource handle recorded at R2: prefer the provider's
            // cleanup token, falling back to the exec path.
            let identity = output
                .cleanup_token
                .clone()
                .unwrap_or_else(|| output.exec_path.to_string_lossy().into_owned());
            *out_capture.lock().expect("output slot") = Some(output);
            Ok(identity)
        }
    })
    .await?;

    let captured = out_slot.lock().expect("output slot").take();
    captured.ok_or_else(|| anyhow::anyhow!("branch allocation did not produce a workspace output"))
}

/// Tear down a just-created branch when a post-create hook fails, using the
/// provider-specific cleanup keyed by the `cleanup_token`.
fn cleanup_created_branch(output: &WorkspacePrepareOutput) {
    let Some(token) = output.cleanup_token.as_deref() else {
        return;
    };
    if token.is_empty() {
        return;
    }
    let provider: Option<Box<dyn ah_fs_snapshots::FsSnapshotProvider>> =
        if token.starts_with("git:") {
            Some(Box::new(ah_fs_snapshots::GitProvider::new()))
        } else if token.starts_with("agentfs:") {
            Some(Box::new(ah_fs_snapshots::AgentFsProvider::new()))
        } else {
            ah_fs_snapshots::provider_for(&output.exec_path).ok()
        };
    if let Some(provider) = provider {
        if let Err(err) = provider.cleanup(token) {
            tracing::warn!(
                target: "ah::branch::hooks",
                cleanup_token = token,
                error = %err,
                "failed to clean up branch after post-create hook failure"
            );
        }
    }
}

/// Emit the `ah branch create` machine/human contract (byte-compatible with the
/// removed `ah agent workspace prepare --json`, plus `branch_id`).
fn emit_branch_create_output(output: &WorkspacePrepareOutput, json: bool) -> Result<()> {
    if json {
        writeln!(io::stdout(), "{}", serde_json::to_string(output)?)?;
    } else {
        writeln!(
            io::stdout(),
            "Prepared workspace at: {}",
            output.exec_path.display()
        )?;
        writeln!(
            io::stdout(),
            "Branch ID: {}",
            output.branch_id.as_deref().unwrap_or("-")
        )?;
        writeln!(io::stdout(), "Working copy mode: {}", output.working_copy)?;
        writeln!(io::stdout(), "Provider: {}", output.provider)?;
        match output.cleanup_token.as_deref() {
            Some(token) => writeln!(io::stdout(), "Cleanup token: {token}")?,
            None => writeln!(io::stdout(), "Cleanup token: (none)")?,
        }
        if let Some(branch) = output.task_branch.as_deref() {
            writeln!(io::stdout(), "Task branch: {branch}")?;
        }
    }
    Ok(())
}

impl RestBranchShowArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().get_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("{} {}", response.id, response.workspace_path))
        }
    }
}

impl RestBranchDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().delete_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("deleted {}", response.id))
        }
    }
}

impl RestBranchDiffArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().diff_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout(response.diff)
        }
    }
}

impl RestBranchFileArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let raw = target
            .get_raw(&format!(
                "/api/v1/branches/{}/files/{}",
                self.branch_id,
                encode_path_segment_path(&self.path)
            ))
            .await?;
        if json_output {
            let text = String::from_utf8(raw.bytes.clone()).ok();
            print_json(&json!({
                "branchId": self.branch_id,
                "path": self.path,
                "status": raw.status.as_u16(),
                "contentType": raw.content_type,
                "sizeBytes": raw.bytes.len(),
                "text": text,
            }))
        } else {
            write_stdout(String::from_utf8_lossy(&raw.bytes))
        }
    }
}

impl RestBranchShareArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let expires = self.expires.unwrap_or_else(|| "24h".to_string());
        validate_duration_hint(&expires)?;
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_agentfs_share(&CreateAgentFsShareRequest {
                identifier: self.branch_id,
                scope: "branch".to_string(),
                ttl: expires,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            let _ = self.token;
            write_stdout_line(response.url)
        }
    }
}

fn validate_duration_hint(value: &str) -> Result<()> {
    let value = value.trim();
    let split_at = value.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(value.len());
    let (amount, unit) = value.split_at(split_at);
    if amount.is_empty() || amount.parse::<u64>().ok().filter(|amount| *amount > 0).is_none() {
        bail!("--expires must be a positive duration such as 30s, 15m, 2h, or 1d");
    }
    if !matches!(
        unit,
        "" | "s"
            | "sec"
            | "secs"
            | "m"
            | "min"
            | "mins"
            | "h"
            | "hr"
            | "hrs"
            | "d"
            | "day"
            | "days"
    ) {
        bail!("--expires uses an unsupported unit; use s, m, h, or d");
    }
    Ok(())
}
