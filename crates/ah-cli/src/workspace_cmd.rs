// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace` — Workspace management commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use crate::config::{ConfigResult, WorkspaceResolution};
use crate::rest_cli::{RestTarget, RestTargetArgs, TargetEndpoint, resolve_target_endpoint};
use crate::workspace_enrollment as enrollment;
use crate::workspace_template as template;
use ah_core::workspace::{self, WorkspaceConfig, WorkspaceUid};
use ah_core::workspace_source::{SourceOutcome, WorkspaceSourceDecl, WorkspaceSourceKind};
use ah_local_db::{AcceptedSource, CatalogWorkspace, EnrollmentState, SourceKind};
use ah_process_output::ReliableOutput;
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
    /// Initialize a workspace, optionally from a workspace template (the
    /// enabled practices, organizational roles, directory skeleton and
    /// recurring schedules of an operating model)
    Init(InitArgs),
    /// List and inspect the available workspace templates
    Templates(TemplatesArgs),
    /// Show the workspace's org-chart and heartbeats: roles by department,
    /// the people holding them, escalation chains, persistent agents,
    /// recurring schedules and the spend circuit-breaker, from its configuration
    #[command(name = "org-chart")]
    OrgChart(OrgChartArgs),
    /// Approve a top-up of a window of the workspace's tripped spend circuit
    /// breaker (the approval its trip page offers): needs spend.approve
    /// within your [org.spend] monthly envelope
    #[command(name = "approve-breaker")]
    ApproveBreaker(ApproveBreakerArgs),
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

/// `ah workspace init`.
#[derive(Args, Debug, Clone, Default)]
pub struct InitArgs {
    /// Directory to initialize (default: the current directory); created when
    /// it does not exist
    pub path: Option<PathBuf>,
    /// Apply this workspace template (see `ah workspace templates list`)
    #[arg(long, value_name = "NAME")]
    pub template: Option<String>,
    /// List the available workspace templates and exit
    #[arg(long = "list-templates", conflicts_with = "template")]
    pub list_templates: bool,
    /// Compute and print the plan (configuration keys, roles, schedules,
    /// directories, setup hints) without writing anything
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Override a template option or a `<practice>.<option>` value; a key the
    /// template does not declare is refused
    #[arg(long = "set", value_name = "KEY=VALUE", requires = "template")]
    pub set: Vec<String>,
    /// Enable a department SaaS connector Extension and report the vault
    /// credentials it still needs
    #[arg(long = "with", value_name = "CONNECTOR", requires = "template")]
    pub with: Vec<String>,
    /// Name for a newly created `.ah-workspace` (an existing one is kept as is)
    #[arg(long)]
    pub name: Option<String>,
    /// Print machine-readable JSON instead of text
    #[arg(long)]
    pub json: bool,
}

/// `ah workspace org-chart`.
#[derive(Args, Debug, Clone, Default)]
pub struct OrgChartArgs {
    /// Workspace path (default: the workspace of the current directory)
    pub path: Option<PathBuf>,
    /// Print the projection as JSON (the document `GET
    /// /api/v1/workspaces/{id}/org-chart` answers) instead of text
    #[arg(long)]
    pub json: bool,
}

/// `ah workspace approve-breaker` (`specs/Spend-Circuit-Breakers.md` §
/// "Workspace-Template Circuit Breaker", item 11).
#[derive(Args, Debug, Clone)]
pub struct ApproveBreakerArgs {
    /// The workspace's identity (`ws_<ULID>`; the trip page's workspaceId)
    pub workspace_id: String,
    /// The tripped window of its circuit breaker
    #[arg(long, value_name = "WINDOW", value_parser = ["daily", "monthly"])]
    pub window: String,
    /// The top-up of the window's ceiling: `+$50`, `+$12.50` or `+50usd` add
    /// to it, `$150` or `150usd` set it (above what was spent and above the
    /// ceiling in force)
    #[arg(
        long = "approve-budget",
        value_name = "DELTA",
        allow_hyphen_values = true
    )]
    pub approve_budget: String,
    /// The top-up of the breaker's other window when it would keep the
    /// breaker tripped: `org=<delta>` in the --approve-budget grammar
    #[arg(
        long = "top-up",
        value_name = "LEVEL=DELTA",
        allow_hyphen_values = true
    )]
    pub top_up: Vec<String>,
    /// The approval's note, kept in the audit row
    #[arg(long, value_name = "NOTE")]
    pub reason: Option<String>,
    /// Print the server's answer as JSON
    #[arg(long)]
    pub json: bool,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah workspace templates`.
#[derive(Args)]
pub struct TemplatesArgs {
    #[command(subcommand)]
    pub command: TemplatesCommands,
}

#[derive(Subcommand)]
pub enum TemplatesCommands {
    /// List the installed and built-in workspace templates
    List {
        /// Print a JSON array instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Show a template's options, practices, directories, roles, escalation
    /// chains, schedules, triggers and recommended connectors
    Show {
        /// The template name
        name: String,
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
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
    /// The project materializer that plans the workspace's membership: the id
    /// of a materializer the server has registered (`plain-git`, `reprobuild`,
    /// ...). The server, the workspace feed and execution profile previews
    /// plan the workspace through it. Default: the built-in plain Git one
    #[arg(long, value_name = "ID", value_parser = parse_materializer_id)]
    pub materializer: Option<String>,
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// A materializer id as the registry spells one (`--materializer`).
fn parse_materializer_id(raw: &str) -> Result<String, String> {
    if ah_project_materializer::registry::is_valid_id(raw) {
        Ok(raw.to_string())
    } else {
        Err("a materializer id is lowercase letters, digits, '-' and '_' (at most 64)".to_string())
    }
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
        WorkspaceCommands::Init(init) => run_workspace_init(init, cwd, config),
        WorkspaceCommands::Templates(templates) => run_workspace_templates(templates, config),
        WorkspaceCommands::OrgChart(org_chart) => run_org_chart(org_chart, cwd, config),
        WorkspaceCommands::ApproveBreaker(approve) => {
            Box::pin(run_approve_breaker(approve, config)).await
        }
        WorkspaceCommands::Create { path, name } => run_create(path, name.as_deref()).await,
        WorkspaceCommands::Repos { path, format } => {
            run_repos(path.as_deref().unwrap_or(cwd), format).await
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
fn accepted_source(
    resolution: &WorkspaceResolution,
    materializer: Option<&str>,
) -> anyhow::Result<AcceptedSource> {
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
                materializer: materializer.map(str::to_string),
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
            materializer: materializer.map(str::to_string),
        }),
        SourceOutcome::DatabaseOnly => Ok(AcceptedSource {
            kind: SourceKind::DbOnly,
            repository: None,
            path: None,
            revision: None,
            materializer: materializer.map(str::to_string),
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
        materializer: source.materializer.clone(),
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
            if let Some(materializer) = &source.materializer {
                let _ = write!(text, " planned by {materializer}");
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
    let source = accepted_source(&resolution, args.materializer.as_deref())?;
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
        None => accepted_source(&resolution, None)?,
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
    /// The URL Git fetches (`insteadOf` applied), with its user info removed:
    /// a token or password embedded in a remote URL is never printed.
    url: String,
    /// The remote's state in the repository state fetcher's model, `null`
    /// when the fetcher has none for it ([`RemoteStateReport`]).
    fetcher: Option<RemoteStateReport>,
}

/// One remote's state in the repository state fetcher's model, as
/// `ah workspace repos` reports it (`specs/Repository-State-Fetcher.md`
/// § "Reading and subscribing", "Surfaces"; `specs/Workspaces.md`
/// § "`ah workspace repos`"). Read from the daemon's database, read-only.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct RemoteStateReport {
    /// `pending`, `ok`, `auth_required`, `not_found`, `unreachable`,
    /// `timed_out`, `offline` or `error`.
    state: &'static str,
    /// Git's reason for the last failure, `None` after a success. The store
    /// holds it with no credential (§ "Privacy").
    error: Option<String>,
    /// The remote's default branch, `None` when it advertises none.
    default_branch: Option<String>,
    /// The default branch's tip.
    default_tip: Option<String>,
    /// When the last successful round confirmed this state, `None` before
    /// the first.
    confirmed_at: Option<String>,
    /// When a round last ran.
    last_attempt_at: Option<String>,
    /// When the next round is due.
    next_due_at: Option<String>,
    /// `active` or `dormant`.
    tier: &'static str,
    /// Whether the fetcher refreshes the model: `false` when
    /// `repository-fetcher.enabled` is off, or the section is refused, in
    /// this configuration; the model then keeps its last state.
    refreshing: bool,
}

impl RemoteStateReport {
    fn from_record(record: &ah_local_db::RemoteRecord, refreshing: bool) -> Self {
        Self {
            state: record.state.as_str(),
            // The fetcher stores Git's reason with the URLs it tried
            // redacted; any other `scheme://user:password@` form Git may have
            // printed is removed here too, so no credential is shown whatever
            // spelling of the URL the message carries.
            error: record
                .last_error
                .as_deref()
                .map(ah_git_remote_identity::redact_user_info_in_text),
            default_branch: record.default_branch.clone(),
            default_tip: record.default_tip.clone(),
            confirmed_at: record.confirmed_at.clone(),
            last_attempt_at: record.last_attempt_at.clone(),
            next_due_at: record.next_due_at.clone(),
            tier: record.tier.as_str(),
            refreshing,
        }
    }

    /// The one-line text form, below the repository's line.
    fn render(&self) -> String {
        let mut line = self.state.to_string();
        if let Some(error) = &self.error {
            let _ = write!(line, " ({})", error.lines().next().unwrap_or_default());
        }
        match (&self.default_branch, &self.default_tip) {
            (Some(branch), Some(tip)) => {
                let _ = write!(line, "; default {branch} at {}", short_commit(tip));
            }
            (Some(branch), None) => {
                let _ = write!(line, "; default {branch}");
            }
            _ => {}
        }
        let _ = write!(
            line,
            "; confirmed {}",
            self.confirmed_at.as_deref().unwrap_or("never")
        );
        if self.refreshing {
            if let Some(due) = &self.next_due_at {
                let _ = write!(line, "; next round {due}");
            }
        } else {
            line.push_str(
                "; not being refreshed (background fetching is off in this configuration)",
            );
        }
        line
    }
}

/// The first 12 characters of a commit id.
fn short_commit(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// The repository state fetcher's model in the daemon's database, opened
/// read-only (`ah_local_db::connection::open_sqlite_read_only`): the database
/// belongs to the daemon, and listing repositories never migrates or writes
/// it. Absent when there is no daemon database, or it cannot be read.
struct FetcherModel {
    pool: ah_local_db::AnyPool,
}

impl FetcherModel {
    async fn open() -> Option<Self> {
        let path = ah_local_db::Database::default_daemon_path().ok()?;
        let pool = ah_local_db::connection::open_sqlite_read_only(&path).await.ok()?;
        Some(Self { pool })
    }

    /// The model of `checkout`'s remote `remote_name`, whose URL is
    /// `configured` as written and `effective` as Git fetches it. The remote
    /// is identified as the fetcher identifies it
    /// (`ah_repository_fetcher::remote::remote_key`), so a remote the fetcher
    /// models through another checkout (a sibling workspace) is found too.
    /// When several organizations model it, the one whose mapping names this
    /// checkout is preferred, else the first.
    async fn remote(
        &self,
        checkout: &Path,
        remote_name: &str,
        configured: &str,
        effective: &str,
    ) -> Option<ah_local_db::RemoteRecord> {
        let (key, _) =
            ah_repository_fetcher::remote::remote_key(configured, effective, checkout).ok()?;
        let remote_id = key.remote_id();
        let store = ah_local_db::RepositoryFetcherStore::new(&self.pool);
        let checkout_path = checkout.to_string_lossy();
        let mut first = None;
        for org_id in store.org_ids().await.ok()? {
            let Ok(Some(record)) = store.remote(&org_id, &remote_id).await else {
                continue;
            };
            let mapped = store
                .remote_for_checkout(&org_id, &checkout_path, remote_name)
                .await
                .ok()
                .flatten();
            if mapped.as_deref() == Some(remote_id.as_str()) {
                return Some(record);
            }
            first.get_or_insert(record);
        }
        first
    }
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
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .reliable_output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `ah workspace repos`: each repository of the workspace with its VCS, current
/// branch and remotes, and each remote's state in the repository state
/// fetcher's model (RSF-M1 stage 4).
async fn run_repos(path: &Path, format: &OutputFormat) -> anyhow::Result<()> {
    let ws = workspace::detect_workspace(path)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected at {}", path.display()))?;
    let model = FetcherModel::open().await;
    // The daemon's own reading of the section (host configuration), not this
    // invocation's, which may include the workspace's layers.
    let refreshing = crate::repository_fetcher_config::refreshing();
    let mut reports = Vec::new();
    for repo in workspace::enumerate_repos(&ws.root) {
        let vcs = vcs_of(&repo);
        let (branch, remotes) = if vcs == "git" {
            let branch = git_field(&repo, &["symbolic-ref", "--short", "-q", "HEAD"])
                .filter(|branch| !branch.is_empty());
            let names: Vec<String> = git_field(&repo, &["remote"])
                .unwrap_or_default()
                .lines()
                .filter(|name| !name.is_empty() && !name.starts_with('-'))
                .map(str::to_string)
                .collect();
            let mut remotes = Vec::new();
            for name in names {
                // As the fetcher reads it: the URL as written, and the URL Git
                // fetches with `insteadOf` applied.
                let configured =
                    git_field(&repo, &["config", "--get", &format!("remote.{name}.url")])
                        .unwrap_or_default();
                let effective =
                    git_field(&repo, &["ls-remote", "--get-url", &name]).unwrap_or_default();
                let fetcher = match &model {
                    Some(model) if !configured.is_empty() && !effective.is_empty() => model
                        .remote(&repo, &name, &configured, &effective)
                        .await
                        .map(|record| RemoteStateReport::from_record(&record, refreshing)),
                    _ => None,
                };
                remotes.push(RemoteReport {
                    url: ah_git_remote_identity::redact_user_info(&effective),
                    name,
                    fetcher,
                });
            }
            (branch, remotes)
        } else {
            (None, Vec::new())
        };
        let relative = repo.strip_prefix(&ws.root).unwrap_or(&repo);
        reports.push(RepoReport {
            name: repo.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            path: if relative.as_os_str().is_empty() {
                ".".to_string()
            } else {
                relative.display().to_string()
            },
            vcs,
            branch,
            remotes,
        });
    }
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
                for remote in &repo.remotes {
                    if let Some(state) = &remote.fetcher {
                        println!("  {}: {}", remote.name, state.render());
                    }
                }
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

/// `ah workspace init`: resolve the stores this machine's configuration
/// selects, then [`init_with`].
pub fn run_workspace_init(
    args: &InitArgs,
    cwd: &Path,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let store = crate::extensions_resolve::resolution_store(config);
    let credentials_dir = ah_credentials::CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        &config.provenance,
        crate::config::base_config_dir(&config.paths),
    )
    .ok()
    .and_then(|credentials| credentials.storage_dir().ok());
    let probe = template::VaultCredentialProbe::new(credentials_dir);
    let mut stdout = std::io::stdout().lock();
    init_with(args, cwd, &store, &probe, &config.provenance, &mut stdout)
}

/// `ah workspace init` over explicit inputs, writing its report to `out`.
///
/// - `--list-templates` is `ah workspace templates list`.
/// - With `--template`, the template is planned ([`template::plan_workspace_template`])
///   and, unless `--dry-run`, applied ([`template::apply_plan`]). The plan is
///   fully validated before the first byte is written, so a refused `--set`,
///   an unknown template or a pinned key leaves the disk as it was.
/// - Without one, `.ah-workspace` is created if the workspace has none and
///   otherwise left alone.
pub fn init_with(
    args: &InitArgs,
    cwd: &Path,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    probe: &dyn template::CredentialProbe,
    pins: &config_core::provenance::Provenance,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    if args.list_templates {
        return write_template_list(store, args.json, out);
    }
    let root = match &args.path {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => cwd.join(path),
        None => cwd.to_path_buf(),
    };

    let Some(name) = &args.template else {
        // A bare init: the marker and nothing else.
        let marker = template::plan_marker(&root, args.name.as_deref())?;
        if !args.dry_run {
            template::write_marker(&root, &marker, template::Anchor::CreateIfMissing)?;
        }
        let verb = match (&marker, args.dry_run) {
            (template::MarkerPlan::Create { .. }, true) => "Would create",
            (template::MarkerPlan::Create { .. }, false) => "Created",
            (template::MarkerPlan::Keep { .. }, _) => "Kept",
        };
        if args.json {
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "dry_run": args.dry_run,
                    "root": root,
                    "marker": marker,
                }))?
            )?;
        } else {
            writeln!(out, "{verb} .ah-workspace in {}", root.display())?;
        }
        return Ok(());
    };

    let request = template::TemplateRequest {
        template: name.clone(),
        overrides: args.set.clone(),
        connectors: args.with.clone(),
        name: args.name.clone(),
    };
    let context = template::PlanContext {
        store,
        credentials: probe,
        pins,
    };
    let (plan, report) = template::plan_and_apply(
        &context,
        &root,
        &request,
        args.dry_run,
        template::Anchor::CreateIfMissing,
    )?;
    if args.json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "dry_run": args.dry_run,
                "plan": plan,
                "applied": report,
            }))?
        )?;
    } else {
        write!(out, "{}", template::render_plan(&plan, report.is_some()))?;
    }
    Ok(())
}

/// `ah workspace org-chart [PATH] [--json]`: project the workspace's merged
/// configuration (the workspace file, the DB workspace layer when this machine
/// has one, and the layers above) and print it.
fn run_org_chart(args: &OrgChartArgs, cwd: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    let start = match &args.path {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => cwd.join(path),
        None => cwd.to_path_buf(),
    };
    let resolution = WorkspaceResolution::detect(&start).ok_or_else(|| {
        anyhow::anyhow!(
            "No workspace detected at {}. Specify a workspace path or run from within one.",
            start.display()
        )
    })?;
    // The ambient configuration was loaded for the current directory; another
    // workspace's chart needs that workspace's own layers.
    let loaded;
    let resolved_json = if args.path.is_some() {
        loaded = crate::config::load_config(Some(&start.to_string_lossy()), None, None)?;
        &loaded.resolved_json
    } else {
        &config.resolved_json
    };
    let identity = resolution
        .workspace
        .config
        .as_ref()
        .and_then(|declaration| declaration.id.as_ref())
        .map(|uid| uid.as_str().to_string());
    let store = crate::extensions_resolve::resolution_store(config);
    let mut stdout = std::io::stdout().lock();
    org_chart_with(
        args,
        identity.as_deref(),
        resolved_json,
        &store,
        &mut stdout,
    )
}

/// `ah workspace org-chart` over an explicit merged configuration and
/// template store, writing the chart (text, or JSON with `--json`) to `out`.
/// Degradations (a recorded template that is not installed) follow the text
/// chart as notes and are left out of the JSON document, which is exactly the
/// REST projection.
pub fn org_chart_with(
    args: &OrgChartArgs,
    workspace_id: Option<&str>,
    config: &serde_json::Value,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    let projected = crate::workspace_org_chart::project_local(workspace_id, config, store)?;
    if args.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&projected.chart)?)?;
    } else {
        write!(
            out,
            "{}",
            crate::workspace_org_chart::render_text(&projected.chart, &projected.notes)
        )?;
    }
    Ok(())
}

/// The approval `ah workspace approve-breaker` sends: the --approve-budget and
/// --top-up grammar of `ah session resume`, refused before a request is sent
/// when a delta or a level does not parse.
fn approve_breaker_request(
    args: &ApproveBreakerArgs,
) -> anyhow::Result<ah_rest_api_contract::ApproveWorkspaceBreakerRequest> {
    let mut budget = ah_rest_api_contract::ApproveBudgetRequest::from_delta(
        &args.approve_budget,
        args.reason.clone(),
    )?;
    budget.top_ups = ah_rest_api_contract::BudgetAncestorTopUp::from_flags(&args.top_up)?;
    Ok(ah_rest_api_contract::ApproveWorkspaceBreakerRequest::of_window(&args.window, budget))
}

/// `ah workspace approve-breaker <WORKSPACE_ID> --window <WINDOW>
/// --approve-budget <DELTA> [--top-up org=<DELTA>] [--reason <NOTE>]`: ask
/// the server to raise the tripped window's ceiling
/// (`POST /api/v1/workspaces/{id}/breaker/approve`). When the target is this
/// machine's daemon the local approver credential is presented, as `ah
/// session resume --approve-budget` does.
async fn run_approve_breaker(
    args: &ApproveBreakerArgs,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    let request = approve_breaker_request(args)?;
    let target = args.target.client_or_observe_local_daemon(&config.config).await?;
    let token = crate::proposals_cmd::approver_token_for(&target, &args.target)?;
    let approved = target
        .rest_client()
        .approve_workspace_breaker(&args.workspace_id, &request, token.as_deref())
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "approving the circuit breaker of workspace {} failed: {}",
                args.workspace_id,
                crate::rest_cli::describe_rest_client_error(&error)
            )
        })?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&approved)?);
    } else {
        println!("{}", breaker_approval_text(&approved));
    }
    Ok(())
}

/// The text form of a breaker approval: what was raised, to what, by whom,
/// the breaker's state after it, and each other raised window and resumed
/// session.
fn breaker_approval_text(
    approved: &ah_rest_api_contract::ApproveWorkspaceBreakerResponse,
) -> String {
    let usd = |value: u64| format!("${:.2}", value as f64 / 1_000_000.0);
    let mut text = format!(
        "approved +{} on the {} window of workspace {}'s circuit breaker, its ceiling now {} \
         ({} spent), by {} (override {}); the window is {}",
        usd(approved.delta),
        approved.window,
        approved.workspace_id,
        usd(approved.new_limit),
        usd(approved.spent),
        approved.approved_by,
        approved.override_id,
        approved.state,
    );
    for ancestor in &approved.ancestors {
        text.push_str(&format!(
            "\nraised the {} {} window by +{}, now {} ({} spent) (override {})",
            ancestor.scope,
            ancestor.window,
            usd(ancestor.delta),
            usd(ancestor.new_limit),
            usd(ancestor.spent),
            ancestor.override_id,
        ));
    }
    for session in &approved.resumed {
        text.push_str(&format!(
            "\nresumed {} ({})",
            session.session_id, session.status
        ));
        if let Some(detail) = &session.detail {
            text.push_str(&format!(": {detail}"));
        }
    }
    text
}

/// `ah workspace templates list|show`.
pub fn run_workspace_templates(args: &TemplatesArgs, config: &ConfigResult) -> anyhow::Result<()> {
    let store = crate::extensions_resolve::resolution_store(config);
    let mut stdout = std::io::stdout().lock();
    templates_with(&args.command, &store, &mut stdout)
}

/// `ah workspace templates` over an explicit store, writing to `out`.
pub fn templates_with(
    command: &TemplatesCommands,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    match command {
        TemplatesCommands::List { json } => write_template_list(store, *json, out),
        TemplatesCommands::Show { name, json } => {
            let detail = template::template_detail(store, name)?;
            if *json {
                writeln!(out, "{}", serde_json::to_string_pretty(&detail)?)?;
            } else {
                write!(out, "{}", template::render_template_detail(&detail))?;
            }
            Ok(())
        }
    }
}

/// The template table (or JSON array). Extensions whose manifests could not be
/// read are reported on stderr in both forms, never dropped.
fn write_template_list(
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    json: bool,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<()> {
    let listing = template::list_templates(store);
    for problem in &listing.problems {
        eprintln!("warning: {problem}");
    }
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&listing.templates)?)?;
        return Ok(());
    }
    if listing.templates.is_empty() {
        writeln!(out, "No workspace templates are installed.")?;
        return Ok(());
    }
    let width = listing.templates.iter().map(|t| t.name.len()).max().unwrap_or(0);
    for entry in &listing.templates {
        writeln!(
            out,
            "{:<width$}  {:<16}  {:<9}  {}",
            entry.name,
            entry.autonomy_mode,
            entry.source,
            entry.title.as_deref().unwrap_or(&entry.description),
        )?;
    }
    Ok(())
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
mod approve_breaker_tests {
    //! `ah workspace approve-breaker`'s parsing and text, without a server.
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: WorkspaceCommands,
    }

    fn parsed(argv: &[&str]) -> anyhow::Result<ApproveBreakerArgs> {
        let cli = Cli::try_parse_from(
            std::iter::once("workspace")
                .chain(std::iter::once("approve-breaker"))
                .chain(argv.iter().copied()),
        )?;
        match cli.command {
            WorkspaceCommands::ApproveBreaker(args) => Ok(args),
            _ => anyhow::bail!("not approve-breaker"),
        }
    }

    /// The flags become the request: the window, the --approve-budget delta
    /// (an addition or a new ceiling) and the other window's --top-up.
    #[test]
    fn the_flags_become_the_breaker_approval() -> anyhow::Result<()> {
        let args = parsed(&[
            "ws_01JABCDEFGHJKMNPQRSTVWXYZ0",
            "--window",
            "monthly",
            "--approve-budget",
            "+$50",
            "--top-up",
            "org=$150",
            "--reason",
            "launch week",
        ])?;
        let request = approve_breaker_request(&args)?;
        assert_eq!(request.window, "monthly");
        assert_eq!(request.unit, ah_rest_api_contract::BudgetTopUpUnit::Usd);
        assert_eq!(request.mode, ah_rest_api_contract::BudgetTopUpMode::Add);
        assert_eq!(request.amount, 50_000_000);
        assert_eq!(request.reason.as_deref(), Some("launch week"));
        assert_eq!(request.top_ups.len(), 1);
        assert_eq!(
            request.top_ups[0].mode,
            ah_rest_api_contract::BudgetTopUpMode::Set
        );
        assert_eq!(request.top_ups[0].amount, 150_000_000);
        let set = approve_breaker_request(&parsed(&[
            "ws_01JABCDEFGHJKMNPQRSTVWXYZ0",
            "--window",
            "daily",
            "--approve-budget",
            "$3000",
        ])?)?;
        assert_eq!(set.mode, ah_rest_api_contract::BudgetTopUpMode::Set);
        assert_eq!(set.amount, 3_000_000_000);
        Ok(())
    }

    /// A window other than daily or monthly, and a delta outside the
    /// grammar, are refused before any request is sent.
    #[test]
    fn a_bad_window_or_delta_is_refused_before_a_request() -> anyhow::Result<()> {
        assert!(parsed(&["ws_1", "--window", "weekly", "--approve-budget", "+$5"]).is_err());
        let bad_delta = parsed(&["ws_1", "--window", "daily", "--approve-budget", "+5eur"])?;
        assert!(approve_breaker_request(&bad_delta).is_err());
        let bad_level = parsed(&[
            "ws_1",
            "--window",
            "daily",
            "--approve-budget",
            "+$5",
            "--top-up",
            "team=+$5",
        ])?;
        assert!(approve_breaker_request(&bad_level).is_err());
        Ok(())
    }

    /// The text names the window, the new ceiling, the approver and the
    /// state after the approval.
    #[test]
    fn the_text_says_what_was_raised() {
        let text = breaker_approval_text(&ah_rest_api_contract::ApproveWorkspaceBreakerResponse {
            workspace_id: "ws_1".to_string(),
            window: "monthly".to_string(),
            override_id: "o-1".to_string(),
            delta: 50_000_000,
            new_limit: 2_550_000_000,
            spent: 2_525_000_000,
            approved_by: "fiona".to_string(),
            state: "armed".to_string(),
            ancestors: Vec::new(),
            resumed: Vec::new(),
        });
        assert_eq!(
            text,
            "approved +$50.00 on the monthly window of workspace ws_1's circuit breaker, its \
             ceiling now $2550.00 ($2525.00 spent), by fiona (override o-1); the window is armed"
        );
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the workspace commands.
    //!
    //! Test doubles, and why each is needed:
    //!
    //! - `test_approving_proposal_executes_effect_once_with_idempotency_receipt`
    //!   (Department SaaS Connectors M3) runs the real REST server
    //!   (`RestHarness`, real handlers over a real database), the Extension
    //!   store on disk (`$AH_HOME/extensions`), the workspace, the proposal
    //!   store and artifact, the CLI command functions and the REST client
    //!   between them. Two things stand in. The connector's HTTP endpoint is a
    //!   local stub MCP server (`ah_extensions::test_support`) that records
    //!   every `tools/call` and honours `Idempotency-Key`, because "executed
    //!   once" and "never executed" are claims about the receiver's side of the
    //!   boundary and only a recording receiver can show them; no SaaS account
    //!   or external network is involved. And the in-process server is
    //!   advertised as this home's daemon by a PID file written the way the
    //!   daemon writes its own, because `ah proposals` presents the approver
    //!   credential only to the server this machine's daemon PID file names, and
    //!   a real daemon process would change nothing under test.
    //! - The other tests describe their own fixtures where they are set up.

    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier;
    use ah_process_output::ReliableOutput;
    use ah_workspace_delta::{DeltaConfig, compute_workspace_delta};
    use config_core::provenance::{Provenance, Scope};
    use std::fs::File;

    /// RSF-M1 stage 4: the `fetcher` object `ah workspace repos` builds from
    /// the fetcher's store carries Git's reason through
    /// [`ah_git_remote_identity::redact_user_info_in_text`], so a password in
    /// a URL spelling the fetcher's own redaction did not catch never reaches
    /// either output form. The record is built here rather than by a round,
    /// because a round stores the error already redacted
    /// (`ah_repository_fetcher`); this is the second line of defence the
    /// command adds on top.
    #[test]
    #[serial_test::parallel(env)]
    fn the_fetcher_state_shows_its_error_without_user_info() {
        use ah_local_db::{MirrorKind, RemoteRecord, RemoteState, RemoteTier};

        let record = RemoteRecord {
            org_id: "org-a".to_string(),
            remote_id: "0".repeat(32),
            canonical_remote: Some("example.com/r".to_string()),
            display_url: "https://example.com/r.git".to_string(),
            fetch_urls: vec!["https://example.com/r.git".to_string()],
            last_fetch_url: None,
            mirror_kind: MirrorKind::Daemon,
            default_branch: None,
            default_tip: None,
            generation: 1,
            state: RemoteState::Unreachable,
            last_error: Some(
                "fatal: unable to access 'https://owner:s3cret-token@example.com/r.git/': 403"
                    .to_string(),
            ),
            last_attempt_at: None,
            confirmed_at: None,
            changed_at: None,
            consecutive_failures: 1,
            next_due_at: None,
            tier: RemoteTier::Active,
        };
        let report = RemoteStateReport::from_record(&record, true);
        let error = report.error.as_deref().expect("the error is shown");
        assert_eq!(
            error,
            "fatal: unable to access 'https://example.com/r.git/': 403"
        );
        let json = serde_json::to_string(&report).expect("serialize the report");
        for output in [json, report.render()] {
            assert!(!output.contains("s3cret-token"), "{output}");
            assert!(!output.contains("owner"), "{output}");
        }
    }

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
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .reliable_output()
            .expect("run git");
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
            .reliable_output()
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

    // -----------------------------------------------------------------
    // `ah workspace init --template` / `ah workspace templates`
    //
    // No mocks: every test runs the real planner and materializer against a
    // real temporary directory, the real embedded built-in templates, a real
    // on-disk installed-Extension store where a practice or connector has to
    // resolve, and the real vault probe (which, with no vault on the device,
    // reports a credential as unknown rather than being faked).
    // -----------------------------------------------------------------

    use ah_extensions::builtin::InstalledWithBuiltins;
    use std::collections::BTreeMap;

    /// The embedded built-ins (the six shipped templates) with `installed`
    /// Extension roots beneath them.
    fn template_store(installed: Vec<PathBuf>) -> InstalledWithBuiltins {
        InstalledWithBuiltins::new(installed, &ah_lib_loader::AhLib::embedded())
    }

    /// Run `ah workspace init` with `args`, returning what it printed.
    fn run_init_with(
        args: &InitArgs,
        cwd: &Path,
        store: &InstalledWithBuiltins,
        pins: &Provenance,
    ) -> anyhow::Result<String> {
        let probe = template::VaultCredentialProbe::new(None);
        let mut out = Vec::new();
        init_with(args, cwd, store, &probe, pins, &mut out)?;
        Ok(String::from_utf8(out).expect("utf-8 output"))
    }

    fn init(args: &InitArgs, cwd: &Path) -> anyhow::Result<String> {
        run_init_with(
            args,
            cwd,
            &template_store(Vec::new()),
            &Provenance::default(),
        )
    }

    fn init_args(template: &str, extra: impl FnOnce(&mut InitArgs)) -> InitArgs {
        let mut args = InitArgs {
            template: Some(template.to_string()),
            ..InitArgs::default()
        };
        extra(&mut args);
        args
    }

    /// Seat a person bound to an account in `role` of the workspace file
    /// `ah workspace init --template` wrote in `dir`. A template declares
    /// roles, not people, and a workspace with a spend ceiling resolves only
    /// once someone on its `spend.approve` chain can be paged
    /// (`OrgContext::with_governance_from_config`).
    fn seat_bound_person(dir: &Path, role: &str) {
        use std::io::Write as _;
        let path = dir.join(".agents/workspace.toml");
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
        write!(
            file,
            "\n[[org.people]]\nid = \"seated-{role}\"\nroles = [\"{role}\"]\n\
             ah-user-ids = [\"acct-{role}\"]\n"
        )
        .expect("append");
    }

    fn read_toml(path: &Path) -> toml::Table {
        std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
            .parse()
            .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
    }

    /// `table[a][b][c]...`, panicking with the path when a step is missing.
    fn at<'a>(table: &'a toml::Table, path: &[&str]) -> &'a toml::Value {
        let mut current: &toml::Value =
            table.get(path[0]).unwrap_or_else(|| panic!("missing {}", path.join(".")));
        for step in &path[1..] {
            current = current.get(*step).unwrap_or_else(|| panic!("missing {}", path.join(".")));
        }
        current
    }

    /// Every file under `root` with its bytes, for before/after comparisons.
    fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    out.insert(format!("{rel}/"), Vec::new());
                    walk(&path, root, out);
                } else {
                    // A dangling symlink has no content to compare.
                    out.insert(rel, std::fs::read(&path).unwrap_or_default());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    /// Install a practice Extension with one `string` option into `store_root`.
    fn install_practice(store_root: &Path, name: &str, option: &str, option_type: &str) {
        let dir = store_root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"test practice\"\n\
                 categories = [\"practice\"]\n\n[[options]]\nkey = \"{option}\"\n\
                 type = \"{option_type}\"\n"
            ),
        )
        .unwrap();
    }

    /// `ah workspace init --template solo-full-company` writes `.ah-workspace`,
    /// the workspace file with the enabled practices and org roles, and a
    /// starter README in every template directory — and the written workspace
    /// file loads as the workspace-file configuration layer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_template_scaffolds_directories_and_workspace_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = init(&init_args("solo-full-company", |_| {}), dir.path()).expect("init");
        let root = dir.path();

        assert!(root.join(".ah-workspace").is_file(), "marker written");

        let config = read_toml(&root.join(".agents/workspace.toml"));
        assert_eq!(
            at(&config, &["extensions", "solo-full-company", "enabled"]).as_bool(),
            Some(true)
        );
        assert_eq!(
            at(&config, &["workspace_template", "autonomy_mode"]).as_str(),
            Some("department-owner")
        );
        let practices: Vec<&str> = at(&config, &["workspace_template", "enabled_practices"])
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        for practice in [
            "spec-driven-development",
            "agents-branch-workflow",
            "workspace-coordinator",
            "spec-index-agent",
            "cross-vendor-review",
        ] {
            assert!(practices.contains(&practice), "{practice} in {practices:?}");
        }
        // A built-in practice is enabled. The practices whose Extensions do not
        // exist yet are reported as setup hints and not enabled (a launch
        // refuses a missing Extension).
        assert_eq!(
            at(
                &config,
                &["extensions", "spec-driven-development", "enabled"]
            )
            .as_bool(),
            Some(true)
        );
        let absent = output
            .lines()
            .find(|line| line.contains("practices not available"))
            .unwrap_or_else(|| panic!("a hint for the absent practices: {output}"));
        assert!(
            absent.contains("workspace-coordinator") && !absent.contains("spec-driven-development"),
            "{absent}"
        );
        // The department practices are built in (operator decision K), so the
        // template enables them instead of reporting them.
        for practice in ["accounting-operations", "marketing-operations"] {
            assert_eq!(
                at(&config, &["extensions", practice, "enabled"]).as_bool(),
                Some(true),
                "{practice}"
            );
            assert!(!absent.contains(practice), "{practice}: {absent}");
        }
        // The built-in `agents-branch-workflow` requires `repository-class`,
        // which the template does not set: enabled without it, every launch
        // assembling its fragment would refuse, so it is a hint naming the
        // `--set` that enables it, and not enabled.
        assert!(
            output.contains(
                "practice 'agents-branch-workflow' needs a value for its required \
                             option(s) repository-class"
            ) && output.contains("--set agents-branch-workflow.repository-class=<value>"),
            "{output}"
        );
        assert!(
            config.get("extensions").unwrap().get("agents-branch-workflow").is_none(),
            "{config:?}"
        );
        // With the class given, it is enabled and gets it.
        let classed = tempfile::tempdir().expect("tempdir");
        init(
            &init_args("solo-full-company", |a| {
                a.set = vec!["agents-branch-workflow.repository-class=product".into()];
            }),
            classed.path(),
        )
        .expect("init with the class");
        let classed = read_toml(&classed.path().join(".agents/workspace.toml"));
        assert_eq!(
            at(
                &classed,
                &["extensions", "agents-branch-workflow", "enabled"]
            )
            .as_bool(),
            Some(true)
        );
        assert_eq!(
            at(
                &classed,
                &[
                    "extensions",
                    "agents-branch-workflow",
                    "options",
                    "repository-class"
                ]
            )
            .as_str(),
            Some("product")
        );

        let roles = at(&config, &["org", "roles"]).as_array().unwrap();
        let role_ids: Vec<&str> =
            roles.iter().filter_map(|r| r.get("id").and_then(toml::Value::as_str)).collect();
        assert!(role_ids.contains(&"founder_owner"), "{role_ids:?}");
        assert_eq!(
            at(&config, &["org", "spend", "founder_owner", "monthly-usd"]).as_integer(),
            Some(2500)
        );
        assert_eq!(
            at(&config, &["org", "escalation", "spend.approve"]).as_array().unwrap().last(),
            Some(&toml::Value::String("founder_owner".into()))
        );
        assert_eq!(
            at(
                &config,
                &["schedules", "daily-cross-department-briefing", "cron"]
            )
            .as_str(),
            Some("0 8 * * *")
        );

        for directory in [
            "specs",
            "milestones",
            "issues",
            "departments/marketing",
            "departments/finance",
            "departments/legal",
        ] {
            let readme = root.join(directory).join("README.md");
            let text = std::fs::read_to_string(&readme)
                .unwrap_or_else(|e| panic!("{}: {e}", readme.display()));
            assert!(
                !text.trim().is_empty(),
                "{directory} README has starter text"
            );
        }

        // The real workspace resolution reads the file the command wrote.
        let resolution = WorkspaceResolution::resolve(root, None).expect("workspace detected");
        assert_eq!(
            resolution.workspace.detection_method,
            ah_core::workspace::DetectionMethod::ExplicitMarker
        );
        match &resolution.source.outcome {
            SourceOutcome::Loaded(layer) => {
                assert!(
                    layer.contents.contains("founder_owner"),
                    "{}",
                    layer.contents
                )
            }
            other => panic!("workspace file not loaded: {other:?}"),
        }
    }

    /// `--dry-run` prints the planned keys, roles, schedules and directories
    /// and leaves the disk exactly as it was — in an empty target, in an
    /// existing tree, and with JSON output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_dry_run_leaves_disk_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");

        // A target that does not exist is not created.
        let target = dir.path().join("fresh");
        let args = init_args("finance-and-legal", |a| {
            a.dry_run = true;
            a.path = Some(target.clone());
        });
        let output = init(&args, dir.path()).expect("dry run");
        assert!(
            !target.exists(),
            "a dry run creates nothing, not even the directory"
        );
        for expected in [
            "Dry run: nothing was written.",
            "extensions.finance-and-legal.enabled",
            "finance_legal_owner",
            "daily-ledger-and-token-reconciliation",
            "0 6 * * *",
            "create departments/finance/inbox/, README.md: create",
            "create departments/legal/msas/",
            "spend.approve",
        ] {
            assert!(
                output.contains(expected),
                "missing `{expected}` in:\n{output}"
            );
        }

        // An existing tree is byte for byte what it was.
        let existing = dir.path().join("existing");
        std::fs::create_dir_all(existing.join("departments/finance")).unwrap();
        std::fs::write(existing.join("notes.txt"), "keep me").unwrap();
        std::fs::create_dir_all(existing.join(".agents")).unwrap();
        std::fs::write(
            existing.join(".agents/workspace.toml"),
            "# mine\neditor = \"x\"\n",
        )
        .unwrap();
        let before = snapshot_tree(&existing);
        let args = init_args("finance-and-legal", |a| {
            a.dry_run = true;
            a.path = Some(existing.clone());
            a.set = vec!["monthly_spend_cap_usd=900".into()];
        });
        init(&args, dir.path()).expect("dry run on an existing tree");
        assert_eq!(snapshot_tree(&existing), before);

        // JSON carries the same plan.
        let args = init_args("finance-and-legal", |a| {
            a.dry_run = true;
            a.json = true;
            a.path = Some(existing.clone());
        });
        let json: serde_json::Value =
            serde_json::from_str(&init(&args, dir.path()).unwrap()).expect("json");
        assert_eq!(json["dry_run"], true);
        assert!(json["applied"].is_null());
        let keys: Vec<&str> = json["plan"]["configuration"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["key"].as_str())
            .collect();
        assert!(
            keys.contains(&"extensions.finance-and-legal.enabled"),
            "{keys:?}"
        );
        assert!(keys.contains(&"org.roles[finance_legal_owner]"), "{keys:?}");
        assert_eq!(json["plan"]["marker"]["action"], "create");
        assert_eq!(snapshot_tree(&existing), before);
    }

    /// Re-running the command on an initialized workspace keeps its
    /// `ws_<ULID>` identity byte for byte, never overwrites a README the user
    /// changed, preserves the workspace file's own keys and comments, and a
    /// second identical run changes nothing at all.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_is_idempotent_and_preserves_existing_readmes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let marker = "id = \"ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6\"\nname = \"acme\"\n";
        std::fs::write(root.join(".ah-workspace"), marker).unwrap();
        std::fs::create_dir_all(root.join("specs/Marketing")).unwrap();
        std::fs::write(
            root.join("specs/Marketing/README.md"),
            "my own positioning notes\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".agents")).unwrap();
        std::fs::write(
            root.join(".agents/workspace.toml"),
            "# the team workspace\neditor = \"mine\" # keep\n\n[[org.roles]]\nid = \"contributor\"\ngrants = [\"task.create\"]\n",
        )
        .unwrap();

        let args = init_args("marketing-and-docs", |a| a.name = Some("ignored".into()));
        init(&args, root).expect("first run");
        assert_eq!(
            std::fs::read_to_string(root.join(".ah-workspace")).unwrap(),
            marker,
            "the identity (and everything else in the marker) is preserved"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("specs/Marketing/README.md")).unwrap(),
            "my own positioning notes\n",
            "a pre-existing README is never overwritten"
        );
        assert!(root.join("departments/marketing/battlecards/README.md").is_file());

        // The workspace file keeps the user's keys and comments, and the
        // user's role stays beside the template's.
        let config_text = std::fs::read_to_string(root.join(".agents/workspace.toml")).unwrap();
        assert!(
            config_text.contains("# the team workspace"),
            "{config_text}"
        );
        assert!(
            config_text.contains("editor = \"mine\" # keep"),
            "{config_text}"
        );
        let config = read_toml(&root.join(".agents/workspace.toml"));
        let role_ids: Vec<&str> = at(&config, &["org", "roles"])
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r.get("id").and_then(toml::Value::as_str))
            .collect();
        assert_eq!(role_ids, ["contributor", "marketing_owner"]);

        // The user edits a README the first run created; a second run keeps it.
        let edited = root.join("departments/marketing/battlecards/README.md");
        std::fs::write(&edited, "edited by the user\n").unwrap();
        let before = snapshot_tree(root);
        let args = init_args("marketing-and-docs", |a| a.json = true);
        let json: serde_json::Value =
            serde_json::from_str(&init(&args, root).expect("second run")).expect("json");
        assert_eq!(
            snapshot_tree(root),
            before,
            "a second identical run changes nothing"
        );
        assert_eq!(json["applied"]["configuration_changed"], false);
        assert_eq!(json["applied"]["marker_written"], false);
        assert_eq!(
            json["applied"]["directories_created"],
            serde_json::json!([])
        );
        assert_eq!(json["applied"]["readmes_created"], serde_json::json!([]));
        assert_eq!(json["plan"]["marker"]["action"], "keep");
        assert_eq!(
            json["plan"]["marker"]["id"],
            "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6"
        );
        assert_eq!(
            std::fs::read_to_string(&edited).unwrap(),
            "edited by the user\n"
        );
    }

    /// `--set` overrides template defaults in the workspace file after being
    /// validated and interpolated by the template resolver; an unknown key, a
    /// value of the wrong type and a value that interpolates to nonsense fail
    /// closed with nothing written.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_set_override_validates_and_interpolates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("ws");
        let args = init_args("solo-full-company", |a| {
            a.path = Some(root.clone());
            a.set = vec![
                "promote_target=main".into(),
                "monthly_spend_cap_usd=1000".into(),
                "daily_briefing_cron=30 7 * * 1-5".into(),
            ];
        });
        init(&args, dir.path()).expect("init with overrides");
        let config = read_toml(&root.join(".agents/workspace.toml"));
        let options = |key: &str| {
            at(
                &config,
                &["extensions", "solo-full-company", "options", key],
            )
        };
        assert_eq!(options("promote_target").as_str(), Some("main"));
        assert_eq!(options("monthly_spend_cap_usd").as_integer(), Some(1000));
        assert_eq!(
            options("min_review_vendors").as_integer(),
            Some(2),
            "a default is typed"
        );
        // Interpolated into the role envelope and the schedule.
        assert_eq!(
            at(&config, &["org", "spend", "founder_owner", "monthly-usd"]).as_integer(),
            Some(1000)
        );
        assert_eq!(
            at(
                &config,
                &["schedules", "daily-cross-department-briefing", "cron"]
            )
            .as_str(),
            Some("30 7 * * 1-5")
        );

        // Fail-closed cases: each leaves a fresh directory empty.
        let cases: [(&str, &str); 6] = [
            ("bogus_key=1", "unknown --set key 'bogus_key'"),
            ("monthly_spend_cap_usd=lots", "is not an integer"),
            ("daily_briefing_cron=every day", "cron"),
            // The built-in practice resolves, so its own schema refuses the key.
            ("agents-branch-workflow.nope=1", "unknown option key 'nope'"),
            ("no-equals-sign", "KEY=VALUE"),
            ("=value", "empty key"),
        ];
        for (set, expected) in cases {
            let fresh = tempfile::tempdir().unwrap();
            let args = init_args("solo-full-company", |a| a.set = vec![set.to_string()]);
            let error = init(&args, fresh.path()).expect_err(set);
            assert!(format!("{error:#}").contains(expected), "{set}: {error:#}");
            assert!(
                snapshot_tree(fresh.path()).is_empty(),
                "{set} wrote something"
            );
        }
        // A key given twice is ambiguous.
        let fresh = tempfile::tempdir().unwrap();
        let args = init_args("solo-full-company", |a| {
            a.set = vec!["promote_target=a".into(), "promote_target=b".into()];
        });
        assert!(init(&args, fresh.path()).is_err());
        assert!(snapshot_tree(fresh.path()).is_empty());
    }

    /// The zero-human option contract lands in the workspace file: the
    /// question-automation mode becomes `question_automation.mode`, the review
    /// vendor count and both spend ceilings are typed template options, and the
    /// monthly ceiling is the autonomous role's `[org.spend]` envelope.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_maps_the_zero_human_option_contract() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = init_args("zero-human-maintainer", |a| {
            a.set = vec![
                "min_review_vendors=4".into(),
                "daily_spend_cap_usd=75".into(),
            ];
        });
        init(&args, dir.path()).expect("init");
        let config = read_toml(&dir.path().join(".agents/workspace.toml"));
        assert_eq!(
            at(&config, &["question_automation", "mode"]).as_str(),
            Some("oracle-consensus")
        );
        let options = |key: &str| {
            at(
                &config,
                &["extensions", "zero-human-maintainer", "options", key],
            )
        };
        assert_eq!(options("min_review_vendors").as_integer(), Some(4));
        assert_eq!(options("daily_spend_cap_usd").as_integer(), Some(75));
        assert_eq!(options("monthly_spend_cap_usd").as_integer(), Some(1000));
        assert_eq!(
            at(
                &config,
                &["org", "spend", "autonomous_maintainer", "monthly-usd"]
            )
            .as_integer(),
            Some(1000)
        );
        assert_eq!(
            at(
                &config,
                &["org", "spend", "human_maintainer", "monthly-usd"]
            )
            .as_str(),
            Some("unlimited")
        );
        // The maintainer's webhook trigger and fallback sweep are both written.
        assert_eq!(
            at(
                &config,
                &["triggers", "issue-and-pr-webhook-triage", "source"]
            )
            .as_str(),
            Some("http-webhook")
        );
        assert_eq!(
            at(
                &config,
                &["schedules", "issue-and-pr-webhook-triage-sweep", "cron"]
            )
            .as_str(),
            Some("*/20 * * * *")
        );

        // A department-owner template sets no question automation.
        let other = tempfile::tempdir().unwrap();
        init(&init_args("engineering-department", |_| {}), other.path()).unwrap();
        assert!(
            read_toml(&other.path().join(".agents/workspace.toml"))
                .get("question_automation")
                .is_none()
        );
    }

    /// The file `ah workspace init` writes is what the zero-human consumers
    /// read: the governance resolves from it (`OrgContext`), and a blocking
    /// question in that workspace routes to oracle consensus whatever
    /// `--auto-answer` resolved to. No mocks: the real materializer output
    /// feeds the real `ah-org-context` and `auto_answer` code.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_output_drives_governance_and_question_routing() {
        use crate::auto_answer::{
            QuestionRoute, question_automation_mode_from_config, route_blocking_question,
        };
        use ah_domain_types::{AutoAnswerCategory, QuestionAutomationMode};

        let dir = tempfile::tempdir().expect("tempdir");
        let args = init_args("zero-human-company", |a| {
            a.set = vec![
                "min_review_vendors=4".into(),
                "daily_spend_cap_usd=75".into(),
            ];
        });
        init(&args, dir.path()).expect("init");
        seat_bound_person(dir.path(), "human_trustee");
        let toml_config = read_toml(&dir.path().join(".agents/workspace.toml"));
        let config: serde_json::Value =
            serde_json::to_value(&toml_config).expect("toml converts to json");
        let org: ah_config_types::org::OrgConfig =
            toml_config["org"].clone().try_into().expect("org section parses");

        let ctx = ah_org_context::OrgContext::from_config(Some(&org))
            .and_then(|c| c.with_governance_from_config(&config))
            .expect("the written file governs");
        assert_eq!(ctx.autonomy_mode(), ah_org_context::AutonomyMode::ZeroHuman);
        let policy = ctx.circuit_breaker_policy().expect("policy");
        assert_eq!(policy.min_consensus_vendors, 4);
        assert_eq!(policy.daily_ceiling_usd, Some(75.0));
        assert_eq!(policy.monthly_ceiling_usd, Some(2500.0));
        assert_eq!(
            policy.escalation_target_role.as_deref(),
            Some("human_trustee")
        );

        let mode = question_automation_mode_from_config(&config).expect("mode parses");
        assert_eq!(mode, QuestionAutomationMode::OracleConsensus);
        assert_eq!(mode, ctx.question_automation_mode());
        for set in [
            vec![AutoAnswerCategory::None],
            vec![AutoAnswerCategory::All],
        ] {
            assert_eq!(
                route_blocking_question(&set, mode, policy.min_consensus_vendors),
                QuestionRoute::OracleConsensus {
                    oracles: ["@spec-index", "@coordinator"],
                    min_vendors: 4
                },
                "{set:?}"
            );
        }

        // Negative control: a department-owner workspace writes no mode, so the
        // default routing applies and `--auto-answer none` reaches the human.
        let other = tempfile::tempdir().unwrap();
        init(&init_args("engineering-department", |_| {}), other.path()).unwrap();
        let other_config: serde_json::Value =
            serde_json::to_value(read_toml(&other.path().join(".agents/workspace.toml"))).unwrap();
        let other_mode = question_automation_mode_from_config(&other_config).unwrap();
        assert_eq!(other_mode, QuestionAutomationMode::Manager);
        assert_eq!(
            route_blocking_question(&[AutoAnswerCategory::None], other_mode, 1),
            QuestionRoute::HumanInbox
        );
        assert_eq!(
            route_blocking_question(&[AutoAnswerCategory::Questions], other_mode, 1),
            QuestionRoute::Manager
        );

        // An unrecognised mode is an error, never a silent human-Inbox route.
        let bad = serde_json::json!({ "question_automation": { "mode": "telepathy" } });
        assert!(question_automation_mode_from_config(&bad).is_err());
    }

    /// `ah workspace org-chart` over the file `ah workspace init --template`
    /// writes: the text and `--json` renderings agree with the workspace's
    /// configured roles, escalation paths and schedules, and with the circuit
    /// breaker the configured options set. No mocks: the real materializer
    /// writes the workspace file, the real `ah-org-context` projection reads it
    /// (as the merged configuration JSON `ah` loads), and the real embedded
    /// template manifests supply the department tags.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cli_workspace_org_chart_renders_text_and_json() {
        use ah_rest_api_contract::org::{
            CircuitBreakerStateNode, HeartbeatKind, OrgAutonomyMode, WorkspaceOrgChartResponse,
        };

        /// Run `ah workspace org-chart` over `dir`'s workspace file.
        fn org_chart(dir: &Path, json: bool) -> String {
            let config: serde_json::Value =
                serde_json::to_value(read_toml(&dir.join(".agents/workspace.toml")))
                    .expect("toml converts to json");
            let mut out = Vec::new();
            org_chart_with(
                &OrgChartArgs { path: None, json },
                None,
                &config,
                &template_store(Vec::new()),
                &mut out,
            )
            .expect("org-chart");
            String::from_utf8(out).expect("utf-8")
        }

        let dir = tempfile::tempdir().expect("tempdir");
        init(
            &init_args("zero-human-company", |a| {
                a.set = vec![
                    "min_review_vendors=4".into(),
                    "daily_spend_cap_usd=75".into(),
                ];
            }),
            dir.path(),
        )
        .expect("init");
        seat_bound_person(dir.path(), "human_trustee");
        let file = read_toml(&dir.path().join(".agents/workspace.toml"));

        // --json: the REST document, matching the configuration key for key.
        let chart: WorkspaceOrgChartResponse =
            serde_json::from_str(&org_chart(dir.path(), true)).expect("the JSON is the REST type");
        assert_eq!(chart.autonomy_mode, OrgAutonomyMode::ZeroHuman);
        assert_eq!(chart.template_name.as_deref(), Some("zero-human-company"));
        let configured_roles: Vec<&str> = file["org"]["roles"]
            .as_array()
            .expect("[[org.roles]]")
            .iter()
            .map(|role| role["id"].as_str().expect("role id"))
            .collect();
        assert_eq!(
            chart.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            configured_roles
        );
        let escalation = file["org"]["escalation"].as_table().expect("[org.escalation]");
        for (category, chain) in escalation {
            let projected = chart
                .escalation_chains
                .iter()
                .find(|c| &c.category == category)
                .unwrap_or_else(|| panic!("no chain for {category}"));
            let configured: Vec<&str> =
                chain.as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
            assert_eq!(projected.roles, configured, "{category}");
        }
        let schedules = file["schedules"].as_table().expect("[schedules]");
        let mut projected_schedules: Vec<(&str, &str)> = chart
            .heartbeats
            .iter()
            .filter(|h| h.kind == HeartbeatKind::Schedule)
            .map(|h| (h.id.as_str(), h.cron.as_deref().expect("cron")))
            .collect();
        projected_schedules.sort();
        let mut configured_schedules: Vec<(&str, &str)> = schedules
            .iter()
            .map(|(id, entry)| (id.as_str(), entry["cron"].as_str().expect("cron")))
            .collect();
        configured_schedules.sort();
        assert_eq!(projected_schedules, configured_schedules);
        assert!(!configured_schedules.is_empty());
        // The options set at init are the breaker's ceilings; nothing read the
        // ledger, so the spend is unknown and the state says so.
        let breaker = &chart.circuit_breaker;
        assert_eq!(breaker.daily.ceiling_usd, Some(75.0));
        assert_eq!(breaker.monthly.ceiling_usd, Some(2500.0));
        assert_eq!(breaker.min_consensus_vendors, 4);
        assert_eq!(breaker.state, CircuitBreakerStateNode::Unobserved);
        assert!(chart.heartbeats.iter().all(|h| h.live.is_none()));
        assert!(!chart.live_sources.scheduled_tasks);
        // The department tags come from the template manifest: the written
        // `[[org.roles]]` carries none.
        assert!(file["org"]["roles"][0].get("department").is_none());

        // Text: the same facts, human-readable.
        let text = org_chart(dir.path(), false);
        for expected in [
            "Org chart:",
            "Autonomy: zero-human; questions: oracle-consensus",
            "Live data: none (the workspace's configuration only)",
            "autonomous_governor",
            "human_trustee",
            "spend.approve: autonomous_governor -> human_trustee",
            "@coordinator (oracle, consensus voter)",
            "@spec-index (oracle, consensus voter)",
            "autonomous-goal-dispatch",
            "*/30 * * * *",
            "hourly-spend-and-policy-watchdog",
            "daily: ceiling $75, spend not read",
            "monthly: ceiling $2500, spend not read",
            "pages: human_trustee",
            "independent reviewer vendors required: 4",
            "unobserved",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        for (id, cron) in &configured_schedules {
            assert!(
                text.contains(id) && text.contains(cron),
                "{id} {cron}\n{text}"
            );
        }

        // A department-owner template groups its roles by department.
        let other = tempfile::tempdir().unwrap();
        init(&init_args("solo-full-company", |_| {}), other.path()).unwrap();
        seat_bound_person(other.path(), "founder_owner");
        let owner_text = org_chart(other.path(), false);
        assert!(
            owner_text.contains("Autonomy: department-owner; questions: manager"),
            "{owner_text}"
        );
        assert!(
            owner_text.contains("\n  marketing\n    marketing_owner"),
            "{owner_text}"
        );
        assert!(
            owner_text.contains("daily-cross-department-briefing"),
            "{owner_text}"
        );
        // The founder's $2500 envelope is the monthly ceiling; no ledger was read.
        assert!(
            owner_text.contains("monthly: ceiling $2500, spend not read"),
            "{owner_text}"
        );
        assert!(owner_text.contains("daily: no ceiling"), "{owner_text}");

        // The chart follows the file: a schedule added to it appears, and a
        // template recorded but not installed degrades to a note.
        let path = dir.path().join(".agents/workspace.toml");
        let mut edited = std::fs::read_to_string(&path).unwrap();
        edited.push_str(
            "\n[schedules.weekly-extra]\nenabled = true\ncron = \"5 4 * * 1\"\ntarget = \"@coordinator\"\n",
        );
        edited = edited.replace(
            "name = \"zero-human-company\"",
            "name = \"retired-template\"",
        );
        std::fs::write(&path, edited).unwrap();
        let text = org_chart(dir.path(), false);
        assert!(
            text.contains("weekly-extra") && text.contains("5 4 * * 1"),
            "{text}"
        );
        assert!(
            text.contains("Note: template 'retired-template' is not installed here"),
            "{text}"
        );
        let json: WorkspaceOrgChartResponse =
            serde_json::from_str(&org_chart(dir.path(), true)).expect("JSON");
        assert!(json.roles.iter().all(|r| r.department.is_none()));

        // A malformed schedule is refused, not drawn.
        std::fs::write(&path, "[schedules.broken]\nenabled = true\n").unwrap();
        let config: serde_json::Value = serde_json::to_value(read_toml(&path)).unwrap();
        let error = org_chart_with(
            &OrgChartArgs::default(),
            None,
            &config,
            &template_store(Vec::new()),
            &mut Vec::new(),
        )
        .expect_err("a schedule without a cron");
        assert!(
            format!("{error:#}").contains("schedules.broken.cron"),
            "{error:#}"
        );
    }

    /// A practice whose Extension is installed is enabled and gets its options
    /// (typed by the practice's own schema); a `--set <practice>.<option>` is
    /// validated against that schema.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_enables_resolvable_practices_and_types_their_options() {
        let store_root = tempfile::tempdir().unwrap();
        install_practice(
            store_root.path(),
            "agents-branch-workflow",
            "promote_target",
            "string",
        );
        install_practice(
            store_root.path(),
            "cross-vendor-review",
            "min_vendors",
            "int",
        );
        let store = template_store(vec![store_root.path().to_path_buf()]);

        let dir = tempfile::tempdir().unwrap();
        let args = init_args("zero-human-company", |a| {
            a.set = vec!["promote_target=trunk".into()];
        });
        let output =
            run_init_with(&args, dir.path(), &store, &Provenance::default()).expect("init");
        let config = read_toml(&dir.path().join(".agents/workspace.toml"));
        assert_eq!(
            at(
                &config,
                &["extensions", "agents-branch-workflow", "enabled"]
            )
            .as_bool(),
            Some(true)
        );
        assert_eq!(
            at(
                &config,
                &[
                    "extensions",
                    "agents-branch-workflow",
                    "options",
                    "promote_target"
                ]
            )
            .as_str(),
            Some("trunk")
        );
        // `cross-vendor-review.min_vendors` is "${options.min_review_vendors}": a
        // string in the template, an integer in the practice's schema.
        assert_eq!(
            at(
                &config,
                &[
                    "extensions",
                    "cross-vendor-review",
                    "options",
                    "min_vendors"
                ]
            )
            .as_integer(),
            Some(3)
        );
        let hint = output
            .lines()
            .find(|line| line.contains("practices not available"))
            .expect("a hint for the practices that are not installed");
        assert!(hint.contains("workspace-coordinator"), "{hint}");
        assert!(
            !hint.contains("cross-vendor-review") && !hint.contains("agents-branch-workflow"),
            "installed practices are not reported missing: {hint}"
        );

        // Nested override: validated by the installed practice's schema.
        let fresh = tempfile::tempdir().unwrap();
        let args = init_args("zero-human-company", |a| {
            a.set = vec!["cross-vendor-review.min_vendors=many".into()];
        });
        let error = run_init_with(&args, fresh.path(), &store, &Provenance::default())
            .expect_err("type mismatch");
        assert!(format!("{error:#}").contains("not an integer"), "{error:#}");
        assert!(snapshot_tree(fresh.path()).is_empty());
        let args = init_args("zero-human-company", |a| {
            a.set = vec!["cross-vendor-review.min_vendors=5".into()];
        });
        run_init_with(&args, fresh.path(), &store, &Provenance::default()).expect("valid nested");
        let config = read_toml(&fresh.path().join(".agents/workspace.toml"));
        assert_eq!(
            at(
                &config,
                &[
                    "extensions",
                    "cross-vendor-review",
                    "options",
                    "min_vendors"
                ]
            )
            .as_integer(),
            Some(5)
        );
    }

    /// `--with`: an installed connector is enabled and its vault credentials are
    /// reported as setup hints without failing; a recommended connector that is
    /// not installed is recorded and hinted; anything else fails closed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_with_connector_reports_credential_setup_hints() {
        let store_root = tempfile::tempdir().unwrap();
        let connector = store_root.path().join("stripe-finance");
        std::fs::create_dir_all(&connector).unwrap();
        std::fs::write(
            connector.join("extension.toml"),
            "name = \"stripe-finance\"\nversion = \"1.0.0\"\ndescription = \"stripe\"\n\n\
             [[credentials]]\nname = \"stripe-restricted-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = { env = \"STRIPE_API_KEY\" }\n",
        )
        .unwrap();
        // Every connector a built-in template recommends is built in since
        // M6, so an installed template recommends one no store holds
        // (`acme-clm-legal`).
        let template = store_root.path().join("acme-legal-desk");
        std::fs::create_dir_all(&template).unwrap();
        std::fs::write(
            template.join("extension.toml"),
            "name = \"acme-legal-desk\"\nversion = \"1.0.0\"\ndescription = \"legal desk\"\n\
             categories = [\"workspace-template\"]\n\n[workspace_template]\n\
             autonomy_mode = \"department-owner\"\n\
             recommended_connectors = [\"stripe-finance\", \"acme-clm-legal\"]\n\n\
             [[workspace_template.roles]]\nid = \"legal_owner\"\ntitle = \"Legal owner\"\n\
             department = \"legal\"\ngrants = [\"legal.approve\"]\n\n\
             [workspace_template.escalation]\ndefault = [\"legal_owner\"]\n\
             \"legal.approve\" = [\"legal_owner\"]\n",
        )
        .unwrap();
        let store = template_store(vec![store_root.path().to_path_buf()]);

        let dir = tempfile::tempdir().unwrap();
        let args = init_args("acme-legal-desk", |a| {
            a.with = vec!["stripe-finance".into(), "acme-clm-legal".into()];
        });
        let output =
            run_init_with(&args, dir.path(), &store, &Provenance::default()).expect("init");
        let config = read_toml(&dir.path().join(".agents/workspace.toml"));
        assert_eq!(
            at(&config, &["extensions", "stripe-finance", "enabled"]).as_bool(),
            Some(true)
        );
        assert!(
            config["extensions"].get("acme-clm-legal").is_none(),
            "an uninstalled connector is not enabled"
        );
        let recorded: Vec<&str> = at(&config, &["workspace_template", "connectors"])
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert_eq!(recorded, ["acme-clm-legal", "stripe-finance"]);
        assert!(
            output.contains("ah credentials add --service stripe --credential stripe-restricted-key --kind api_key"),
            "{output}"
        );
        assert!(
            output.contains("connector 'acme-clm-legal' is not installed"),
            "{output}"
        );

        // A name that is neither installed nor recommended is a typo.
        let fresh = tempfile::tempdir().unwrap();
        let args = init_args("solo-full-company", |a| {
            a.with = vec!["stirpe-finance".into()]
        });
        let error = run_init_with(&args, fresh.path(), &store, &Provenance::default())
            .expect_err("unknown connector");
        assert!(format!("{error:#}").contains("stirpe-finance"), "{error:#}");
        assert!(snapshot_tree(fresh.path()).is_empty());
    }

    /// `--with <preset>` means what it means on `ah <agent> --with`: a
    /// department preset enables its transitive `depends_on` stack, a preset
    /// whose member is not installed fails closed naming it, and nothing is
    /// written on the failure. Real installed Extensions in a tempdir store.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_with_preset_enables_the_connector_stack() {
        let store_root = tempfile::tempdir().unwrap();
        let install = |name: &str, body: &str| {
            let dir = store_root.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("extension.toml"),
                format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n{body}"),
            )
            .unwrap();
        };
        install("accounting-operations", "categories = [\"practice\"]\n");
        install(
            "stripe-finance",
            "categories = [\"saas-connector\"]\ndepends_on = [\"accounting-operations\"]\n\n\
             [connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.stripe.com\"]\n\
             read_only_tools = [{ tool = \"stripe.balance.get\", capability = \"payments.read\" }]\n\n\
             [[credentials]]\nname = \"stripe-restricted-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = { env = \"STRIPE_API_KEY\" }\n",
        );
        // `netsuite-accounting` is a connector no store holds (the packaged
        // finance connectors are built in, so they would resolve).
        install(
            "finance-suite",
            "categories = [\"department-preset\"]\n\
             depends_on = [\"stripe-finance\", \"netsuite-accounting\"]\n",
        );
        let store = template_store(vec![store_root.path().to_path_buf()]);

        // The preset names a connector that is not installed: refused whole.
        let fresh = tempfile::tempdir().unwrap();
        let args = init_args("solo-full-company", |a| {
            a.with = vec!["finance-suite".into()]
        });
        let error = run_init_with(&args, fresh.path(), &store, &Provenance::default())
            .expect_err("a preset with an uninstalled member");
        let message = format!("{error:#}");
        assert!(
            message.contains("'finance-suite' depends on 'netsuite-accounting'"),
            "{message}"
        );
        assert!(message.contains("known Extensions:"), "{message}");
        assert!(snapshot_tree(fresh.path()).is_empty());

        // Install the missing member: the whole stack is enabled, and the
        // credentials of the connectors in it are reported.
        install(
            "netsuite-accounting",
            "categories = [\"saas-connector\"]\n\n[connector_policy]\ndepartment = \"finance\"\nallowed_egress_hosts = [\"quickbooks.api.intuit.com\"]\nread_only_tools = [{ tool = \"quickbooks.accounts.list\", capability = \"ledger.read\" }]\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let output =
            run_init_with(&args, dir.path(), &store, &Provenance::default()).expect("init");
        let config = read_toml(&dir.path().join(".agents/workspace.toml"));
        for name in [
            "finance-suite",
            "stripe-finance",
            "netsuite-accounting",
            "accounting-operations",
        ] {
            assert_eq!(
                at(&config, &["extensions", name, "enabled"]).as_bool(),
                Some(true),
                "{name} is enabled by --with finance-suite"
            );
        }
        assert!(
            output.contains("ah credentials add --service stripe --credential stripe-restricted-key --kind api_key"),
            "{output}"
        );
    }

    /// Merging into a workspace file that already declares an organization keeps
    /// the user's entries and refuses a result whose roles, people and
    /// escalation no longer add up — before writing anything.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_refuses_an_invalid_merged_organization() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".agents/workspace.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // A person holding a role nothing defines: the template's roles do not
        // make the merged organization valid, so the merge is refused.
        let seed = "[[org.people]]\nid = \"p\"\nroles = [\"ghost\"]\n";
        std::fs::write(&file, seed).unwrap();
        let error = init(&init_args("solo-full-company", |_| {}), dir.path())
            .expect_err("dangling role reference");
        assert!(format!("{error:#}").contains("[org]"), "{error:#}");
        assert_eq!(
            snapshot_tree(dir.path()).len(),
            2,
            "only .agents and the seed file"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), seed);
    }

    /// A key an admin pinned below the workspace-file scope is refused, by the
    /// dry run and the real run alike, and nothing is written.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_refuses_pinned_keys() {
        let mut pins = Provenance::default();
        pins.pinned_by.insert("question_automation.mode".to_owned(), Scope::System);
        let store = template_store(Vec::new());
        for dry_run in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let args = init_args("zero-human-company", |a| a.dry_run = dry_run);
            let error = run_init_with(&args, dir.path(), &store, &pins).expect_err("pinned");
            assert!(
                format!("{error:#}").contains("question_automation"),
                "dry run {dry_run}: {error:#}"
            );
            assert!(
                snapshot_tree(dir.path()).is_empty(),
                "dry run {dry_run} wrote something"
            );
        }
        // The same template initializes where nothing is pinned.
        let dir = tempfile::tempdir().unwrap();
        run_init_with(
            &init_args("zero-human-company", |_| {}),
            dir.path(),
            &store,
            &Provenance::default(),
        )
        .expect("unpinned");
    }

    /// A template directory reached through a symlink that leaves the workspace
    /// is refused rather than written through.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_refuses_a_directory_symlinked_out_of_the_workspace() {
        let outside = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("specs")).unwrap();
        let error = init(&init_args("engineering-department", |_| {}), dir.path())
            .expect_err("symlink escape");
        assert!(
            format!("{error:#}").contains("leaves the workspace"),
            "{error:#}"
        );
        assert!(
            snapshot_tree(outside.path()).is_empty(),
            "nothing written through the link"
        );
        assert!(!dir.path().join(".agents").exists());
    }

    /// The paths the template writes outside its own directories (`.agents`,
    /// `.agents/workspace.toml`, `.ah-workspace`) get the same symlink
    /// refusal as a template directory: one leaving the workspace is refused by
    /// the dry run and the real run alike, before anything is written, and the
    /// target outside is left untouched.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_refuses_managed_paths_symlinked_out_of_the_workspace() {
        use std::os::unix::fs::symlink;
        // Each case links one managed path to something outside, and says what
        // the outside holds beforehand.
        for case in ["agents-dir", "workspace-file", "marker", "dangling-marker"] {
            for dry_run in [true, false] {
                let outside = tempfile::tempdir().unwrap();
                let dir = tempfile::tempdir().unwrap();
                match case {
                    "agents-dir" => {
                        symlink(outside.path(), dir.path().join(".agents")).unwrap();
                    }
                    "workspace-file" => {
                        std::fs::create_dir(dir.path().join(".agents")).unwrap();
                        let target = outside.path().join("workspace.toml");
                        std::fs::write(&target, "[org]\n").unwrap();
                        symlink(&target, dir.path().join(".agents/workspace.toml")).unwrap();
                    }
                    "marker" => {
                        let target = outside.path().join("marker");
                        std::fs::write(&target, "name = \"x\"\n").unwrap();
                        symlink(&target, dir.path().join(".ah-workspace")).unwrap();
                    }
                    _ => {
                        symlink(
                            outside.path().join("missing"),
                            dir.path().join(".ah-workspace"),
                        )
                        .unwrap();
                    }
                }
                let before_outside = snapshot_tree(outside.path());
                let before_inside = snapshot_tree(dir.path());
                let error = init(
                    &init_args("solo-full-company", |a| a.dry_run = dry_run),
                    dir.path(),
                )
                .expect_err("symlink escape");
                let text = format!("{error:#}");
                assert!(
                    text.contains("leaves the workspace") || text.contains("broken symlink"),
                    "{case} (dry run {dry_run}): {text}"
                );
                assert_eq!(
                    snapshot_tree(outside.path()),
                    before_outside,
                    "{case} (dry run {dry_run}): wrote outside the workspace"
                );
                assert_eq!(
                    snapshot_tree(dir.path()),
                    before_inside,
                    "{case} (dry run {dry_run}): wrote inside the workspace"
                );
            }
        }
    }

    /// A managed path that is a symlink staying inside the workspace is
    /// accepted, as a template directory is.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_accepts_a_managed_path_symlinked_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("real-agents")).unwrap();
        std::os::unix::fs::symlink("real-agents", dir.path().join(".agents")).unwrap();
        init(&init_args("solo-full-company", |_| {}), dir.path()).expect("inside link");
        assert!(dir.path().join("real-agents/workspace.toml").is_file());
    }

    /// `ah workspace init` with no template creates only the marker, once.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_without_template_creates_only_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let args = InitArgs {
            name: Some("plain".into()),
            ..InitArgs::default()
        };
        init(&args, dir.path()).expect("init");
        assert_eq!(
            snapshot_tree(dir.path()).keys().cloned().collect::<Vec<_>>(),
            [".ah-workspace"]
        );
        let marker = std::fs::read_to_string(dir.path().join(".ah-workspace")).unwrap();
        assert!(marker.contains("name = \"plain\""), "{marker}");
        let again = InitArgs {
            name: Some("different".into()),
            ..InitArgs::default()
        };
        let output = init(&again, dir.path()).expect("re-init");
        assert!(output.starts_with("Kept"), "{output}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".ah-workspace")).unwrap(),
            marker
        );
    }

    /// `templates list` and `templates show`, in text and JSON, over the six
    /// built-ins and an installed template that shadows one of them.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_templates_list_and_show() {
        let store = template_store(Vec::new());
        let run = |command: TemplatesCommands| -> String {
            let mut out = Vec::new();
            templates_with(&command, &store, &mut out).expect("templates");
            String::from_utf8(out).unwrap()
        };

        let listed: serde_json::Value =
            serde_json::from_str(&run(TemplatesCommands::List { json: true })).expect("json");
        let names: Vec<&str> =
            listed.as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "engineering-department",
                "finance-and-legal",
                "marketing-and-docs",
                "solo-full-company",
                "zero-human-company",
                "zero-human-maintainer",
            ]
        );
        let company = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "zero-human-company")
            .unwrap();
        assert_eq!(company["autonomy_mode"], "zero-human");
        for field in [
            "title",
            "description",
            "enabled_practices",
            "recommended_connectors",
        ] {
            assert!(!company[field].is_null(), "{field}");
        }
        let text = run(TemplatesCommands::List { json: false });
        assert!(
            text.contains("solo-full-company") && text.contains("department-owner"),
            "{text}"
        );

        let shown: serde_json::Value = serde_json::from_str(&run(TemplatesCommands::Show {
            name: "zero-human-maintainer".into(),
            json: true,
        }))
        .expect("json");
        assert_eq!(shown["autonomy_mode"], "zero-human");
        let option_keys: Vec<&str> = shown["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["key"].as_str())
            .collect();
        assert!(
            option_keys.contains(&"daily_spend_cap_usd"),
            "{option_keys:?}"
        );
        assert_eq!(
            shown["workspace_template"]["triggers"][0]["id"],
            "issue-and-pr-webhook-triage"
        );
        let text = run(TemplatesCommands::Show {
            name: "solo-full-company".into(),
            json: false,
        });
        for expected in [
            "promote_target",
            "founder_owner",
            "weekly-unit-economics-audit",
            "stripe-finance",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }

        // An unknown name lists the templates that exist.
        let mut out = Vec::new();
        let error = templates_with(
            &TemplatesCommands::Show {
                name: "nope".into(),
                json: false,
            },
            &store,
            &mut out,
        )
        .expect_err("unknown template");
        assert!(
            format!("{error:#}").contains("solo-full-company"),
            "{error:#}"
        );
        // `--list-templates` on init is the same listing.
        let mut via_init = Vec::new();
        let args = InitArgs {
            list_templates: true,
            json: true,
            ..InitArgs::default()
        };
        init_with(
            &args,
            Path::new("."),
            &store,
            &template::VaultCredentialProbe::new(None),
            &Provenance::default(),
            &mut via_init,
        )
        .unwrap();
        let via_init: serde_json::Value = serde_json::from_slice(&via_init).unwrap();
        assert_eq!(via_init, listed);
    }

    /// The `init` and `templates` flags parse as specified, and the argument
    /// definitions are internally consistent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_init_arguments_parse_and_conflict_as_specified() {
        use clap::{CommandFactory, Parser};
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            command: WorkspaceCommands,
        }
        Cli::command().debug_assert();
        let parse =
            |args: &[&str]| Cli::try_parse_from(std::iter::once("ah").chain(args.iter().copied()));

        let parsed = parse(&[
            "init",
            "--template",
            "solo-full-company",
            "--dry-run",
            "--set",
            "a=1",
            "--set",
            "b=2",
            "--with",
            "stripe-finance",
            "--name",
            "acme",
            "somewhere",
        ])
        .ok()
        .unwrap();
        let WorkspaceCommands::Init(init) = parsed.command else {
            panic!("not init")
        };
        assert_eq!(init.template.as_deref(), Some("solo-full-company"));
        assert!(init.dry_run);
        assert_eq!(init.set, ["a=1", "b=2"]);
        assert_eq!(init.with, ["stripe-finance"]);
        assert_eq!(init.name.as_deref(), Some("acme"));
        assert_eq!(init.path, Some(PathBuf::from("somewhere")));

        assert!(parse(&["init", "--list-templates"]).is_ok());
        assert!(parse(&["init", "--list-templates", "--template", "x"]).is_err());
        assert!(
            parse(&["init", "--set", "a=1"]).is_err(),
            "--set needs --template"
        );
        assert!(
            parse(&["init", "--with", "x"]).is_err(),
            "--with needs --template"
        );
        assert!(parse(&["templates", "list", "--json"]).is_ok());
        assert!(parse(&["templates", "show", "solo-full-company", "--json"]).is_ok());
        assert!(parse(&["templates", "show"]).is_err());
    }

    // -----------------------------------------------------------------------
    // Department SaaS Connectors M3: `ah proposals approve` executes a held
    // tool call once.
    //
    // The department workspace commands and the proposals queue meet here: the
    // proposal is written into the workspace's `departments/<dept>/outbox/`
    // and approving it executes the held call against the connector.
    //
    // Real: the REST server (`RestHarness`, real handlers over a real
    // database), the Extension store on disk (`$AH_HOME/extensions`), the
    // workspace, the proposal store and artifact, the CLI command functions and
    // the REST client between them. The test doubles, and why each is needed,
    // are in this module's header.
    // -----------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn test_approving_proposal_executes_effect_once_with_idempotency_receipt() {
        use crate::proposals_cmd::{
            ApproveArgs, ListArgs, ProposalsCommands, RejectArgs, ShowArgs,
            handle_proposals_command,
        };
        use ah_extensions::test_support::{STRIPE_FINANCE_TOML, StubMcpServer};
        use ah_rest_api_contract::{CreateProposalRequest, ProposalStatus};
        use ah_rest_server::ServerConfig;
        use ah_rest_server::config::AcpConfig;
        use ah_rest_server::operation_registry::{
            ActionMethod, DEFAULT_MAX_RESPONSE_BYTES, RegisteredIntegrationAction,
        };
        use ah_rest_server::test_harness::rest_harness::RestHarness;
        use ah_rest_server::test_harness::test_controller::TestTaskController;

        // The server resolves the connector's policy from the Extension store.
        let home = tempfile::tempdir().expect("home");
        let extension_dir = home.path().join("extensions").join("stripe-finance");
        std::fs::create_dir_all(&extension_dir).unwrap();
        std::fs::write(extension_dir.join("extension.toml"), STRIPE_FINANCE_TOML).unwrap();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(previous) => unsafe { std::env::set_var("AH_HOME", previous) },
                    None => unsafe { std::env::remove_var("AH_HOME") },
                }
            }
        }
        let _restore = RestoreHome(std::env::var_os("AH_HOME"));
        unsafe { std::env::set_var("AH_HOME", home.path()) };

        let workspace = tempfile::tempdir().expect("workspace");
        let connector = StubMcpServer::start();
        let mut server_config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            api_key: None,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..AcpConfig::default()
            },
            // The connector proposal directory `ah proposals` itself resolves
            // (beside the daemon database), where it looks for the approver
            // credential.
            connector_proposals_dir: ah_rest_server::handlers::proposals::default_proposal_dir(),
            ..ServerConfig::default()
        };
        server_config.operations.integration_actions.insert(
            "stripe.refunds.create".to_string(),
            RegisteredIntegrationAction {
                url: url::Url::parse(&format!("{}/mcp", connector.url())).unwrap(),
                method: ActionMethod::Post,
                headers: Default::default(),
                bearer_token_env: None,
                idempotency_key_header: Some("Idempotency-Key".to_string()),
                idempotent: false,
                reconcile_url: None,
                timeout: std::time::Duration::from_secs(5),
                max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
                description: None,
                input_schema: None,
                output_schema: None,
            },
        );
        let harness = RestHarness::start_with_config(
            std::sync::Arc::new(TestTaskController::new()),
            server_config,
        )
        .await;
        // Advertise the server as this home's daemon (see the module header):
        // `ah proposals approve|reject` present the approver credential only
        // to the server the daemon PID file names.
        struct RestorePidFile(Option<std::ffi::OsString>);
        impl Drop for RestorePidFile {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(previous) => unsafe { std::env::set_var("AH_DAEMON_PID_FILE", previous) },
                    None => unsafe { std::env::remove_var("AH_DAEMON_PID_FILE") },
                }
            }
        }
        let _restore_pid_file = RestorePidFile(std::env::var_os("AH_DAEMON_PID_FILE"));
        let pid_file = home.path().join("daemon.pid");
        unsafe { std::env::set_var("AH_DAEMON_PID_FILE", &pid_file) };
        let advertised = url::Url::parse(&harness.rest_url).expect("server URL");
        ah_server::pidfile::write_pid_file_atomic(
            &pid_file,
            &ah_server::pidfile::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: "2026-11-07T00:00:00Z".to_string(),
                control_sock: home.path().join("daemon.sock"),
                rest: Some(ah_server::pidfile::RestEndpoint {
                    host: advertised.host_str().expect("host").to_string(),
                    port: advertised.port().expect("port"),
                }),
                database: ah_local_db::Database::default_daemon_path().ok(),
                ..Default::default()
            },
        )
        .expect("PID file");
        let target = || RestTargetArgs {
            server: Some(harness.rest_url.clone()),
            ..RestTargetArgs::default()
        };
        let config: crate::config::Config =
            serde_json::from_value(serde_json::json!({})).expect("default config");

        // The requesting session, registered with the server the way a launch
        // registers it with the daemon: the server takes the proposal's
        // workspace from this record (operator decision B).
        let mut session =
            ah_local_db::SessionRecord::new("session-ws", "running", "2026-11-08T00:00:00Z");
        session.workspace_path = Some(workspace.path().to_string_lossy().into_owned());
        ah_local_db::SessionStore::for_database(
            &harness.db,
            &ah_local_db::TenantContext::default(),
        )
        .insert(&session)
        .await
        .expect("session row");

        // The gateway holds the refund: the connector is not called.
        let client = ah_rest_client::RestClient::from_url(
            &harness.rest_url,
            ah_rest_client::AuthConfig::default(),
        )
        .expect("client");
        let held = client
            .create_proposal(&CreateProposalRequest {
                extension: "stripe-finance".to_string(),
                tool: "stripe.refunds.create".to_string(),
                arguments: serde_json::json!({ "amount_usd": 150, "charge": "ch_ws" }),
                session_id: "session-ws".to_string(),
                supporting_documents: vec![],
            })
            .await
            .expect("held");
        assert_eq!(held.status, "proposal_queued");
        let id = held.proposal_id.clone();
        assert!(
            held.artifact_path.starts_with("departments/finance/outbox/refunds/prop_"),
            "{}",
            held.artifact_path
        );
        let artifact = workspace.path().join(&held.artifact_path);
        assert!(artifact.is_file());
        assert!(connector.calls().is_empty(), "a held call is not executed");

        // `ah proposals list|show` read it without running anything.
        handle_proposals_command(
            ProposalsCommands::List(ListArgs {
                rest: target(),
                department: Some("finance".to_string()),
                status: Some("pending".to_string()),
                json: true,
            }),
            &config,
            false,
        )
        .await
        .expect("list");
        handle_proposals_command(
            ProposalsCommands::Show(ShowArgs {
                rest: target(),
                id: id.clone(),
            }),
            &config,
            false,
        )
        .await
        .expect("show");
        assert!(connector.calls().is_empty());

        // `ah proposals approve` executes the held call once, with the proposal
        // id as the idempotency key.
        handle_proposals_command(
            ProposalsCommands::Approve(ApproveArgs {
                rest: target(),
                id: id.clone(),
                note: Some("verified against the charge".to_string()),
            }),
            &config,
            false,
        )
        .await
        .expect("approve");
        let calls = connector.calls();
        assert_eq!(calls.len(), 1, "executed exactly once: {calls:?}");
        assert_eq!(calls[0].tool, "stripe.refunds.create");
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({ "amount_usd": 150, "charge": "ch_ws" })
        );
        assert_eq!(calls[0].idempotency_key.as_deref(), Some(id.as_str()));
        assert_eq!(connector.effect_count(), 1);

        // The receipt is in the proposal artifact and in the record.
        let text = std::fs::read_to_string(&artifact).unwrap();
        assert!(
            text.contains("## Decision") && text.contains("## Execution receipt"),
            "{text}"
        );
        assert!(
            text.contains("`effect_performed`")
                && text.contains(&format!("- Idempotency key: `{id}`")),
            "{text}"
        );
        let record = client.get_proposal(&id).await.expect("show");
        assert_eq!(record.status, ProposalStatus::Approved);
        assert_eq!(record.execution.state, "executed");
        let receipt = record.execution.receipt.expect("receipt");
        assert_eq!(
            (receipt.outcome.as_str(), receipt.status, receipt.attempts),
            ("effect_performed", Some(200), 1)
        );
        assert_eq!(receipt.idempotency_key, id);

        // A duplicate replay is refused and runs nothing, as is a late reject.
        let replay = handle_proposals_command(
            ProposalsCommands::Approve(ApproveArgs {
                rest: target(),
                id: id.clone(),
                note: None,
            }),
            &config,
            false,
        )
        .await
        .expect_err("a replay is refused");
        assert!(replay.to_string().contains("already executed"), "{replay}");
        let late = handle_proposals_command(
            ProposalsCommands::Reject(RejectArgs {
                rest: target(),
                id: id.clone(),
                note: "too late".to_string(),
            }),
            &config,
            false,
        )
        .await
        .expect_err("a late rejection is refused");
        assert!(late.to_string().contains("already approved"), "{late}");
        assert_eq!(connector.calls().len(), 1, "the effect was not repeated");
        assert_eq!(connector.effect_count(), 1);

        harness.shutdown();
    }
}
