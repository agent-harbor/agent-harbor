// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon` subcommand group: lifecycle management for the unified
//! Agent Harbor daemon.
//!
//! M2 of the Auto-Daemonization plan introduces the skeleton: `serve`
//! binds the control socket via the `ah_daemon` lifecycle helper and
//! manages the PID file; `status` reports liveness based on the PID
//! file contents. The control socket has no business logic yet — it
//! accepts and immediately closes connections. Subsequent milestones
//! graft the TaskManager RPC, REST/SSE server, and ACP gateway onto
//! this skeleton.

use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::collections::BTreeMap;

use ah_ipc::{ReadinessChannel, ReadinessWaiter, ReadyProbe};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::{Args, Subcommand, ValueEnum};
use tracing::{info, warn};

pub use ah_daemon::pidfile::{
    DaemonPidFile, RestEndpoint, default_webui_pid_shim_path, is_pid_alive, read_pid_file,
    read_pid_file_opt, write_pid_file_atomic, write_webui_pid_shim,
};

/// Default REST port. Mirrors the convention webui used historically.
const DEFAULT_REST_PORT: u16 = 3001;
/// Maximum number of sequential ports to try before giving up.
const MAX_REST_PORT_ATTEMPTS: u16 = 100;
/// Budget for the hot-upgrade successor daemon to become ready. This is a full
/// daemon cold start (migrations + socket bind), which under heavy load takes
/// tens of seconds while still making progress, so it must be generous — a
/// tight budget aborts an upgrade that would otherwise succeed. Same class as
/// the client discovery budget.
const ACTIVATION_SUCCESSOR_READY_TIMEOUT: Duration =
    ah_daemon::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;
const ACTIVATION_FAULT_AFTER_SUCCESSOR_BEFORE_PUBLICATION: &str =
    "after-successor-before-publication";

/// Top-level `ah daemon` arguments.
#[derive(Args, Debug, Clone)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonSubcommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DaemonSubcommands {
    /// Run the unified Agent Harbor daemon (M2 skeleton).
    Serve(Box<ServeArgs>),
    /// Print whether the daemon is running based on the PID file.
    Status(StatusArgs),
    /// Activate an installed Agent Harbor version and hand off a running daemon.
    ActivateInstalledVersion(ActivateInstalledVersionArgs),
    /// Clean up an installed version after live references drain.
    CleanupInstalledVersion(CleanupInstalledVersionArgs),
    /// Compatibility alias for pre-installed-version package hooks.
    #[command(name = "activate-root", hide = true)]
    ActivateRoot(ActivateRootArgs),
    /// Measure the daemon's RSS, FD, thread, and idle CPU footprint at
    /// three load points (cold, warm, post_load) and emit JSON. Feeds the
    /// Regime A vs Regime B decision in `Auto-Daemonization.md`.
    Footprint(crate::daemon_footprint::FootprintArgs),
}

/// Arguments for `ah daemon serve`.
#[derive(Args, Debug, Clone)]
pub struct ServeArgs {
    /// Idle shutdown timer in seconds. The daemon exits after this many
    /// seconds without any activity on the control socket.
    #[arg(long, default_value = "86400")]
    pub idle_timeout: u64,

    /// Internal: marks the process as a detached daemon child spawned by
    /// the auto-daemonize path. Currently a placeholder; M3 wires the
    /// auto-spawn integration.
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Override the PID file path (test/dev helper). When unset, the
    /// platform-specific default from `ah_daemon::paths` is used.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket path (test/dev helper). When unset,
    /// the platform-specific default is used.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,

    /// REST host. Honors `AH_REST_HOST` env var; defaults to `127.0.0.1`.
    #[arg(long, default_value = "127.0.0.1")]
    pub rest_host: IpAddr,

    /// REST port. Honors `AH_REST_PORT` env var; when unset and not
    /// overridden, allocates the first free port starting at 3001.
    #[arg(long)]
    pub rest_port: Option<u16>,

    /// Disable the REST server. The daemon still binds the control
    /// socket; the legacy `webui.pid` shim is NOT written when this is
    /// set. Useful for daemon-only test configurations.
    #[arg(long, hide = true)]
    pub no_rest: bool,

    /// Override the legacy `webui.pid` shim path (test/dev helper).
    /// When unset, `AH_WEBUI_PID_FILE`/`AH_HOME`/platform defaults
    /// apply.
    #[arg(long, hide = true)]
    pub webui_pid_file: Option<PathBuf>,

    /// Override the ACP UDS path (test/dev helper). When unset, the
    /// `ah_acp_bridge::default_uds_path()` value is used.
    #[arg(long, hide = true)]
    pub acp_sock: Option<PathBuf>,

    /// Disable the ACP UDS listener. When set the daemon does not bind
    /// `acp_sock` and the PID file's `acp_sock` field is left unset.
    #[arg(long, hide = true)]
    pub no_acp: bool,

    /// Override the recording aggregator's task-manager UDS path
    /// (test/dev helper). When unset, `task_manager_socket_path()` from
    /// `ah_core::task_manager_wire` is used.
    #[arg(long, hide = true)]
    pub task_manager_sock: Option<PathBuf>,

    /// Internal/test helper for daemon hot upgrades. When set, a live
    /// daemon recorded in this PID file is asked to drain via SIGTERM and
    /// this process takes over the same advertised sockets after it exits.
    #[arg(long, hide = true)]
    pub upgrade_from: Option<PathBuf>,

    /// Disable the recording aggregator's task-manager UDS listener.
    /// When set the daemon does not bind `task_manager_sock` and the PID
    /// file's `task_manager_sock` field is left unset. The shared
    /// `RecordingAggregator` is not constructed.
    #[arg(long, hide = true)]
    pub no_recording: bool,

    /// Override the recordings root directory (test/dev helper).
    /// Each session gets a `{recordings_dir}/{session_id}/events.ahr`
    /// file. When unset, `${data_dir}/agent-harbor/recordings/` is used.
    #[arg(long, hide = true)]
    pub recordings_dir: Option<PathBuf>,

    /// Upstream URL the ACP bridge forwards to. WebSocket URLs (`ws://`,
    /// `wss://`) and REST base URLs (`http://`, `https://`) are
    /// supported. When unset the daemon falls back to an inline ACP
    /// gateway equivalent to `--daemonize=never`.
    #[arg(long = "remote-server")]
    pub remote_server: Option<String>,

    /// Target tokens-per-second value reported in the M8 tray feed.
    /// Honors `AH_TARGET_TOKENS_PER_SEC` env var; defaults to 0.
    #[arg(long = "target-tokens-per-sec")]
    pub target_tokens_per_sec: Option<f64>,
}

/// Arguments for `ah daemon status`.
#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    /// Override the PID file path; mirrors the `ah daemon serve` flag.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,
}

/// How the installed-version directory is owned.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum InstalledVersionStorageMode {
    /// Agent Harbor owns the version under the activation store.
    Managed,
    /// A package manager owns an immutable version directory.
    ExternalImmutable,
}

/// Arguments for `ah daemon activate-installed-version`.
#[derive(Args, Debug, Clone)]
pub struct ActivateInstalledVersionArgs {
    /// Complete installed Agent Harbor version directory to make current.
    #[arg(long = "installed-version-dir", value_name = "PATH")]
    pub installed_version_dir: PathBuf,

    /// How the installed version's lifecycle is owned.
    #[arg(
        long = "storage-mode",
        value_name = "managed|external-immutable",
        value_enum
    )]
    pub storage_mode: InstalledVersionStorageMode,

    /// Stable installed-version identifier. Required for managed storage.
    #[arg(long = "version-id", value_name = "ID")]
    pub version_id: Option<String>,

    /// Daemon executable to start from the installed version. Defaults to
    /// `<installed-version-dir>/bin/ah`.
    #[arg(long = "daemon-bin", value_name = "PATH")]
    pub daemon_bin: Option<PathBuf>,

    /// Activation store path used for current-version metadata and live references.
    #[arg(
        long = "activation-store",
        value_name = "PATH",
        env = "AH_ACTIVATION_STORE"
    )]
    pub activation_store: PathBuf,

    /// Package-manager channel or installer family that supplied the runtime root.
    #[arg(
        long = "runtime-channel",
        value_name = "NAME",
        env = "AH_RUNTIME_ROOT_CHANNEL",
        default_value = "package"
    )]
    pub runtime_channel: String,

    /// Optional package-manager-owned pin for this daemon generation.
    #[arg(long = "runtime-pin", value_name = "PATH", env = "AH_RUNTIME_GC_ROOT")]
    pub runtime_pin: Option<PathBuf>,

    /// Override the daemon PID file inspected for a live old generation.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket passed to a successor daemon when the PID file
    /// does not carry one. Normal activations use the socket in the PID file.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,
}

/// Arguments for `ah daemon cleanup-installed-version`.
#[derive(Args, Debug, Clone)]
pub struct CleanupInstalledVersionArgs {
    /// How the installed version's lifecycle is owned.
    #[arg(
        long = "storage-mode",
        value_name = "managed|external-immutable",
        value_enum
    )]
    pub storage_mode: InstalledVersionStorageMode,

    /// Stable installed-version identifier. Required for managed cleanup.
    #[arg(long = "version-id", value_name = "ID")]
    pub version_id: Option<String>,

    /// Complete package-manager-owned installed-version directory to probe.
    /// Required for external immutable cleanup probes.
    #[arg(long = "installed-version-dir", value_name = "PATH")]
    pub installed_version_dir: Option<PathBuf>,

    /// Activation store path used for current-version metadata and live references.
    #[arg(
        long = "activation-store",
        value_name = "PATH",
        env = "AH_ACTIVATION_STORE"
    )]
    pub activation_store: PathBuf,
}

/// Hidden compatibility arguments for `ah daemon activate-root`.
#[derive(Args, Debug, Clone)]
pub struct ActivateRootArgs {
    /// Immutable runtime root to make current for new Agent Harbor processes.
    #[arg(long = "runtime-root", value_name = "PATH")]
    pub runtime_root: PathBuf,

    /// Daemon executable to start from the runtime root.
    #[arg(long = "daemon-bin", value_name = "PATH")]
    pub daemon_bin: Option<PathBuf>,

    /// Activation store path used for current-root metadata and live references.
    #[arg(
        long = "activation-store",
        value_name = "PATH",
        env = "AH_ACTIVATION_STORE"
    )]
    pub activation_store: PathBuf,

    /// Package-manager channel or installer family that supplied the runtime root.
    #[arg(
        long = "runtime-channel",
        value_name = "NAME",
        env = "AH_RUNTIME_ROOT_CHANNEL",
        default_value = "package"
    )]
    pub runtime_channel: String,

    /// Optional package-manager-owned live root for this daemon generation.
    #[arg(
        long = "runtime-gc-root",
        value_name = "PATH",
        env = "AH_RUNTIME_GC_ROOT"
    )]
    pub runtime_gc_root: Option<PathBuf>,

    /// Override the daemon PID file inspected for a live old generation.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket passed to a successor daemon when the PID file
    /// does not carry one. Normal activations use the socket in the PID file.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,
}

impl DaemonArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            DaemonSubcommands::Serve(args) => args.run().await,
            DaemonSubcommands::Status(args) => args.run().await,
            DaemonSubcommands::ActivateInstalledVersion(args) => args.run().await,
            DaemonSubcommands::CleanupInstalledVersion(args) => args.run().await,
            DaemonSubcommands::ActivateRoot(args) => args.run().await,
            DaemonSubcommands::Footprint(args) => args.run().await,
        }
    }
}

/// Resolve the PID file path: explicit override > `AH_DAEMON_PID_FILE` env
/// > platform default (which itself honors `AH_HOME`).
pub fn resolve_pid_file_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(p) = std::env::var("AH_DAEMON_PID_FILE") {
        return PathBuf::from(p);
    }
    ah_daemon::paths::default_pid_file_path()
}

/// Resolve the control socket path: explicit override > `AH_DAEMON_CONTROL_SOCK`
/// env > platform default.
pub fn resolve_control_socket_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(p) = std::env::var("AH_DAEMON_CONTROL_SOCK") {
        return PathBuf::from(p);
    }
    ah_daemon::paths::default_control_socket_path()
}

impl ServeArgs {
    pub async fn run(self) -> Result<()> {
        run_serve(self).await
    }
}

impl ActivateInstalledVersionArgs {
    pub async fn run(self) -> Result<()> {
        run_activate_installed_version(ActivationRequest::from(self))
    }
}

impl CleanupInstalledVersionArgs {
    pub async fn run(self) -> Result<()> {
        run_cleanup_installed_version(self)
    }
}

impl ActivateRootArgs {
    pub async fn run(self) -> Result<()> {
        run_activate_installed_version(ActivationRequest::from(self))
    }
}

#[derive(Debug)]
struct ActivationRequest {
    installed_version_dir: PathBuf,
    storage_mode: InstalledVersionStorageMode,
    version_id: Option<String>,
    daemon_bin: Option<PathBuf>,
    activation_store: PathBuf,
    runtime_channel: String,
    runtime_pin: Option<PathBuf>,
    pid_file: Option<PathBuf>,
    control_sock: Option<PathBuf>,
}

enum ActivationPublication {
    ExternalImmutable {
        runtime_channel: String,
        installed_version_dir: PathBuf,
        metadata: BTreeMap<String, String>,
    },
    Managed {
        version: ah_activation_store::VersionId,
    },
}

impl ActivationPublication {
    fn publish(&self, store: &ah_activation_store::ActivationStore) -> Result<()> {
        match self {
            Self::ExternalImmutable {
                runtime_channel,
                installed_version_dir,
                metadata,
            } => {
                store
                    .activate_immutable_package_root(
                        runtime_channel.clone(),
                        installed_version_dir.clone(),
                        metadata.clone(),
                    )
                    .with_context(|| {
                        format!(
                            "activating external immutable installed version {}",
                            installed_version_dir.display()
                        )
                    })?;
            }
            Self::Managed { version } => {
                store
                    .activate_version(version)
                    .with_context(|| format!("activating managed installed version {version}"))?;
            }
        }
        Ok(())
    }
}

impl From<ActivateInstalledVersionArgs> for ActivationRequest {
    fn from(args: ActivateInstalledVersionArgs) -> Self {
        Self {
            installed_version_dir: args.installed_version_dir,
            storage_mode: args.storage_mode,
            version_id: args.version_id,
            daemon_bin: args.daemon_bin,
            activation_store: args.activation_store,
            runtime_channel: args.runtime_channel,
            runtime_pin: args.runtime_pin,
            pid_file: args.pid_file,
            control_sock: args.control_sock,
        }
    }
}

impl From<ActivateRootArgs> for ActivationRequest {
    fn from(args: ActivateRootArgs) -> Self {
        Self {
            installed_version_dir: args.runtime_root,
            storage_mode: InstalledVersionStorageMode::ExternalImmutable,
            version_id: None,
            daemon_bin: args.daemon_bin,
            activation_store: args.activation_store,
            runtime_channel: args.runtime_channel,
            runtime_pin: args.runtime_gc_root,
            pid_file: args.pid_file,
            control_sock: args.control_sock,
        }
    }
}

fn run_activate_installed_version(args: ActivationRequest) -> Result<()> {
    let installed_version_dir = absolutize(&args.installed_version_dir);
    let activation_store = absolutize(&args.activation_store);
    let runtime_pin = args.runtime_pin.as_ref().map(|path| absolutize(path));

    let daemon_bin = args
        .daemon_bin
        .as_ref()
        .map(|path| absolutize(path))
        .unwrap_or_else(|| installed_version_dir.join("bin/ah"));
    validate_installed_version_dir(&installed_version_dir)?;
    validate_daemon_binary_runs(&daemon_bin)?;

    let store = ah_activation_store::ActivationStore::open(&activation_store)
        .with_context(|| format!("opening activation store {}", activation_store.display()))?;
    let previous_current_runtime = store.current_runtime().with_context(|| {
        format!(
            "reading current runtime from {}",
            activation_store.display()
        )
    })?;
    let mut metadata = BTreeMap::new();
    metadata.insert("runtime_channel".to_string(), args.runtime_channel.clone());
    metadata.insert(
        "installed_version_dir".to_string(),
        installed_version_dir.to_string_lossy().into_owned(),
    );
    metadata.insert(
        "daemon_bin".to_string(),
        daemon_bin.to_string_lossy().into_owned(),
    );
    metadata.insert(
        "storage_mode".to_string(),
        storage_mode_name(args.storage_mode).to_string(),
    );
    if let Some(version_id) = args.version_id.as_ref() {
        metadata.insert("version_id".to_string(), version_id.clone());
    }

    let publication = match args.storage_mode {
        InstalledVersionStorageMode::ExternalImmutable => {
            ActivationPublication::ExternalImmutable {
                runtime_channel: args.runtime_channel.clone(),
                installed_version_dir: installed_version_dir.clone(),
                metadata,
            }
        }
        InstalledVersionStorageMode::Managed => {
            let version_id = args
                .version_id
                .as_deref()
                .context("--version-id is required for --storage-mode managed")?;
            let version = ah_activation_store::VersionId::new(version_id.to_string())?;
            let expected_dir = absolutize(&store.version_root(&version));
            if installed_version_dir != expected_dir {
                bail!(
                    "managed installed version {} must be the activation-store version directory {}",
                    installed_version_dir.display(),
                    expected_dir.display()
                );
            }
            if !expected_dir.is_dir() {
                bail!(
                    "managed installed version {version} is not staged at {}",
                    expected_dir.display()
                );
            }
            ActivationPublication::Managed { version }
        }
    };

    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let Some(existing) = read_pid_file_opt(&pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
    else {
        publication.publish(&store)?;
        info!(
            installed_version_dir = %installed_version_dir.display(),
            activation_store = %activation_store.display(),
            "activated installed version; no daemon PID file present"
        );
        return Ok(());
    };

    if !is_pid_alive(existing.pid) {
        publication.publish(&store)?;
        info!(
            old_pid = existing.pid,
            installed_version_dir = %installed_version_dir.display(),
            "activated installed version; daemon PID file is stale"
        );
        return Ok(());
    }

    spawn_activation_successor(ActivationSuccessor {
        runtime_root: &installed_version_dir,
        daemon_bin: &daemon_bin,
        activation_store: &activation_store,
        runtime_channel: &args.runtime_channel,
        runtime_gc_root: runtime_pin.as_deref(),
        pid_file_path: &pid_file_path,
        existing: &existing,
        control_sock_override: args.control_sock.as_deref(),
    })?;
    let activation_fault_triggered = should_fail_activation_after_successor_before_publication();
    let publish_result = if activation_fault_triggered {
        Err(anyhow::anyhow!(
            "activation fault injection: failing after successor daemon takeover before current pointer publication"
        ))
    } else {
        publication.publish(&store)
    };
    if let Err(error) = publish_result {
        let current_restore = if activation_fault_triggered {
            Ok("current pointer was not changed before the activation fault".to_string())
        } else {
            restore_previous_current_runtime(previous_current_runtime.as_ref(), &store)
                .map(|()| "previous current pointer restore succeeded".to_string())
                .map_err(|restore_error| {
                    anyhow::anyhow!("previous current pointer restore failed: {restore_error}")
                })
        };
        let rollback = rollback_to_previous_daemon_generation(
            previous_current_runtime.as_ref(),
            &activation_store,
            &pid_file_path,
        );
        match (current_restore, rollback) {
            (Ok(current_restore), Ok(rollback_pid)) => {
                bail!(
                    "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore}; daemon rollback succeeded with pid {} and version {}",
                    rollback_pid.pid,
                    rollback_pid.version
                );
            }
            (Ok(current_restore), Err(rollback_error)) => {
                bail!(
                    "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore}; daemon rollback failed: {rollback_error}"
                );
            }
            (Err(current_restore_error), Ok(rollback_pid)) => {
                bail!(
                    "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore_error}; daemon rollback succeeded with pid {} and version {}",
                    rollback_pid.pid,
                    rollback_pid.version
                );
            }
            (Err(current_restore_error), Err(rollback_error)) => {
                bail!(
                    "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore_error}; daemon rollback failed: {rollback_error}"
                );
            }
        }
    }
    info!(
        old_pid = existing.pid,
        installed_version_dir = %installed_version_dir.display(),
        "activated installed version after daemon handoff"
    );
    Ok(())
}

fn run_cleanup_installed_version(args: CleanupInstalledVersionArgs) -> Result<()> {
    let activation_store = absolutize(&args.activation_store);
    let store = ah_activation_store::ActivationStore::open(&activation_store)
        .with_context(|| format!("opening activation store {}", activation_store.display()))?;

    let outcome = match args.storage_mode {
        InstalledVersionStorageMode::Managed => {
            let version_id = args
                .version_id
                .as_deref()
                .context("--version-id is required for --storage-mode managed")?;
            let version = ah_activation_store::VersionId::new(version_id.to_string())?;
            store.cleanup_version(&version).map_err(cleanup_installed_version_error)?
        }
        InstalledVersionStorageMode::ExternalImmutable => {
            let installed_version_dir = args.installed_version_dir.as_deref().context(
                "--installed-version-dir is required for --storage-mode external-immutable",
            )?;
            store
                .cleanup_external_root(absolutize(installed_version_dir))
                .map_err(cleanup_installed_version_error)?
        }
    };

    print_cleanup_outcome(&outcome);
    Ok(())
}

fn cleanup_installed_version_error(
    error: ah_activation_store::ActivationStoreError,
) -> anyhow::Error {
    match error {
        ah_activation_store::ActivationStoreError::CurrentVersion { version } => anyhow::anyhow!(
            "refusing to clean current installed version `{version}`; activate a newer version before removing it"
        ),
        ah_activation_store::ActivationStoreError::LiveReferences { root, blockers } => {
            anyhow::anyhow!("{}", render_live_reference_blockers(&root, &blockers))
        }
        other => anyhow::anyhow!(other),
    }
}

fn render_live_reference_blockers(
    root: &Path,
    blockers: &[ah_activation_store::CleanupBlocker],
) -> String {
    let mut report = format!(
        "refusing to clean installed version root {} because live references still point at it:",
        root.display()
    );
    for blocker in blockers {
        report.push_str(&format!(
            "\n  - reference_id: {}\n    kind: {}\n    pid: {}\n    root: {}",
            blocker.reference_id,
            live_reference_kind_name(&blocker.kind),
            blocker.pid.map(|pid| pid.to_string()).unwrap_or_else(|| "none".to_string()),
            blocker.root.display()
        ));
        if let Some(gc_root) = blocker.gc_root.as_ref() {
            report.push_str(&format!("\n    gc_root: {}", gc_root.display()));
        }
    }
    report
}

fn live_reference_kind_name(kind: &ah_activation_store::LiveReferenceKind) -> &'static str {
    match kind {
        ah_activation_store::LiveReferenceKind::Daemon => "daemon",
        ah_activation_store::LiveReferenceKind::Runner => "runner",
        ah_activation_store::LiveReferenceKind::Mount => "mount",
        ah_activation_store::LiveReferenceKind::MappedShim => "mapped_shim",
        ah_activation_store::LiveReferenceKind::VoiceSession => "voice_session",
        ah_activation_store::LiveReferenceKind::External => "external",
    }
}

fn print_cleanup_outcome(outcome: &ah_activation_store::CleanupOutcome) {
    #[allow(clippy::disallowed_methods)]
    match outcome {
        ah_activation_store::CleanupOutcome::RemovedVersion { version, root } => {
            println!(
                "removed managed installed version {version} at {}",
                root.display()
            );
        }
        ah_activation_store::CleanupOutcome::ExternalRootNotManaged { root } => {
            println!(
                "external immutable installed version {} is not managed by the activation store; no files were removed",
                root.display()
            );
        }
    }
}

fn storage_mode_name(mode: InstalledVersionStorageMode) -> &'static str {
    match mode {
        InstalledVersionStorageMode::Managed => "managed",
        InstalledVersionStorageMode::ExternalImmutable => "external-immutable",
    }
}

fn validate_installed_version_dir(installed_version_dir: &Path) -> Result<()> {
    if !installed_version_dir.is_dir() {
        bail!(
            "installed version directory {} is not a directory",
            installed_version_dir.display()
        );
    }
    Ok(())
}

fn validate_daemon_binary_runs(daemon_bin: &Path) -> Result<()> {
    if !daemon_bin.is_file() {
        bail!(
            "installed version daemon binary {} is not a file",
            daemon_bin.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(daemon_bin)
            .with_context(|| format!("inspecting {}", daemon_bin.display()))?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            bail!(
                "installed version daemon binary {} is not executable",
                daemon_bin.display()
            );
        }
    }
    let output = StdCommand::new(daemon_bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("executing {} --version", daemon_bin.display()))?;
    if output.status.success() {
        Ok(())
    } else {
        bail!(
            "{} --version failed with status {}: {}",
            daemon_bin.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

struct ActivationSuccessor<'a> {
    runtime_root: &'a Path,
    daemon_bin: &'a Path,
    activation_store: &'a Path,
    runtime_channel: &'a str,
    runtime_gc_root: Option<&'a Path>,
    pid_file_path: &'a Path,
    existing: &'a DaemonPidFile,
    control_sock_override: Option<&'a Path>,
}

fn spawn_activation_successor(successor: ActivationSuccessor<'_>) -> Result<DaemonPidFile> {
    let control_sock = successor
        .control_sock_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| successor.existing.control_sock.clone());
    let mut cmd = StdCommand::new(successor.daemon_bin);
    cmd.arg("daemon")
        .arg("serve")
        .arg("--daemon-child")
        .arg("--upgrade-from")
        .arg(successor.pid_file_path)
        .arg("--pid-file")
        .arg(successor.pid_file_path)
        .arg("--control-sock")
        .arg(control_sock)
        .env("AH_ACTIVATION_STORE", successor.activation_store)
        .env("AH_RUNTIME_ROOT", successor.runtime_root)
        .env("AH_RUNTIME_ROOT_CHANNEL", successor.runtime_channel)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(runtime_gc_root) = successor.runtime_gc_root {
        cmd.env("AH_RUNTIME_GC_ROOT", runtime_gc_root);
    }
    if let Some(store_name) = successor.runtime_root.file_name().and_then(|name| name.to_str()) {
        cmd.env("AH_RUNTIME_VERSION", store_name)
            .env("AH_DAEMON_PAYLOAD_VERSION", store_name)
            .env("AH_RUNNER_VERSION", store_name);
    }

    if let Some(task_manager_sock) = successor.existing.task_manager_sock.as_ref() {
        cmd.arg("--task-manager-sock").arg(task_manager_sock);
    } else {
        cmd.arg("--no-recording");
    }
    if let Some(acp_sock) = successor.existing.acp_sock.as_ref() {
        cmd.arg("--acp-sock").arg(acp_sock);
    } else {
        cmd.arg("--no-acp");
    }
    if let Some(rest) = successor.existing.rest.as_ref() {
        cmd.arg("--rest-port").arg(rest.port.to_string());
    } else {
        cmd.arg("--no-rest");
    }

    // Establish an event-driven readiness channel so we wake the instant the
    // successor has drained the predecessor, rebound the sockets, and written its
    // PID file — rather than only discovering takeover on the next poll tick.
    // Best-effort: if the channel can't be created (or the successor is an older
    // build that predates readiness signalling), we fall back to PID-file
    // takeover polling, so a downgrade/rollback successor is never penalised.
    let readiness = match ReadinessChannel::new() {
        Ok(ch) => {
            cmd.env(ah_daemon::client::READY_TOKEN_ENV, ch.token());
            Some(ch)
        }
        Err(err) => {
            warn!(
                ?err,
                "could not create successor readiness channel; using PID-file polling"
            );
            None
        }
    };

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "spawning successor daemon from {} for old pid {}",
            successor.daemon_bin.display(),
            successor.existing.pid
        )
    })?;
    let new_pid = child.id();
    info!(
        old_pid = successor.existing.pid,
        new_pid,
        runtime_root = %successor.runtime_root.display(),
        "spawned successor daemon"
    );
    // The child inherited the (Unix) write FD at fork; drop our writer copy so the
    // read end can observe EOF if the successor dies without signalling.
    let waiter = readiness.map(|ch| ch.into_waiter());
    wait_for_activation_successor_ready(
        &mut child,
        waiter,
        successor.pid_file_path,
        successor.existing.pid,
        ACTIVATION_SUCCESSOR_READY_TIMEOUT,
    )
}

fn should_fail_activation_after_successor_before_publication() -> bool {
    matches!(
        std::env::var("AH_DAEMON_ACTIVATION_FAULT").ok().as_deref(),
        Some(ACTIVATION_FAULT_AFTER_SUCCESSOR_BEFORE_PUBLICATION)
    )
}

fn rollback_to_previous_daemon_generation(
    previous_current: Option<&ah_activation_store::CurrentRuntime>,
    activation_store: &Path,
    pid_file_path: &Path,
) -> Result<DaemonPidFile> {
    let previous_current = previous_current
        .context("cannot restore previous daemon generation because no previous current runtime was captured")?;
    let daemon_bin = previous_current.root.join("bin/ah");
    validate_daemon_binary_runs(&daemon_bin)
        .with_context(|| format!("validating previous daemon binary {}", daemon_bin.display()))?;
    let current = read_pid_file_opt(pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
        .context("cannot restore previous daemon generation because the daemon PID file is missing after successor takeover")?;
    if !is_pid_alive(current.pid) {
        bail!(
            "cannot restore previous daemon generation because current daemon pid {} from {} is not alive",
            current.pid,
            pid_file_path.display()
        );
    }

    spawn_activation_successor(ActivationSuccessor {
        runtime_root: &previous_current.root,
        daemon_bin: &daemon_bin,
        activation_store,
        runtime_channel: previous_runtime_channel(previous_current),
        runtime_gc_root: previous_runtime_gc_root(previous_current).as_deref(),
        pid_file_path,
        existing: &current,
        control_sock_override: None,
    })
    .with_context(|| {
        format!(
            "restoring previous daemon generation from {}",
            previous_current.root.display()
        )
    })
}

fn restore_previous_current_runtime(
    previous_current: Option<&ah_activation_store::CurrentRuntime>,
    store: &ah_activation_store::ActivationStore,
) -> Result<()> {
    let previous_current = previous_current.context(
        "cannot restore previous current pointer because no previous current runtime was captured",
    )?;
    match &previous_current.source {
        ah_activation_store::RuntimeRootSource::ActivationStoreVersion { version } => store
            .activate_version(version)
            .with_context(|| format!("restoring managed current version {version}"))?,
        ah_activation_store::RuntimeRootSource::ImmutablePackageRoot { channel } => {
            store
                .activate_immutable_package_root(
                    channel.clone(),
                    previous_current.root.clone(),
                    previous_current.metadata.clone(),
                )
                .with_context(|| {
                    format!(
                        "restoring immutable current root {}",
                        previous_current.root.display()
                    )
                })?;
        }
        ah_activation_store::RuntimeRootSource::NixStorePath
        | ah_activation_store::RuntimeRootSource::ExternalDependency => {
            bail!(
                "cannot restore legacy current runtime source {:?} at {}",
                previous_current.source,
                previous_current.root.display()
            );
        }
    }
    Ok(())
}

fn previous_runtime_channel(current: &ah_activation_store::CurrentRuntime) -> &str {
    if let Some(channel) = current.metadata.get("runtime_channel") {
        return channel;
    }
    match &current.source {
        ah_activation_store::RuntimeRootSource::ImmutablePackageRoot { channel } => channel,
        ah_activation_store::RuntimeRootSource::ActivationStoreVersion { .. } => "activation-store",
        ah_activation_store::RuntimeRootSource::NixStorePath => "nix",
        ah_activation_store::RuntimeRootSource::ExternalDependency => "external",
    }
}

fn previous_runtime_gc_root(current: &ah_activation_store::CurrentRuntime) -> Option<PathBuf> {
    current
        .metadata
        .get("runtime_gc_root")
        .or_else(|| current.metadata.get("runtime_pin"))
        .map(PathBuf::from)
}

fn wait_for_activation_successor_ready(
    child: &mut std::process::Child,
    mut readiness: Option<ReadinessWaiter>,
    pid_file_path: &Path,
    old_pid: u32,
    timeout: Duration,
) -> Result<DaemonPidFile> {
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    let successor_pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        // (1) Crash detection. Authoritative for every successor on every OS,
        //     including a successor too old to signal readiness and the Windows
        //     case where the Event cannot observe death. This is also why a
        //     readiness `Died` probe below is treated as advisory: the daemon
        //     closes the channel right after signalling, so post-ready EOF is
        //     normal — only `try_wait` decides that the process actually exited.
        if let Some(status) = child.try_wait().with_context(|| {
            format!("waiting for successor daemon pid {successor_pid} to take over")
        })? {
            bail!(
                "successor daemon pid {successor_pid} exited with status {status} before taking over {}",
                pid_file_path.display()
            );
        }

        // (2) Takeover detection via the PID file. Covers an older successor that
        //     predates readiness signalling (it never sends the byte, but it does
        //     write the PID file), so a downgrade/rollback hand-off still works.
        if let Some(current) = read_pid_file_opt(pid_file_path)
            .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
        {
            if current.pid == successor_pid {
                if is_pid_alive(current.pid) {
                    return Ok(current);
                }
                bail!(
                    "successor daemon pid {successor_pid} wrote {} but is no longer alive",
                    pid_file_path.display()
                );
            }
            if current.pid != old_pid && is_pid_alive(current.pid) {
                bail!(
                    "daemon PID file {} was taken over by unexpected pid {}; expected successor pid {successor_pid}",
                    pid_file_path.display(),
                    current.pid
                );
            }
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            bail!(
                "successor daemon pid {successor_pid} did not take over {} within {:?}",
                pid_file_path.display(),
                timeout
            );
        }

        // (3) Pace the loop on the readiness channel when we have one, so a new
        //     successor wakes us the instant it signals instead of sleeping the
        //     whole interval. All probe outcomes just loop back to the
        //     authoritative checks above; only a channel I/O fault disables the
        //     channel and reverts to a plain sleep.
        match readiness.as_ref() {
            Some(w) => match w.probe(POLL_INTERVAL) {
                ReadyProbe::Ready | ReadyProbe::Died | ReadyProbe::Pending => {}
                ReadyProbe::Io(err) => {
                    warn!(%err, "successor readiness probe failed; reverting to PID-file polling");
                    readiness = None;
                    std::thread::sleep(POLL_INTERVAL);
                }
            },
            None => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Signal event-driven readiness to whoever spawned us, if they asked for it by
/// setting [`ah_daemon::client::READY_TOKEN_ENV`]. This is the daemon-side half
/// of the [`ah_ipc::readiness`] handshake and is used identically by a cold-start
/// launcher and by the upgrade hand-off coordinator: the successor daemon signals
/// the moment it has drained the predecessor, rebound the sockets, and written
/// its PID file, so the coordinator can proceed to publish without polling.
///
/// Best-effort by design: any failure is logged and swallowed. A daemon that
/// cannot signal readiness must still serve, and an older launcher that never set
/// the token must still be able to discover us via the PID file.
fn signal_readiness_if_requested() {
    let Some(token) = std::env::var_os(ah_daemon::client::READY_TOKEN_ENV) else {
        return;
    };
    let token = token.to_string_lossy();
    match ah_ipc::ReadinessNotifier::from_token(&token).and_then(|n| n.notify_ready()) {
        Ok(()) => info!("signalled readiness to launcher/upgrade coordinator"),
        Err(err) => {
            warn!(%err, token = %token, "failed to signal readiness; launcher will fall back to PID-file polling")
        }
    }
}

#[cfg(not(unix))]
async fn run_serve(args: ServeArgs) -> Result<()> {
    let _ = args;
    bail!("ah daemon serve is not yet supported on this platform");
}

#[cfg(unix)]
async fn run_serve(args: ServeArgs) -> Result<()> {
    // Install signal handlers FIRST, before any other work. The B5
    // `sigterm_triggers_graceful_shutdown` integration test sends
    // SIGTERM to the test process within ~40 ms of spawning the
    // daemon — which can land before slow startup steps (e.g. the
    // `LocalTaskManager` build) finish. Without an installed handler
    // the kernel default action is process termination, killing the
    // test runner. Registering `tokio::signal::Signal` here ensures
    // the daemon catches SIGTERM/SIGINT throughout startup, not just
    // once it reaches the accept loop.
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
    let mut sigint = signal(SignalKind::interrupt()).context("install SIGINT handler")?;
    let _runtime_root_pin =
        pin_daemon_runtime_root_if_configured().context("pinning daemon runtime root")?;

    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let control_sock_path = resolve_control_socket_path(args.control_sock.as_deref());
    let upgrade_from = args.upgrade_from.clone();

    // Convert to absolute paths so the PID file always records canonical
    // locations (consumers of `control_sock` should not need to know our cwd).
    let control_sock_path = absolutize(&control_sock_path);

    let acp_sock_path = if args.no_acp {
        None
    } else {
        Some(absolutize(
            &args.acp_sock.clone().unwrap_or_else(ah_acp_bridge::default_uds_path),
        ))
    };

    let task_manager_sock_path = if args.no_recording {
        None
    } else {
        Some(absolutize(&args.task_manager_sock.clone().unwrap_or_else(
            ah_core::task_manager_wire::task_manager_socket_path,
        )))
    };

    ah_daemon::paths::ensure_parent_dir(&pid_file_path)
        .with_context(|| format!("creating parent dir for {}", pid_file_path.display()))?;
    ah_daemon::paths::ensure_parent_dir(&control_sock_path)
        .with_context(|| format!("creating parent dir for {}", control_sock_path.display()))?;
    if let Some(acp) = acp_sock_path.as_ref() {
        ah_daemon::paths::ensure_parent_dir(acp)
            .with_context(|| format!("creating parent dir for {}", acp.display()))?;
    }
    if let Some(tm) = task_manager_sock_path.as_ref() {
        ah_daemon::paths::ensure_parent_dir(tm)
            .with_context(|| format!("creating parent dir for {}", tm.display()))?;
    }

    // Reject startup if a live daemon already owns the PID file unless this
    // process is explicitly a hot-upgrade successor for that PID file.
    if let Some(existing) = read_pid_file_opt(&pid_file_path)? {
        if is_pid_alive(existing.pid) {
            if upgrade_from.as_deref() == Some(pid_file_path.as_path()) {
                validate_upgrade_before_drain()?;
                if should_fail_upgrade_before_drain() {
                    bail!("daemon hot-upgrade fault injection: failing before old daemon drain");
                }
                // Generous drain budget: the outgoing daemon must finish
                // in-flight requests + flush recordings before exiting, which
                // under heavy load takes well over 10s while still making
                // progress. A tight budget aborts a hot upgrade that would
                // otherwise succeed.
                request_upgrade_drain(
                    existing.pid,
                    &pid_file_path,
                    ah_daemon::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
                )
                .await?;
                if let Ok(raw) = std::env::var("AH_DAEMON_UPGRADE_REBIND_DELAY_MS") {
                    let delay_ms = raw
                        .parse::<u64>()
                        .with_context(|| "parsing AH_DAEMON_UPGRADE_REBIND_DELAY_MS")?;
                    if delay_ms > 0 {
                        info!(
                            delay_ms,
                            "delaying daemon rebind for deterministic hot-upgrade tests"
                        );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
            } else {
                bail!(
                    "daemon already running at {} (pid {})",
                    pid_file_path.display(),
                    existing.pid
                );
            }
        } else {
            warn!(
                pid = existing.pid,
                path = %pid_file_path.display(),
                "stale daemon PID file detected; replacing"
            );
        }
        let _ = fs::remove_file(&pid_file_path);
    }

    // Pre-clean any stale sockets so `lifecycle::bind_paths` can bind
    // without racing against itself; `bind_paths` also clears them but
    // doing it here keeps the PID file write and socket bind consistent.
    if control_sock_path.exists() {
        let _ = fs::remove_file(&control_sock_path);
    }
    if let Some(acp) = acp_sock_path.as_ref() {
        if acp.exists() {
            let _ = fs::remove_file(acp);
        }
    }
    if let Some(tm) = task_manager_sock_path.as_ref() {
        if tm.exists() {
            let _ = fs::remove_file(tm);
        }
    }

    // Resolve the REST host/port (env vars override the clap defaults so
    // `ah webui` can pass overrides via env without needing custom argv).
    let rest_host = resolve_rest_host(args.rest_host)?;
    let rest_port_pref = resolve_rest_port_pref(args.rest_port);

    // M8: shared tray-metrics aggregator. Constructed once and shared
    // between the recording aggregator (producer) and the REST server's
    // AppState (consumer). When the daemon runs without recording, we
    // still construct the aggregator so the SSE endpoint serves an
    // empty snapshot rather than a 503.
    let target_tokens_per_sec = resolve_target_tokens_per_sec(args.target_tokens_per_sec);
    let tray_metrics = Arc::new(
        ah_rest_server::tray_metrics::TokenRateAggregator::with_threshold(
            target_tokens_per_sec,
            resolve_active_threshold(),
        ),
    );

    // Probe a free REST port (drop the probe listener, then let the REST
    // server re-bind it). The brief window between probe-drop and rebind
    // is the same race the legacy `ah webui` had; not worse.
    let (rest_endpoint, rest_join, rest_started_at) = if args.no_rest {
        (None, None, None)
    } else {
        let probe = bind_rest_listener(rest_host, rest_port_pref)
            .context("binding REST listener for daemon-hosted server")?;
        let bound: SocketAddr = probe.local_addr().context("reading REST local_addr")?;
        drop(probe);
        let started_at = Utc::now().to_rfc3339();

        // Persist the channels DB across daemon restarts.  ServerConfig's
        // default is `:memory:`, which is fine for tests but wrong for a
        // long-running daemon — channel registrations and chat history
        // would vanish on every restart.
        let daemon_db_path = ah_daemon::recorder::default_daemon_db_path();
        if let Some(parent) = daemon_db_path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                warn!(?parent, ?err, "failed to ensure daemon DB parent directory");
            }
        }
        let database_path = daemon_db_path.to_string_lossy().into_owned();

        // Master key for the M1 TokenCipher (encrypts bot tokens at rest).
        // Honors AH_TOKEN_ENCRYPTION_KEY_PATH; without it the Telegram
        // channel-store CRUD path can't encrypt new tokens, so the daemon
        // can still serve non-Telegram traffic but `ah manager join
        // telegram` will fail.
        let token_encryption_key_path =
            std::env::var("AH_TOKEN_ENCRYPTION_KEY_PATH").ok().map(std::path::PathBuf::from);
        if token_encryption_key_path.is_none() {
            warn!(
                "AH_TOKEN_ENCRYPTION_KEY_PATH is not set; Telegram bot registration will fail. \
                 Generate one with `just telegram-bot-key-init` and add it to ~/.config/agent-harbor-dev/env."
            );
        }

        // M4 webhook URL construction needs a public base URL.  Optional —
        // the long-poll transport works without it; only `transport=webhook`
        // PATCH calls need it.
        let public_base_url = std::env::var("AH_PUBLIC_BASE_URL").ok().and_then(|v| {
            let trimmed = v.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });

        // M2 shared platform-bot token source.  Either a literal env var
        // (AH_PLATFORM_BOT_TOKEN) or a file path (AH_PLATFORM_BOT_TOKEN_FILE,
        // typically populated by the infra repo's deployment script that
        // ran `age -d` on the encrypted token).  Branded per-team bots
        // (M5) don't use this path; they live in the channels DB.
        let platform_bot_token_source =
            if let Ok(path) = std::env::var("AH_PLATFORM_BOT_TOKEN_FILE") {
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(ah_bot_manager::PlatformTokenSource::File(
                        std::path::PathBuf::from(trimmed),
                    ))
                }
            } else if std::env::var_os("AH_PLATFORM_BOT_TOKEN").is_some() {
                Some(ah_bot_manager::PlatformTokenSource::EnvVar(
                    "AH_PLATFORM_BOT_TOKEN".to_string(),
                ))
            } else {
                None
            };

        let server_config = ah_rest_server::ServerConfig {
            bind_addr: bound,
            enable_cors: true,
            enable_webui: true,
            rendezvous_url: load_daemon_rendezvous_url(),
            recordings_dir: args
                .recordings_dir
                .clone()
                .or_else(|| Some(ah_daemon::recorder::default_recordings_dir())),
            database_path,
            token_encryption_key_path,
            public_base_url,
            platform_bot_token_source,
            ..ah_rest_server::ServerConfig::default()
        };

        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new(server_config.clone())
                .await
                .context("constructing REST server dependencies")?;
        let mut state = deps.into_state();
        state.tray_metrics = Some(tray_metrics.clone());
        // LR1: install the platform-default service activator so the
        // REST dispatch path can materialize a currently-offline
        // enrolled executor before forwarding the request. Also share
        // the activator with the presence registry so its
        // `Lost → Reaped` transition tries to revive the executor
        // before applying RestartPolicy.
        let activator = crate::server::service_activator::platform_default();
        state.executor_activator = activator.clone();
        state.executor_presence.set_activator(activator).await;

        // LR3: install the production Tart-backed VM session launcher
        // so the new `POST /api/v1/vm-sessions/launch` endpoint can
        // stage the BI1 share + boot a Tart VM in-process. The
        // launcher is wired only when Tart is available on the host
        // (it builds the orchestrator lazily); other platforms keep
        // the default unconfigured launcher and surface a clear
        // 200+status="error" REST response.
        #[cfg(target_os = "macos")]
        {
            match ah_vm::backends::tart::TartOrchestrator::new_macos() {
                Ok(orch) => {
                    let launcher = crate::agent::vm_session_launcher::TartVmSessionLauncher::new(
                        std::sync::Arc::new(orch),
                    );
                    state.vm_session_launcher = launcher;
                }
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "LR3: TartOrchestrator unavailable; vm-sessions/launch will surface a configuration error"
                    );
                }
            }
        }

        let server = ah_rest_server::Server::with_state(server_config, state)
            .await
            .context("constructing ah_rest_server::Server")?;

        let join = tokio::spawn(async move {
            if let Err(err) = server.run().await {
                warn!(?err, "REST server exited with error");
            }
        });

        info!(
            host = %rest_host,
            port = bound.port(),
            "daemon REST server listening"
        );
        (
            Some(RestEndpoint {
                host: rest_host.to_string(),
                port: bound.port(),
            }),
            Some(join),
            Some(started_at),
        )
    };

    let pid_started_at = rest_started_at.clone().unwrap_or_else(|| Utc::now().to_rfc3339());

    let idle_timeout = Duration::from_secs(args.idle_timeout);

    // Phase 1: construct the LocalTaskManager BEFORE binding sockets
    // and BEFORE writing the PID file. Construction can take several
    // hundred milliseconds (tmux mux setup, recorder wiring, etc.) and
    // we must not let that latency leak into the "PID file is published"
    // moment — the daemon_metrics tests assert the daemon is fully
    // serving (accept loop pumping, REST aggregator updating from
    // events on `task_manager_sock`) within 3 s of the PID file
    // appearing.
    //
    // If construction fails we have NOT bound any sockets and have NOT
    // written the PID file, so the unhappy path leaves no on-disk
    // residue. (M4 daemon-default config: recording enabled, no MCP,
    // tmux multiplexer.)
    let task_manager = ah_tui_multiplexer::create_local_task_manager_with_multiplexer(
        ah_tui_multiplexer::TaskManagerConfig {
            recording_disabled: false,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        },
        ah_domain_types::MultiplexerType::Tmux,
    )
    .await
    .map_err(|e| anyhow::anyhow!("daemon failed to construct LocalTaskManager: {e}"))?;

    // Phase 2a: pre-bind every UDS listener. The bind step is
    // synchronous and fast; once past it, every advertised socket path
    // is guaranteed to exist on disk and the kernel will queue
    // connections until accept() is invoked.
    //
    // Binds happen BEFORE the PID file write so a fast observer (e.g.
    // an integration test polling for the PID file) cannot read
    // `acp_sock`/`task_manager_sock` from the PID file before
    // `UnixListener::bind` has taken hold. (M8 invariant —
    // `pid_file_carries_acp_sock`.)
    //
    // If bind fails we have NOT written the PID file yet, so the
    // unhappy path also cannot leak a stale PID file.
    let mut bind_paths: Vec<PathBuf> = Vec::with_capacity(3);
    bind_paths.push(control_sock_path.clone());
    if let Some(p) = acp_sock_path.as_ref() {
        bind_paths.push(p.clone());
    }
    if let Some(p) = task_manager_sock_path.as_ref() {
        bind_paths.push(p.clone());
    }
    let mut pre_bound =
        ah_daemon::lifecycle::bind_paths(bind_paths).context("binding daemon UDS listeners")?;

    // Phase 2b: pair each pre-bound listener with its accept handler in
    // the same input order used for `bind_paths` above. The
    // LocalTaskManager constructed in Phase 1 is captured by the
    // control-socket handler closure here.
    let pre_listeners = pre_bound.take_listeners();
    let mut pre_iter = pre_listeners.into_iter();
    let mut handlers: Vec<ah_daemon::lifecycle::BoundListenerWithHandler> = Vec::with_capacity(3);
    let remote_workspace_proxy = match args.remote_server.as_deref() {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => Some(
            ah_daemon::rpc::server::RemoteWorkspaceProxy::from_url(url).map_err(|err| {
                anyhow::anyhow!("daemon failed to construct remote workspace proxy: {err}")
            })?,
        ),
        _ => None,
    };

    let control_pre = pre_iter.next().expect("control_sock pre-bound listener must be present");
    let task_manager_for_loop = task_manager.clone();
    let remote_workspace_for_loop = remote_workspace_proxy.clone();
    handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
        control_pre,
        move |stream| {
            let tm = task_manager_for_loop.clone();
            let remote_workspace = remote_workspace_for_loop.clone();
            async move {
                if let Err(err) = ah_daemon::rpc::server::serve_control_socket_with_remote(
                    tm,
                    stream,
                    remote_workspace,
                )
                .await
                {
                    warn!(?err, "control-socket session ended with error");
                }
            }
        },
    ));

    if acp_sock_path.is_some() {
        let acp_pre = pre_iter.next().expect("acp pre-bound listener must be present");
        let upstream = args.remote_server.as_deref().map(crate::acp::parse_upstream);
        let idle_secs = args.idle_timeout;
        handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
            acp_pre,
            move |stream| {
                let upstream = upstream.clone();
                async move {
                    let auth = crate::acp::rest_auth_from_env();
                    if let Err(err) = handle_acp_connection(stream, upstream, auth, idle_secs).await
                    {
                        warn!(?err, "acp-socket session ended with error");
                    }
                }
            },
        ));
    }

    let mut shutdown_uploader: Option<ah_daemon::uploader::AhrUploader> = None;
    if task_manager_sock_path.is_some() {
        let tm_pre = pre_iter.next().expect("task-manager pre-bound listener must be present");
        let recordings_dir = args
            .recordings_dir
            .clone()
            .unwrap_or_else(ah_daemon::recorder::default_recordings_dir);
        if let Err(err) = std::fs::create_dir_all(&recordings_dir) {
            warn!(
                path = %recordings_dir.display(),
                error = %err,
                "failed to create recordings directory; aggregator may fail to write"
            );
        }
        // M10: construct the upstream uploader iff `--remote-server` was
        // given AND it points at an HTTP(S) endpoint. WebSocket upstreams
        // are still consumed by the ACP gateway path; the M10 uploader is
        // strictly REST-based.
        let self_rest_url =
            rest_endpoint.as_ref().map(|rest| format!("http://{}:{}", rest.host, rest.port));
        let uploader = match args.remote_server.as_deref() {
            Some(url) if Some(url) == self_rest_url.as_deref() => {
                info!(
                    remote = %url,
                    "daemon ACP REST bridge points at this daemon; disabling upstream AHR uploader"
                );
                None
            }
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                match ah_daemon::uploader::AhrUploader::new(url, recordings_dir.clone()) {
                    Ok(u) => {
                        info!(remote = %url, "daemon AHR upstream uploader configured");
                        Some(u)
                    }
                    Err(err) => {
                        warn!(remote = %url, error = %err, "failed to construct AHR uploader; running without upstream");
                        None
                    }
                }
            }
            _ => None,
        };
        shutdown_uploader = uploader.clone();
        let aggregator = ah_daemon::recorder::RecordingAggregator::with_uploader(
            recordings_dir,
            Some(tray_metrics.clone()),
            uploader,
        );
        if should_reconcile_stale_recordings_on_startup(upgrade_from.as_deref()) {
            aggregator.spawn_startup_stale_recording_reconciliation();
        }
        info!(
            path = %tm_pre.socket_path.display(),
            "daemon recording aggregator listening"
        );
        handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
            tm_pre,
            move |stream| {
                let agg = aggregator.clone();
                async move {
                    if let Err(err) = agg.handle_connection(Box::new(stream)).await {
                        warn!(?err, "task_manager_sock session ended with error");
                    }
                }
            },
        ));
    }

    // Phase 3: spawn the accept loop as a background tokio task BEFORE
    // writing the PID file. Once `tokio::spawn` returns, the spawned
    // task is scheduled and the accept loop will start consuming queued
    // connections at the next runtime tick. Because every advertised
    // UDS was already bound in Phase 2a, the kernel buffers any
    // connections that arrive between `spawn` and the first poll of the
    // task — those connections are then drained by the accept loop, so
    // observers do not stall.
    //
    // This ordering closes the metrics-test race: a client that reads
    // the PID file, connects to `task_manager_sock`, and writes a
    // `SessionEvent` is GUARANTEED that some thread is running
    // `accept()` and that the recording aggregator handler is wired up
    // — which means `tray_metrics` will be updated and the SSE feed
    // will reflect the event within the test's poll budget.
    //
    // `run_bound_with_handlers` consumes both the handler vec and the
    // `PreBoundListeners` (so its `SocketCleanup` guards unlink the
    // socket files when the accept loop ends, regardless of how it
    // ended).
    let daemon_handle = tokio::spawn(ah_daemon::lifecycle::run_bound_with_handlers(
        handlers,
        pre_bound,
        idle_timeout,
    ));

    // Phase 4: write the PID file. At this point all three invariants
    // hold simultaneously:
    //   - Every advertised UDS path is bound (M8 invariant —
    //     `pid_file_carries_acp_sock`).
    //   - The accept loop is spawned and will pump connections on every
    //     advertised UDS (metrics-test invariant —
    //     `idle_since_ms_set_when_no_active_sessions`).
    //   - REST is serving (existing invariant —
    //     `wait_for_pid_file_with_rest`).
    let contents = DaemonPidFile {
        pid: std::process::id(),
        version: std::env::var("AH_DAEMON_PAYLOAD_VERSION")
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
        started_at: pid_started_at.clone(),
        control_sock: control_sock_path.clone(),
        rest: rest_endpoint.clone(),
        acp_sock: acp_sock_path.clone(),
        task_manager_sock: task_manager_sock_path.clone(),
    };
    write_pid_file_atomic(&pid_file_path, &contents)
        .with_context(|| format!("writing PID file {}", pid_file_path.display()))?;
    info!(path = %pid_file_path.display(), pid = contents.pid, "daemon PID file written");

    // Install the PID-file cleanup guard only AFTER the PID file was
    // successfully written; otherwise a write failure would still leave
    // the guard trying to unlink a non-existent file (harmless, just
    // noisy in logs).
    let pid_for_cleanup = pid_file_path.clone();
    let cleanup = scopeguard::guard(pid_for_cleanup, |p| {
        if let Err(err) = fs::remove_file(&p) {
            if err.kind() != ErrorKind::NotFound {
                warn!(path = %p.display(), error = %err, "failed to remove PID file");
            }
        }
    });

    // Legacy `webui.pid` shim — only when REST is enabled, per the spec
    // (no shim should exist if no REST endpoint is being advertised).
    let webui_shim_path = if let Some(rest) = rest_endpoint.as_ref() {
        let path = resolve_webui_shim_path(args.webui_pid_file.as_deref());
        ah_daemon::paths::ensure_parent_dir(&path)
            .with_context(|| format!("creating parent dir for webui shim {}", path.display()))?;
        write_webui_pid_shim(
            &path,
            std::process::id(),
            &rest.host,
            rest.port,
            &pid_started_at,
        )
        .with_context(|| format!("writing legacy webui.pid shim at {}", path.display()))?;
        info!(path = %path.display(), "daemon legacy webui.pid shim written");
        Some(path)
    } else {
        None
    };
    let webui_cleanup = webui_shim_path.clone().map(|p| {
        scopeguard::guard(p, |p| {
            if let Err(err) = fs::remove_file(&p) {
                if err.kind() != ErrorKind::NotFound {
                    warn!(path = %p.display(), error = %err, "failed to remove webui.pid shim");
                }
            }
        })
    });

    // Phase 4b: signal the launcher / upgrade coordinator that we are ready.
    // Every readiness invariant now holds (PID file written, all UDS bound, the
    // accept loop pumping, REST serving), so this is the precise "serving" point.
    // Best-effort and never fatal: a daemon that cannot signal must still serve,
    // and a launcher that predates this protocol simply never set the token.
    signal_readiness_if_requested();

    // Phase 5: race the daemon's accept-loop join handle against the OS
    // shutdown signals so SIGTERM/SIGINT trigger a graceful exit. If
    // signals fire first we abort the accept-loop task; in both cases
    // dropping the join handle / PreBoundListeners cascades into the
    // socket-file cleanup.
    let mut daemon_handle = daemon_handle;
    let result = tokio::select! {
        join_res = &mut daemon_handle => {
            match join_res {
                Ok(inner) => inner,
                Err(join_err) if join_err.is_cancelled() => Ok(()),
                Err(join_err) => Err(anyhow::anyhow!(
                    "daemon accept-loop task panicked: {join_err}"
                )),
            }
        }
        _ = sigterm.recv() => {
            info!(signal = "SIGTERM", "received shutdown signal; exiting daemon");
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
        _ = sigint.recv() => {
            info!(signal = "SIGINT", "received shutdown signal; exiting daemon");
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
    };

    if let Some(uploader) = shutdown_uploader.take() {
        uploader.flush_all_for_shutdown(Duration::from_secs(5)).await;
    }

    if let Some(handle) = rest_join {
        handle.abort();
        let _ = handle.await;
    }

    drop(webui_cleanup);
    drop(cleanup);
    result
}

fn should_reconcile_stale_recordings_on_startup(upgrade_from: Option<&Path>) -> bool {
    if upgrade_from.is_some() {
        return false;
    }

    let Some(store_path) = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return true;
    };

    let store = match ah_activation_store::ActivationStore::open(&store_path) {
        Ok(store) => store,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to open activation store while checking live runners; keeping startup stale-session reconciliation enabled"
            );
            return true;
        }
    };
    let references = match store.live_references() {
        Ok(references) => references,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to read activation live references; keeping startup stale-session reconciliation enabled"
            );
            return true;
        }
    };

    !references.iter().any(|reference| {
        matches!(
            &reference.kind,
            ah_activation_store::LiveReferenceKind::Runner
        ) && reference.pid.is_none_or(is_pid_alive)
    })
}

#[cfg(unix)]
struct RuntimeRootLiveReferenceGuard {
    store: ah_activation_store::ActivationStore,
    reference_id: String,
}

#[cfg(unix)]
impl Drop for RuntimeRootLiveReferenceGuard {
    fn drop(&mut self) {
        if let Err(err) = self.store.remove_live_reference(&self.reference_id) {
            warn!(
                reference_id = %self.reference_id,
                error = %err,
                "failed to remove daemon runtime-root live reference"
            );
        }
    }
}

#[cfg(unix)]
fn pin_daemon_runtime_root_if_configured() -> Result<Option<RuntimeRootLiveReferenceGuard>> {
    let Some(store_path) = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return Ok(None);
    };
    let Some(runtime_root) = runtime_root_from_env("AH_DAEMON_PAYLOAD_ROOT") else {
        return Ok(None);
    };
    let runtime_gc_root = std::env::var_os("AH_RUNTIME_GC_ROOT").map(PathBuf::from);
    let runtime_channel =
        std::env::var("AH_RUNTIME_ROOT_CHANNEL").unwrap_or_else(|_| "package".to_string());

    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let reference_id = format!("daemon-{}", std::process::id());
    let mut metadata = BTreeMap::new();
    metadata.insert(
        "runtime_root".to_string(),
        runtime_root.to_string_lossy().into_owned(),
    );
    metadata.insert(
        "runtime_version".to_string(),
        std::env::var("AH_RUNTIME_VERSION")
            .or_else(|_| std::env::var("AH_DAEMON_PAYLOAD_VERSION"))
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
    );
    store
        .record_immutable_live_reference(ah_activation_store::ImmutableLiveReferenceRecord {
            reference_id: reference_id.clone(),
            kind: ah_activation_store::LiveReferenceKind::Daemon,
            pid: std::process::id(),
            channel: runtime_channel,
            root: runtime_root,
            gc_root: runtime_gc_root,
            metadata,
        })
        .context("recording daemon runtime-root live reference")?;
    Ok(Some(RuntimeRootLiveReferenceGuard {
        store,
        reference_id,
    }))
}

fn runtime_root_from_env(legacy_fallback: &str) -> Option<PathBuf> {
    std::env::var_os("AH_RUNTIME_ROOT")
        .or_else(|| std::env::var_os(legacy_fallback))
        .map(PathBuf::from)
}

#[cfg(unix)]
fn should_fail_upgrade_before_drain() -> bool {
    matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-drain")
    )
}

#[cfg(unix)]
fn validate_upgrade_before_drain() -> Result<()> {
    let store_path = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from);
    let Some(store_path) = store_path else {
        if matches!(
            std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
            Some("before-adoption") | Some("before-commit")
        ) {
            bail!(
                "daemon hot-upgrade adoption validation fault requested without AH_ACTIVATION_STORE"
            );
        }
        return Ok(());
    };

    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let mut live_runner_count = 0usize;

    for reference in store
        .live_references()
        .with_context(|| format!("reading live references from {}", store_path.display()))?
    {
        if !matches!(
            &reference.kind,
            ah_activation_store::LiveReferenceKind::Runner
        ) {
            continue;
        }
        live_runner_count += 1;

        if let Some(pid) = reference.pid {
            if !is_pid_alive(pid) {
                bail!(
                    "live runner reference {} points at dead pid {}",
                    reference.reference_id,
                    pid
                );
            }
        }

        let runner_protocol_version = reference
            .metadata
            .get("runner_protocol_version")
            .map(|raw| {
                raw.parse::<u16>().with_context(|| {
                    format!(
                        "parsing runner_protocol_version for live reference {}",
                        reference.reference_id
                    )
                })
            })
            .transpose()?
            .unwrap_or(ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED);
        if !ah_core::task_manager_wire::runner_protocol_version_supported(runner_protocol_version) {
            bail!(
                "live runner reference {} declares unsupported protocol version {}; supported range is {}..={}",
                reference.reference_id,
                runner_protocol_version,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
            );
        }
    }

    if matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-adoption") | Some("before-commit")
    ) {
        if live_runner_count == 0 {
            bail!(
                "daemon hot-upgrade adoption validation fault requested but no live runner references were present in {}",
                store_path.display()
            );
        }
        bail!(
            "daemon hot-upgrade fault injection: failing during pre-drain runner adoption validation after validating {live_runner_count} live runner(s)"
        );
    }

    Ok(())
}

#[cfg(unix)]
async fn request_upgrade_drain(pid: u32, pid_file: &Path, timeout: Duration) -> Result<()> {
    info!(
        old_pid = pid,
        pid_file = %pid_file.display(),
        "requesting daemon hot-upgrade drain"
    );

    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if is_pid_alive(pid) {
            return Err(err).with_context(|| format!("signalling old daemon pid {pid}"));
        }
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let live = is_pid_alive(pid);
        let pid_file_still_refs_old = read_pid_file_opt(pid_file)
            .ok()
            .flatten()
            .is_some_and(|current| current.pid == pid);
        if !live || !pid_file_still_refs_old {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "old daemon pid {} did not drain within {:?} for hot upgrade",
                pid,
                timeout
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn load_daemon_rendezvous_url() -> Option<String> {
    let paths = config_core::paths::discover_paths(None);
    match config_core::load_all(&paths, None) {
        Ok(resolved) => resolved
            .json
            .pointer("/rendezvous/url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        Err(err) => {
            warn!(error = %err, "failed to load daemon rendezvous configuration");
            None
        }
    }
}

#[cfg(unix)]
async fn handle_acp_connection(
    stream: tokio::net::UnixStream,
    upstream: Option<crate::acp::DaemonUpstream>,
    auth: ah_rest_client::auth::AuthConfig,
    idle_timeout: u64,
) -> Result<()> {
    if let Some(up) = upstream {
        crate::acp::handle_daemon_connection(stream, up, auth, idle_timeout).await
    } else {
        // No upstream configured: bridge the accepted ACP connection through
        // the inline gateway's stdio interface.
        crate::acp::run_inline_acp_for_stream(stream, idle_timeout).await
    }
}

#[cfg(unix)]
fn resolve_rest_host(default_from_clap: IpAddr) -> Result<IpAddr> {
    if let Ok(s) = std::env::var("AH_REST_HOST") {
        let parsed: IpAddr =
            s.parse().with_context(|| format!("invalid AH_REST_HOST value: {s}"))?;
        return Ok(parsed);
    }
    Ok(default_from_clap)
}

#[cfg(unix)]
fn resolve_active_threshold() -> Duration {
    if let Ok(s) = std::env::var("AH_TRAY_ACTIVE_THRESHOLD_MS") {
        if let Ok(ms) = s.parse::<u64>() {
            return Duration::from_millis(ms);
        }
    }
    ah_rest_server::tray_metrics::DEFAULT_ACTIVE_THRESHOLD
}

#[cfg(unix)]
fn resolve_target_tokens_per_sec(cli: Option<f64>) -> f64 {
    if let Some(v) = cli {
        return v;
    }
    if let Ok(s) = std::env::var("AH_TARGET_TOKENS_PER_SEC") {
        if let Ok(v) = s.parse::<f64>() {
            return v;
        }
    }
    0.0
}

#[cfg(unix)]
fn resolve_rest_port_pref(default_from_clap: Option<u16>) -> Option<u16> {
    if let Ok(s) = std::env::var("AH_REST_PORT") {
        if let Ok(p) = s.parse::<u16>() {
            return Some(p);
        }
    }
    default_from_clap
}

#[cfg(unix)]
fn bind_rest_listener(host: IpAddr, port_pref: Option<u16>) -> std::io::Result<TcpListener> {
    if let Some(port) = port_pref {
        return TcpListener::bind((host, port));
    }
    let mut last_err: Option<std::io::Error> = None;
    for offset in 0..MAX_REST_PORT_ATTEMPTS {
        let port = DEFAULT_REST_PORT.saturating_add(offset);
        match TcpListener::bind((host, port)) {
            Ok(l) => return Ok(l),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, "no REST port available")
    }))
}

#[cfg(unix)]
fn resolve_webui_shim_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    default_webui_pid_shim_path()
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

impl StatusArgs {
    pub async fn run(self) -> Result<()> {
        let path = resolve_pid_file_path(self.pid_file.as_deref());
        let outcome = compute_status(&path);
        let (stdout_text, exit_code) = render_status(&outcome);
        // Direct stdout write; this is a user-facing CLI command.
        #[allow(clippy::disallowed_methods)]
        {
            print!("{stdout_text}");
        }
        if exit_code == 0 {
            Ok(())
        } else {
            std::process::exit(exit_code)
        }
    }
}

/// Result of inspecting the PID file for `ah daemon status`.
#[derive(Debug)]
pub enum StatusOutcome {
    Running {
        pid: u32,
        control_sock: PathBuf,
        uptime_ms: u128,
    },
    NotRunning(String),
}

/// Inspect the PID file and decide whether the daemon is alive.
pub fn compute_status(path: &Path) -> StatusOutcome {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return StatusOutcome::NotRunning(format!("no PID file at {}", path.display()));
        }
        Err(e) => {
            return StatusOutcome::NotRunning(format!(
                "failed to read PID file {}: {}",
                path.display(),
                e
            ));
        }
    };
    let parsed: DaemonPidFile = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return StatusOutcome::NotRunning(format!("unparseable PID file: {}", e));
        }
    };
    if !is_pid_alive(parsed.pid) {
        return StatusOutcome::NotRunning(format!("pid {} not alive", parsed.pid));
    }
    let uptime_ms = chrono::DateTime::parse_from_rfc3339(&parsed.started_at)
        .ok()
        .map(|started| {
            let now = Utc::now();
            now.signed_duration_since(started.with_timezone(&Utc)).num_milliseconds().max(0) as u128
        })
        .unwrap_or(0);
    StatusOutcome::Running {
        pid: parsed.pid,
        control_sock: parsed.control_sock,
        uptime_ms,
    }
}

/// Convert a `StatusOutcome` into the human-readable lines documented in
/// acceptance criterion B7 plus an exit code (0 = running, 1 otherwise).
pub fn render_status(outcome: &StatusOutcome) -> (String, i32) {
    match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            uptime_ms,
        } => {
            let s = format!(
                "running\npid={pid}\ncontrol_sock={}\nrest=\nuptime={uptime_ms}\n",
                control_sock.display()
            );
            (s, 0)
        }
        StatusOutcome::NotRunning(reason) => (format!("not running\n({reason})\n"), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Missing PID file is reported as not-running.
    #[test]
    fn status_handles_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.pid");
        let outcome = compute_status(&path);
        assert!(matches!(outcome, StatusOutcome::NotRunning(_)));
        let (text, exit) = render_status(&outcome);
        assert!(text.starts_with("not running\n"));
        assert_eq!(exit, 1);
    }

    /// Unparseable PID file is reported as not-running.
    #[test]
    fn status_handles_garbage_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garbage.pid");
        std::fs::write(&path, b"not json").unwrap();
        let outcome = compute_status(&path);
        match outcome {
            StatusOutcome::NotRunning(reason) => {
                assert!(reason.contains("unparseable"), "got: {reason}");
            }
            other => panic!("expected NotRunning, got {other:?}"),
        }
    }

    /// Live PID file produces a `running` payload.
    #[cfg(unix)]
    #[test]
    fn status_running_payload_for_self_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
            rest: None,
            acp_sock: None,
            task_manager_sock: None,
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        match &outcome {
            StatusOutcome::Running {
                pid, control_sock, ..
            } => {
                assert_eq!(*pid, std::process::id());
                assert_eq!(control_sock, &PathBuf::from("/tmp/sock"));
            }
            other => panic!("expected Running, got {other:?}"),
        }
        let (text, exit) = render_status(&outcome);
        assert!(text.contains("running\n"));
        assert!(text.contains(&format!("pid={}", std::process::id())));
        assert!(text.contains("control_sock=/tmp/sock"));
        assert!(text.contains("uptime="));
        assert_eq!(exit, 0);
    }
}
