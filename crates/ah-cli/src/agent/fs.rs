// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::transport::{
    ControlTransport, build_branch_create_request, build_branch_list_request,
    build_interpose_get_request, build_interpose_set_request, build_snapshot_list_request,
    send_control_request,
};
use agentharborfs_proto::*;
use ah_fs_snapshots::{
    AgentHarborFsProvider, FsSnapshotProvider, ProviderCapabilities, provider_for,
};
use anyhow::{Result, anyhow};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

fn is_expected_provider_unavailable_error(err: &ah_fs_snapshots::Error) -> bool {
    match err {
        ah_fs_snapshots::Error::Provider { message } => {
            message.contains("No suitable provider found")
                || message.contains(" is not available for ")
                || message.contains(" provider is not enabled ")
                || message.contains("Snapshots are disabled")
        }
        _ => false,
    }
}

fn should_suppress_snapshot_hook_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<ah_fs_snapshots::Error>()
            .is_some_and(is_expected_provider_unavailable_error)
    })
}
/// JSON output for filesystem status
#[derive(Serialize, Deserialize, Clone)]
struct FsCapabilitiesJson {
    score: u8,
    supports_cow_overlay: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct ProviderStatusJson {
    name: String,
    capabilities: FsCapabilitiesJson,
    detection_notes: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct FsStatusJson {
    path: String,
    filesystem_type: String,
    mount_point: Option<String>,
    /// The provider named by `--fs-snapshots`, or `None` when the caller left
    /// selection to auto-detection.
    #[serde(skip_serializing_if = "Option::is_none")]
    requested: Option<String>,
    selected: ProviderStatusJson,
    /// Every provider compiled into this build, in selection order, including
    /// the ones that scored 0. Their `detection_notes` carry the reason a
    /// provider was passed over, which is the whole diagnostic value of this
    /// command.
    providers: Vec<ProviderStatusJson>,
    agentharborfs: Option<ProviderStatusJson>,
}

/// Emitted instead of [`FsStatusJson`] when detection or selection fails.
///
/// `specs/CLI-FS-Snapshot-Provider-Selection.md` ("Error semantics") and
/// `specs/CLI/server.md` (`ah agent fs status`) both require `--json` to emit
/// an `error` field and exit non-zero in this case.
#[derive(Serialize, Deserialize, Clone)]
struct FsStatusErrorJson {
    path: String,
    filesystem_type: String,
    mount_point: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested: Option<String>,
    error: String,
    /// Reported even on failure: when the requested provider is unusable these
    /// notes say why, and which providers were available instead.
    providers: Vec<ProviderStatusJson>,
}

fn build_provider_status(caps: &ProviderCapabilities) -> ProviderStatusJson {
    ProviderStatusJson {
        name: format!("{:?}", caps.kind),
        capabilities: FsCapabilitiesJson {
            score: caps.score,
            supports_cow_overlay: caps.supports_cow_overlay,
        },
        detection_notes: caps.notes.clone(),
    }
}

#[derive(Args, Clone)]
pub struct StatusOptions {
    /// Path to analyze (default: current working directory)
    #[arg(short, long)]
    path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,

    /// Include detailed capability information
    #[arg(long)]
    verbose: bool,

    /// Only perform detection without provider selection
    #[arg(long)]
    detect_only: bool,
}

#[derive(Args, Clone)]
pub struct InitSessionOptions {
    /// Optional name for the initial snapshot
    #[arg(short, long)]
    name: Option<String>,

    /// Repository path (defaults to current directory)
    #[arg(short, long)]
    repo: Option<PathBuf>,

    /// Workspace name
    #[arg(short, long)]
    workspace: Option<String>,
}

#[derive(Args, Clone)]
pub struct SnapshotsOptions {
    /// Session ID (branch name or repo/branch) - currently ignored, lists all snapshots
    #[arg(value_name = "SESSION_ID")]
    session_id: Option<String>,

    /// AgentHarborFS mount point (defaults to $XDG_RUNTIME_DIR/agentharborfs)
    #[arg(long)]
    mount: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Args, Clone)]
pub struct SnapshotOptions {
    /// Emit a native turn boundary without taking a filesystem snapshot.
    #[arg(long, value_parser = ["awaiting-input", "resumed"])]
    activity: Option<String>,
    /// Report a sub-agent of the launch, from its hook payload on stdin: `started`
    /// (the `Agent` call starts it) or `stopped` (its `SubagentStop` hook).
    #[arg(long, value_parser = ["started", "stopped"])]
    subagent: Option<String>,
    /// Recorder IPC socket path for notification (optional)
    #[arg(long)]
    recorder_socket: Option<String>,

    /// Optional user-visible snapshot label.
    #[arg(long)]
    label: Option<String>,

    /// Rollout hook payload appended by Codex/Claude hooks (ignored).
    #[arg(value_name = "ROLLOUT_PAYLOAD", trailing_var_arg = true)]
    rollout_payload: Vec<String>,
}

#[derive(Subcommand, Clone)]
pub enum BranchCommands {
    /// Create a new branch from a snapshot
    Create {
        /// Snapshot ID to create branch from
        #[arg(value_name = "SNAPSHOT_ID")]
        snapshot_id: String,

        /// Optional name for the branch
        #[arg(short, long)]
        name: Option<String>,

        /// AgentHarborFS mount point (defaults to $XDG_RUNTIME_DIR/agentharborfs)
        #[arg(long)]
        mount: Option<PathBuf>,
    },
    /// List all branches
    List {
        /// AgentHarborFS mount point (defaults to $XDG_RUNTIME_DIR/agentharborfs)
        #[arg(long)]
        mount: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Enter a branch directory (execute command in branch context)
    Enter {
        /// Branch ID to enter
        #[arg(value_name = "BRANCH_ID")]
        branch_id: String,

        /// AgentHarborFS mount point (defaults to $XDG_RUNTIME_DIR/agentharborfs)
        #[arg(long)]
        mount: Option<PathBuf>,

        /// Command to execute
        #[arg(value_name = "COMMAND", trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
}

#[derive(Subcommand, Clone)]
pub enum InterposeCommands {
    /// Get current interpose configuration
    Get {
        /// AgentHarborFS mount point
        #[arg(long)]
        mount: Option<PathBuf>,
    },
    /// Set interpose configuration options
    Set {
        /// AgentHarborFS mount point
        #[arg(long)]
        mount: Option<PathBuf>,

        /// Enable/disable interpose mode
        #[arg(long)]
        enabled: Option<bool>,

        /// Maximum file size for bounded copy (bytes)
        #[arg(long)]
        max_copy_bytes: Option<u64>,

        /// Require reflink support for forwarding
        #[arg(long)]
        require_reflink: Option<bool>,
    },
}

#[derive(Clone, Subcommand)]
pub enum AgentHarborFsCommands {
    /// Run filesystem detection and report capabilities
    Status(StatusOptions),

    /// Create initial AgentHarborFS snapshot for a session
    InitSession(InitSessionOptions),

    /// Create a snapshot at the current state
    Snapshot(SnapshotOptions),

    /// List snapshots for a session
    Snapshots(SnapshotsOptions),

    /// Branch operations
    Branch {
        #[command(subcommand)]
        subcommand: BranchCommands,
    },

    /// Interpose configuration operations
    Interpose {
        #[command(subcommand)]
        subcommand: InterposeCommands,
    },
}

impl AgentHarborFsCommands {
    /// `fs_snapshots` is the global `--fs-snapshots` selector. `status` reports
    /// on it; `snapshot` takes it as its opt-in and provider (continuous
    /// snapshots are opt-in); the others address an already-mounted
    /// AgentHarborFS control plane directly.
    pub async fn run(self, fs_snapshots: Option<crate::tui::FsSnapshotsType>) -> Result<()> {
        match self {
            AgentHarborFsCommands::Status(opts) => Self::status(opts, fs_snapshots).await,
            AgentHarborFsCommands::InitSession(opts) => Self::init_session(opts).await,
            AgentHarborFsCommands::Snapshot(opts) => Self::snapshot(opts, fs_snapshots).await,
            AgentHarborFsCommands::Snapshots(opts) => Self::list_snapshots(opts).await,
            AgentHarborFsCommands::Branch { subcommand } => match subcommand {
                BranchCommands::Create {
                    snapshot_id,
                    name,
                    mount,
                } => Self::branch_create(snapshot_id, name, mount).await,
                BranchCommands::List { mount, json } => Self::branch_list(mount, json).await,
                BranchCommands::Enter {
                    branch_id,
                    mount,
                    command,
                } => Self::branch_enter(branch_id, mount, command).await,
            },
            AgentHarborFsCommands::Interpose { subcommand } => match subcommand {
                InterposeCommands::Get { mount } => Self::interpose_get(mount).await,
                InterposeCommands::Set {
                    mount,
                    enabled,
                    max_copy_bytes,
                    require_reflink,
                } => Self::interpose_set(mount, enabled, max_copy_bytes, require_reflink).await,
            },
        }
    }

    /// Get the mount point from an optional override or use the default
    #[allow(dead_code)]
    fn get_mount_point(mount: Option<PathBuf>) -> PathBuf {
        super::agentharborfs_helpers::get_mount_point(mount)
    }

    async fn status(
        opts: StatusOptions,
        fs_snapshots: Option<crate::tui::FsSnapshotsType>,
    ) -> Result<()> {
        let path = opts.path.unwrap_or_else(|| std::env::current_dir().unwrap());

        let filesystem_type = Self::detect_filesystem_type(&path);
        let mount_point = Self::detect_mount_point(&path);

        // `--fs-snapshots auto` (and the flag being absent) must behave exactly
        // as before: `provider_for_kind` delegates to `provider_for` for
        // `Auto`, which is what `specs/CLI/server.md` requires this command to
        // call. A named provider is honoured rather than silently replaced by
        // whatever scored highest — reporting "Git" to someone who asked
        // whether ZFS works is the failure this guards against.
        let requested_kind = fs_snapshots.map(|selector| selector.provider_kind());
        let requested = fs_snapshots
            .filter(|selector| !matches!(selector, crate::tui::FsSnapshotsType::Auto))
            .map(|selector| selector.as_config_str().to_string());

        // Probe everything first: these notes are reported whether selection
        // succeeds or fails, and they are the only place a detected-but-unusable
        // provider (e.g. a ZFS dataset the snapshots daemon will not manage)
        // becomes visible.
        let probed = ah_fs_snapshots::probe_all_providers(&path)
            .map(|capabilities| capabilities.iter().map(build_provider_status).collect())
            .unwrap_or_else(|_| Vec::new());

        let selection = match requested_kind {
            Some(kind) => ah_fs_snapshots::provider_for_kind(&path, kind),
            None => provider_for(&path),
        };

        let provider = match selection {
            Ok(provider) => provider,
            Err(err) => {
                // Spec-mandated failure shape: an `error` field in JSON and a
                // non-zero exit, never a success naming a different provider.
                if opts.json {
                    let json = FsStatusErrorJson {
                        path: path.display().to_string(),
                        filesystem_type,
                        mount_point,
                        requested,
                        error: err.to_string(),
                        providers: probed,
                    };
                    #[allow(clippy::disallowed_methods)]
                    {
                        println!("{}", serde_json::to_string_pretty(&json)?);
                    }
                }
                return Err(anyhow!(err));
            }
        };

        let capabilities = provider.detect_capabilities(&path);
        let selected_status = build_provider_status(&capabilities);
        let selected_is_agentharborfs = selected_status.name == "AgentHarborFs";

        let agentharborfs_status = {
            let caps = AgentHarborFsProvider::new().detect_capabilities(&path);
            Some(build_provider_status(&caps))
        };

        let json = FsStatusJson {
            path: path.display().to_string(),
            filesystem_type: filesystem_type.clone(),
            mount_point: mount_point.clone(),
            requested,
            selected: selected_status.clone(),
            providers: probed,
            agentharborfs: agentharborfs_status.clone(),
        };

        if opts.json {
            #[allow(clippy::disallowed_methods)]
            {
                println!("{}", serde_json::to_string_pretty(&json)?);
            }
            return Ok(());
        }

        let heading = if opts.detect_only {
            "Filesystem detection for"
        } else {
            "Filesystem status for"
        };
        tracing::info!(target: "ah-cli", "{}: {}", heading, path.display());
        tracing::info!(target: "ah-cli", "Filesystem type: {}", filesystem_type);
        if let Some(mount) = &mount_point {
            tracing::info!(target: "ah-cli", "Mount point: {}", mount);
        }
        if let Some(requested) = &json.requested {
            tracing::info!(target: "ah-cli", "Requested provider: {}", requested);
        }

        Self::print_provider_status("Selected provider", &selected_status, opts.verbose);

        // Show the providers that lost, so a surprising selection explains
        // itself without a second command.
        for candidate in &json.providers {
            if candidate.name == selected_status.name {
                continue;
            }
            Self::print_provider_status(
                &format!("Other provider: {}", candidate.name),
                candidate,
                opts.verbose,
            );
        }

        if opts.detect_only {
            if let Some(agentharborfs) = &agentharborfs_status {
                tracing::info!(target: "ah-cli", "");
                Self::print_provider_status(
                    "AgentHarborFS provider (experimental)",
                    agentharborfs,
                    true,
                );
            }
            return Ok(());
        }

        if let Some(agentharborfs) = &agentharborfs_status {
            if !selected_is_agentharborfs {
                tracing::info!(target: "ah-cli", "");
                Self::print_provider_status(
                    "AgentHarborFS provider (experimental)",
                    agentharborfs,
                    true,
                );
            }
        }

        Ok(())
    }

    fn print_provider_status(title: &str, provider: &ProviderStatusJson, verbose: bool) {
        tracing::info!(target: "ah-cli", "{title}: {}", provider.name);
        tracing::info!(target: "ah-cli", "Capability score: {}", provider.capabilities.score);
        tracing::info!(target: "ah-cli", "Supports CoW overlay: {}",
            if provider.capabilities.supports_cow_overlay { "yes" } else { "no" }
        );

        if (verbose || title.contains("AgentHarborFS")) && !provider.detection_notes.is_empty() {
            tracing::info!(target: "ah-cli", "Notes:");
            for note in &provider.detection_notes {
                tracing::info!(target: "ah-cli", "  - {}", note);
            }
        }
    }

    /// Filesystem type backing `path`, or `"unknown"` when the platform
    /// cannot report one.
    ///
    /// Shares the mount-table lookup with `ah health` (see
    /// `crate::mount_info`); this used to be a hardcoded `"unknown"`.
    fn detect_filesystem_type(path: &Path) -> String {
        crate::mount_info::detect_filesystem_type(path).unwrap_or_else(|| "unknown".to_string())
    }

    /// Mount point backing `path`, when the platform can report one.
    fn detect_mount_point(path: &Path) -> Option<String> {
        crate::mount_info::detect_mount_point(path)
    }

    async fn init_session(opts: InitSessionOptions) -> Result<()> {
        // TODO: Once AgentHarborFS and database persistence are implemented, this will:
        // 1. Resolve repository path (default to current dir)
        // 2. Detect appropriate snapshot provider for the path
        // 3. Prepare writable workspace if needed
        // 4. Create initial snapshot using provider.snapshot_now()
        // 5. Record snapshot metadata in database

        let repo_path = opts.repo.unwrap_or_else(|| std::env::current_dir().unwrap());

        tracing::info!(target: "ah-cli", "Initializing session snapshots for repository: {}", repo_path.display());
        if let Some(name) = &opts.name {
            tracing::info!(target: "ah-cli", "Snapshot name: {}", name);
        }
        if let Some(workspace) = &opts.workspace {
            tracing::info!(target: "ah-cli", "Workspace: {}", workspace);
        }
        tracing::info!(target: "ah-cli", "Note: AgentHarborFS and database persistence not yet implemented in this milestone");
        tracing::info!(target: "ah-cli", "When implemented, this will create initial filesystem snapshots for time travel");

        Ok(())
    }

    async fn snapshot(
        opts: SnapshotOptions,
        fs_snapshots: Option<crate::tui::FsSnapshotsType>,
    ) -> Result<()> {
        if let Some(activity) = &opts.activity {
            return report_activity(
                activity == "awaiting-input",
                opts.recorder_socket.as_deref(),
            )
            .await;
        }

        if let Some(edge) = &opts.subagent {
            return report_subagent(edge == "started", opts.recorder_socket.as_deref()).await;
        }

        // Continuous snapshots are opt-in, and this command is what snapshot
        // hooks run — including hooks an older build left in a settings file.
        // Decide before touching any provider whether this invocation was
        // asked for a snapshot at all
        // (`crate::continuous_snapshots::snapshot_command_decision`).
        let sandbox_context = ah_snapshot_service::read_sandbox_context();
        let branch_provider = std::env::var("AH_SNAPSHOT_PROVIDER").is_ok_and(|value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "" | "auto" | "disable" | "none"
            )
        });
        let decision = crate::continuous_snapshots::snapshot_command_decision(
            &crate::continuous_snapshots::SnapshotCommandSignals {
                flag: fs_snapshots,
                launch_env: std::env::var(crate::continuous_snapshots::CONTINUOUS_SNAPSHOTS_ENV)
                    .ok()
                    .as_deref()
                    .and_then(crate::continuous_snapshots::parse_env_value),
                sandbox_context: sandbox_context.is_some(),
                branch_provider,
                configured: crate::continuous_snapshots::configured_fs_snapshots(),
            },
        );
        let selected_provider = match decision {
            crate::continuous_snapshots::SnapshotCommandDecision::Take(provider) => provider,
            crate::continuous_snapshots::SnapshotCommandDecision::Skip(reason) => {
                // Exit 0: a hook must never fail the agent's tool call. Say why
                // on stderr for an operator who ran the command by hand (hooks
                // discard it).
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("ah agent fs snapshot: no snapshot taken: {reason}");
                }
                return Ok(());
            }
        };

        let repo_path = match std::env::current_dir() {
            Ok(p) => p,
            Err(e) => {
                // When invoked as a PostToolUse hook the cwd may not be resolvable
                // (e.g. the agent removed the directory). Exit cleanly so we don't
                // pollute the agent's output.
                debug!(
                    "Snapshot skipped: unable to determine current directory: {}",
                    e
                );
                return Ok(());
            }
        };
        let label = opts.label.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        // Snapshot the path the PROVIDER created the working copy at, not the
        // path we happen to be standing in.
        //
        // Inside a path-preserving branch view those differ: the cwd is the
        // original repository path, which the branch's CoW clone is bound over.
        // Provider selection resolves a path against the *host* mount table, so
        // snapshotting the cwd would resolve the branch's PARENT dataset and
        // snapshot the source — silently writing the branch's history into the
        // repository it was branched from. `AH_BRANCH_EXEC_PATH` is where the
        // clone actually lives, which is the dataset a snapshot of this branch
        // must name.
        let snapshot_path = crate::branch_context::branch_provider_path_from_env()
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| repo_path.clone());
        if snapshot_path != repo_path {
            debug!(
                "Snapshotting the branch working copy {} rather than the view at {}",
                snapshot_path.display(),
                repo_path.display()
            );
        }

        let mut request = ah_snapshot_service::SnapshotRequest::from_workspace(&snapshot_path);
        request.label = Some(label.clone());

        // When running inside a sandbox, use the provider and cleanup token
        // from the sandbox context file instead of auto-detection.
        if let Some(ctx) = sandbox_context {
            request.provider = ctx.provider;
            request.cleanup_token = Some(ctx.workspace_token);
            if let Some(socket) = ctx.daemon_socket {
                std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket);
            }
        } else {
            // Check AH_SNAPSHOT_PROVIDER env var for explicit provider selection.
            // This is used by integration tests and the composable branch-agent
            // workflow to override auto-detection (which may select AgentHarborFS/FSKit
            // over Git on macOS). It is also the in-sandbox fallback for the
            // agentharborfs-interpose backend: /run/ah/sandbox-context lands on the
            // sandbox-side tmpfs which is invisible behind the shim's daemon
            // (the daemon's mount namespace doesn't include the sandbox's /run).
            if let Ok(provider_str) = std::env::var("AH_SNAPSHOT_PROVIDER") {
                request.provider = match provider_str.to_lowercase().as_str() {
                    "git" => ah_fs_snapshots::SnapshotProviderKind::Git,
                    "zfs" => ah_fs_snapshots::SnapshotProviderKind::Zfs,
                    "btrfs" => ah_fs_snapshots::SnapshotProviderKind::Btrfs,
                    "agentharborfs" => ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs,
                    "disable" | "none" => ah_fs_snapshots::SnapshotProviderKind::Disable,
                    _ => ah_fs_snapshots::SnapshotProviderKind::Auto,
                };
            } else if let Some(selected) = selected_provider {
                // The provider the opted-in hook (or the operator) named.
                request.provider = selected.provider_kind();
            }
            // The sandbox launcher exports AH_SNAPSHOT_CLEANUP_TOKEN with the
            // workspace token it registered against the provider. Without it
            // the AgentHarborFS provider rejects the snapshot request with
            // "Unknown workspace cleanup token". Falling back to "test:inplace:…"
            // only works for providers that auto-detect the workspace path.
            request.cleanup_token =
                ah_proc_contain::server_secrets::var("AH_SNAPSHOT_CLEANUP_TOKEN")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .or_else(|| Some(format!("test:inplace:{}", snapshot_path.display())));
        }

        let recorder_socket = opts.recorder_socket;
        if let Some(socket) = &recorder_socket {
            request.recorder_socket = Some(socket.into());
        }

        // Exit cleanly when no snapshot provider is available (e.g. AgentHarborFS daemon
        // not running, no btrfs/zfs backing store). This is common when the TUI
        // launches Claude without fs_snapshots enabled — the user's global
        // settings.json still contains the PostToolUse hook but the provider is
        // absent. Returning Ok(()) with exit code 0 prevents visible error text
        // in the agent's tmux pane.
        let result = match ah_snapshot_service::take_snapshot(request).await {
            Ok(r) => r,
            Err(e) => {
                // Whatever this command exits with, the session has no snapshot
                // it can use. One may exist all the same, if the failure came
                // after its allocation.
                report_snapshot_not_taken(&format!("{e:#}"), recorder_socket.as_deref()).await;
                if should_suppress_snapshot_hook_error(&e) {
                    debug!("Snapshot skipped (provider unavailable): {:#}", e);
                    return Ok(());
                }
                return Err(e);
            }
        };

        // Print snapshot ID so callers (tests, scripts) can verify creation.
        // Also print a usage line so the bench harness can attribute
        // per-phase disk cost per backend. The line is always emitted —
        // unknown byte counts are surfaced as `used=- referenced=-`,
        // metadata-only snapshots as `captures_content=0`. Scripts can
        // safely grep for this line independent of the underlying
        // provider's introspection support.
        #[allow(clippy::disallowed_methods)]
        {
            println!("snapshot:{}", result.snapshot.id);
            let used = result
                .usage
                .used_bytes
                .map(|b| b.to_string())
                .unwrap_or_else(|| "-".to_string());
            let referenced = result
                .usage
                .referenced_bytes
                .map(|b| b.to_string())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "snapshot-usage:id={} used={} referenced={} captures_content={}",
                result.snapshot.id,
                used,
                referenced,
                if result.usage.captures_content { 1 } else { 0 }
            );
        }
        debug!("Provider: {:?}", result.snapshot.provider);

        Ok(())
    }

    async fn list_snapshots(opts: SnapshotsOptions) -> Result<()> {
        let mount_point = Self::get_mount_point(opts.mount);
        let control_path = mount_point.join(".agentharborfs").join("control");

        if !control_path.exists() {
            return Err(anyhow!(
                "AgentHarborFS control file not found at {:?}. Is the filesystem mounted?",
                control_path
            ));
        }

        let transport = ControlTransport::new(mount_point.clone())?;
        // Version 2 adds each snapshot's source branch and orphan flag
        // (`AgentHarborFS-Control-Messages.md` § Versioning). A host that
        // predates it answers version 1, or refuses the version; then the
        // listing has no genesis facts.
        let mut response =
            send_control_request(transport.clone(), Request::snapshot_list_with_genesis()).await;
        if matches!(&response, Ok(Response::Error(err)) if String::from_utf8_lossy(&err.error).contains("version"))
        {
            response = send_control_request(transport, build_snapshot_list_request()).await;
        }
        let response = response.map(|response| match response {
            Response::SnapshotListWithGenesis(list) => Response::SnapshotListWithGenesis(list),
            Response::SnapshotList(list) => Response::SnapshotListWithGenesis(
                agentharborfs_proto::SnapshotListWithGenesisResponse {
                    snapshots: list
                        .snapshots
                        .into_iter()
                        .map(|s| agentharborfs_proto::SnapshotGenesisInfo {
                            id: s.id,
                            name: s.name,
                            source_branch: Vec::new(),
                            orphaned: false,
                        })
                        .collect(),
                },
            ),
            other => other,
        });

        match response {
            Ok(Response::SnapshotListWithGenesis(list)) => {
                if opts.json {
                    // JSON output
                    let snapshots: Vec<serde_json::Value> = list
                        .snapshots
                        .iter()
                        .map(|s| {
                            let id = String::from_utf8_lossy(&s.id).into_owned();
                            let name =
                                s.name.as_ref().map(|n| String::from_utf8_lossy(n).into_owned());
                            let source_branch = (!s.source_branch.is_empty())
                                .then(|| String::from_utf8_lossy(&s.source_branch).into_owned());
                            serde_json::json!({
                                "id": id,
                                "name": name,
                                "source_branch": source_branch,
                                "orphaned": s.orphaned
                            })
                        })
                        .collect();
                    #[allow(clippy::disallowed_methods)]
                    {
                        println!("{}", serde_json::to_string_pretty(&snapshots)?);
                    }
                } else {
                    // Human-readable output
                    if list.snapshots.is_empty() {
                        tracing::info!(target: "ah-cli", "No snapshots found");
                    } else {
                        tracing::info!(target: "ah-cli", "Snapshots:");
                        for snapshot in &list.snapshots {
                            let id = String::from_utf8_lossy(&snapshot.id);
                            let name = snapshot
                                .name
                                .as_ref()
                                .map(|n| String::from_utf8_lossy(n).into_owned())
                                .unwrap_or_else(|| "-".to_string());
                            let orphan = if snapshot.orphaned { "\torphaned" } else { "" };
                            tracing::info!(target: "ah-cli", "  SNAPSHOT\t{}\t{}{}", id, name, orphan);
                        }
                    }
                }
                Ok(())
            }
            Ok(Response::Error(err)) => Err(anyhow!(
                "snapshot_list failed: {} (errno={})",
                String::from_utf8_lossy(&err.error),
                err.code.unwrap_or_default()
            )),
            Ok(other) => Err(anyhow!("unexpected response: {:?}", other)),
            Err(e) => Err(anyhow!("control request failed: {}", e)),
        }
    }

    async fn branch_create(
        snapshot_id: String,
        name: Option<String>,
        mount: Option<PathBuf>,
    ) -> Result<()> {
        let mount_point = Self::get_mount_point(mount);
        let control_path = mount_point.join(".agentharborfs").join("control");

        if !control_path.exists() {
            return Err(anyhow!(
                "AgentHarborFS control file not found at {:?}. Is the filesystem mounted?",
                control_path
            ));
        }

        let transport = ControlTransport::new(mount_point.clone())?;
        let request = build_branch_create_request(snapshot_id.clone(), name.clone());

        match send_control_request(transport, request).await {
            Ok(Response::BranchCreate(resp)) => {
                let branch_id = String::from_utf8_lossy(&resp.branch.id);
                let branch_name = resp
                    .branch
                    .name
                    .as_ref()
                    .map(|n| String::from_utf8_lossy(n).into_owned())
                    .unwrap_or_else(|| "-".to_string());

                if branch_name != "-" {
                    tracing::info!(target: "ah-cli", "BRANCH_ID={}\tNAME={}", branch_id, branch_name);
                } else {
                    tracing::info!(target: "ah-cli", "BRANCH_ID={}", branch_id);
                }
                Ok(())
            }
            Ok(Response::Error(err)) => Err(anyhow!(
                "branch_create failed: {} (errno={})",
                String::from_utf8_lossy(&err.error),
                err.code.unwrap_or_default()
            )),
            Ok(other) => Err(anyhow!("unexpected response: {:?}", other)),
            Err(e) => Err(anyhow!("control request failed: {}", e)),
        }
    }

    async fn branch_list(mount: Option<PathBuf>, json: bool) -> Result<()> {
        let mount_point = Self::get_mount_point(mount);
        let control_path = mount_point.join(".agentharborfs").join("control");

        if !control_path.exists() {
            return Err(anyhow!(
                "AgentHarborFS control file not found at {:?}. Is the filesystem mounted?",
                control_path
            ));
        }

        let transport = ControlTransport::new(mount_point.clone())?;
        let request = build_branch_list_request();

        match send_control_request(transport, request).await {
            Ok(Response::BranchList(list)) => {
                if json {
                    // JSON output
                    let branches: Vec<serde_json::Value> = list
                        .branches
                        .iter()
                        .map(|b| {
                            let id = String::from_utf8_lossy(&b.id).into_owned();
                            let name =
                                b.name.as_ref().map(|n| String::from_utf8_lossy(n).into_owned());
                            serde_json::json!({
                                "id": id,
                                "name": name
                            })
                        })
                        .collect();
                    #[allow(clippy::disallowed_methods)]
                    {
                        println!("{}", serde_json::to_string_pretty(&branches)?);
                    }
                } else {
                    // Human-readable output
                    if list.branches.is_empty() {
                        tracing::info!(target: "ah-cli", "No branches found");
                    } else {
                        tracing::info!(target: "ah-cli", "Branches:");
                        for branch in &list.branches {
                            let id = String::from_utf8_lossy(&branch.id);
                            let name = branch
                                .name
                                .as_ref()
                                .map(|n| String::from_utf8_lossy(n).into_owned())
                                .unwrap_or_else(|| "-".to_string());
                            tracing::info!(target: "ah-cli", "  BRANCH\t{}\t{}", id, name);
                        }
                    }
                }
                Ok(())
            }
            Ok(Response::Error(err)) => Err(anyhow!(
                "branch_list failed: {} (errno={})",
                String::from_utf8_lossy(&err.error),
                err.code.unwrap_or_default()
            )),
            Ok(other) => Err(anyhow!("unexpected response: {:?}", other)),
            Err(e) => Err(anyhow!("control request failed: {}", e)),
        }
    }

    async fn branch_enter(
        branch_id: String,
        mount: Option<PathBuf>,
        command: Vec<String>,
    ) -> Result<()> {
        if command.is_empty() {
            return Err(anyhow!("No command specified to execute"));
        }

        let mount_point = Self::get_mount_point(mount);
        let control_path = mount_point.join(".agentharborfs").join("control");

        if !control_path.exists() {
            return Err(anyhow!(
                "AgentHarborFS control file not found at {:?}. Is the filesystem mounted?",
                control_path
            ));
        }

        // M9: Use path-based access to the branch directory
        // The branch directory is accessible at /mount/branches/<id>/
        let branch_path = mount_point.join("branches").join(&branch_id);

        if !branch_path.exists() {
            return Err(anyhow!(
                "Branch directory not found at {:?}. Does branch '{}' exist?",
                branch_path,
                branch_id
            ));
        }

        // M12: Full sandbox integration for process isolation
        // On Linux, use sandbox-core to create isolated namespaces
        // On macOS, use ah-sandbox-macos for sandbox-exec integration
        #[cfg(target_os = "linux")]
        {
            use sandbox_core::namespaces::NamespaceConfig;
            use sandbox_core::{ProcessConfig, Sandbox};

            debug!(
                "Executing command in sandboxed branch: {:?} (branch_path: {:?})",
                command, branch_path
            );

            // Configure the sandbox with namespace isolation
            let namespace_config = NamespaceConfig {
                user_ns: true,  // Enable user namespace for unprivileged operation
                mount_ns: true, // Enable mount namespace for filesystem isolation
                pid_ns: true,   // Enable PID namespace for process isolation
                uts_ns: true,   // Enable UTS namespace for hostname isolation
                ipc_ns: true,   // Enable IPC namespace for IPC isolation
                net_ns: true,   // Enable network namespace for network isolation
                time_ns: false, // Optional, not needed for branch isolation
                uid_map: None,  // Use default mapping (current user -> root in ns)
                gid_map: None,  // Use default mapping (current group -> root in ns)
            };

            // Configure the process to run with the branch directory as working directory
            let process_config = ProcessConfig {
                command: command.clone(),
                working_dir: Some(branch_path.to_string_lossy().to_string()),
                env: std::env::vars().collect(), // Inherit environment variables
                tmpfs_size: Some("256m".to_string()), // Isolated /tmp
                net_isolation: true,             // Enable network isolation
                allow_internet: false,           // No internet by default
                agentharborfs_overlay: None,     // Branch path is already the AgentHarborFS mount
                agentharborfs_interpose_runtime_dir: None,
                allow_containers: false, // Container workloads disabled by default
                init_files: vec![],
                egress_allowlist_ips: vec![],
                egress_allowlist_hosts: vec![],
                dns_upstream: None,
                dns_min_ttl_secs: None,
                resolver_control_fd: None,
            };

            // Create and execute the sandbox
            let mut sandbox = Sandbox::with_namespace_config(namespace_config)
                .with_process_config(process_config);

            // Execute the process in the sandbox
            // This will fork, create namespaces, and exec the command
            sandbox
                .exec_process()
                .await
                .map_err(|e| anyhow!("Sandbox execution failed: {}", e))?;

            Ok(())
        }

        #[cfg(target_os = "macos")]
        {
            use ah_sandbox_macos::SbplBuilder;
            use std::process::Command;

            debug!(
                "Executing command with macOS sandbox in branch: {:?} (branch_path: {:?})",
                command, branch_path
            );

            // Build Seatbelt profile for macOS sandboxing
            // Allow read/write access to the branch directory
            let _profile = SbplBuilder::new()
                .allow_read_subpath(branch_path.to_string_lossy().to_string())
                .allow_write_subpath(branch_path.to_string_lossy().to_string())
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_process_fork()
                .allow_sysctl_read(true)
                .build();

            // Apply the sandbox profile before executing the command
            // Note: This requires the ah-macos-launcher binary for proper sandbox-exec integration
            // For now, we fall back to simple execution with cwd set to branch directory
            // Full sandbox-exec integration is tracked in the sandbox implementation

            let program = &command[0];
            let args = if command.len() > 1 {
                &command[1..]
            } else {
                &[]
            };

            // TODO: Integrate with ah-macos-launcher for full sandbox-exec support
            // For M12, we use basic process isolation with working directory
            let status = Command::new(program)
                .args(args)
                .current_dir(&branch_path)
                .status()
                .map_err(|e| anyhow!("failed to execute command '{}': {}", program, e))?;

            if status.success() {
                Ok(())
            } else {
                let code = status.code().unwrap_or(1);
                Err(anyhow!("command exited with status {}", code))
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            use std::process::Command;

            // On other platforms, fall back to simple execution
            debug!(
                "Executing command without sandbox (unsupported platform): {:?}",
                command
            );

            let program = &command[0];
            let args = if command.len() > 1 {
                &command[1..]
            } else {
                &[]
            };

            let status = Command::new(program)
                .args(args)
                .current_dir(&branch_path)
                .status()
                .map_err(|e| anyhow!("failed to execute command '{}': {}", program, e))?;

            if status.success() {
                Ok(())
            } else {
                let code = status.code().unwrap_or(1);
                Err(anyhow!("command exited with status {}", code))
            }
        }
    }

    async fn interpose_get(mount: Option<PathBuf>) -> Result<()> {
        let mount_point =
            mount.ok_or_else(|| anyhow!("Mount point is required for interpose operations"))?;

        // Create control transport
        let transport = ControlTransport::new(mount_point)?;

        // Build and send get request for each configuration key
        let keys = ["enabled", "max_copy_bytes", "require_reflink"];

        tracing::info!(target: "ah-cli", "Current interpose configuration:");

        for key in &keys {
            let request = build_interpose_get_request(key.to_string());
            match send_control_request(transport.clone(), request).await {
                Ok(response) => match response {
                    Response::InterposeSetGet(response) => {
                        let value = String::from_utf8(response.value)
                            .map_err(|e| anyhow!("Invalid UTF-8 in response: {}", e))?;
                        tracing::info!(target: "ah-cli", "- {}: {}", key, value);
                    }
                    Response::Error(error_response) => {
                        tracing::info!(target: "ah-cli", "- {}: Error {}", key, String::from_utf8_lossy(&error_response.error));
                    }
                    _ => {
                        tracing::info!(target: "ah-cli", "- {}: Unexpected response type", key);
                    }
                },
                Err(e) => {
                    tracing::info!(target: "ah-cli", "- {}: Failed to query ({})", key, e);
                }
            }
        }

        Ok(())
    }

    async fn interpose_set(
        mount: Option<PathBuf>,
        enabled: Option<bool>,
        max_copy_bytes: Option<u64>,
        require_reflink: Option<bool>,
    ) -> Result<()> {
        let mount_point =
            mount.ok_or_else(|| anyhow!("Mount point is required for interpose operations"))?;

        // Create control transport
        let transport = ControlTransport::new(mount_point)?;

        tracing::info!(target: "ah-cli", "Setting interpose configuration:");

        // Send set requests for each provided option
        if let Some(enabled) = enabled {
            let value = enabled.to_string();
            let request = build_interpose_set_request("enabled".to_string(), value.clone());
            match send_control_request(transport.clone(), request).await {
                Ok(response) => match response {
                    Response::InterposeSetGet(response) => {
                        let updated_value = String::from_utf8(response.value)
                            .map_err(|e| anyhow!("Invalid UTF-8 in response: {}", e))?;
                        tracing::info!(target: "ah-cli", "- enabled: {} (confirmed: {})", value, updated_value);
                    }
                    Response::Error(error_response) => {
                        tracing::info!(target: "ah-cli", "- enabled: Failed to set - {}", String::from_utf8_lossy(&error_response.error));
                    }
                    _ => {
                        tracing::info!(target: "ah-cli", "- enabled: Unexpected response type");
                    }
                },
                Err(e) => {
                    tracing::info!(target: "ah-cli", "- enabled: Failed to set ({})", e);
                }
            }
        }

        if let Some(max_copy_bytes) = max_copy_bytes {
            let value = max_copy_bytes.to_string();
            let request = build_interpose_set_request("max_copy_bytes".to_string(), value.clone());
            match send_control_request(transport.clone(), request).await {
                Ok(response) => match response {
                    Response::InterposeSetGet(response) => {
                        let updated_value = String::from_utf8(response.value)
                            .map_err(|e| anyhow!("Invalid UTF-8 in response: {}", e))?;
                        tracing::info!(target: "ah-cli", "- max_copy_bytes: {} (confirmed: {})", value, updated_value);
                    }
                    Response::Error(error_response) => {
                        tracing::info!(target: "ah-cli", "- max_copy_bytes: Failed to set - {}", String::from_utf8_lossy(&error_response.error));
                    }
                    _ => {
                        tracing::info!(target: "ah-cli", "- max_copy_bytes: Unexpected response type");
                    }
                },
                Err(e) => {
                    tracing::info!(target: "ah-cli", "- max_copy_bytes: Failed to set ({})", e);
                }
            }
        }

        if let Some(require_reflink) = require_reflink {
            let value = require_reflink.to_string();
            let request = build_interpose_set_request("require_reflink".to_string(), value.clone());
            match send_control_request(transport.clone(), request).await {
                Ok(response) => match response {
                    Response::InterposeSetGet(response) => {
                        let updated_value = String::from_utf8(response.value)
                            .map_err(|e| anyhow!("Invalid UTF-8 in response: {}", e))?;
                        tracing::info!(target: "ah-cli", "- require_reflink: {} (confirmed: {})", value, updated_value);
                    }
                    Response::Error(error_response) => {
                        tracing::info!(target: "ah-cli", "- require_reflink: Failed to set - {}", String::from_utf8_lossy(&error_response.error));
                    }
                    _ => {
                        tracing::info!(target: "ah-cli", "- require_reflink: Unexpected response type");
                    }
                },
                Err(e) => {
                    tracing::info!(target: "ah-cli", "- require_reflink: Failed to set ({})", e);
                }
            }
        }

        if enabled.is_none() && max_copy_bytes.is_none() && require_reflink.is_none() {
            tracing::info!(target: "ah-cli", "No configuration options specified to set");
        }

        Ok(())
    }
}

/// How long a sub-agent's stop waits for the parent transcript to show the call
/// that launched it. The launch result is written when the call returns, before
/// the sub-agent runs, so this wait is a safety margin, not the normal path.
const SUBAGENT_LAUNCH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Report a native turn boundary (`--activity awaiting-input|resumed`, Claude
/// Code's `Stop` / `UserPromptSubmit` hooks) to the recorder at
/// `recorder_socket`, else `AH_RECORDER_IPC_SOCKET`; nothing without either.
/// Also run, unchanged, by `ah`'s argv fast path (`crate::hook_fast_path`).
pub(crate) async fn report_activity(
    awaiting_input: bool,
    recorder_socket: Option<&str>,
) -> Result<()> {
    let socket = recorder_socket
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("AH_RECORDER_IPC_SOCKET").map(PathBuf::from));
    if let Some(socket) = socket {
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ah_recorder::ipc::IpcClient::new(socket).notify_activity(awaiting_input),
        )
        .await??;
        anyhow::ensure!(
            response.is_success(),
            "activity hook rejected: {:?}",
            response.error_message()
        );
    }
    Ok(())
}

/// Report a snapshot that was asked for and not taken to the session's recorder
/// (`specs/ah-agent-record.md` § 8), which puts the reason in the session's
/// log: the hook's stderr is discarded. Best effort: the command ends as it
/// would have without a recorder. One that predates the report closes the
/// connection unanswered.
async fn report_snapshot_not_taken(reason: &str, recorder_socket: Option<&str>) {
    let socket = recorder_socket
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("AH_RECORDER_IPC_SOCKET").map(PathBuf::from));
    let Some(socket) = socket else {
        return;
    };
    let sent = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        ah_recorder::ipc::IpcClient::new(socket).notify_snapshot_failed(reason),
    )
    .await;
    match sent {
        Ok(Ok(response)) if response.is_success() => {}
        Ok(Ok(response)) => debug!(
            "The recorder refused the snapshot failure: {:?}",
            response.error_message()
        ),
        Ok(Err(error)) => debug!("The recorder did not take the snapshot failure: {error}"),
        Err(_) => debug!("The recorder did not answer the snapshot failure in time"),
    }
}

/// Report a sub-agent of the launch to the recorder (LU-M5). A start carries the
/// `Agent` call's `tool_use_id` in the hook payload. A stop carries only the
/// sub-agent's `agent_id`, so the call is read from the parent transcript the
/// payload names. A sub-agent that cannot be matched is not reported; the hook command
/// ends in `|| true`, so a failure never fails the agent's turn.
pub(crate) async fn report_subagent(started: bool, recorder_socket: Option<&str>) -> Result<()> {
    let payload = read_hook_payload();
    let tool_use_id = if started {
        payload["tool_use_id"].as_str().map(str::to_string)
    } else {
        let agent_id = payload["agent_id"].as_str().unwrap_or_default();
        let transcript = payload["transcript_path"].as_str().unwrap_or_default();
        tool_use_id_from_transcript(transcript, agent_id).await
    };
    let Some(tool_use_id) = tool_use_id else {
        tracing::debug!(target: "ah-cli", "sub-agent hook: no Agent call to report");
        return Ok(());
    };
    let socket = recorder_socket
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("AH_RECORDER_IPC_SOCKET").map(PathBuf::from));
    if let Some(socket) = socket {
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ah_recorder::ipc::IpcClient::new(socket).notify_subagent(started, &tool_use_id),
        )
        .await??;
        anyhow::ensure!(
            response.is_success(),
            "sub-agent hook rejected: {:?}",
            response.error_message()
        );
    }
    Ok(())
}

/// The hook payload Claude Code writes on stdin, or `null` when there is none
/// (a terminal, or a payload that is not JSON).
fn read_hook_payload() -> serde_json::Value {
    use std::io::{IsTerminal as _, Read as _};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return serde_json::Value::Null;
    }
    let mut text = String::new();
    // A hook payload is small; the read is bounded so a stdin that never ends
    // cannot hold the hook.
    let _ = stdin.lock().take(1 << 20).read_to_string(&mut text);
    serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
}

/// The `tool_use_id` of the call that launched `agent_id`, read from the parent
/// transcript. It is retried for a short time, since the result may not be
/// written yet.
async fn tool_use_id_from_transcript(transcript: &str, agent_id: &str) -> Option<String> {
    if transcript.is_empty() || agent_id.is_empty() {
        return None;
    }
    let deadline = tokio::time::Instant::now() + SUBAGENT_LAUNCH_WAIT;
    loop {
        if let Ok(text) = tokio::fs::read_to_string(transcript).await {
            if let Some(id) = ah_agent_activity::tool_use_id_for_agent(&text, agent_id) {
                return Some(id);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{is_expected_provider_unavailable_error, should_suppress_snapshot_hook_error};
    use std::io::Write;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_cli_fs_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn suppresses_known_provider_unavailable_errors() {
        let mut log = TestLog::new("suppresses_known_provider_unavailable_errors");
        let err = ah_fs_snapshots::Error::provider(
            "Requested provider AgentHarborFs is not available for /tmp",
        );
        let suppress = is_expected_provider_unavailable_error(&err);
        let _ = writeln!(log.file, "suppress={suppress}, err={err}");
        assert!(
            suppress,
            "expected unavailable provider error to be suppressed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn does_not_suppress_unexpected_provider_failures() {
        let mut log = TestLog::new("does_not_suppress_unexpected_provider_failures");
        let err = anyhow::Error::from(ah_fs_snapshots::Error::provider(
            "daemon responded with malformed metadata payload",
        ));
        let suppress = should_suppress_snapshot_hook_error(&err);
        let _ = writeln!(log.file, "suppress={suppress}, err={err:#}");
        assert!(!suppress, "unexpected provider errors must propagate");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn does_not_suppress_non_provider_errors() {
        let mut log = TestLog::new("does_not_suppress_non_provider_errors");
        let err = anyhow::Error::from(ah_fs_snapshots::Error::snapshot_creation(
            "permission denied creating snapshot",
        ));
        let suppress = should_suppress_snapshot_hook_error(&err);
        let _ = writeln!(log.file, "suppress={suppress}, err={err:#}");
        assert!(!suppress, "non-provider errors must propagate");
    }
}
