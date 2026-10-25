// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User-facing `ah agent branch` command family.
//!
//! Provides interactive porcelain for creating, entering, listing, and deleting
//! AgentHarborFS branches. This is a higher-level interface on top of the low-level
//! `ah agent fs branch` plumbing commands.

use super::agentharborfs_helpers::{self, BranchInfo};
use super::fuzzy_select::{FuzzySelectItem, fuzzy_select};
use crate::tui::FsSnapshotsType;
use ah_local_db::resource_intents::ResourceProvider as LedgerProvider;
use ah_local_db::{Database, ResourceIntent, ResourceIntentPlan, ResourceIntentStore};
use anyhow::Result;
use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Interactive AgentHarborFS branch management.
///
/// Create, enter, list, and delete AgentHarborFS filesystem branches.
/// When invoked without a subcommand, opens an interactive fuzzy selector
/// to choose and enter an existing branch.
///
/// Branches provide isolated filesystem views (copy-on-write overlays) for
/// agent coding sessions. They are stackable with `ah sandbox` — enter
/// a branch first, then launch a sandbox inside the branch shell for full
/// process + filesystem isolation.
#[derive(Args, Clone)]
pub struct BranchArgs {
    #[command(subcommand)]
    pub command: Option<BranchSubcommands>,

    /// AgentHarborFS mount point (default: $XDG_RUNTIME_DIR/agentharborfs)
    #[arg(long, global = true)]
    pub mount: Option<PathBuf>,
}

#[derive(Subcommand, Clone)]
pub enum BranchSubcommands {
    /// Create a new branch and optionally enter it
    Create(BranchCreateArgs),
    /// Enter an existing branch (interactive fuzzy select if no ID given)
    Enter(BranchEnterArgs),
    /// List active branches
    List(BranchListArgs),
    /// Delete a branch and reclaim its storage
    Delete(BranchDeleteArgs),
}

#[derive(Args, Clone)]
pub struct BranchCreateArgs {
    /// Snapshot ID to create branch from (if omitted, uses the latest snapshot)
    #[arg(value_name = "SNAPSHOT_ID")]
    pub snapshot_id: Option<String>,

    /// Human-readable name for the branch
    #[arg(short, long)]
    pub name: Option<String>,

    /// Filesystem snapshot provider (for --dry-run detection)
    #[arg(long, value_enum)]
    pub fs_snapshots: Option<FsSnapshotsType>,

    /// Report what kind of snapshot would be created without actually creating anything
    #[arg(long)]
    pub dry_run: bool,

    /// Don't enter the branch after creating it
    #[arg(long)]
    pub no_enter: bool,

    /// Command to run inside the branch (default: $SHELL)
    #[arg(long = "command", num_args = 1..)]
    pub shell_command: Option<Vec<String>>,
}

#[derive(Args, Clone)]
pub struct BranchEnterArgs {
    /// Branch ID or name (opens interactive fuzzy selector if omitted)
    #[arg(value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Command to run inside the branch (default: $SHELL)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Clone)]
pub struct BranchListArgs {
    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone)]
pub struct BranchDeleteArgs {
    /// Branch ID or name (opens interactive fuzzy selector if omitted)
    #[arg(value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Force deletion even if branch has bound processes
    #[arg(short = 'f', long)]
    pub force: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

impl BranchArgs {
    pub async fn run(self, _fs_snapshots: Option<FsSnapshotsType>) -> Result<()> {
        match self.command {
            None => {
                // Default: fuzzy-select and enter
                enter_branch(self.mount, None, vec![]).await
            }
            Some(BranchSubcommands::Create(args)) => create_branch(self.mount, args).await,
            Some(BranchSubcommands::Enter(args)) => {
                enter_branch(self.mount, args.branch, args.command).await
            }
            Some(BranchSubcommands::List(args)) => list_branches(self.mount, args).await,
            Some(BranchSubcommands::Delete(args)) => delete_branch(self.mount, args).await,
        }
    }
}

/// Get the user's preferred shell.
fn default_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
}

/// Build the command to execute when entering a branch.
fn resolve_command(command: &[String]) -> Vec<String> {
    if command.is_empty() {
        vec![default_shell()]
    } else {
        command.to_vec()
    }
}

/// Convert branch list to fuzzy select items.
fn branches_to_items(branches: &[BranchInfo]) -> Vec<FuzzySelectItem> {
    branches
        .iter()
        .map(|b| FuzzySelectItem {
            id: b.id.clone(),
            label: b.name.clone().unwrap_or_else(|| b.id.clone()),
            detail: if b.name.is_some() {
                Some(format!("id: {}", b.id))
            } else {
                None
            },
        })
        .collect()
}

/// Interactively select a branch using fuzzy matching.
async fn select_branch(mount: Option<PathBuf>) -> Result<Option<BranchInfo>> {
    let branches = agentharborfs_helpers::fetch_branch_list(mount).await?;
    if branches.is_empty() {
        tracing::info!(target: "ah-cli", "No branches found");
        return Ok(None);
    }

    let items = branches_to_items(&branches);
    let selected = fuzzy_select("Select branch", items)?;

    match selected {
        Some(item) => {
            // Find the matching branch info
            Ok(branches.into_iter().find(|b| b.id == item.id))
        }
        None => Ok(None),
    }
}

/// Resolve a branch argument: if provided, look it up; otherwise fuzzy-select.
async fn resolve_branch(
    mount: Option<PathBuf>,
    branch_arg: Option<String>,
) -> Result<Option<BranchInfo>> {
    match branch_arg {
        Some(ref arg) => {
            // User provided a branch ID or name — look it up
            let branches = agentharborfs_helpers::fetch_branch_list(mount).await?;
            let found =
                branches.into_iter().find(|b| b.id == *arg || b.name.as_deref() == Some(arg));
            if found.is_none() {
                return Err(anyhow::anyhow!("Branch '{}' not found", arg));
            }
            Ok(found)
        }
        None => select_branch(mount).await,
    }
}

// --- Resource-intent ledger wiring (Task-Resource-Management M13, §R1–R3) ---

/// The resource-ledger provider that owns *logical* AgentHarborFS branches
/// (Task-Resource-Management M16).
///
/// Crucially this is the dedicated `AgentHarborFsBranch` bucket, **not** the
/// FSKit/FUSE substrate bucket. A logical branch (`<mount>/branches/<id>`) is
/// created over the control transport and is NOT visible to the path-based
/// FSKit/FUSE inventories; recording its obligation under those buckets left it
/// permanently unmatched → reaped past salvage → `confirm_absent` trivially true
/// → falsely discharged while the branch still lived (the exact M13 bug). The
/// `AgentHarborFsBranch` bucket is instead matched by the control-transport
/// `AgentHarborFsBranchProvider`, so the obligation is renewed every scan and only
/// discharged once the branch is actually gone.
pub(crate) fn branch_ledger_provider() -> LedgerProvider {
    LedgerProvider::AgentHarborFsBranch
}

/// Mint a fresh ownership-root id for a new branch. The id is embeddable in a
/// substrate name (`[A-Za-z0-9_.-]`) so it survives the R3 round-trip.
pub(crate) fn new_branch_owner_id() -> String {
    format!("branch-{}", uuid::Uuid::new_v4())
}

/// The branch-name marker that carries the owning-branch id (R3.1 owner stamp).
/// The AgentHarborFS proto `BranchInfo` has no dedicated owner/label field, so — until
/// one is added — the owning-branch id is stamped into (and parsed back out of)
/// the branch *name*: `ah-owner=<owner_id>[;<user-name>]`.
const BRANCH_OWNER_MARKER: &str = "ah-owner=";

/// Stamp the owning-branch id into the branch name so the control-transport
/// [`AgentHarborFsBranchProvider`] inventory can recover ownership (R3.1). Preserves
/// any user-supplied name after a `;` separator.
pub(crate) fn stamp_owner_in_name(owner_id: &str, user_name: Option<&str>) -> String {
    match user_name {
        Some(name) if !name.is_empty() => format!("{BRANCH_OWNER_MARKER}{owner_id};{name}"),
        _ => format!("{BRANCH_OWNER_MARKER}{owner_id}"),
    }
}

/// Recover the owning-branch id from a stamped branch name (R3.1), if present.
pub(crate) fn parse_owner_from_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix(BRANCH_OWNER_MARKER)?;
    let owner = rest.split(';').next().unwrap_or("");
    if owner.is_empty() {
        None
    } else {
        Some(owner.to_string())
    }
}

/// Recover the user-facing display name from a stamped branch name (the portion
/// after the owner marker), or `None` when the branch carries only the stamp.
pub(crate) fn display_name_from_stamp(name: &str) -> Option<String> {
    match name.strip_prefix(BRANCH_OWNER_MARKER) {
        Some(rest) => match rest.split_once(';') {
            Some((_owner, user)) if !user.is_empty() => Some(user.to_string()),
            _ => None,
        },
        None => Some(name.to_string()),
    }
}

/// Open the local resource-intent ledger (the same default DB the daemon
/// reconciler/reaper uses). Recording the obligation is a precondition for
/// allocation (R1), so a failure to reach the ledger is fatal rather than
/// silently skipped.
pub(crate) async fn open_branch_intent_db() -> Result<Database> {
    Database::open_daemon_default()
        .await
        .map_err(|e| anyhow::anyhow!("failed to open resource-intent ledger: {e}"))
}

/// **R1 + R2.** Record the branch's cleanup obligation in the ledger *before*
/// the snapshot/mount is allocated, then record the concrete resource handle
/// once allocation succeeds.
///
/// The intent row is durably committed (`state=creating`, carrying the
/// owning-branch id + provider + planned name) **before** `allocate` runs, so a
/// crash between intent-write and allocation leaves a reap-eligible intent,
/// never a silent orphan. `allocate` performs the real substrate allocation and
/// returns the concrete resource identity (the AgentHarborFS branch id), which is
/// written back to the intent (R2). Idempotent by token via
/// [`ResourceIntentStore::provision`].
pub(crate) async fn provision_branch_intent<F, Fut>(
    store: &ResourceIntentStore,
    owner_id: &str,
    provider: LedgerProvider,
    allocate: F,
) -> Result<ResourceIntent>
where
    F: FnOnce(ResourceIntent) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    // Branch-before-resource: commit the ownership root first.
    store.ensure_branch(owner_id).await?;
    let plan = ResourceIntentPlan {
        branch_id: owner_id.to_string(),
        provider,
        resource_kind: "mount".to_string(),
        // The planned name carries the owning-branch id (R3.1) so the
        // reconciler can associate a discovered resource with this intent.
        planned_name: format!("agentharborfs-branch-{owner_id}"),
        idempotency_token: format!("agentharborfs-branch:{owner_id}"),
    };
    let intent = store
        .provision(&plan, move |intent| async move {
            // Preserve the full anyhow source chain (`{:#}`), not just the top
            // context (`to_string()`). Otherwise a provider failure like
            // "…: this AgentHarborFS session owns process-local resources and cannot
            // be handed off" is flattened to the bare top context and surfaces
            // as an opaque "Generic database error: Failed to transfer …",
            // masking the real cause.
            allocate(intent)
                .await
                .map_err(|e| ah_local_db::Error::generic(format!("{e:#}")))
        })
        .await?;
    Ok(intent)
}

/// **R2 confirm-before-terminal.** Advance the intent to `terminating`, run the
/// provider delete + a list-back confirmation via `delete_and_confirm_gone`
/// (which returns whether the resource is actually gone), and only mark the
/// intent `terminated` once the resource is confirmed absent. If it still
/// lists, the intent is left non-terminal so the reconciler/reaper retries.
/// Returns whether the resource was confirmed gone.
async fn terminate_branch_intent<F, Fut>(
    store: &ResourceIntentStore,
    intent_id: &str,
    delete_and_confirm_gone: F,
) -> Result<bool>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    store.mark_terminating(intent_id).await?;
    let gone = delete_and_confirm_gone().await?;
    if gone {
        // Terminal state is an observation, never an intention.
        store.mark_terminated(intent_id, true).await?;
    } else {
        tracing::warn!(target: "ah-cli",
            "branch resource for intent {} not confirmed gone after delete; \
             leaving intent non-terminal for the reaper to retry",
            intent_id
        );
    }
    Ok(gone)
}

/// Find the active intent whose recorded handle is `branch_id` (the AgentHarborFS
/// branch id written back at R2), if any.
async fn find_branch_intent(
    store: &ResourceIntentStore,
    provider: LedgerProvider,
    branch_id: &str,
) -> Result<Option<ResourceIntent>> {
    let active = store.list_active(provider).await?;
    Ok(active.into_iter().find(|i| i.resource_identity.as_deref() == Some(branch_id)))
}

/// List-back check: is `branch_id` still present in the mount's branch listing?
async fn branch_still_present(mount: Option<PathBuf>, branch_id: &str) -> Result<bool> {
    let branches = agentharborfs_helpers::fetch_branch_list(mount).await?;
    Ok(branches.iter().any(|b| b.id == branch_id))
}

async fn create_branch(mount: Option<PathBuf>, args: BranchCreateArgs) -> Result<()> {
    // --dry-run: report provider info without creating anything
    if args.dry_run {
        let cwd = std::env::current_dir()?;
        let provider = ah_fs_snapshots::provider_for(&cwd)?;
        let caps = provider.detect_capabilities(&cwd);

        #[allow(clippy::disallowed_methods)]
        {
            println!("Dry-run: snapshot provider detection for {}", cwd.display());
            println!("  Provider: {:?}", caps.kind);
            println!("  Capability score: {}", caps.score);
            println!(
                "  Supports CoW overlay: {}",
                if caps.supports_cow_overlay {
                    "yes"
                } else {
                    "no"
                }
            );
            for note in &caps.notes {
                println!("  Note: {}", note);
            }
        }
        return Ok(());
    }

    // Resolve snapshot ID
    let snapshot_id = match args.snapshot_id {
        Some(id) => id,
        None => {
            // List snapshots and use the most recent one
            let snapshots = fetch_snapshot_list(mount.clone()).await?;
            if snapshots.is_empty() {
                return Err(anyhow::anyhow!(
                    "No snapshots found. Create a snapshot first with `ah agent fs snapshot`"
                ));
            }
            let latest = &snapshots[snapshots.len() - 1];
            tracing::info!(target: "ah-cli",
                "Using latest snapshot: {} {}",
                latest.0,
                latest.1.as_deref().unwrap_or("")
            );
            latest.0.clone()
        }
    };

    // R1: record the branch's cleanup obligation in the resource-intent ledger
    // BEFORE allocating the mount, so a crash between intent-write and
    // allocation leaves a reap-eligible intent instead of a silent orphan. The
    // allocation itself (the control-transport branch create) runs strictly
    // inside the `provision` closure, after the durable intent commit.
    let db = open_branch_intent_db().await?;
    let store = ResourceIntentStore::new(db.pool());
    let owner_id = new_branch_owner_id();
    let provider = branch_ledger_provider();

    let name_slot: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
    let name_out = name_slot.clone();
    let mount_alloc = mount.clone();
    // R3.1 owner stamp: the AgentHarborFS proto BranchInfo has no owner field, so the
    // owning-branch id rides in the branch *name* (`ah-owner=<owner>;<user>`),
    // which the control-transport `AgentHarborFsBranchProvider` inventory parses back
    // out so the reconciler can match a branch SUBSTRATE by owning-branch id.
    let stamped_name = stamp_owner_in_name(&owner_id, args.name.as_deref());
    let snapshot_for_alloc = snapshot_id.clone();
    let intent = provision_branch_intent(&store, &owner_id, provider, move |_intent| async move {
        let (branch_id, branch_name) =
            create_branch_via_transport(mount_alloc, &snapshot_for_alloc, Some(stamped_name))
                .await?;
        *name_out.lock().expect("name slot") = branch_name;
        // R2: the AgentHarborFS branch id is the concrete resource handle.
        Ok(branch_id)
    })
    .await?;

    let branch_id = intent
        .resource_identity
        .clone()
        .ok_or_else(|| anyhow::anyhow!("branch allocation did not yield a resource identity"))?;
    // Strip the owner stamp for display so the user sees their own name (or the
    // branch id) rather than the internal `ah-owner=…` marker.
    let branch_name = name_slot
        .lock()
        .expect("name slot")
        .clone()
        .and_then(|n| display_name_from_stamp(&n));

    let display_name = branch_name.as_deref().unwrap_or(&branch_id);
    tracing::info!(target: "ah-cli", "Created branch: {}", display_name);
    if branch_name.is_some() {
        tracing::info!(target: "ah-cli", "  Branch ID: {}", branch_id);
    }

    if args.no_enter {
        return Ok(());
    }

    // Enter the branch
    let command = args.shell_command.unwrap_or_else(|| vec![default_shell()]);
    spawn_in_branch(mount, &branch_id, &command)
}

async fn enter_branch(
    mount: Option<PathBuf>,
    branch_arg: Option<String>,
    command: Vec<String>,
) -> Result<()> {
    let branch = resolve_branch(mount.clone(), branch_arg).await?;
    let branch = match branch {
        Some(b) => b,
        None => return Ok(()), // User cancelled
    };

    let command = resolve_command(&command);
    spawn_in_branch(mount, &branch.id, &command)
}

fn spawn_in_branch(mount: Option<PathBuf>, branch_id: &str, command: &[String]) -> Result<()> {
    let mount_point = agentharborfs_helpers::get_mount_point(mount);
    let branch_path = agentharborfs_helpers::resolve_branch_path(&mount_point, branch_id)?;

    let program = &command[0];
    let args = if command.len() > 1 {
        &command[1..]
    } else {
        &[]
    };

    tracing::info!(target: "ah-cli",
        "Entering branch {} at {}",
        branch_id,
        branch_path.display()
    );

    let status = std::process::Command::new(program)
        .args(args)
        .current_dir(&branch_path)
        .env("AH_BRANCH_ID", branch_id)
        .status()
        .map_err(|e| anyhow::anyhow!("failed to execute '{}': {}", program, e))?;

    if status.success() {
        Ok(())
    } else {
        let code = status.code().unwrap_or(1);
        std::process::exit(code);
    }
}

async fn list_branches(mount: Option<PathBuf>, args: BranchListArgs) -> Result<()> {
    let branches = agentharborfs_helpers::fetch_branch_list(mount).await?;

    if args.json {
        let json: Vec<serde_json::Value> = branches
            .iter()
            .map(|b| {
                serde_json::json!({
                    "id": b.id,
                    "name": b.name,
                })
            })
            .collect();
        #[allow(clippy::disallowed_methods)]
        {
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
    } else if branches.is_empty() {
        tracing::info!(target: "ah-cli", "No branches found");
    } else {
        tracing::info!(target: "ah-cli", "Branches:");
        for branch in &branches {
            let name = branch.name.as_deref().unwrap_or("-");
            tracing::info!(target: "ah-cli", "  {}\t{}", branch.id, name);
        }
    }

    Ok(())
}

async fn delete_branch(mount: Option<PathBuf>, args: BranchDeleteArgs) -> Result<()> {
    let branch = resolve_branch(mount.clone(), args.branch).await?;
    let branch = match branch {
        Some(b) => b,
        None => return Ok(()), // User cancelled
    };

    // Confirmation prompt
    if !args.yes {
        let display_name = branch.name.as_deref().unwrap_or(&branch.id);
        #[allow(clippy::disallowed_methods)]
        {
            eprint!(
                "Delete branch '{}'? This cannot be undone. [y/N] ",
                display_name
            );
            std::io::Write::flush(&mut std::io::stderr())?;
        }

        let mut response = String::new();
        std::io::stdin().read_line(&mut response)?;
        let response = response.trim().to_lowercase();
        if !response.starts_with('y') {
            tracing::info!(target: "ah-cli", "Cancelled");
            return Ok(());
        }
    }

    // R2 confirm-before-terminal: move the intent to `terminating`, run the
    // provider delete, and only mark it terminated after a list-back confirms
    // the mount is actually gone. If no obligation was recorded (e.g. a branch
    // created before M13), fall back to a plain delete.
    let db = open_branch_intent_db().await?;
    let store = ResourceIntentStore::new(db.pool());
    let provider = branch_ledger_provider();
    let intent = find_branch_intent(&store, provider, &branch.id).await?;

    let bytes_slot = std::sync::Arc::new(std::sync::Mutex::new(0u64));
    let force = args.force;
    match &intent {
        Some(intent) => {
            let bytes_out = bytes_slot.clone();
            let mount_del = mount.clone();
            let mount_confirm = mount.clone();
            let branch_id = branch.id.clone();
            terminate_branch_intent(&store, &intent.id, move || async move {
                let bytes = delete_branch_via_transport(mount_del, &branch_id, force).await?;
                *bytes_out.lock().expect("bytes slot") = bytes;
                // List-back: the delete call returning is not evidence; only an
                // inventory that no longer shows the branch confirms it gone.
                let gone = !branch_still_present(mount_confirm, &branch_id).await?;
                Ok(gone)
            })
            .await?;
        }
        None => {
            tracing::warn!(target: "ah-cli",
                "no resource-intent obligation recorded for branch {}; deleting without ledger update",
                branch.id
            );
            let bytes = delete_branch_via_transport(mount, &branch.id, force).await?;
            *bytes_slot.lock().expect("bytes slot") = bytes;
        }
    }
    let bytes_reclaimed = *bytes_slot.lock().expect("bytes slot");

    let display_name = branch.name.as_deref().unwrap_or(&branch.id);
    tracing::info!(target: "ah-cli", "Deleted branch: {}", display_name);
    if bytes_reclaimed > 0 {
        let reclaimed = format_bytes(bytes_reclaimed);
        tracing::info!(target: "ah-cli", "  Reclaimed: {}", reclaimed);
    }

    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} bytes", bytes)
    }
}

// --- Transport helpers (delegate to low-level control protocol) ---

/// Fetch list of snapshots via control transport.
async fn fetch_snapshot_list(mount: Option<PathBuf>) -> Result<Vec<(String, Option<String>)>> {
    use crate::transport::{ControlTransport, build_snapshot_list_request, send_control_request};

    let mount_point = agentharborfs_helpers::get_mount_point(mount);
    agentharborfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_snapshot_list_request();

    match send_control_request(transport, request).await {
        Ok(agentharborfs_proto::Response::SnapshotList(list)) => {
            let snapshots = list
                .snapshots
                .into_iter()
                .map(|s| {
                    let id = String::from_utf8_lossy(&s.id).into_owned();
                    let name = s.name.map(|n| String::from_utf8_lossy(&n).into_owned());
                    (id, name)
                })
                .collect();
            Ok(snapshots)
        }
        Ok(agentharborfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "snapshot_list failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

/// Create a branch via control transport. Returns (branch_id, branch_name).
async fn create_branch_via_transport(
    mount: Option<PathBuf>,
    snapshot_id: &str,
    name: Option<String>,
) -> Result<(String, Option<String>)> {
    use crate::transport::{ControlTransport, build_branch_create_request, send_control_request};

    let mount_point = agentharborfs_helpers::get_mount_point(mount);
    agentharborfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_branch_create_request(snapshot_id.to_string(), name);

    match send_control_request(transport, request).await {
        Ok(agentharborfs_proto::Response::BranchCreate(resp)) => {
            let branch_id = String::from_utf8_lossy(&resp.branch.id).into_owned();
            let branch_name = resp.branch.name.map(|n| String::from_utf8_lossy(&n).into_owned());
            Ok((branch_id, branch_name))
        }
        Ok(agentharborfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "branch_create failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

/// Delete a branch via control transport. Returns bytes reclaimed.
async fn delete_branch_via_transport(
    mount: Option<PathBuf>,
    branch_id: &str,
    force: bool,
) -> Result<u64> {
    use crate::transport::{ControlTransport, build_branch_delete_request, send_control_request};

    let mount_point = agentharborfs_helpers::get_mount_point(mount);
    agentharborfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_branch_delete_request(branch_id.to_string(), force);

    match send_control_request(transport, request).await {
        Ok(agentharborfs_proto::Response::BranchDelete(resp)) => Ok(resp.bytes_reclaimed),
        Ok(agentharborfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "branch_delete failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

// --- Control-transport `BranchControl` (Task-Resource-Management M16) --------

/// A control-transport-backed [`BranchControl`](ah_fs_snapshots::resource_provider::BranchControl)
/// so the shared reconciler in `ah-fs-snapshots` can list/delete *logical*
/// AgentHarborFS branches without depending on `ah-cli` (dependency inversion — the
/// transport client lives here). Injected into the daemon reconciler via
/// [`ah_fs_snapshots::reestablish::spawn_local_reconciler`].
pub struct TransportBranchControl {
    mount: Option<PathBuf>,
}

impl TransportBranchControl {
    /// Create a control over `mount` (or the default mount when `None`).
    pub fn new(mount: Option<PathBuf>) -> Self {
        Self { mount }
    }
}

#[async_trait::async_trait]
impl ah_fs_snapshots::resource_provider::BranchControl for TransportBranchControl {
    async fn list(
        &self,
    ) -> ah_fs_snapshots::Result<Vec<ah_fs_snapshots::resource_provider::BranchListEntry>> {
        use ah_fs_snapshots::resource_provider::BranchListEntry;
        // Inventory gracefully: a host with no mounted AgentHarborFS control plane has
        // no logical branches to reconcile, exactly like the other providers.
        match agentharborfs_helpers::fetch_branch_list(self.mount.clone()).await {
            Ok(branches) => Ok(branches
                .into_iter()
                .map(|b| BranchListEntry {
                    id: b.id,
                    owner: b.name.as_deref().and_then(parse_owner_from_name),
                })
                .collect()),
            Err(_) => Ok(Vec::new()),
        }
    }

    async fn delete(&self, id: &str) -> ah_fs_snapshots::Result<()> {
        delete_branch_via_transport(self.mount.clone(), id, true)
            .await
            .map(|_| ())
            .map_err(|e| ah_fs_snapshots::Error::snapshot_cleanup(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    //! Task-Resource-Management M13 verification: `ah branch` threads its
    //! snapshot/mount lifecycle through the resource-intent ledger + the shared
    //! reconciler/reaper (R1–R3).
    use super::*;
    use ah_local_db::ResourceIntentState;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, SystemTime};

    /// R1: `ah branch create` writes the provision intent to the ledger BEFORE
    /// the fs-snapshots allocation runs. We drive the exact helper `create_branch`
    /// uses (`provision_branch_intent`) with an allocation closure that (a)
    /// asserts the intent row is already durably present when it runs, then (b)
    /// simulates a crash by erroring before returning an identity. The durable
    /// `creating` intent must survive with no identity and be reap-eligible.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_branch_create_persists_intent_before_allocation() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let owner = "branch-crash";
        let provider = branch_ledger_provider();
        let token = format!("agentharborfs-branch:{owner}");

        let allocated = Arc::new(AtomicBool::new(false));
        let allocated_c = allocated.clone();
        let pool = db.pool().clone();
        let token_c = token.clone();

        let result = provision_branch_intent(&store, owner, provider, move |_intent| async move {
            allocated_c.store(true, Ordering::SeqCst);
            // The intent must already be committed by the time allocation runs.
            let inner = ResourceIntentStore::new(&pool);
            let existing =
                inner.get_by_token(&token_c).await.map_err(|e| anyhow::anyhow!(e.to_string()))?;
            assert!(
                existing.is_some(),
                "R1 violated: intent must be committed BEFORE allocation runs"
            );
            // Simulate a crash between intent-write and completion.
            Err(anyhow::anyhow!("simulated crash during branch allocation"))
        })
        .await;

        assert!(
            result.is_err(),
            "the simulated allocation crash must propagate"
        );
        assert!(
            allocated.load(Ordering::SeqCst),
            "allocation was attempted (proving the intent preceded it)"
        );

        // The obligation survives the crash: a durable `creating` intent, no
        // identity, present in the reconciler's active working set.
        let recovered = store
            .get_by_token(&token)
            .await
            .expect("query")
            .expect("durable creating intent must survive the crash (no silent orphan)");
        assert_eq!(recovered.state, ResourceIntentState::Creating);
        assert!(
            recovered.resource_identity.is_none(),
            "no identity should be recorded when allocation crashed"
        );
        let active = store.list_active(provider).await.expect("list_active");
        assert!(
            active.iter().any(|i| i.id == recovered.id),
            "the crashed-create intent must be reap-eligible (in list_active)"
        );
    }

    /// R2 confirm-before-terminal: `ah branch delete` only marks the intent
    /// terminated after a provider list-back confirms the mount is gone. A
    /// delete whose list-back still shows the resource keeps the intent in
    /// `terminating` (so the reaper retries); a confirmed-gone delete reaches
    /// `terminated`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_branch_delete_confirms_gone_before_terminal() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let provider = branch_ledger_provider();

        // Seed a running branch intent exactly as create does.
        let intent = provision_branch_intent(&store, "branch-del", provider, |_i| async {
            Ok("mount-del".to_string())
        })
        .await
        .expect("provision");
        assert_eq!(intent.state, ResourceIntentState::Running);

        // Case A: the list-back STILL shows the resource -> not terminal.
        let gone = terminate_branch_intent(&store, &intent.id, || async { Ok(false) })
            .await
            .expect("terminate (still present)");
        assert!(!gone);
        let still = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(
            still.state,
            ResourceIntentState::Terminating,
            "intent must NOT be terminal while the resource still lists (reaper retries)"
        );

        // Case B: the list-back confirms it gone -> terminal.
        let gone = terminate_branch_intent(&store, &intent.id, || async { Ok(true) })
            .await
            .expect("terminate (confirmed gone)");
        assert!(gone);
        let done = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(
            done.state,
            ResourceIntentState::Terminated,
            "intent reaches terminal only after the resource is confirmed gone"
        );
    }

    // ---- Fake fs-snapshots provider for the shared-loop reap test (R3) ----

    use ah_fs_snapshots::reconciler::{ReconcileConfig, Reconciler};
    use ah_fs_snapshots::resource_provider::{
        DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, RecoverOutcome,
        ResourceHandle, ResourcePlan, ResourceProvider as FsResourceProvider, ResourceProviderKind,
    };

    /// The fs-snapshots provider kind that maps to `branch_ledger_provider()`
    /// (the dedicated logical-branch bucket, M16).
    fn fake_kind() -> ResourceProviderKind {
        ResourceProviderKind::AgentHarborFsBranch
    }

    fn disc(
        identity: &str,
        branch: Option<&str>,
        dep: Option<&str>,
        ct: Option<SystemTime>,
    ) -> DiscoveredResource {
        DiscoveredResource {
            kind: fake_kind(),
            resource_kind: "mount".to_string(),
            identity: identity.to_string(),
            owning_branch_id: branch.map(str::to_string),
            deployment_id: dep.map(str::to_string),
            lease_id: None,
            lease_expires_at: None,
            creation_time: ct,
            teardown_rank: 0,
        }
    }

    #[derive(Clone)]
    struct FakeHandle {
        inventory: Arc<Mutex<Vec<DiscoveredResource>>>,
        destroy_calls: Arc<Mutex<Vec<String>>>,
    }

    impl FakeHandle {
        fn new(inv: Vec<DiscoveredResource>) -> Self {
            Self {
                inventory: Arc::new(Mutex::new(inv)),
                destroy_calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn destroyed(&self) -> Vec<String> {
            self.destroy_calls.lock().unwrap().clone()
        }
    }

    struct FakeBranchProvider {
        kind: ResourceProviderKind,
        handle: FakeHandle,
    }

    #[async_trait::async_trait]
    impl FsResourceProvider for FakeBranchProvider {
        fn kind(&self) -> ResourceProviderKind {
            self.kind
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: self.kind,
                resource_kind: "mount".to_string(),
                planned_name: format!("agentharborfs-branch-{branch_id}"),
                idempotency_token: format!("agentharborfs-branch:{branch_id}"),
            }
        }
        async fn create(
            &self,
            plan: &ResourcePlan,
            owner: &OwnerTags,
        ) -> ah_fs_snapshots::Result<ResourceHandle> {
            Ok(ResourceHandle {
                kind: self.kind,
                resource_kind: "mount".to_string(),
                identity: plan.planned_name.clone(),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            })
        }
        async fn inventory(
            &self,
            _deployment_id: &str,
        ) -> ah_fs_snapshots::Result<Vec<DiscoveredResource>> {
            Ok(self.handle.inventory.lock().unwrap().clone())
        }
        async fn destroy(
            &self,
            target: &DiscoveredResource,
        ) -> ah_fs_snapshots::Result<DestroyOutcome> {
            self.handle.destroy_calls.lock().unwrap().push(target.identity.clone());
            let mut inv = self.handle.inventory.lock().unwrap();
            let before = inv.len();
            inv.retain(|r| r.identity != target.identity);
            Ok(if inv.len() < before {
                DestroyOutcome::Destroyed
            } else {
                DestroyOutcome::AlreadyGone
            })
        }
        async fn health(&self) -> ProviderHealth {
            ProviderHealth::Ok
        }
        async fn recover(&self) -> ah_fs_snapshots::Result<RecoverOutcome> {
            Ok(RecoverOutcome::NotSupported)
        }
    }

    /// R3: a branch resource that is self-describing (owning-branch id +
    /// `ah-owner`) but whose intent was never committed (simulated creator
    /// crash) is adopted+reaped by the SAME reconciler/reaper entrypoint that
    /// handles session orphans — no branch-specific reaper. A live, intent-backed
    /// branch (seeded through the very R1/R2 helper `ah branch create` uses) is
    /// left untouched.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_orphaned_branch_resource_reaped_by_shared_loop() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let dep = "dep-branch-test";

        // A live, intent-backed branch — seeded via the production R1/R2 helper.
        provision_branch_intent(
            &store,
            "branch-live",
            branch_ledger_provider(),
            |_i| async { Ok("mount-live".to_string()) },
        )
        .await
        .expect("provision live branch");

        let now = SystemTime::now();
        let old = Some(now - Duration::from_secs(7200)); // past the age guard
        let handle = FakeHandle::new(vec![
            // Intent-backed live branch resource (must be untouched).
            disc("mount-live", Some("branch-live"), Some(dep), old),
            // A branch orphan: self-describing (owning-branch id + ah-owner), but
            // no intent — the create-then-crash orphan.
            disc("mount-orphan", Some("branch-orphan"), Some(dep), old),
        ]);
        let providers: Vec<Box<dyn FsResourceProvider>> = vec![Box::new(FakeBranchProvider {
            kind: fake_kind(),
            handle: handle.clone(),
        })];
        let reconciler = Reconciler::new(ReconcileConfig::new(dep));

        // Scan 1: the orphan is seen for the FIRST time -> never destroyed.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 1");
        assert!(
            handle.destroyed().is_empty(),
            "no branch resource destroyed on first sight"
        );

        // Scan 2: the orphan (2 scans + old enough) is reaped by the shared loop.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("scan 2");
        assert_eq!(
            handle.destroyed(),
            vec!["mount-orphan".to_string()],
            "the shared reconciler/reaper reaps the branch orphan (no branch-specific path); \
             the intent-backed live branch is untouched"
        );

        // The live branch intent survived and is still running (adopted).
        let live = store.list_for_branch("branch-live").await.expect("list");
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].state, ResourceIntentState::Running);
    }

    // ---- M16: control-transport branch provider + owner-stamp matching ----

    use ah_fs_snapshots::resource_provider::{
        AgentHarborFsBranchProvider, BranchControl, BranchListEntry,
    };

    /// An in-memory [`BranchControl`] so the M16 tests can drive the real
    /// [`AgentHarborFsBranchProvider`] inventory/destroy/list-back without a mount.
    #[derive(Clone, Default)]
    struct FakeBranchControl {
        branches: Arc<Mutex<Vec<BranchListEntry>>>,
        deletes: Arc<Mutex<Vec<String>>>,
    }
    impl FakeBranchControl {
        fn new(branches: Vec<BranchListEntry>) -> Self {
            Self {
                branches: Arc::new(Mutex::new(branches)),
                deletes: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn deletes(&self) -> Vec<String> {
            self.deletes.lock().unwrap().clone()
        }
    }
    #[async_trait::async_trait]
    impl BranchControl for FakeBranchControl {
        async fn list(&self) -> ah_fs_snapshots::Result<Vec<BranchListEntry>> {
            Ok(self.branches.lock().unwrap().clone())
        }
        async fn delete(&self, id: &str) -> ah_fs_snapshots::Result<()> {
            self.deletes.lock().unwrap().push(id.to_string());
            self.branches.lock().unwrap().retain(|b| b.id != id);
            Ok(())
        }
    }

    fn entry(id: &str, owner: &str) -> BranchListEntry {
        BranchListEntry {
            id: id.to_string(),
            owner: Some(owner.to_string()),
        }
    }

    /// M16: a logical-branch orphan carrying its owning-branch id is matched to
    /// its committed intent **through `intent_matches_resource`'s owning-branch
    /// arm** — NOT the generic quarantine path — and reaped over the control
    /// transport, closing R3 for a branch SUBSTRATE.
    ///
    /// The intent is `terminating` with NO recorded identity and a `planned_name`
    /// that does NOT equal the branch id, so the ONLY match arm that can pair it
    /// to the discovered branch is the owning-branch-id arm. A quarantine reclaim
    /// is impossible here: `AgentHarborFsBranchProvider` reports no creation time, so
    /// quarantine would `Hold(UnknownAge)` forever. A destroy therefore proves
    /// the owning-branch MATCH drove the reap.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn e2e_branch_orphan_reaped_by_owning_branch_id() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let dep = "dep-m16";
        let owner = "branch-owner-42";
        let real_branch_id = "br-real-abc123";

        // A committed intent for the branch, stuck `terminating` with no recorded
        // identity (an interrupted delete): matchable ONLY by owning-branch id.
        store.ensure_branch(owner).await.expect("ensure branch");
        let plan = ResourceIntentPlan {
            branch_id: owner.to_string(),
            provider: branch_ledger_provider(),
            resource_kind: "branch".to_string(),
            planned_name: format!("agentharborfs-branch-{owner}"),
            idempotency_token: format!("agentharborfs-branch:{owner}"),
        };
        let intent = store.commit_intent(&plan).await.expect("commit intent");
        store.mark_terminating(&intent.id).await.expect("mark terminating");

        // The branch is still listed by the control transport, stamped with its
        // owning-branch id but under a DIFFERENT substrate id than planned_name.
        let control = FakeBranchControl::new(vec![entry(real_branch_id, owner)]);
        let providers: Vec<Box<dyn FsResourceProvider>> = vec![Box::new(
            AgentHarborFsBranchProvider::new(Arc::new(control.clone())),
        )];
        let reconciler = Reconciler::new(ReconcileConfig::new(dep));

        // A SINGLE pass reaps it — quarantine would need >= 2 scans AND a known
        // age, so a first-pass destroy can only be the owning-branch MATCH+reap.
        let report = reconciler
            .reconcile_once(db.pool(), &providers, SystemTime::now())
            .await
            .expect("reconcile");

        // Reaped over the transport via the owning-branch match, confirmed gone.
        assert_eq!(
            control.deletes(),
            vec![real_branch_id.to_string()],
            "the branch was located by owning-branch id and deleted over the transport"
        );
        let pr = &report.providers[0];
        assert!(
            pr.held.is_empty() && pr.destroyed_unknown.is_empty(),
            "NOT the generic quarantine path (no held/destroyed-unknown entries)"
        );
        assert_eq!(pr.reaped.len(), 1, "the matched intent was reaped");
        assert!(pr.reaped[0].confirmed_gone, "confirmed gone via list-back");
        let done = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(done.state, ResourceIntentState::Terminated);
    }

    /// M16: a committed branch intent whose branch is STILL listed by the
    /// control-transport inventory is matched + owner-renewed on every scan and
    /// is NEVER reaped/discharged — even many salvage windows past creation (the
    /// exact false-discharge bug M13 held on). Only once the branch is ACTUALLY
    /// deleted (no longer listed) does its intent discharge.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn e2e_branch_intent_not_false_discharged() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let dep = "dep-m16-fd";
        let owner = "branch-live-7";
        let branch_id = "br-live-xyz";

        // A fully-provisioned running branch intent (R1+R2), exactly as create.
        let intent = provision_branch_intent(&store, owner, branch_ledger_provider(), {
            let id = branch_id.to_string();
            move |_i| async move { Ok(id) }
        })
        .await
        .expect("provision");
        assert_eq!(intent.state, ResourceIntentState::Running);

        let control = FakeBranchControl::new(vec![entry(branch_id, owner)]);
        let providers: Vec<Box<dyn FsResourceProvider>> = vec![Box::new(
            AgentHarborFsBranchProvider::new(Arc::new(control.clone())),
        )];
        let reconciler = Reconciler::new(ReconcileConfig::new(dep));

        // Drive the clock FAR past the 24h salvage window across several scans,
        // with the branch still listed the whole time.
        let base = SystemTime::now();
        for hours in [1u64, 48, 96, 240] {
            let report = reconciler
                .reconcile_once(
                    db.pool(),
                    &providers,
                    base + Duration::from_secs(hours * 3600),
                )
                .await
                .unwrap_or_else(|e| panic!("scan @ {hours}h: {e}"));
            let pr = &report.providers[0];
            assert!(
                pr.reaped.is_empty(),
                "scan @ {hours}h: a still-listed branch must NEVER be reaped/discharged"
            );
            assert!(
                control.deletes().is_empty(),
                "scan @ {hours}h: the branch must not be deleted while it is still listed"
            );
            let cur = store.get(&intent.id).await.expect("get").expect("present");
            assert_eq!(
                cur.state,
                ResourceIntentState::Running,
                "scan @ {hours}h: the matched intent stays running (last_seen renewed)"
            );
        }

        // Now the branch is ACTUALLY deleted (no longer listed). The next scan,
        // still past the salvage window, discharges the obligation — and ONLY
        // now, because the branch is genuinely gone.
        control.branches.lock().unwrap().clear();
        let report = reconciler
            .reconcile_once(
                db.pool(),
                &providers,
                base + Duration::from_secs(300 * 3600),
            )
            .await
            .expect("post-delete scan");
        assert_eq!(
            report.providers[0].reaped.len(),
            1,
            "the deleted branch's intent is reaped"
        );
        assert!(report.providers[0].reaped[0].confirmed_gone);
        let done = store.get(&intent.id).await.expect("get").expect("present");
        assert_eq!(
            done.state,
            ResourceIntentState::Terminated,
            "only an actually-deleted branch's intent is discharged"
        );

        // Sanity: the discharge was the salvage path, not a spurious transport
        // delete — the branch was already gone from the listing, so no delete
        // call was issued.
        assert!(
            control.deletes().is_empty(),
            "no transport delete is issued for a branch that was already gone"
        );
    }
}
