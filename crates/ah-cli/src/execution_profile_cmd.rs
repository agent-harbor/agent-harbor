// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah execution-profile` — preview and publish shared execution profiles
//! (`specs/Execution-Profiles.md`; `specs/CLI/execution-profile.md`).
//!
//! - `preview` resolves a profile (or an inline launch) to its contract and
//!   prints the resolved fields with their origins, the pinned sandbox profile,
//!   the dependency closure and field-level diagnostics. It is **pure**: with a
//!   server it calls `POST /api/v1/execution-profiles/preview`; without one it
//!   resolves this checkout's configuration and plans the closure from the
//!   snapshot `ah workspace materialize` resolved for the commit `HEAD` names
//!   now (a stale one is reported, not planned from), through the
//!   materializer's sandboxed `plan`. It never fetches, clones, runs an agent
//!   or creates a task.
//! - `publish` stores a profile as an immutable revision on a server.
//! - `revision` shows a published revision.

#![allow(clippy::disallowed_methods)] // CLI commands print to stdout/stderr

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_execution_profiles::planner::MaterializerClosurePlanner;
use ah_execution_profiles::preview::{
    ClosurePlanner, PlannedClosure, PreviewContext, WorkspaceDirectory, WorkspaceRef,
    WorkspaceSourceRevision,
};
use ah_execution_profiles::{Tenancy, preview};
use ah_project_materializer::PreparerOptions;
use ah_project_materializer::registry::PLAIN_GIT_ID;
use ah_rest_api_contract::{
    CreateTaskRequest, ExecutionProfilePreview, ExecutionProfilePreviewRequest,
    ExecutionProfileRevision, PublishExecutionProfileRequest,
};
use anyhow::{Context as _, bail};
use async_trait::async_trait;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value};

use crate::config::ConfigResult;
use crate::rest_cli::RestTargetArgs;

/// `ah execution-profile`.
#[derive(Args, Debug, Clone)]
pub struct ExecutionProfileArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub command: ExecutionProfileCommands,
}

/// `ah execution-profile` subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum ExecutionProfileCommands {
    /// Preview a profile's resolved contract, closure and diagnostics.
    /// Pure: nothing is fetched, cloned, run, released or created.
    Preview(PreviewArgs),
    /// Publish a profile as an immutable revision of your team on a server.
    Publish(PublishArgs),
    /// Show a published revision.
    Revision(RevisionArgs),
}

/// Output format.
#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable.
    Text,
    /// One JSON document.
    Json,
}

/// `ah execution-profile preview`.
#[derive(Args, Debug, Clone)]
pub struct PreviewArgs {
    /// The profile (`[execution-profiles.<name>]`). Omitted: preview the
    /// anonymous profile of `--launch-file` alone.
    pub name: Option<String>,
    /// The workspace whose configuration scope the profile resolves in, by
    /// `ws_` identity or name (server previews).
    #[arg(long)]
    pub workspace: Option<String>,
    /// Preview this published revision instead of live configuration
    /// (server previews).
    #[arg(long)]
    pub revision: Option<String>,
    /// An explicit override, `FIELD=VALUE` (`max-runtime=20m`,
    /// `executor.required-hosts=["h1"]`); VALUE is JSON, or a string.
    /// Repeatable.
    #[arg(long = "set", value_name = "FIELD=VALUE")]
    pub overrides: Vec<String>,
    /// An inline launch (a `CreateTaskRequest` JSON document) whose fields
    /// normalize to an anonymous profile.
    #[arg(long)]
    pub launch_file: Option<PathBuf>,
    /// The project materializer that plans the closure (local previews).
    #[arg(long, default_value = PLAIN_GIT_ID)]
    pub materializer: String,
    /// Output format.
    #[arg(long, value_enum, default_value = "text")]
    pub format: OutputFormat,
    /// The server to preview on. Without one, the preview is computed here
    /// from this checkout's configuration.
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah execution-profile publish`.
#[derive(Args, Debug, Clone)]
pub struct PublishArgs {
    /// The profile.
    pub name: String,
    /// The workspace whose configuration scope the profile resolves in.
    #[arg(long)]
    pub workspace: Option<String>,
    /// Output format.
    #[arg(long, value_enum, default_value = "text")]
    pub format: OutputFormat,
    /// The server to publish on.
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// `ah execution-profile revision`.
#[derive(Args, Debug, Clone)]
pub struct RevisionArgs {
    /// The revision (`sha256:…`).
    pub revision: String,
    /// Output format.
    #[arg(long, value_enum, default_value = "json")]
    pub format: OutputFormat,
    /// The server to read it from.
    #[command(flatten)]
    pub target: RestTargetArgs,
}

/// Parse `--set FIELD=VALUE` into a profile table. `FIELD` may name a key of
/// the `executor` or `tools` table with a dot. VALUE is JSON when it parses as
/// JSON, otherwise a string.
pub fn overrides_table(assignments: &[String]) -> anyhow::Result<Map<String, Value>> {
    let mut table = Map::new();
    for assignment in assignments {
        let (field, raw) = assignment
            .split_once('=')
            .with_context(|| format!("--set {assignment} is not FIELD=VALUE"))?;
        let value = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()));
        match field.split_once('.') {
            Some((outer, inner)) => {
                let entry =
                    table.entry(outer.to_string()).or_insert_with(|| Value::Object(Map::new()));
                let Value::Object(map) = entry else {
                    bail!("--set {field}: {outer} is already set to a value that is not a table");
                };
                map.insert(inner.to_string(), value);
            }
            None => {
                table.insert(field.to_string(), value);
            }
        }
    }
    Ok(table)
}

/// The preview request the arguments describe.
fn preview_request(args: &PreviewArgs) -> anyhow::Result<ExecutionProfilePreviewRequest> {
    let overrides = if args.overrides.is_empty() {
        None
    } else {
        let table = overrides_table(&args.overrides)?;
        Some(
            serde_json::from_value(Value::Object(table))
                .context("--set names a field that is not an execution profile field")?,
        )
    };
    let launch = match &args.launch_file {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            let request: CreateTaskRequest = serde_json::from_str(&text)
                .with_context(|| format!("{} is not a CreateTaskRequest", path.display()))?;
            Some(Box::new(request))
        }
        None => None,
    };
    Ok(ExecutionProfilePreviewRequest {
        profile: args.name.clone(),
        // A local preview resolves the policy from this checkout, so it sends
        // no inventory (`RAR6`); a remote preview is what needs one.
        configured_accounts: None,
        revision: args.revision.clone(),
        workspace: args.workspace.clone(),
        overrides,
        launch,
    })
}

/// The commit `HEAD` of the checkout at `root` names, read locally (`git
/// rev-parse HEAD`, no fetch). `None` when it cannot be read: the preview then
/// plans from the latest snapshot recorded for the checkout's `HEAD`.
fn head_commit(root: &Path) -> Option<String> {
    crate::starting_points::resolve_head(root).ok()
}

/// The workspaces a local preview can name: this checkout's, and every
/// workspace this machine's enrollment records hold.
struct LocalWorkspaces {
    candidates: Vec<WorkspaceRef>,
}

impl LocalWorkspaces {
    async fn new(config: &ConfigResult) -> Self {
        let mut candidates = Vec::new();
        if let Some(resolution) = &config.workspace {
            let workspace = &resolution.workspace;
            let root = dunce::canonicalize(&workspace.root).unwrap_or(workspace.root.clone());
            let name = workspace
                .config
                .as_ref()
                .and_then(|c| c.name.clone())
                .or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| workspace.id.clone());
            candidates.push(WorkspaceRef {
                id: workspace.id.clone(),
                name,
                // The checkout itself, as `ah workspace materialize` resolves it,
                // with the commit its `HEAD` names now (a local read, never a
                // fetch), so a snapshot recorded before `HEAD` moved is
                // reported stale rather than planned from.
                source: Some(WorkspaceSourceRevision {
                    repository: Some(root.display().to_string()),
                    revision: "HEAD".to_string(),
                    commit: head_commit(&root),
                }),
                materializer: None,
            });
        }
        if let Ok(records) = crate::workspace_enrollment::local_records().await {
            for record in records {
                if candidates.iter().any(|c| c.id == record.uid) {
                    continue;
                }
                // An enrollment records its accepted commit.
                let source = record
                    .enrollment
                    .source
                    .as_ref()
                    .and_then(|source| source.revision.clone())
                    .map(|revision| WorkspaceSourceRevision {
                        repository: None,
                        commit: Some(revision.clone()),
                        revision,
                    });
                candidates.push(WorkspaceRef {
                    id: record.uid.clone(),
                    name: record.name.clone(),
                    source,
                    // A local preview plans with the one `--materializer`.
                    materializer: None,
                });
            }
        }
        Self { candidates }
    }
}

#[async_trait]
impl WorkspaceDirectory for LocalWorkspaces {
    async fn find(&self, name_or_id: &str) -> Result<WorkspaceRef, String> {
        self.candidates
            .iter()
            .find(|w| w.id == name_or_id)
            .or_else(|| self.candidates.iter().find(|w| w.name == name_or_id))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "no workspace {name_or_id}: neither this checkout nor an enrollment on this \
                     machine"
                )
            })
    }
}

/// A planner that has no materializer to plan with, and says why.
struct Unavailable(String);

#[async_trait]
impl ClosurePlanner for Unavailable {
    async fn plan(&self, _: &WorkspaceRef, _: &[String]) -> Result<PlannedClosure, String> {
        Err(self.0.clone())
    }
}

/// Preview here, from this checkout's configuration.
async fn preview_locally(
    args: &PreviewArgs,
    request: &ExecutionProfilePreviewRequest,
    cwd: &Path,
    config: &ConfigResult,
) -> anyhow::Result<ExecutionProfilePreview> {
    // The repository layers of the checkout this command runs in, as
    // `ah config --explain` and `ah workspace materialize` see them.
    let reloaded;
    let config = match (
        &config.paths.repo,
        config_core::paths::discover_repo_root(cwd),
    ) {
        (None, Some(root)) => {
            reloaded = crate::config::load_config(Some(&root.to_string_lossy()), None, None)?;
            &reloaded
        }
        _ => config,
    };
    let workspaces = LocalWorkspaces::new(config).await;
    let mut warnings = Vec::new();
    let registry = crate::workspace_materialize::build_registry(config, &mut warnings);
    for warning in &warnings {
        eprintln!("warning: {warning}");
    }
    let planner: Box<dyn ClosurePlanner> = match (
        registry.select(&args.materializer),
        crate::workspace_materialize::preparer_dirs(),
    ) {
        (Ok(descriptor), Ok(dirs)) => Box::new(MaterializerClosurePlanner::new(
            descriptor.clone(),
            dirs,
            PreparerOptions {
                // Interactive, like `ah workspace materialize`: without a
                // sandbox the plan runs unconfined and the preview says so
                // (`planIsolation`).
                fall_back_to_unconfined: true,
                ..PreparerOptions::default()
            },
        )),
        (Err(message), _) => Box::new(Unavailable(message)),
        (_, Err(error)) => Box::new(Unavailable(error.to_string())),
    };
    // The repository LLM policy of the repositories visible here, so the
    // preview refuses a disjoint governed set exactly as admission does
    // (`disjoint-repository-llm-policy`).
    let credentials_config = crate::agent::repo_llm_policy::process_credentials_config()?;
    let repo_llm_policy =
        crate::agent::repo_llm_policy::preview_policy_inputs(cwd, &credentials_config).await?;
    let context = PreviewContext {
        config: &config.effective,
        workspaces: &workspaces,
        planner: planner.as_ref(),
        revisions: None,
        tenancy: Tenancy::SingleTenant,
        repo_llm_policy: repo_llm_policy.as_ref(),
        // The full inputs above are already resolved locally, so the
        // server-side inventory path (`RAR6`) is not needed here.
        configured_accounts: &[],
    };
    Ok(preview(&context, request).await)
}

fn print_preview(preview: &ExecutionProfilePreview) {
    if let Some(profile) = &preview.profile {
        println!("Profile: {profile}");
    }
    if let Some(revision) = &preview.revision {
        println!("Revision: {revision}");
    }
    if let Some(workspace) = &preview.workspace {
        println!("Workspace: {} ({})", workspace.name, workspace.id);
    }
    if let Some(sandbox) = &preview.sandbox {
        println!(
            "Sandbox profile: {} ({}, {})",
            sandbox.name, sandbox.kind, sandbox.revision
        );
    }
    println!("Fields:");
    let fields: BTreeMap<String, Value> = preview
        .fields
        .as_object()
        .map(|map| map.clone().into_iter().collect())
        .unwrap_or_default();
    for (field, value) in &fields {
        let origins: Vec<String> = preview
            .origins
            .iter()
            .filter(|(path, _)| *path == field || path.starts_with(&format!("{field}.")))
            .flat_map(|(_, origins)| origins.iter().map(ToString::to_string))
            .collect();
        println!("  {field} = {value}");
        if !origins.is_empty() {
            println!("      from {}", origins.join("; "));
        }
    }
    match &preview.closure {
        Some(closure) => {
            println!(
                "Closure ({} @ {}, plan {}):",
                closure.source.repository, closure.source.commit, closure.plan_isolation
            );
            for repo in &closure.repositories {
                println!(
                    "  {:<20} {:<30} {}  ({}){}",
                    repo.id,
                    repo.path,
                    repo.commit,
                    repo.reasons.join("; "),
                    if repo.in_grant {
                        ""
                    } else {
                        "  OUTSIDE THE GRANT"
                    }
                );
            }
        }
        None => println!("Closure: (none)"),
    }
    if !preview.executor_requirements.required_hosts.is_empty() {
        println!(
            "Required executors: {}",
            preview.executor_requirements.required_hosts.join(", ")
        );
    }
    if !preview.required_connections.credential_refs.is_empty() {
        println!(
            "Credential references: {}",
            preview.required_connections.credential_refs.join(", ")
        );
    }
    if preview.diagnostics.is_empty() {
        println!("Diagnostics: none");
    } else {
        println!("Diagnostics:");
        for diagnostic in &preview.diagnostics {
            println!("  {:?}: {diagnostic}", diagnostic.severity);
        }
    }
}

fn print_revision(revision: &ExecutionProfileRevision, format: OutputFormat) -> anyhow::Result<()> {
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(revision)?),
        OutputFormat::Text => {
            println!(
                "{} {} ({}, published by {} at {})",
                if revision.created {
                    "Published"
                } else {
                    "Already published"
                },
                revision.revision,
                revision.name,
                revision.published_by,
                revision.published_at
            );
        }
    }
    Ok(())
}

/// Run `ah execution-profile`.
pub async fn run(
    args: &ExecutionProfileArgs,
    cwd: &Path,
    config: &ConfigResult,
) -> anyhow::Result<()> {
    match &args.command {
        ExecutionProfileCommands::Preview(preview_args) => {
            let request = preview_request(preview_args)?;
            let result = if preview_args.target.has_configured_base_url(&config.config) {
                let target = preview_args.target.client(&config.config)?;
                target
                    .rest_client()
                    .preview_execution_profile(&request)
                    .await
                    .context("preview failed")?
            } else {
                preview_locally(preview_args, &request, cwd, config).await?
            };
            match preview_args.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Text => print_preview(&result),
            }
            if !result.launchable {
                bail!(
                    "the contract has {} error diagnostic(s)",
                    result.diagnostics.iter().filter(|d| d.is_error()).count()
                );
            }
            Ok(())
        }
        ExecutionProfileCommands::Publish(publish_args) => {
            let target = publish_args.target.client_or_local_daemon(&config.config)?;
            let revision = target
                .rest_client()
                .publish_execution_profile(
                    &publish_args.name,
                    &PublishExecutionProfileRequest {
                        configured_accounts: None,
                        workspace: publish_args.workspace.clone(),
                    },
                )
                .await
                .context("publish failed")?;
            print_revision(&revision, publish_args.format)
        }
        ExecutionProfileCommands::Revision(revision_args) => {
            let target = revision_args.target.client_or_local_daemon(&config.config)?;
            let revision = target
                .rest_client()
                .get_execution_profile_revision(&revision_args.revision)
                .await
                .context("cannot read the revision")?;
            print_revision(&revision, revision_args.format)
        }
    }
}

/// WA4 normalization corpus. In this crate because one corpus entry is the
/// request `ah task --executor` really sends, built by the CLI's own request
/// builder (`TaskCreateArgs::build_loop_driver_task_request`).
///
/// # Mocks
///
/// None: the requests are parsed by the production `CreateTaskRequest`
/// deserializer, the `--executor` request is built by the CLI's own code path
/// from parsed command-line arguments, and normalization, resolution and
/// launch reconstruction are the production ones.
#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::delegated_agent::DelegatedAgent;
    use ah_domain_types::scheduled_task::ScheduledTaskSpec;
    use ah_execution_profiles::normalize::{
        apply_to_delegated_agent, normalize_create_task_request, normalize_delegated_agent,
        normalize_scheduled_task, scheduled_launch,
    };
    use ah_execution_profiles::{LaunchSettings, resolve_contract};
    use ah_rest_api_contract::{DiagnosticCode, FieldOrigin, SubSessionLaunchEnvelope};
    use clap::Parser as _;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn base() -> Value {
        json!({
            "prompt": "fix the flaky test",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }],
            "output": { "format": "text", "flavor": "native" },
        })
    }

    fn with(extra: Value) -> Value {
        let mut body = base();
        for (key, value) in extra.as_object().expect("object") {
            body[key] = value.clone();
        }
        body
    }

    /// The full sub-session launch envelope: every field set.
    fn full_envelope() -> Value {
        json!({
            "sandbox": true,
            "sandboxType": "devcontainer",
            "allowNetwork": true,
            "allowContainers": true,
            "allowVms": false,
            "allowKvm": true,
            "vmOrchestrator": "lima",
            "vmGuestOs": "linux",
            "vmName": "build-vm",
            "startingPoint": "dirty",
            "homeIsolation": "host",
            "web": true,
            "launcherFlags": ["--cloud", "--no-auto-update"],
            "account": "work-account",
            "slots": { "reviewer": { "account": "review-bot", "collectOutputFiles": ["report.md"] } },
            "supervisor": { "sessionId": "sess-supervisor", "database": "/var/lib/ah/daemon.sqlite" },
        })
    }

    /// Requests covering every `CreateTaskRequest` field with a non-default
    /// value, plus the edge cases of the lossless split.
    fn corpus() -> Vec<(&'static str, Value)> {
        vec![
            ("minimal", base()),
            (
                "everything",
                json!({
                    "budget": { "unit": "usd", "total": 12.5 },
                    "org_id": "11111111-1111-1111-1111-111111111111",
                    "project_id": "proj-7",
                    "prompt": "ship the feature",
                    "repo": {
                        "mode": "git",
                        "url": "https://git.example/acme/web.git",
                        "branch": "main",
                        "commit": "0123456789abcdef0123456789abcdef01234567",
                    },
                    "runtime": {
                        "type": "devcontainer",
                        "devcontainer_path": ".devcontainer/devcontainer.json",
                        "resources": { "cpu": 4, "memoryMiB": 8192 },
                    },
                    "workspace": { "id": "ws_01HZY0D5Q8S8VQ8T4K6Q4M7Z2N", "snapshotPreference": ["zfs", "btrfs"] },
                    "workspace_path": "/srv/checkouts/web",
                    "working_copy_mode": "git_worktree",
                    "sandbox": {
                        "profile": "restricted",
                        "allow-network": true,
                        "rw-paths": ["/var/cache/build"],
                        "limits": { "pids-max": 2048 },
                    },
                    "secretShielding": { "mode": "strict", "patterns": true },
                    "sudo": { "allow-dynamic": true, "allowed-commands": "apt-get *", "run-as": "root" },
                    "allowedTools": ["Read", "Edit(./report/**)"],
                    "completionCriteria": {
                        "requiredPaths": ["report.md"],
                        "validator": { "argv": ["lint-report", "report.md"], "timeoutSecs": 60 },
                        "maxAttempts": 2
                    },
                    "agents": [
                        {
                            "agent": { "software": "claude", "version": "1.2" },
                            "model": "opus",
                            "count": 2,
                            "settings": { "temperature": 0.2 },
                            "display_name": "Claude (review)",
                            "acp_stdio_launch_command": { "binary": "mock-agent", "args": ["--fast"] },
                            "tier": "premium",
                        },
                        { "agent": { "software": "codex", "version": "latest" }, "model": "gpt-5" },
                    ],
                    "llmProvider": {
                        "apiStyle": "anthropic",
                        "baseUrl": "https://llm.example/v1",
                        "apiKey": "sk-inline-secret",
                        "model": "opus",
                    },
                    "statistics": { "gatherTokenStats": true, "logLlmRequests": true },
                    "delivery": { "mode": "pr", "targetBranch": "main" },
                    "output": { "format": "json", "flavor": "ah", "nonInteractive": true },
                    "taskExecutor": { "engine": "agent-harbor", "nodejsInterpreter": "electron" },
                    "manager": { "autoAnswer": ["questions", "permissions"] },
                    "extensions": { "with": ["figma-wireframing"], "without": ["spec-review"] },
                    "labels": { "team": "web" },
                    "sub_session_launch": full_envelope(),
                    "origin": { "channel": "telegram", "conversationId": "-1001", "threadId": "42" },
                    "webhooks": [{ "event": "task.completed", "url": "https://hooks.example/done" }],
                    "fleet": {
                        "mode": "multiOs",
                        "shape": { "linux": { "min": 1, "max": 2 } },
                        "requiredHosts": ["exec-a"],
                        "optionalHosts": ["exec-b"],
                        "leader": { "os": "linux" },
                    },
                    "requires": [{ "feature": "gpu.cuda", "versionReq": ">=12.0" }],
                    "fromSnapshot": "clean",
                    "contextFiles": ["src/lib.rs"],
                    "taskContextFiles": [{
                        "name": "plan",
                        "path": "/srv/checkouts/web/.ah/plan.md",
                        "description": "the plan",
                    }],
                    "withDesktop": "auto",
                    "allowDesktopSharing": true,
                    "parentSessionId": "sess-parent",
                    // Caller-owned: how the caller ranks the work.
                    "priority": "high",
                    // The launch's selection: not a profile field, carried
                    // through as launch input so the request round-trips.
                    "executionProfile": {
                        "profile": "triage",
                        "overrides": { "max-runtime": "15m" },
                    },
                }),
            ),
            (
                "sandbox-without-profile",
                with(json!({ "sandbox": { "debug": false } })),
            ),
            ("empty-sandbox", with(json!({ "sandbox": {} }))),
            (
                "sandbox-profile-only",
                with(json!({ "sandbox": { "profile": "local" } })),
            ),
            (
                "workspace-without-id",
                with(json!({ "workspace": { "snapshotPreference": [] } })),
            ),
            ("default-fleet", with(json!({ "fleet": {} }))),
            (
                "branch-delivery",
                with(json!({ "delivery": { "mode": "branch", "targetBranch": "release" } })),
            ),
            (
                "patch-delivery",
                with(json!({ "delivery": { "mode": "patch" } })),
            ),
            (
                "bare-envelope",
                with(json!({ "sub_session_launch": { "sandbox": false } })),
            ),
            (
                "no-auto-answer",
                with(json!({ "manager": { "autoAnswer": [] } })),
            ),
        ]
    }

    /// The request `ah task --executor exec-a --executor exec-b` sends.
    fn executor_request() -> CreateTaskRequest {
        // Parsed on the stack `ah` itself parses on: its `main` runs Clap on
        // `run_on_entrypoint_stack`'s enlarged stack, and building and
        // matching the whole `ah` command tree in a debug build needs more
        // than a test thread's 2 MiB.
        let cli = ah_core::async_entrypoint::run_on_entrypoint_stack("ah-cli-parse", || {
            crate::Cli::try_parse_from([
                "ah",
                "task",
                "create",
                "--prompt",
                "run on the GPU box",
                "--executor",
                "exec-a",
                "--executor",
                "exec-b",
            ])
        })
        .expect("spawn the ah CLI parse thread")
        .expect("ah task parses");
        let Some(crate::Commands::Task {
            subcommand: crate::task::TaskCommands::Create(args),
        }) = cli.command
        else {
            panic!("ah task create parsed as another command");
        };
        let workspace = ah_fs_snapshots::PreparedWorkspace {
            exec_path: PathBuf::from("/srv/checkouts/gpu"),
            working_copy: ah_fs_snapshots::WorkingCopyMode::Worktree,
            provider: ah_fs_snapshots::SnapshotProviderKind::Git,
            cleanup_token: String::new(),
        };
        let agents: Vec<ah_rest_api_contract::AgentChoice> =
            serde_json::from_value(base()["agents"].clone()).expect("agents");
        args.build_loop_driver_task_request(
            "run on the GPU box",
            &workspace,
            &agents,
            &[("owner".to_string(), "cli".to_string())],
            ah_domain_types::SessionPriority::default(),
            ah_domain_types::AutoAnswerTiming::default(),
        )
    }

    /// The property names of a component of the published REST contract
    /// (`ah_rest_api_contract::openapi_schema`): an enumeration of the
    /// request's fields that does not come from the serde code under test.
    fn contract_properties(component: &str) -> BTreeSet<String> {
        let openapi =
            serde_json::to_value(ah_rest_api_contract::openapi_schema()).expect("openapi");
        openapi
            .pointer(&format!("/components/schemas/{component}/properties"))
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("the contract publishes {component}'s properties"))
            .keys()
            .cloned()
            .collect()
    }

    /// Every key of `object` whose value differs from `baseline`'s.
    fn exercised(object: &Value, baseline: &Value) -> BTreeSet<String> {
        object
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, value)| baseline.get(key.as_str()) != Some(*value))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// A corpus of existing `CreateTaskRequest` bodies, scheduled-task payloads
    /// and delegated-agent templates normalizes to profiles whose resolved
    /// contracts round-trip to the same launch parameters.
    ///
    /// Vacuity guard: the corpus covers every `CreateTaskRequest` field,
    /// including each `SubSessionLaunchEnvelope` field and the request
    /// `ah task --executor` sends, asserted against the published contract's
    /// field list.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inline_launch_fields_normalize_to_anonymous_profile() {
        let mut requests: Vec<(String, CreateTaskRequest)> = corpus()
            .into_iter()
            .map(|(name, body)| {
                let request: CreateTaskRequest = serde_json::from_value(body)
                    .unwrap_or_else(|error| panic!("corpus entry {name} is a request: {error}"));
                (name.to_string(), request)
            })
            .collect();
        let executor = executor_request();
        assert_eq!(
            executor.fleet.as_ref().map(|fleet| fleet.required_hosts.clone()),
            Some(vec!["exec-a".to_string(), "exec-b".to_string()]),
            "`ah task --executor` sends fleet.requiredHosts"
        );
        requests.push(("ah task --executor".to_string(), executor));

        // --- Vacuity guard: every field of the contract is exercised. ---
        let minimal = serde_json::to_value(&requests[0].1).expect("serialize");
        let mut covered = BTreeSet::new();
        let mut envelope_covered = BTreeSet::new();
        let default_envelope =
            serde_json::to_value(SubSessionLaunchEnvelope::default()).expect("serialize");
        for (_, request) in &requests {
            let value = serde_json::to_value(request).expect("serialize");
            covered.extend(exercised(&value, &minimal));
            if let Some(envelope) = value.get("sub_session_launch") {
                envelope_covered.extend(exercised(envelope, &default_envelope));
            }
        }
        let fields = contract_properties("CreateTaskRequest");
        let missing: Vec<&String> = fields.difference(&covered).collect();
        assert!(
            missing.is_empty(),
            "CreateTaskRequest fields the corpus never sets: {missing:?}"
        );
        let envelope_fields = contract_properties("SubSessionLaunchEnvelope");
        let missing: Vec<&String> = envelope_fields.difference(&envelope_covered).collect();
        assert!(
            missing.is_empty(),
            "envelope fields the corpus never sets: {missing:?}"
        );
        assert!(
            fields.len() >= 30 && envelope_fields.len() >= 15,
            "{fields:?} {envelope_fields:?}"
        );

        // --- Every request round-trips through its resolved contract. ---
        for (name, request) in &requests {
            let normalized = normalize_create_task_request(request, Tenancy::SingleTenant)
                .unwrap_or_else(|errors| panic!("{name} normalizes: {errors:?}"));
            let contract = resolve_contract(&LaunchSettings {
                inline: Some(normalized.profile.clone()),
                ..LaunchSettings::default()
            });
            assert!(
                contract.is_launchable(),
                "{name}: {:?}",
                contract.diagnostics
            );
            for origins in contract.origins().values() {
                assert!(
                    origins.iter().all(|o| matches!(o, FieldOrigin::Inline { .. })),
                    "{name}: every field comes from the inline launch: {origins:?}"
                );
            }
            let rebuilt = contract
                .launch_request(&normalized.input)
                .unwrap_or_else(|errors| panic!("{name} rebuilds: {errors:?}"));
            assert_eq!(
                &rebuilt, request,
                "{name} round-trips to the same launch parameters"
            );
            // The profile survives its own serialization (what publication
            // stores) unchanged.
            let body = contract.body();
            let reparsed: ah_config_types::execution_profiles::ExecutionProfileBody =
                serde_json::from_value(serde_json::to_value(&body).expect("serialize"))
                    .expect("reparse");
            assert_eq!(reparsed, body, "{name}");
        }

        // `--executor` lands on the executor requirements; metadata commits are
        // the delivery when none is named.
        let executor = &requests.last().expect("executor request").1;
        let body = normalize_create_task_request(executor, Tenancy::SingleTenant)
            .expect("normalizes")
            .profile
            .body;
        assert_eq!(
            body.executor.as_ref().and_then(|e| e.required_hosts.clone()),
            Some(vec!["exec-a".to_string(), "exec-b".to_string()])
        );
        assert_eq!(body.executor.as_ref().and_then(|e| e.fleet.clone()), None);
        assert_eq!(
            body.delivery, None,
            "no delivery named: the metadata-commit default"
        );
        assert_eq!(
            ah_config_types::execution_profiles::ProfileDeliveryMode::default(),
            ah_config_types::execution_profiles::ProfileDeliveryMode::MetadataCommits
        );

        // The sub-session launch envelope is still refused from a tenant of a
        // multi-tenant deployment.
        let everything = &requests[1].1;
        let refused = normalize_create_task_request(everything, Tenancy::MultiTenant)
            .expect_err("refused for a tenant");
        assert_eq!(refused[0].code, DiagnosticCode::RefusedForTenant);
        assert_eq!(refused[0].field, "sub-sessions");

        // --- Scheduled-task payloads. ---
        let payload = serde_json::to_value(everything).expect("payload");
        let scheduled = [
            (
                ScheduledTaskSpec::Task {
                    task_payload_json: payload,
                },
                Some(1_800),
            ),
            (
                ScheduledTaskSpec::Task {
                    task_payload_json: serde_json::to_value(&requests[0].1).expect("payload"),
                },
                None,
            ),
            (
                ScheduledTaskSpec::DelegatedAgentInbound {
                    agent_id: "agent-1".to_string(),
                    scope_key: "#launches".to_string(),
                    inbound_payload_json: json!({ "text": "scan the hashtag" }),
                },
                Some(600),
            ),
        ];
        for (spec, timeout) in scheduled {
            let (profile, input) = normalize_scheduled_task(&spec, timeout, Tenancy::SingleTenant)
                .expect("normalizes");
            if timeout.is_some() {
                assert!(
                    profile.body.max_runtime.is_some(),
                    "timeout_secs is max-runtime"
                );
            }
            let contract = resolve_contract(&LaunchSettings {
                inline: Some(profile),
                ..LaunchSettings::default()
            });
            assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
            let (rebuilt, rebuilt_timeout) =
                scheduled_launch(&contract.body(), &input).expect("rebuilds");
            assert_eq!(rebuilt_timeout, timeout);
            match (&spec, &rebuilt) {
                (
                    ScheduledTaskSpec::Task {
                        task_payload_json: a,
                    },
                    ScheduledTaskSpec::Task {
                        task_payload_json: b,
                    },
                ) => {
                    let a: CreateTaskRequest = serde_json::from_value(a.clone()).expect("a");
                    let b: CreateTaskRequest = serde_json::from_value(b.clone()).expect("b");
                    assert_eq!(a, b, "the payload launches with the same parameters");
                }
                _ => assert_eq!(rebuilt, spec),
            }
        }

        // --- Delegated-agent templates. ---
        let agent: DelegatedAgent = serde_json::from_value(json!({
            "id": "agent-1",
            "org_id": "11111111-1111-1111-1111-111111111111",
            "workspace_id": "ws_01HZY0D5Q8S8VQ8T4K6Q4M7Z2N",
            "name": "launch-watch",
            "purpose": "answer launch questions",
            "created_by_ah_user_id": "user-1",
            "created_at": "2026-10-13T00:00:00Z",
            "updated_at": "2026-10-13T00:00:00Z",
            "status": "active",
            "sandbox_profile_id": "public-intake",
            "workspace_template_id": "tmpl-1",
            "session_scope": "thread",
            "session_ttl_secs": 3600,
            "session_max_messages": 50,
            "session_max_concurrent": 3,
            "ampa_adapter_installs": ["install-slack"],
            "custom_tools_per_adapter": { "install-slack": ["post_reply"] },
            "network_agnostic_tools": ["chat_search_messages"],
            "external_mcp_tools": ["kb.search"],
            "self_reflection_tool_enabled": false,
            "self_reflection_scope": "own_threads_only",
            "self_reflection_max_lookback_days": 7,
            "feeds": [],
            "mention_triggers": [],
            "follow_list": [],
            "rate_inbound_per_hour": 60,
            "engagement_filter": {},
            "outbound_policy": { "kind": "autonomous" },
            "output_filters": [],
            "rate_outbound_per_hour": 10,
            "rate_outbound_per_day": 50,
            "rate_outbound_per_target_per_day": 5,
            "cost_budget_per_month_usd": 25.0,
            "display_name": "Launch Watch",
            "avatar_url": null,
            "bio": null,
            "cannot_impersonate": [],
            "audit_log_level": "summary",
            "audit_retention_days": 30,
            "allow_lower_tier_sandbox": true,
            "allow_wildcard_egress": false,
        }))
        .expect("a delegated agent");
        let profile = normalize_delegated_agent(&agent);
        let contract = resolve_contract(&LaunchSettings {
            inline: Some(profile),
            ..LaunchSettings::default()
        });
        assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
        let rebuilt = apply_to_delegated_agent(&contract.body(), &agent);
        assert_eq!(
            rebuilt, agent,
            "the delegated agent launches with the same settings"
        );
        // Its monthly budget and session concurrency stay with the agent: an
        // agent carrying other values keeps them under the same profile.
        let mut other = agent.clone();
        other.cost_budget_per_month_usd = 99.0;
        other.session_max_concurrent = 9;
        let applied = apply_to_delegated_agent(&contract.body(), &other);
        assert_eq!(applied.cost_budget_per_month_usd, 99.0);
        assert_eq!(applied.session_max_concurrent, 9);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn set_assignments_build_an_override_table() {
        let table = overrides_table(&[
            "max-runtime=20m".to_string(),
            "executor.required-hosts=[\"h1\"]".to_string(),
            "capabilities=[\"issues.read\"]".to_string(),
        ])
        .expect("parses");
        assert_eq!(
            Value::Object(table),
            json!({
                "max-runtime": "20m",
                "executor": { "required-hosts": ["h1"] },
                "capabilities": ["issues.read"],
            })
        );
        assert!(overrides_table(&["no-equals".to_string()]).is_err());
    }
}
