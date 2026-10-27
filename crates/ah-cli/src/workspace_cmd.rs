// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace` — Workspace management commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use crate::config::{ConfigResult, WorkspaceResolution};
use crate::rest_cli::{RestTarget, RestTargetArgs, TargetEndpoint, resolve_target_endpoint};
use crate::workspace_enrollment as enrollment;
use ah_core::workspace::{self, WorkspaceConfig, WorkspaceUid};
use ah_core::workspace_source::{SourceOutcome, WorkspaceSourceDecl, WorkspaceSourceKind};
use ah_local_db::{AcceptedSource, CatalogWorkspace, EnrollmentState, SourceKind};
use ah_repo::VcsRepo;
use ah_rest_api_contract::{EnrollWorkspaceRequest, WorkspaceSourceRef};
use ah_workspace_delta::{DeltaApplicationResult, WorkspaceDelta, apply_delta};
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use config_core::workspace_file::{LoadedRevision, WORKSPACE_FILE_PATH};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommands,
}

#[derive(Subcommand)]
pub enum WorkspaceCommands {
    /// List the workspace catalog: your team's workspaces on the server, or
    /// the workspaces enrolled on this machine when no server is configured
    List {
        #[arg(long, value_enum, default_value = "text")]
        format: OutputFormat,
        #[command(flatten)]
        target: RestTargetArgs,
    },
    /// Show details about a workspace
    Show {
        /// Workspace path (default: the workspace of the current directory)
        name: Option<String>,
        #[command(flatten)]
        target: RestTargetArgs,
    },
    /// Create a workspace at the given directory
    Create {
        /// Directory path for the new workspace
        path: PathBuf,
        /// Friendly name for the workspace
        #[arg(long)]
        name: Option<String>,
    },
    /// List the repositories of a workspace
    Repos {
        /// Workspace path (default: the workspace of the current directory)
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "text")]
        format: OutputFormat,
    },
    /// Enroll the workspace: give it a `ws_<ULID>` identity bound to your team
    /// and accept its configuration source at the current revision
    Enroll(EnrollArgs),
    /// Register an offline (provisional) enrollment with the server
    Register(RegisterArgs),
    /// Revoke the workspace's enrollment; its identity and history remain
    Unenroll(UnenrollArgs),
    /// Delete the workspace from the catalog (the server's, and this machine's
    /// record of it); its tasks and sessions remain
    Delete(DeleteArgs),
    /// Reconcile the workspace references stored in this machine's database
    /// (paths, catalog ids, names) with workspace identities
    Migrate(crate::workspace_migrate::MigrateArgs),
    /// Prepare projects of the workspace at pinned commits through a
    /// registered project materializer (`--dry-run` prints the plan and the
    /// grants it needs)
    Materialize(crate::workspace_materialize::MaterializeArgs),
    /// Import a legacy `.ah/config.toml`, which is never loaded, into the
    /// workspace file of the workspace's root configuration source
    #[command(name = "import-legacy-config")]
    ImportLegacyConfig {
        /// The legacy file to import (default: the only one the workspace has)
        #[arg(long)]
        from: Option<PathBuf>,
        /// Report what would be imported without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Workspace delta operations for cross-environment starting points
    Delta {
        #[command(subcommand)]
        command: WorkspaceDeltaCommands,
    },
}

/// `ah workspace enroll`.
#[derive(Args)]
pub struct EnrollArgs {
    /// Workspace path (default: the workspace of the current directory)
    pub path: Option<PathBuf>,
    /// Enroll under a new identity even when `.ah-workspace` already has one:
    /// for an independent fork, or a copy whose identity another team holds
    #[arg(long = "new")]
    pub new_identity: bool,
    /// Enroll on this machine only, with a provisional identity, even when a
    /// server is configured; `ah workspace register` registers it later
    #[arg(long)]
    pub offline: bool,
    /// The workspace's name (default: `.ah-workspace` `name`, else the root
    /// directory's name)
    #[arg(long)]
    pub name: Option<String>,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah workspace register`.
#[derive(Args)]
pub struct RegisterArgs {
    /// Workspace path (default: the workspace of the current directory)
    pub path: Option<PathBuf>,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah workspace unenroll`.
#[derive(Args)]
pub struct UnenrollArgs {
    /// Workspace path (default: the workspace of the current directory)
    pub path: Option<PathBuf>,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah workspace delete`.
#[derive(Args)]
pub struct DeleteArgs {
    /// Workspace path (default: the workspace of the current directory)
    pub path: Option<PathBuf>,
    /// Also remove the workspace's `.ah/` directory and its `.ah-workspace`
    /// marker (by default no file on disk is touched)
    #[arg(long)]
    pub clean: bool,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

#[derive(Subcommand)]
pub enum WorkspaceDeltaCommands {
    /// Apply a serialized ah-workspace-delta payload to a workspace
    Apply {
        /// Workspace path whose git repository receives the delta
        #[arg(long)]
        workspace: PathBuf,

        /// JSON file containing an ah-workspace-delta payload
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Clone, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

pub async fn run(args: &WorkspaceArgs, cwd: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    match &args.command {
        WorkspaceCommands::List { format, target } => run_list(format, target, config).await,
        WorkspaceCommands::Show { name, target } => {
            run_show(name.as_deref(), cwd, target, config).await
        }
        WorkspaceCommands::Create { path, name } => run_create(path, name.as_deref()).await,
        WorkspaceCommands::Repos { path, format } => {
            run_repos(path.as_deref().unwrap_or(cwd), format)
        }
        WorkspaceCommands::Enroll(enroll) => run_enroll(enroll, cwd, config).await,
        WorkspaceCommands::Register(register) => run_register(register, cwd, config).await,
        WorkspaceCommands::Unenroll(unenroll) => run_unenroll(unenroll, cwd, config).await,
        WorkspaceCommands::Delete(delete) => run_delete(delete, cwd, config).await,
        WorkspaceCommands::Migrate(migrate) => crate::workspace_migrate::run(migrate).await,
        WorkspaceCommands::Materialize(materialize) => {
            crate::workspace_materialize::run(materialize, cwd, config).await
        }
        WorkspaceCommands::ImportLegacyConfig { from, dry_run } => {
            run_import_legacy_config(from.as_deref(), *dry_run, cwd)
        }
        WorkspaceCommands::Delta { command } => run_delta(command).await,
    }
}

async fn run_delta(command: &WorkspaceDeltaCommands) -> anyhow::Result<()> {
    match command {
        WorkspaceDeltaCommands::Apply { workspace, file } => {
            let result = apply_delta_file_to_workspace(workspace, file)?;
            println!(
                "Applied workspace delta: layers={} untracked_files={} binary_files={}",
                result.layers.len(),
                result.untracked_files_written,
                result.binary_files_written
            );
            Ok(())
        }
    }
}

pub(crate) fn apply_delta_file_to_workspace(
    workspace_path: &Path,
    delta_file: &Path,
) -> anyhow::Result<DeltaApplicationResult> {
    let payload = std::fs::read_to_string(delta_file)
        .with_context(|| format!("read workspace delta file {}", delta_file.display()))?;
    let delta: WorkspaceDelta = serde_json::from_str(&payload)
        .with_context(|| format!("parse workspace delta file {}", delta_file.display()))?;
    let repo = VcsRepo::new(workspace_path)
        .with_context(|| format!("open git workspace {}", workspace_path.display()))?;
    let result = apply_delta(&repo, &delta)
        .with_context(|| format!("apply workspace delta to {}", workspace_path.display()))?;
    if !result.success {
        let details = result
            .layers
            .iter()
            .filter(|layer| !layer.success)
            .map(|layer| {
                format!(
                    "{:?}: {}",
                    layer.layer,
                    layer.error.as_deref().unwrap_or("unknown error")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        bail!(
            "workspace delta application failed for {}{}",
            workspace_path.display(),
            if details.is_empty() {
                String::new()
            } else {
                format!(": {details}")
            }
        );
    }
    Ok(result)
}

/// Where `ah workspace` reads and writes the catalog.
enum CatalogTarget {
    /// No server is configured (or `--offline`): this machine's local catalog.
    Local,
    /// A configured or direct server.
    Server(Box<CatalogServer>),
}

/// A catalog server, and whether the checkout itself named it.
struct CatalogServer {
    client: RestTarget,
    /// The untrusted configuration scope (`.agents/config.toml` and the like,
    /// which come with the checkout) that named this server, if one did. Such
    /// a server is never asked to vouch for an enrollment: it could answer
    /// that any revision is enrolled.
    named_by_checkout: Option<&'static str>,
}

impl CatalogServer {
    /// Refuse a server the checkout named for an operation whose answer this
    /// machine records as its enrollment.
    fn require_user_named(&self, action: &str) -> anyhow::Result<()> {
        if let Some(scope) = self.named_by_checkout {
            bail!(
                "refusing {action} through {}: that server is named by the checkout's own \
                 configuration ({scope} scope), and a server the checkout names could vouch for \
                 any revision. Name the server yourself with --remote-server, AH_REMOTE_SERVER or \
                 `remote-server` in your user configuration.",
                self.client.base_url()
            );
        }
        Ok(())
    }
}

impl CatalogTarget {
    /// The server when one is configured, else the local catalog. The local
    /// daemon is never started for this: a local, single-user installation's
    /// catalog is the local database itself.
    fn resolve(
        target: &RestTargetArgs,
        config: &ConfigResult,
        offline: bool,
    ) -> anyhow::Result<Self> {
        if offline {
            return Ok(Self::Local);
        }
        Ok(match resolve_target_endpoint(target, &config.config) {
            TargetEndpoint::LocalDaemon => Self::Local,
            TargetEndpoint::Configured(_) | TargetEndpoint::DirectRemote(_) => {
                Self::Server(Box::new(CatalogServer {
                    client: target.client(&config.config)?,
                    named_by_checkout: enrollment::checkout_named_server(
                        target,
                        &config.config,
                        &config.provenance,
                    ),
                }))
            }
        })
    }
}

/// Turn a REST failure into the server's own explanation: a refusal carries a
/// detail the user can act on (`ah workspace enroll --new`, a missing
/// permission), which the client's generic rendering would bury.
fn server_error(action: &str, error: ah_rest_client::RestClientError) -> anyhow::Error {
    match error {
        ah_rest_client::RestClientError::ServerError { status, details } => {
            anyhow::anyhow!(
                "{action} was refused by the server ({status}): {}",
                details.detail
            )
        }
        other => anyhow::Error::new(other).context(format!("{action} failed")),
    }
}

/// Detect the workspace at `path`, refusing an `.ah-workspace` that does not
/// parse: rewriting it would discard whatever it declared.
fn workspace_at(path: &Path) -> anyhow::Result<WorkspaceResolution> {
    // Resolve without an enrollment: enrollment commands need the selected
    // source and the revision loaded from it, not a trust decision.
    let resolution = WorkspaceResolution::resolve(path, None)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected at {}", path.display()))?;
    if let Some(error) = &resolution.workspace.config_error {
        bail!(".ah-workspace is invalid; fix it first: {error}");
    }
    Ok(resolution)
}

/// The configuration source and revision an enrollment of `resolution`
/// accepts: the selected source, at the revision its workspace file was loaded
/// from. Refused when that is not a commit, because an enrollment names a
/// revision and an uncommitted file has none.
fn accepted_source(resolution: &WorkspaceResolution) -> anyhow::Result<AcceptedSource> {
    let source = &resolution.source;
    match &source.outcome {
        SourceOutcome::Loaded(layer) => {
            let revision = match &layer.loaded_revision {
                LoadedRevision::Commit(revision) => revision.to_string(),
                LoadedRevision::Uncommitted => bail!(
                    "the workspace file {} is not committed (or differs from HEAD); commit it \
                     so the enrollment can accept a revision",
                    layer.origin
                ),
            };
            Ok(AcceptedSource {
                kind: match source.kind {
                    WorkspaceSourceKind::Root => SourceKind::Root,
                    WorkspaceSourceKind::Dedicated => SourceKind::Dedicated,
                    WorkspaceSourceKind::DbOnly => SourceKind::DbOnly,
                },
                repository: Some(layer.locator.repository.clone()),
                path: Some(layer.locator.path.clone()),
                revision: Some(revision),
            })
        }
        // A root checkout without a workspace file: the source is accepted,
        // with no revision to trust until a file is committed and the
        // workspace enrolled again.
        SourceOutcome::Absent => Ok(AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(WORKSPACE_FILE_PATH.to_string()),
            revision: None,
        }),
        SourceOutcome::DatabaseOnly => Ok(AcceptedSource {
            kind: SourceKind::DbOnly,
            repository: None,
            path: None,
            revision: None,
        }),
        SourceOutcome::Failed(reason) => {
            bail!(
                "the workspace configuration source cannot be read, so it cannot be enrolled: {reason}"
            )
        }
    }
}

fn source_ref(source: &AcceptedSource) -> WorkspaceSourceRef {
    WorkspaceSourceRef {
        kind: source.kind.as_str().to_string(),
        repository: source.repository.clone(),
        path: source.path.clone(),
    }
}

/// The workspace's name: `--name`, else `.ah-workspace` `name`, else the root
/// directory's name.
fn workspace_name(explicit: Option<&str>, resolution: &WorkspaceResolution) -> String {
    explicit
        .map(str::to_string)
        .or_else(|| resolution.workspace.config.as_ref().and_then(|c| c.name.clone()))
        .unwrap_or_else(|| {
            resolution
                .workspace
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "workspace".to_string())
        })
}

fn describe_source(source: Option<&AcceptedSource>) -> String {
    match source {
        None => "(none)".to_string(),
        Some(source) => {
            let mut text = source.kind.as_str().to_string();
            if let (Some(repository), Some(path)) = (&source.repository, &source.path) {
                let _ = write!(text, " {repository}:{path}");
            }
            let _ = write!(
                text,
                " at {}",
                source
                    .revision
                    .as_deref()
                    .unwrap_or("no revision (no committed workspace file)")
            );
            text
        }
    }
}

/// `ah workspace enroll`: give the workspace its identity, bind it to the
/// caller's team, and accept its configuration source at the loaded revision.
///
/// With a server, the server enrolls it (it decides who may) and this
/// machine's record mirrors the answer; without one, or with `--offline`, the
/// enrollment is recorded on this machine with a provisional identity that
/// `ah workspace register` registers later. `.ah-workspace` is written last,
/// so a refused enrollment changes nothing.
async fn run_enroll(args: &EnrollArgs, cwd: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    let resolution = workspace_at(args.path.as_deref().unwrap_or(cwd))?;
    let source = accepted_source(&resolution)?;
    let mut declaration = resolution.workspace.config.clone().unwrap_or_default();
    let uid = match (&declaration.id, args.new_identity) {
        (Some(existing), false) => existing.clone(),
        _ => WorkspaceUid::generate(),
    };
    let name = workspace_name(args.name.as_deref(), &resolution);
    let target = CatalogTarget::resolve(&args.target, config, args.offline)?;
    let (state, recorded_name) = match &target {
        CatalogTarget::Local => {
            let record = enrollment::record_local_enrollment(
                uid.as_str(),
                &name,
                &source,
                &enrollment::local_principal(),
                EnrollmentState::Provisional,
            )
            .await?;
            declaration.provisional = true;
            (
                "provisional (enrolled on this machine; register it with `ah workspace register`)",
                record.name,
            )
        }
        CatalogTarget::Server(server) => {
            server.require_user_named("enrolling the workspace")?;
            let request = EnrollWorkspaceRequest {
                name: name.clone(),
                source: source_ref(&source),
                revision: source.revision.clone(),
            };
            let entry = server
                .client
                .rest_client()
                .enroll_workspace(uid.as_str(), &request)
                .await
                .map_err(|error| server_error("enrolling the workspace", error))?;
            let record =
                enrollment::record_server_enrollment(uid.as_str(), &entry, &source).await?;
            declaration.provisional = false;
            ("enrolled", record.name)
        }
    };
    declaration.id = Some(uid.clone());
    if args.name.is_some() {
        declaration.name = Some(name);
    }
    let marker = workspace::write_workspace_config(&resolution.workspace.root, &declaration)?;
    println!("Workspace: {}", resolution.workspace.root.display());
    println!("ID: {uid}");
    println!("Name: {recorded_name}");
    println!("Enrollment: {state}");
    println!("Accepted source: {}", describe_source(Some(&source)));
    println!("Identity written to {}", marker.display());
    Ok(())
}

/// `ah workspace register`: register an offline enrollment's provisional
/// identity with the server, which adopts it unchanged. A copy of the
/// workspace registering with the same team is the same workspace; an
/// identity another team holds is refused, and the server says to enroll a
/// new one.
async fn run_register(
    args: &RegisterArgs,
    cwd: &Path,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let resolution = workspace_at(args.path.as_deref().unwrap_or(cwd))?;
    let mut declaration = resolution.workspace.config.clone().unwrap_or_default();
    let Some(uid) = declaration.id.clone() else {
        bail!("the workspace has no identity to register; run `ah workspace enroll` first");
    };
    let CatalogTarget::Server(server) = CatalogTarget::resolve(&args.target, config, false)? else {
        bail!(
            "no server is configured to register with; pass --remote-server (or set \
             `remote-server`)"
        );
    };
    server.require_user_named("registering the workspace")?;
    // The revision this machine accepted offline, when it has the record;
    // otherwise (a copy of the workspace made on another machine) the
    // revision loaded here.
    let local = enrollment::local_record(uid.as_str()).await?;
    let source = match local.as_ref().and_then(|record| record.enrollment.active_source()) {
        Some(source) => source.clone(),
        None => accepted_source(&resolution)?,
    };
    let name = local
        .as_ref()
        .map(|record| record.name.clone())
        .unwrap_or_else(|| workspace_name(None, &resolution));
    let request = EnrollWorkspaceRequest {
        name,
        source: source_ref(&source),
        revision: source.revision.clone(),
    };
    let entry = server
        .client
        .rest_client()
        .enroll_workspace(uid.as_str(), &request)
        .await
        .map_err(|error| server_error("registering the workspace", error))?;
    let record = enrollment::record_server_enrollment(uid.as_str(), &entry, &source).await?;
    declaration.provisional = false;
    workspace::write_workspace_config(&resolution.workspace.root, &declaration)?;
    println!("Workspace: {}", resolution.workspace.root.display());
    println!("ID: {uid} (registered with {})", server.client.base_url());
    println!("Name: {}", record.name);
    println!("Accepted source: {}", describe_source(Some(&source)));
    Ok(())
}

/// `ah workspace unenroll`: revoke the enrollment. The identity stays in
/// `.ah-workspace` and every task and session that references the workspace
/// remains; only the authority goes — the accepted revision is untrusted again.
async fn run_unenroll(
    args: &UnenrollArgs,
    cwd: &Path,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let resolution = workspace_at(args.path.as_deref().unwrap_or(cwd))?;
    let declaration = resolution.workspace.config.clone().unwrap_or_default();
    let Some(uid) = declaration.id.clone() else {
        bail!("the workspace has no identity; there is no enrollment to revoke");
    };
    // A provisional enrollment exists only on this machine.
    let offline = declaration.provisional;
    match CatalogTarget::resolve(&args.target, config, offline)? {
        CatalogTarget::Local => {
            if !enrollment::revoke_local_enrollment(uid.as_str(), &enrollment::local_principal())
                .await?
            {
                bail!("workspace {uid} is not enrolled on this machine");
            }
        }
        CatalogTarget::Server(server) => {
            server.require_user_named("unenrolling the workspace")?;
            server
                .client
                .rest_client()
                .unenroll_workspace(uid.as_str())
                .await
                .map_err(|error| server_error("unenrolling the workspace", error))?;
            // The server revoked it; whatever this machine recorded goes too.
            enrollment::revoke_local_enrollment(uid.as_str(), &enrollment::local_principal())
                .await?;
        }
    }
    println!("Workspace: {}", resolution.workspace.root.display());
    println!("ID: {uid}");
    println!("Enrollment: unenrolled (the identity and history remain)");
    Ok(())
}

/// `ah workspace delete`: remove the workspace from the catalog — the
/// server's, through `DELETE /api/v1/workspaces/{id}` (which needs
/// workspace-administration permission and emits a workspace-deleted event),
/// and this machine's record of it. A provisional identity was never
/// registered, so only this machine's record exists. The workspace's tasks and
/// sessions remain. No file on disk is touched unless `--clean` asks for the
/// `.ah/` directory and the `.ah-workspace` marker to go too.
async fn run_delete(args: &DeleteArgs, cwd: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    let resolution = workspace_at(args.path.as_deref().unwrap_or(cwd))?;
    let declaration = resolution.workspace.config.clone().unwrap_or_default();
    let Some(uid) = declaration.id.clone() else {
        bail!("the workspace has no identity, so no catalog has it; there is nothing to delete");
    };
    let deleted_from = match CatalogTarget::resolve(&args.target, config, declaration.provisional)?
    {
        CatalogTarget::Local => {
            if !enrollment::delete_local_record(uid.as_str()).await? {
                bail!("workspace {uid} is not recorded on this machine");
            }
            "this machine's catalog".to_string()
        }
        CatalogTarget::Server(server) => {
            server.require_user_named("deleting the workspace")?;
            server
                .client
                .rest_client()
                .delete_workspace(uid.as_str())
                .await
                .map_err(|error| server_error("deleting the workspace", error))?;
            // The server deleted it; this machine's record of it goes too.
            enrollment::delete_local_record(uid.as_str()).await?;
            format!("{} and this machine's record", server.client.base_url())
        }
    };
    println!("Workspace: {}", resolution.workspace.root.display());
    println!("ID: {uid}");
    println!("Deleted from {deleted_from}; its tasks and sessions remain");
    if args.clean {
        let root = &resolution.workspace.root;
        let state = root.join(".ah");
        if state.is_dir() {
            std::fs::remove_dir_all(&state)
                .with_context(|| format!("remove {}", state.display()))?;
            println!("Removed {}", state.display());
        }
        let marker = root.join(workspace::WORKSPACE_MARKER);
        if marker.is_file() {
            std::fs::remove_file(&marker)
                .with_context(|| format!("remove {}", marker.display()))?;
            println!("Removed {}", marker.display());
        }
    }
    Ok(())
}

fn render_record(record: &CatalogWorkspace) -> String {
    let enrollment = &record.enrollment;
    let mut text = enrollment.state.as_str().to_string();
    if let Some(source) = &enrollment.source {
        let _ = write!(text, "; source {}", describe_source(Some(source)));
    }
    if let (Some(by), Some(at)) = (&enrollment.enrolled_by, &enrollment.enrolled_at) {
        let _ = write!(text, "; enrolled by {by} at {at}");
    }
    if let (Some(by), Some(at)) = (&enrollment.unenrolled_by, &enrollment.unenrolled_at) {
        let _ = write!(text, "; unenrolled by {by} at {at}");
    }
    text
}

/// `ah workspace list`: the catalog — the server's workspaces of the caller's
/// team, or the workspaces enrolled on this machine.
async fn run_list(
    format: &OutputFormat,
    target: &RestTargetArgs,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let entries = match CatalogTarget::resolve(target, config, false)? {
        CatalogTarget::Server(server) => server
            .client
            .rest_client()
            .list_workspaces()
            .await
            .map_err(|error| server_error("listing workspaces", error))?,
        CatalogTarget::Local => {
            enrollment::local_records().await?.into_iter().map(local_entry).collect()
        }
    };
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&entries)?),
        OutputFormat::Text => {
            if entries.is_empty() {
                println!("No workspaces. Enroll one with `ah workspace enroll`.");
            }
            for entry in entries {
                let state = serde_json::to_value(entry.enrollment.state)?;
                println!(
                    "{}\t{}\t{}\t{}",
                    entry.id,
                    entry.name,
                    state.as_str().unwrap_or("?"),
                    entry.team_id.as_deref().unwrap_or("-")
                );
            }
        }
    }
    Ok(())
}

/// A local catalog row in the REST contract's shape, so `list` prints one
/// format whichever catalog it read.
fn local_entry(record: CatalogWorkspace) -> ah_rest_api_contract::Workspace {
    use ah_rest_api_contract::{WorkspaceEnrollment, WorkspaceEnrollmentState};
    let enrollment = record.enrollment;
    let (source, revision) = match enrollment.source {
        Some(source) => (Some(source_ref(&source)), source.revision),
        None => (None, None),
    };
    ah_rest_api_contract::Workspace {
        id: record.uid,
        name: record.name,
        team_id: record.team_id,
        created_at: record.created_at,
        enrollment: WorkspaceEnrollment {
            state: match enrollment.state {
                EnrollmentState::None => WorkspaceEnrollmentState::None,
                EnrollmentState::Provisional => WorkspaceEnrollmentState::Provisional,
                EnrollmentState::Enrolled => WorkspaceEnrollmentState::Enrolled,
                EnrollmentState::Unenrolled => WorkspaceEnrollmentState::Unenrolled,
            },
            source,
            revision,
            enrolled_by: enrollment.enrolled_by,
            enrolled_at: enrollment.enrolled_at,
            unenrolled_by: enrollment.unenrolled_by,
            unenrolled_at: enrollment.unenrolled_at,
        },
    }
}

/// The enrollment section of `ah workspace show`. With a server configured and
/// a registered identity, the server's answer is fetched and this machine's
/// record is brought in line with it first, so a revocation made elsewhere
/// stops this machine trusting the revision. A server that cannot be reached is
/// reported and the local record shown as it is. A server the checkout's own
/// configuration names is not asked at all: its answer could enroll any
/// revision, and asking it would hand it the user's credentials.
async fn render_enrollment(
    resolution: &WorkspaceResolution,
    target: &RestTargetArgs,
    config: &ConfigResult,
) -> anyhow::Result<String> {
    let mut out = String::new();
    let Some(declaration) = resolution.workspace.config.as_ref() else {
        let _ = writeln!(out, "Enrollment: none (no .ah-workspace identity)");
        return Ok(out);
    };
    let Some(uid) = declaration.id.as_ref() else {
        let _ = writeln!(out, "Enrollment: none (no .ah-workspace identity)");
        return Ok(out);
    };
    if !declaration.provisional {
        if let CatalogTarget::Server(server) = CatalogTarget::resolve(target, config, false)? {
            let base_url = server.client.base_url();
            match server.named_by_checkout {
                Some(scope) => {
                    let _ = writeln!(
                        out,
                        "Server: {base_url} not asked: it is named by the checkout's own \
                         configuration ({scope} scope); showing this machine's record"
                    );
                }
                None => refresh_from(&server.client, uid, &mut out).await?,
            }
        }
    }
    let record = enrollment::local_record(uid.as_str()).await?;
    let _ = writeln!(
        out,
        "Enrollment: {}{}",
        record
            .as_ref()
            .map(render_record)
            .unwrap_or_else(|| "none on this machine".to_string()),
        if declaration.provisional {
            " (provisional identity, not yet registered)"
        } else {
            ""
        }
    );
    Ok(out)
}

/// Bring this machine's record of `uid` in line with `server`'s answer.
async fn refresh_from(
    server: &RestTarget,
    uid: &WorkspaceUid,
    out: &mut String,
) -> anyhow::Result<()> {
    match server.rest_client().get_workspace(uid.as_str()).await {
        Ok(entry) => {
            enrollment::refresh_from_server_entry(
                uid.as_str(),
                &entry,
                &enrollment::local_principal(),
            )
            .await?;
            let _ = writeln!(out, "Server: {} (record refreshed)", server.base_url());
        }
        Err(ah_rest_client::RestClientError::ServerError { status, .. })
            if status == reqwest::StatusCode::NOT_FOUND =>
        {
            enrollment::revoke_local_enrollment(uid.as_str(), &enrollment::local_principal())
                .await?;
            let _ = writeln!(
                out,
                "Server: {} has no workspace {uid} for your team",
                server.base_url()
            );
        }
        Err(error) => {
            let _ = writeln!(
                out,
                "Server: {} could not be asked ({error}); showing this machine's record",
                server.base_url()
            );
        }
    }
    Ok(())
}

async fn run_show(
    name: Option<&str>,
    cwd: &Path,
    target: &RestTargetArgs,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let start = name.map(PathBuf::from).unwrap_or_else(|| cwd.to_path_buf());
    if WorkspaceResolution::resolve(&start, None).is_none() {
        return Err(match name {
            Some(name) => anyhow::anyhow!("Not a workspace: {name}"),
            None => anyhow::anyhow!(
                "No workspace detected. Specify a workspace path or run from within one."
            ),
        });
    }
    // The enrollment section refreshes this machine's record first, so the
    // source section below reports the trust that record now grants.
    let enrollment_section = match workspace_at(&start) {
        Ok(resolution) => render_enrollment(&resolution, target, config).await?,
        Err(_) => String::new(),
    };
    let resolution = WorkspaceResolution::detect(&start)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected at {}", start.display()))?;
    let ws = &resolution.workspace;

    print!("{}", render_workspace_source(&resolution));
    // The DB workspace layer, as configuration resolution in this workspace
    // merges it — after the enrollment refresh above, so it reflects the
    // record that refresh wrote.
    let start_text = start.to_string_lossy().into_owned();
    match crate::config::load_config(Some(&start_text), None, None) {
        Ok(resolved) => match resolved.db_workspace {
            Some(layer) => println!("  DB workspace layer: {}", layer.describe()),
            None => println!(
                "  DB workspace layer: none (the workspace has no enrolled identity to key it by)"
            ),
        },
        Err(error) => println!("  DB workspace layer: not resolved ({error:#})"),
    }
    print!("{enrollment_section}");
    println!();

    if let Some(ref config) = ws.config {
        println!("Configuration:");
        if let Some(ref name) = config.name {
            println!("  Name: {name}");
        }
        if let Some(ref server) = config.server {
            println!("  Server: {server}");
        }
        if let Some(ref repo_filter) = config.repos {
            println!("  Configured repos: {}", repo_filter.join(", "));
        }
        println!();
    }

    let repos = workspace::enumerate_repos(&ws.root);
    println!("Repositories ({}):", repos.len());
    for repo in &repos {
        let name = repo.file_name().unwrap_or_default().to_string_lossy();
        println!("  {name} ({})", repo.display());
    }

    // Check for memory files
    let memory_dir = ws.root.join(".ah/memory");
    if memory_dir.is_dir() {
        let memory_count = std::fs::read_dir(&memory_dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        println!();
        println!("Memory files: {memory_count}");
    }

    Ok(())
}

/// One repository of a workspace, as `ah workspace repos` reports it.
#[derive(serde::Serialize)]
struct RepoReport {
    name: String,
    path: String,
    vcs: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    remotes: Vec<RemoteReport>,
}

#[derive(serde::Serialize)]
struct RemoteReport {
    name: String,
    url: String,
}

/// The VCS of a repository root, by its marker.
fn vcs_of(repo: &Path) -> &'static str {
    for (marker, vcs) in [
        (".git", "git"),
        (".hg", "hg"),
        (".bzr", "bzr"),
        (".fossil", "fossil"),
    ] {
        if repo.join(marker).exists() {
            return vcs;
        }
    }
    "unknown"
}

/// Run `git` in `repo` for a report field; a failure is an absent field, not an
/// error, because one repository without a remote or on a detached HEAD must
/// not hide the others.
fn git_field(repo: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git").arg("-C").arg(repo).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `ah workspace repos`: each repository of the workspace with its VCS, current
/// branch and remotes.
fn run_repos(path: &Path, format: &OutputFormat) -> anyhow::Result<()> {
    let ws = workspace::detect_workspace(path)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected at {}", path.display()))?;
    let reports: Vec<RepoReport> = workspace::enumerate_repos(&ws.root)
        .into_iter()
        .map(|repo| {
            let vcs = vcs_of(&repo);
            let (branch, remotes) = if vcs == "git" {
                let branch = git_field(&repo, &["symbolic-ref", "--short", "-q", "HEAD"])
                    .filter(|branch| !branch.is_empty());
                let remotes = git_field(&repo, &["remote"])
                    .unwrap_or_default()
                    .lines()
                    .filter(|name| !name.is_empty())
                    .map(|name| RemoteReport {
                        name: name.to_string(),
                        url: git_field(&repo, &["remote", "get-url", name]).unwrap_or_default(),
                    })
                    .collect();
                (branch, remotes)
            } else {
                (None, Vec::new())
            };
            let relative = repo.strip_prefix(&ws.root).unwrap_or(&repo);
            RepoReport {
                name: repo.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                path: if relative.as_os_str().is_empty() {
                    ".".to_string()
                } else {
                    relative.display().to_string()
                },
                vcs,
                branch,
                remotes,
            }
        })
        .collect();
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&reports)?),
        OutputFormat::Text => {
            println!("Workspace: {}", ws.root.display());
            for repo in &reports {
                println!(
                    "{}\t{}\t{}\t{}",
                    repo.path,
                    repo.vcs,
                    repo.branch.as_deref().unwrap_or("(detached)"),
                    repo.remotes
                        .iter()
                        .map(|remote| format!("{}={}", remote.name, remote.url))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
        }
    }
    Ok(())
}

/// The workspace, its identity and its configuration source — which
/// repository, revision and path the workspace file comes from, why that source
/// is selected, and what came of reading it — plus any legacy `.ah/config.toml`
/// that is present and not read.
///
/// Shared by `ah workspace show` and `ah config --explain`, so the two cannot
/// describe the source differently.
pub(crate) fn render_workspace_source(resolution: &WorkspaceResolution) -> String {
    let ws = &resolution.workspace;
    let source = &resolution.source;
    let mut out = String::new();
    let _ = writeln!(out, "Workspace: {}", ws.root.display());
    let _ = writeln!(out, "ID: {}", ws.id);
    let _ = writeln!(out, "Identity: {}", ws.id_kind);
    let _ = writeln!(out, "Detection: {:?}", ws.detection_method);
    if let Some(error) = &ws.config_error {
        let _ = writeln!(out, ".ah-workspace: INVALID — {error}");
    }

    let _ = writeln!(out, "Configuration source: {}", source.kind);
    let _ = writeln!(out, "  Origin: {}", source.origin);
    let _ = writeln!(
        out,
        "  Repository: {}",
        source
            .repository
            .as_deref()
            .map(|repo| repo.display().to_string())
            .unwrap_or_else(|| "(none)".to_string())
    );
    let declared_rev = match ws.config.as_ref().and_then(|config| config.source.as_ref()) {
        Some(WorkspaceSourceDecl::Dedicated { rev, .. }) => Some(rev.as_str()),
        _ => None,
    };
    let revision = match (&source.outcome, declared_rev) {
        (SourceOutcome::Loaded(layer), _) => layer.loaded_revision.to_string(),
        (_, Some(rev)) => format!("{rev} (pinned; not resolved)"),
        (_, None) => "(none)".to_string(),
    };
    let _ = writeln!(out, "  Revision: {revision}");
    let _ = writeln!(
        out,
        "  Path: {}",
        source.path.as_deref().unwrap_or("(none)")
    );
    let file = match &source.outcome {
        SourceOutcome::Loaded(layer) => format!(
            "loaded at the workspace-file scope from {} (trust: {} — {})",
            layer.origin,
            layer.trust_tier(),
            layer.trust_reason()
        ),
        SourceOutcome::Absent => "absent (the source has no workspace file)".to_string(),
        SourceOutcome::DatabaseOnly => {
            "none (db-only source: the workspace's configuration comes from the DB workspace scope)"
                .to_string()
        }
        SourceOutcome::Failed(reason) => format!("NOT LOADED — {reason}"),
    };
    let _ = writeln!(out, "  Workspace file: {file}");

    let legacy = workspace::legacy_ah_configs(ws);
    if !legacy.is_empty() {
        let _ = writeln!(out, "Legacy configuration (never loaded):");
        for path in legacy {
            let _ = writeln!(
                out,
                "  {} — UNREAD; import it with `ah workspace import-legacy-config --from {}`",
                path.display(),
                path.display()
            );
        }
    }
    out
}

/// `ah workspace import-legacy-config`: move the settings of a legacy
/// `.ah/config.toml` — which no loader reads — into the workspace file of the
/// root configuration source, where they resolve at the workspace-file scope.
///
/// Explicit by design (`specs/Workspace-Repositories.md`: "reported as unread
/// and offered for import, never loaded implicitly"). It refuses rather than
/// guesses: a key the workspace file already sets to a different value is a
/// conflict, reported by name and never by value, and nothing is written. The
/// imported file is renamed to `config.toml.imported`, so it is no longer
/// reported as unread.
fn run_import_legacy_config(from: Option<&Path>, dry_run: bool, cwd: &Path) -> anyhow::Result<()> {
    let resolution = WorkspaceResolution::detect(cwd)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected from {}", cwd.display()))?;
    let legacy = workspace::legacy_ah_configs(&resolution.workspace);
    let from = match from {
        Some(path) => {
            let path = dunce::canonicalize(path)
                .with_context(|| format!("cannot find {}", path.display()))?;
            if !legacy.iter().any(|candidate| candidate == &path) {
                bail!(
                    "{} is not a legacy .ah/config.toml of the workspace at {}",
                    path.display(),
                    resolution.workspace.root.display()
                );
            }
            path
        }
        None => match legacy.as_slice() {
            [] => bail!(
                "the workspace at {} has no legacy .ah/config.toml",
                resolution.workspace.root.display()
            ),
            [only] => only.clone(),
            many => bail!(
                "the workspace has {} legacy files; name one with --from: {}",
                many.len(),
                many.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ),
        },
    };
    if resolution.source.kind != WorkspaceSourceKind::Root {
        bail!(
            "the workspace's configuration source is {} ({}); the import writes the root \
             checkout's .agents/workspace.toml, which that source does not read. Move the \
             settings into the selected source instead.",
            resolution.source.kind,
            resolution.source.origin
        );
    }
    let target = resolution.workspace.root.join(config_core::workspace_file::WORKSPACE_FILE_PATH);
    let renamed = from.with_extension("toml.imported");
    if renamed.exists() {
        bail!(
            "{} already exists; remove it before importing {} again",
            renamed.display(),
            from.display()
        );
    }

    let legacy_text = std::fs::read_to_string(&from)
        .with_context(|| format!("cannot read {}", from.display()))?;
    // The same validation a loaded layer gets. The faults name keys and lines,
    // never values: a configuration value is as likely as not a secret.
    if let Err(faults) =
        config_core::loader::parse_layer(&legacy_text, config_core::Scope::WorkspaceFile)
    {
        bail!(
            "{} is not a valid configuration layer, so it was not imported — {}",
            from.display(),
            config_core::LayerFault::join(&faults)
        );
    }
    let legacy_doc: toml::Table = legacy_text
        .parse()
        .with_context(|| format!("cannot parse {}", from.display()))?;

    // Checked against the resolution every `ah` command loads.
    let pins = crate::config::load_config(None, None, None)?.provenance;
    let imported = apply_legacy_import(&target, &legacy_doc, &pins, &from, dry_run)?;
    if dry_run {
        println!(
            "Would import {} key(s) from {} into {} (workspace-file scope): {}",
            imported.len(),
            from.display(),
            target.display(),
            imported.join(", ")
        );
        return Ok(());
    }
    std::fs::rename(&from, &renamed).with_context(|| {
        format!(
            "imported into {}, but could not rename {} to {}; rename it by hand",
            target.display(),
            from.display(),
            renamed.display()
        )
    })?;
    println!(
        "Imported {} key(s) from {} into {} (workspace-file scope): {}",
        imported.len(),
        from.display(),
        target.display(),
        imported.join(", ")
    );
    println!("The imported file was renamed to {}.", renamed.display());
    Ok(())
}

/// Refuse an import that would move a value a pin bound below the
/// workspace-file scope (a system pin, say) covers: the merge would discard it
/// there, so the settings would silently stop applying
/// (`specs/Configuration.md` §"Admin-enforced values"). Every such key is
/// named with its pin, as the conflicts are, and nothing is written.
fn refuse_pinned_imports(
    pins: &config_core::provenance::Provenance,
    imported: &[String],
    from: &Path,
) -> anyhow::Result<()> {
    let refused: Vec<String> = imported
        .iter()
        .filter_map(|key| {
            pins.refuse_pinned_write(
                "import",
                config_core::provenance::loaded_key(key),
                config_core::Scope::WorkspaceFile,
            )
            .err()
        })
        .map(|refusal| refusal.to_string())
        .collect();
    if !refused.is_empty() {
        bail!(
            "not imported: {}. The admin-enforced values are in effect; remove those settings \
             from {} and import again.",
            refused.join("; "),
            from.display()
        );
    }
    Ok(())
}

/// Add the keys of `legacy_doc` that the workspace file at `target` does not set
/// yet, and return their dotted names; `dry_run` computes them without
/// writing. A key the file sets to a different value refuses the import, and
/// so does a key a pin bound below the workspace-file scope covers
/// ([`refuse_pinned_imports`], against `pins`).
///
/// The import is a patch of the workspace file (Self-Hosted-Fleet M9,
/// `specs/Configuration.md` "Writing configuration files"): the keys are added
/// to its format-preserving document, so its comments and formatting survive,
/// and the patch is committed through the compare-and-swap writer, re-made on
/// the file as it is at commit time. `imported` is recorded on every run of the
/// patch, so it describes the committed one. The pin refusal is part of the
/// patch too: every application — a retry after a conflict, and the dry run —
/// refuses a pinned key before anything is rendered, so none is ever written.
fn apply_legacy_import(
    target: &Path,
    legacy_doc: &toml::Table,
    pins: &config_core::provenance::Provenance,
    from: &Path,
    dry_run: bool,
) -> anyhow::Result<Vec<String>> {
    let imported = std::cell::RefCell::new(Vec::<String>::new());
    let patch = |base: &str| -> anyhow::Result<String> {
        let mut target_doc: toml::Table = if base.trim().is_empty() {
            toml::Table::new()
        } else {
            base.parse().with_context(|| format!("cannot parse {}", target.display()))?
        };
        let mut document = config_core::writer::parse_config_document(base, target)?;
        let mut added = Vec::new();
        let mut conflicts = Vec::new();
        merge_legacy_table(&mut target_doc, legacy_doc, &[], &mut added, &mut conflicts);
        if !conflicts.is_empty() {
            bail!(
                "not imported: {} already sets {} to a different value. Resolve the conflict by \
                 hand, then import again.",
                target.display(),
                conflicts.join(", ")
            );
        }
        let added_keys: Vec<String> =
            added.iter().map(|(segments, _)| segments.join(".")).collect();
        refuse_pinned_imports(pins, &added_keys, from)?;
        for (segments, value) in &added {
            let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
            config_core::writer::set_item_at(&mut document, &segments, value)?;
        }
        let rendered = document.to_string();
        if let Err(faults) =
            config_core::loader::parse_layer(&rendered, config_core::Scope::WorkspaceFile)
        {
            bail!(
                "the merged workspace file would not be a valid configuration layer — {}",
                config_core::LayerFault::join(&faults)
            );
        }
        *imported.borrow_mut() = added_keys;
        Ok(rendered)
    };
    if dry_run {
        let base = match std::fs::read_to_string(target) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", target.display()));
            }
        };
        patch(&base)?;
    } else {
        config_core::writer::commit_patch_cas(
            target,
            &patch,
            &config_core::writer::CasOptions::default(),
        )?;
    }
    Ok(imported.into_inner())
}

/// Merge `source` into `target` leaf by leaf, recording each key added (its
/// path and value, for the patch to apply) and each dotted key `target` already
/// sets to a different value. Tables merge; everything else — arrays included —
/// is a leaf, as in the configuration merge.
fn merge_legacy_table(
    target: &mut toml::Table,
    source: &toml::Table,
    prefix: &[String],
    imported: &mut Vec<(Vec<String>, toml::Value)>,
    conflicts: &mut Vec<String>,
) {
    for (key, value) in source {
        let mut path = prefix.to_vec();
        path.push(key.clone());
        match (target.get_mut(key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(incoming)) => {
                merge_legacy_table(existing, incoming, &path, imported, conflicts);
            }
            (Some(existing), incoming) => {
                if existing != incoming {
                    conflicts.push(path.join("."));
                }
            }
            (None, incoming) => {
                target.insert(key.clone(), incoming.clone());
                imported.push((path, incoming.clone()));
            }
        }
    }
}

/// `ah workspace create`: place an `.ah-workspace` marker at `path`.
///
/// Refused when `path` already has one: overwriting it would discard the
/// workspace's identity — an enrolled `ws_<ULID>` that tasks, sessions and the
/// server's catalog refer to — and its configuration-source declaration.
async fn run_create(path: &Path, name: Option<&str>) -> anyhow::Result<()> {
    let marker = path.join(workspace::WORKSPACE_MARKER);
    if marker.symlink_metadata().is_ok() {
        bail!(
            "{} already exists; `ah workspace create` does not overwrite a workspace's \
             declaration (it may carry an enrolled identity). Edit it, or use \
             `ah workspace enroll` to give the workspace an identity.",
            marker.display()
        );
    }
    std::fs::create_dir_all(path)?;

    let config = WorkspaceConfig {
        name: name.map(|s| s.to_string()),
        ..WorkspaceConfig::default()
    };
    let config_path = workspace::write_workspace_config(path, &config)?;

    println!("Created workspace at: {}", path.display());
    println!("Configuration: {}", config_path.display());

    if let Some(ws) = workspace::detect_workspace(path) {
        println!("Workspace ID: {}", ws.id);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier;
    use ah_workspace_delta::{DeltaConfig, compute_workspace_delta};
    use config_core::provenance::{Provenance, Scope};
    use std::fs::File;

    /// `ah workspace import-legacy-config` refuses to move a value a pin bound
    /// below the workspace-file scope covers — a whole imported table under a
    /// pinned key, a `[general]` key by its loaded name — naming each pin, and
    /// lets everything else through (a pin of the workspace file itself binds
    /// only the scopes above it).
    #[test]
    #[serial_test::parallel(env)]
    fn an_import_under_a_lower_pin_is_refused_naming_the_pin() {
        let mut pins = Provenance::default();
        pins.pinned_by.insert("ui_broker.mode".to_owned(), Scope::System);
        pins.pinned_by.insert("theme".to_owned(), Scope::DbTeam);
        pins.pinned_by.insert("editor".to_owned(), Scope::WorkspaceFile);
        let from = Path::new("legacy.toml");

        let error = refuse_pinned_imports(
            &pins,
            &[
                "ui_broker".to_owned(),
                "general.theme".to_owned(),
                "editor".to_owned(),
            ],
            from,
        )
        .expect_err("refused under the pins");
        assert_eq!(
            error.to_string(),
            format!(
                "not imported: Cannot import 'ui_broker' in workspace-file scope: it is enforced \
                 by the system scope's pin on 'ui_broker.mode', which a workspace-file value \
                 cannot override; Cannot import 'theme' in workspace-file scope: it is enforced \
                 by the db-team scope's pin on 'theme', which a workspace-file value cannot \
                 override. The admin-enforced values are in effect; remove those settings from \
                 {} and import again.",
                from.display()
            )
        );
        refuse_pinned_imports(&pins, &["editor".to_owned(), "repo.name".to_owned()], from)
            .expect("unpinned keys and the file's own pin import");
    }

    /// The pin refusal is part of the import's compare-and-swap patch: the dry
    /// run and the commit both refuse a key a system pin covers, and the
    /// workspace file is left byte for byte; with the pin gone the same import
    /// is made.
    #[test]
    #[serial_test::parallel(env)]
    fn the_import_patch_refuses_a_pinned_key_in_the_dry_run_and_the_commit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join(".agents").join("workspace.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let seed = "# the team workspace\neditor = \"mine\" # keep\n";
        std::fs::write(&target, seed).unwrap();
        let legacy: toml::Table = "[ui_broker]\nmode = \"full\"\n".parse().unwrap();
        let from = dir.path().join(".ah").join("config.toml");
        let mut pins = Provenance::default();
        pins.pinned_by.insert("ui_broker".to_owned(), Scope::System);

        for dry_run in [true, false] {
            let error = apply_legacy_import(&target, &legacy, &pins, &from, dry_run)
                .expect_err("refused under the pin");
            assert!(
                error.to_string().starts_with(
                    "not imported: Cannot import 'ui_broker' in workspace-file scope: it is \
                     enforced by the system scope's pin on 'ui_broker'"
                ),
                "dry run {dry_run}: {error}"
            );
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                seed,
                "dry run {dry_run}: nothing is written"
            );
        }

        let imported = apply_legacy_import(&target, &legacy, &Provenance::default(), &from, false)
            .expect("imported without the pin");
        assert_eq!(imported, vec!["ui_broker".to_string()]);
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(
            text.contains("editor = \"mine\" # keep") && text.contains("mode = \"full\""),
            "{text}"
        );
    }
    use std::io::Write;
    use std::process::Command;

    /// Self-Hosted-Fleet M9: `ah workspace import-legacy-config` adds the
    /// legacy keys as a format-preserving patch committed through the
    /// compare-and-swap writer. The workspace file's comments and other keys
    /// survive, an edit an editor makes inside the race window is kept, and a
    /// dry run writes nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_legacy_import_keeps_comments_and_a_concurrent_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join(".agents").join("workspace.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let seed = "# the team workspace\neditor = \"mine\" # keep\n";
        std::fs::write(&target, seed).unwrap();
        let legacy: toml::Table = "editor = \"mine\"\nui = \"tui\"\n".parse().unwrap();

        let no_pins = config_core::provenance::Provenance::default();
        let from = dir.path().join(".ah").join("config.toml");
        let dry = apply_legacy_import(&target, &legacy, &no_pins, &from, true).expect("dry run");
        assert_eq!(dry, vec!["ui".to_string()]);
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            seed,
            "a dry run writes nothing"
        );

        let imported = config_core::writer::test_hooks::with_external_edit_before_publish(
            |path| {
                let mut text = std::fs::read_to_string(path).unwrap();
                text.push_str("# added in an editor\n");
                std::fs::write(path, text).unwrap();
            },
            || apply_legacy_import(&target, &legacy, &no_pins, &from, false),
        )
        .expect("import");
        assert_eq!(imported, vec!["ui".to_string()]);
        let text = std::fs::read_to_string(&target).unwrap();
        for kept in [
            "# the team workspace",
            "editor = \"mine\" # keep",
            "# added in an editor",
        ] {
            assert!(text.contains(kept), "lost `{kept}`:\n{text}");
        }
        let parsed: toml::Value = text.parse().unwrap();
        assert_eq!(parsed["ui"].as_str(), Some("tui"), "{text}");
    }

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "ah-workspace-delta-apply-{}-{}.log",
                name,
                std::process::id()
            ));
            let file = File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{msg}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = std::fs::metadata(&self.path) {
                    eprintln!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                }
            }
        }
    }

    fn git(repo: &Path, args: &[&str], log: &mut TestLog) {
        log.record(&format!("git -C {} {}", repo.display(), args.join(" ")));
        let output = Command::new("git").arg("-C").arg(repo).args(args).output().expect("run git");
        if !output.status.success() {
            log.record(&format!("status: {}", output.status));
            log.record(&format!(
                "stdout: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
            log.record(&format!(
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
            panic!(
                "git command failed: git -C {} {}",
                repo.display(),
                args.join(" ")
            );
        }
    }

    fn init_repo(repo: &Path, log: &mut TestLog) {
        std::fs::create_dir_all(repo).expect("create repo");
        git(repo, &["init", "--quiet"], log);
        git(
            repo,
            &["config", "user.email", "ah-test@example.invalid"],
            log,
        );
        git(repo, &["config", "user.name", "AH Test"], log);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn apply_delta_file_to_workspace_applies_tracked_dirty_change() {
        let mut log = TestLog::new("tracked-dirty-change");
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        init_repo(&source, &mut log);
        std::fs::write(source.join("README.md"), "clean\n").expect("write source file");
        git(&source, &["add", "README.md"], &mut log);
        git(&source, &["commit", "--quiet", "-m", "clean"], &mut log);
        let ancestor = Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse");
        assert!(ancestor.status.success());
        let ancestor = String::from_utf8(ancestor.stdout).expect("utf8 commit");
        let ancestor = ancestor.trim().to_string();

        std::fs::write(source.join("README.md"), "dirty\n").expect("write dirty source file");
        let source_repo = VcsRepo::new(&source).expect("source repo");
        let delta = compute_workspace_delta(
            &source_repo,
            &ancestor,
            &DeltaConfig {
                include_untracked: false,
                max_file_size: None,
            },
        )
        .expect("compute delta");
        let delta_file = temp.path().join("delta.json");
        std::fs::write(
            &delta_file,
            serde_json::to_vec_pretty(&delta).expect("serialize delta"),
        )
        .expect("write delta");

        let source_arg = source.to_string_lossy().to_string();
        git(
            temp.path(),
            &["clone", "--quiet", &source_arg, "target"],
            &mut log,
        );
        git(&target, &["checkout", "--quiet", &ancestor], &mut log);

        let result =
            apply_delta_file_to_workspace(&target, &delta_file).expect("apply delta from file");
        assert!(result.success);
        assert_eq!(
            std::fs::read_to_string(target.join("README.md")).expect("read target file"),
            "dirty\n"
        );
    }

    /// A catalog server named by the checkout's own configuration (the repo
    /// scopes, or a workspace file nobody enrolled) is recognized as such, so
    /// enrollment commands refuse it and `ah workspace show` does not ask it;
    /// a server the user named (flag, user configuration) is not.
    #[test]
    #[serial_test::parallel(env)]
    fn a_server_named_by_the_checkout_is_recognized() {
        let config: crate::config::Config =
            serde_json::from_value(serde_json::json!({"remote-server": "http://repo.example"}))
                .expect("config");
        let named_by = |scope: Option<Scope>| {
            let mut provenance = Provenance::default();
            if let Some(scope) = scope {
                provenance.winner.insert("remote-server".to_string(), scope);
            }
            enrollment::checkout_named_server(&RestTargetArgs::default(), &config, &provenance)
        };
        assert_eq!(named_by(Some(Scope::Repo)), Some("repo"));
        assert_eq!(named_by(Some(Scope::RepoUser)), Some("repo-user"));
        assert_eq!(named_by(Some(Scope::WorkspaceFile)), Some("workspace-file"));
        assert_eq!(
            named_by(None),
            Some("unknown"),
            "unknown provenance fails closed"
        );
        // Controls: the user's own configuration and environment.
        assert_eq!(named_by(Some(Scope::User)), None);
        assert_eq!(named_by(Some(Scope::Env)), None);
        // A workspace file whose loaded revision is the enrolled one is configured.
        let mut enrolled = Provenance::default();
        enrolled.winner.insert("remote-server".to_string(), Scope::WorkspaceFile);
        enrolled.layer_tiers.insert(Scope::WorkspaceFile, ConfigScopeTier::Configured);
        assert_eq!(
            enrollment::checkout_named_server(&RestTargetArgs::default(), &config, &enrolled),
            None
        );
        // An explicit --remote-server overrides whatever the checkout said.
        let mut repo = Provenance::default();
        repo.winner.insert("remote-server".to_string(), Scope::Repo);
        let flag = RestTargetArgs {
            remote_server: Some("http://mine.example".to_string()),
            ..Default::default()
        };
        assert_eq!(
            enrollment::checkout_named_server(&flag, &config, &repo),
            None
        );
    }
}
