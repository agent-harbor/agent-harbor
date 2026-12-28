// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon activate-installed-version`, `cleanup-installed-version`,
//! and the hidden `activate-root` compatibility alias. These commands
//! drive the activation-store hand-off: publishing the current pointer,
//! spawning a successor daemon when one is already running, and
//! rolling back on failure.

use std::collections::BTreeMap;
// The `fs` callers in this file are inside `#[cfg(unix)]` code (the
// executable-bit preflight, the Linux process-environment read); gate the
// import to match so Windows clippy doesn't flag it.
#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use anyhow::{Context, Result, bail};
use clap::Args;
use tracing::info;

#[cfg(not(target_os = "macos"))]
use super::upgrade_overlap::{ActivationSuccessor, spawn_activation_successor};
use super::{
    DaemonPidFile, InstalledVersionStorageMode, absolutize, is_pid_alive, read_pid_file_opt,
    resolve_pid_file_path,
};

const ACTIVATION_FAULT_AFTER_SUCCESSOR_BEFORE_PUBLICATION: &str =
    "after-successor-before-publication";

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
pub struct ActivationRequest {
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
        metadata: BTreeMap<String, String>,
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
            Self::Managed { version, metadata } => {
                store
                    .activate_version_with_metadata(version, metadata.clone())
                    .with_context(|| format!("activating managed installed version {version}"))?;
            }
        }
        Ok(())
    }
}

/// The current pointer's metadata key for the activation's `--runtime-pin`.
pub const RUNTIME_PIN_METADATA_KEY: &str = "runtime_pin";

impl ActivationRequest {
    /// The activation that published `current`, repeated for the daemon whose
    /// PID file is `pid_file` (`ah upgrade apply`, `specs/Live-Upgrades.md`
    /// § CLI): the installed-version directory, storage mode, version id,
    /// channel, daemon executable and runtime pin it recorded in the
    /// pointer's metadata, each falling back to what the pointer itself says
    /// (its root and source) when an older activation did not record it.
    ///
    /// The second value says whether the pointer recorded a runtime pin; one
    /// that predates the record is repeated without a pin.
    pub fn repeating(
        current: &ah_activation_store::CurrentRuntime,
        activation_store: &Path,
        pid_file: &Path,
    ) -> Result<(Self, bool)> {
        use ah_activation_store::RuntimeRootSource;

        let recorded = |key: &str| current.metadata.get(key).filter(|value| !value.is_empty());
        let storage_mode = match recorded("storage_mode").map(String::as_str) {
            Some("managed") => InstalledVersionStorageMode::Managed,
            Some("external-immutable") => InstalledVersionStorageMode::ExternalImmutable,
            Some(other) => bail!("the current pointer records an unknown storage mode `{other}`"),
            None => match current.source {
                RuntimeRootSource::ActivationStoreVersion { .. } => {
                    InstalledVersionStorageMode::Managed
                }
                RuntimeRootSource::ImmutablePackageRoot { .. }
                | RuntimeRootSource::NixStorePath
                | RuntimeRootSource::ExternalDependency => {
                    InstalledVersionStorageMode::ExternalImmutable
                }
            },
        };
        let version_id = recorded("version_id").cloned().or_else(|| match &current.source {
            RuntimeRootSource::ActivationStoreVersion { version } => {
                Some(version.as_str().to_string())
            }
            _ => None,
        });
        let runtime_channel = recorded("runtime_channel")
            .cloned()
            .or_else(|| match &current.source {
                RuntimeRootSource::ImmutablePackageRoot { channel } => Some(channel.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "package".to_string());
        let runtime_pin = recorded(RUNTIME_PIN_METADATA_KEY).map(PathBuf::from);
        let pin_recorded = runtime_pin.is_some();
        // A Nix-managed daemon cannot launch sessions without its GC root
        // (`ah_session_supervision`'s runtime), so an unpinned repeat would
        // hand over to a daemon that fails every launch.
        if !pin_recorded && runtime_channel == "nix" {
            bail!(
                "the current pointer records no runtime pin for its nix installation; \
                 run its activation again (home-switch) instead"
            );
        }
        // What runs is the installed version's: the pointer's metadata may name
        // only its own root and an executable under it.
        let installed_version_dir = recorded("installed_version_dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| current.root.clone());
        // The root of an installed version that links its launcher from another
        // package is that package's (`activate_primary`).
        let same_root = |path: &Path| match (path.canonicalize(), current.root.canonicalize()) {
            (Ok(path), Ok(root)) => path == root,
            _ => path == current.root,
        } || ah_server::current_build::same_launcher(path, &current.root);
        if !same_root(&installed_version_dir) {
            bail!(
                "the current pointer's installed_version_dir {} is not its root {}",
                installed_version_dir.display(),
                current.root.display()
            );
        }
        let daemon_bin = recorded("daemon_bin").map(PathBuf::from);
        if let Some(daemon_bin) = daemon_bin.as_ref() {
            let under_root = daemon_bin.is_absolute()
                && (daemon_bin.starts_with(&current.root)
                    || daemon_bin.starts_with(&installed_version_dir)
                    || current.root.canonicalize().is_ok_and(|root| daemon_bin.starts_with(root)));
            if !under_root {
                bail!(
                    "the current pointer's daemon_bin {} is not under its root {}",
                    daemon_bin.display(),
                    current.root.display()
                );
            }
        }
        Ok((
            Self {
                installed_version_dir,
                storage_mode,
                version_id,
                daemon_bin,
                activation_store: activation_store.to_path_buf(),
                runtime_channel,
                runtime_pin,
                pid_file: Some(pid_file.to_path_buf()),
                control_sock: None,
            },
            pin_recorded,
        ))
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

pub fn run_activate_installed_version(args: ActivationRequest) -> Result<()> {
    let primary_pid_file = resolve_pid_file_path(args.pid_file.as_deref());
    let installed_version_dir = absolutize(&args.installed_version_dir);
    activate_primary(args)?;
    // The primary is on the installed version: stop the user's idle isolated
    // daemons of older release builds and report the busy ones
    // (specs/Live-Upgrades.md § Daemon replacement, "A rollout's activation
    // and isolated daemons"). This step only reports; it never fails the
    // activation.
    let roots = super::isolated::IsolatedRoots::for_primary(&primary_pid_file);
    let current = ah_server::current_build::CurrentBuild::from_root(&installed_version_dir);
    super::isolated::retire_idle_isolated_daemons(&roots, &primary_pid_file, current.as_ref());
    Ok(())
}

/// Hand the primary daemon over to the installed version (or keep it, when it
/// already runs that version) and publish the activation pointer.
fn activate_primary(args: ActivationRequest) -> Result<()> {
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
    // With the keys above, what `ah upgrade apply` needs to repeat this
    // activation ([`ActivationRequest::repeating`]).
    if let Some(runtime_pin) = runtime_pin.as_ref() {
        metadata.insert(
            RUNTIME_PIN_METADATA_KEY.to_string(),
            runtime_pin.to_string_lossy().into_owned(),
        );
    }
    // The daemon this activation hands over: clients apply the current build
    // only to it (`ah_server::current_build::CurrentBuild::governs`).
    metadata.insert(
        ah_server::current_build::PID_FILE_METADATA_KEY.to_string(),
        resolve_pid_file_path(args.pid_file.as_deref()).to_string_lossy().into_owned(),
    );

    let publication = match args.storage_mode {
        InstalledVersionStorageMode::ExternalImmutable => {
            ActivationPublication::ExternalImmutable {
                runtime_channel: args.runtime_channel.clone(),
                // The pointer names the package the launcher lives in, which is
                // what every client, an older one included, finds the daemon's
                // executable under. The metadata keeps the directory that was
                // activated: the runtime pin links to it, so the successor and
                // a rollback run with it (`launch_root`).
                installed_version_dir: ah_server::current_build::launcher_package(
                    &installed_version_dir,
                ),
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
            ActivationPublication::Managed { version, metadata }
        }
    };

    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let existing = match read_pid_file_opt(&pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
    {
        Some(existing) => Some(existing),
        // No PID file is not yet "no daemon": one that holds the instance lock
        // is running and has not published its PID file (it is starting, or
        // an `ah` of another build started it on demand).
        None => wait_for_starting_daemon(&pid_file_path)?,
    };
    let Some(existing) = existing else {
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

    // The daemon already runs this installed version: `home-switch` activates
    // on every switch, also when the pin did not change, and a hand-over here
    // would restart the daemon for nothing. Only the pointer is published.
    if daemon_runs_installed_version(
        &existing,
        &installed_version_dir,
        &daemon_bin,
        &activation_store,
    ) {
        publication.publish(&store)?;
        info!(
            pid = existing.pid,
            installed_version_dir = %installed_version_dir.display(),
            "activated installed version; the running daemon already runs it, so it is kept"
        );
        return Ok(());
    }

    // How a running daemon on another build is handed over
    // ([`ActivationHandover`]). On macOS it execs the new build in place.
    info!(
        pid = existing.pid,
        handover = ?ActivationHandover::for_this_platform(),
        "handing the running daemon over to the installed version"
    );
    #[cfg(target_os = "macos")]
    {
        if let Some(control_sock) = args.control_sock.as_ref() {
            info!(
                control_sock = %control_sock.display(),
                "--control-sock names the socket of a forked successor; an in-place hand-over \
                 keeps the daemon's own sockets, so it is not used"
            );
        }
        activate_in_place(InPlaceActivation {
            publication: &publication,
            store: &store,
            previous_current_runtime: previous_current_runtime.as_ref(),
            existing: &existing,
            pid_file_path: &pid_file_path,
            daemon_bin: &daemon_bin,
            activation_store: &activation_store,
            installed_version_dir: &installed_version_dir,
        })
    }
    // Elsewhere the coordinator starts an overlapping successor.
    #[cfg(not(target_os = "macos"))]
    {
        // Published as soon as the successor commits (the predecessor is then
        // shutting down and the activation is the successor's), so a coordinator
        // that stops waiting cannot leave the running daemon and the pointer naming
        // different versions. Published again below after the takeover; that
        // second publish is idempotent and keeps the rollback on failure. The
        // fault hook models a publication that fails, so it fails both.
        let publish_on_commit = || -> Result<()> {
            if should_fail_activation_after_successor_before_publication() {
                bail!("activation fault injection: current pointer publication fails");
            }
            publication.publish(&store)
        };
        spawn_activation_successor(ActivationSuccessor {
            runtime_root: &installed_version_dir,
            daemon_bin: &daemon_bin,
            activation_store: &activation_store,
            runtime_channel: &args.runtime_channel,
            runtime_gc_root: runtime_pin.as_deref(),
            pid_file_path: &pid_file_path,
            existing: &existing,
            control_sock_override: args.control_sock.as_deref(),
            publish_on_commit: Some(&publish_on_commit),
        })?;
        let activation_fault_triggered =
            should_fail_activation_after_successor_before_publication();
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
                        "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore}; daemon rollback succeeded with pid {} from {}",
                        rollback_pid.pid,
                        restored_root_display(previous_current_runtime.as_ref())
                    );
                }
                (Ok(current_restore), Err(rollback_error)) => {
                    bail!(
                        "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore}; daemon rollback failed: {rollback_error}"
                    );
                }
                (Err(current_restore_error), Ok(rollback_pid)) => {
                    bail!(
                        "activation failed after successor daemon takeover before publishing current pointer: {error}; {current_restore_error}; daemon rollback succeeded with pid {} from {}",
                        rollback_pid.pid,
                        restored_root_display(previous_current_runtime.as_ref())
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
}

/// How an activation hands a running daemon of another build over.
///
/// `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)" (operator
/// decision, 2026-11-20): on macOS the daemon is launchd's job (DMI-AREQ1
/// decision D6) and launchd runs one instance per label, so the coordinator
/// starts nothing; the daemon drains and execs the new build under its own
/// pid, staying launchd's job with the identity its macOS grants follow.
/// Elsewhere the coordinator starts an overlapping successor
/// (`super::upgrade_overlap`), which on macOS is not even compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivationHandover {
    /// The daemon execs the new build in place.
    ExecInPlace,
    /// The coordinator forks a successor that takes over.
    Overlap,
}

impl ActivationHandover {
    /// The hand-over of this platform.
    pub(crate) const fn for_this_platform() -> Self {
        if cfg!(target_os = "macos") {
            Self::ExecInPlace
        } else {
            Self::Overlap
        }
    }
}

/// What [`activate_in_place`] needs of the activation.
#[cfg(target_os = "macos")]
struct InPlaceActivation<'a> {
    publication: &'a ActivationPublication,
    store: &'a ah_activation_store::ActivationStore,
    previous_current_runtime: Option<&'a ah_activation_store::CurrentRuntime>,
    existing: &'a DaemonPidFile,
    pid_file_path: &'a Path,
    daemon_bin: &'a Path,
    activation_store: &'a Path,
    installed_version_dir: &'a Path,
}

/// The macOS activation of a running daemon on another build: refuse a target
/// whose identity the grants do not follow, publish the pointer, and ask the
/// daemon to exec the new build in place
/// (`ah_server::exec_handover::hand_over_in_place`). The bundle is updated in
/// place already, so the pointer is published first; when the hand-over then
/// fails (refused, or the new build did not become ready and the previous one
/// was run again in place), the previous pointer is restored and the failure
/// reported.
#[cfg(target_os = "macos")]
fn activate_in_place(activation: InPlaceActivation<'_>) -> Result<()> {
    // Never displace the bundle (operator decision of 2026-11-21,
    // specs/Computer-Use/Computer-Use.md beside decision D6): a non-bundle
    // build (the Nix store, the activation store) is refused only when it
    // would hand over a daemon that runs the app bundle's daemon binary. A
    // daemon of another build (a Mac without the app bundle) is handed over
    // in place to whatever the activation names, so nix-darwin and Home
    // Manager switches keep working there.
    if ah_server::exec_handover::daemon_bundle_program(
        activation.pid_file_path,
        &activation.existing.version,
    )
    .is_some()
    {
        if let Some(refusal) = ah_server::exec_handover::bundle_exec_target_refusal(
            activation.daemon_bin,
            Some(activation.activation_store),
        ) {
            bail!("{refusal}");
        }
    }
    // The daemon serves the previous build in place of this very file, which
    // failed to start in place earlier: refused before the pointer moves.
    if let Some(refusal) =
        ah_server::exec_handover::known_bad_refusal(activation.pid_file_path, activation.daemon_bin)
    {
        bail!("{refusal}");
    }
    if should_fail_activation_after_successor_before_publication() {
        bail!(
            "activation fault injection: current pointer publication fails; the daemon was not \
             handed over"
        );
    }
    // The runner live references, validated and pruned before the hand-over
    // as the overlapping successor does before it asks for the drain
    // (`specs/Live-Upgrades.md` § Defects, "Stale runner references"): a live
    // runner of an unsupported protocol refuses the hand-over before the
    // pointer moves, and a reference whose process is gone is removed.
    super::upgrade::validate_runner_references(Some(activation.activation_store))
        .context("validating the runner live references before the in-place hand-over")?;
    activation.publication.publish(activation.store)?;
    let budgets = super::upgrade::ActivationBudgets::from_env();
    // The new image runs with the daemon's own environment (its `PATH`
    // included, OD-18), except what names the build it now runs: the
    // installed version and its store, carried in the private request file
    // (`ah_server::exec_handover::ExecRuntime`).
    let outcome = ah_server::exec_handover::hand_over_in_place_with(
        activation.pid_file_path,
        activation.existing.pid,
        activation.daemon_bin,
        &ah_server::exec_handover::ExecRuntime {
            runtime_root: Some(activation.installed_version_dir.to_path_buf()),
            activation_store: Some(activation.activation_store.to_path_buf()),
        },
        ah_server::exec_handover::InPlaceBudgets {
            take: budgets.prepare,
            total: budgets.takeover,
        },
    );
    let restore = || match restore_previous_current_runtime(
        activation.previous_current_runtime,
        activation.store,
    ) {
        Ok(()) => "the previous current pointer was restored".to_string(),
        Err(error) => format!("the previous current pointer could not be restored: {error:#}"),
    };
    match outcome {
        Ok(ah_server::exec_handover::InPlaceOutcome::Serving) => {
            info!(
                pid = activation.existing.pid,
                installed_version_dir = %activation.installed_version_dir.display(),
                "activated installed version; the daemon execs it in place under the same pid"
            );
            Ok(())
        }
        Ok(ah_server::exec_handover::InPlaceOutcome::FellBack { reason, pid }) => bail!(
            "the daemon was handed over in place, but the new build {} did not become ready \
             ({reason}); the previous build was run again in place and serves (pid {pid}); {}",
            activation.daemon_bin.display(),
            restore()
        ),
        Ok(ah_server::exec_handover::InPlaceOutcome::NotTaken) => {
            // A daemon of a build that predates the in-place hand-over ignored
            // the request (`specs/Daemon-Hot-Upgrades.md` § In-place hand-over
            // (macOS), step 2).
            match ah_server::exec_handover::stop_daemon_that_ignored_the_request(
                activation.pid_file_path,
                activation.existing.pid,
                &super::payload_version_for_executable(activation.daemon_bin),
                PRE_HANDOVER_STOP_WAIT,
            ) {
                // The pointer already names the target build: started as a
                // client starts a daemon, it is the one that runs.
                Ok(()) => start_activated_daemon().with_context(|| {
                    format!(
                        "the daemon (pid {}) of an older build ignored the in-place hand-over \
                         and was stopped, but the activated build did not start; the next `ah` \
                         command starts it",
                        activation.existing.pid
                    )
                }),
                Err(error) => bail!("activation failed: {error:#}; {}", restore()),
            }
        }
        Err(error) => bail!("activation failed: {error:#}; {}", restore()),
    }
}

/// Start the daemon the activation pointer names, as a client does
/// (`crate::rest_cli::ensure_local_daemon_started`), from the synchronous
/// activation: on the caller's runtime when there is one.
#[cfg(target_os = "macos")]
fn start_activated_daemon() -> Result<()> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| {
            handle.block_on(crate::rest_cli::ensure_local_daemon_started())
        }),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("a runtime to start the activated daemon")?
            .block_on(crate::rest_cli::ensure_local_daemon_started()),
    }
}

/// How long an activation waits for a daemon of a build that predates the
/// in-place hand-over to stop after `SIGTERM` (its own shutdown is bounded by
/// a 15 s deadline).
#[cfg(target_os = "macos")]
const PRE_HANDOVER_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub fn run_cleanup_installed_version(args: CleanupInstalledVersionArgs) -> Result<()> {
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
        ah_activation_store::LiveReferenceKind::SessionObligation => "session_obligation",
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

/// Whether the daemon `existing` describes already is what this activation
/// would start: the daemon binary it would hand over to (`daemon_bin`), from
/// the installed version at `installed_version_dir`, under the activation
/// store at `activation_store`.
///
/// The PID file's identity is a stamp the daemon was given (`AH_BIN`), not a
/// reading of the process, so where the process's environment is readable
/// (Linux, `/proc/<pid>/environ`) it must agree: `AH_RUNTIME_ROOT` names the
/// installed version and `AH_ACTIVATION_STORE` the store. A daemon of the
/// right build started without the activation's environment (a shell opened
/// before the Home Manager module was enabled) records no live reference and
/// no GC root, and is handed over, which repairs it. Where the environment
/// cannot be read, the identity decides.
/// The environment variable that bounds how long an activation waits for a
/// daemon that holds the instance lock to publish its PID file
/// ([`wait_for_starting_daemon`]), in seconds.
const START_WAIT_ENV: &str = "AH_DAEMON_ACTIVATION_START_WAIT_SECS";

/// The default of [`START_WAIT_ENV`]: five minutes. A daemon's start can hold
/// its PID file that long: on arch (2026-12-08) one spent 247 s marking stale
/// sessions interrupted before it published it.
const DEFAULT_START_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// The daemon of `pid_file` that holds the instance lock but has not
/// published its PID file yet, once it has (so the activation hands it over
/// as any running daemon), or `None` when no daemon holds the lock (nothing
/// runs, and the pointer alone is published).
///
/// An activation used to take a missing PID file for "no daemon": it
/// published the pointer and returned success with nothing printed, while a
/// daemon an older client had just started kept running its own build
/// (high-mem and arch, 2026-12-08; issue
/// `2026-12-08-an-activation-that-hands-nothing-over-returns-0-while-a-daemon-without-a-pid-file-runs`).
///
/// # Errors
/// The daemon still holds the lock without a PID file after the wait
/// ([`START_WAIT_ENV`]): it was not handed over, so the activation fails and
/// publishes nothing.
fn wait_for_starting_daemon(pid_file: &Path) -> Result<Option<DaemonPidFile>> {
    if !ah_server::pidfile::daemon_instance_running(pid_file) {
        return Ok(None);
    }
    let wait = std::env::var(START_WAIT_ENV)
        .ok()
        .and_then(|secs| secs.trim().parse::<u64>().ok())
        .map_or(DEFAULT_START_WAIT, std::time::Duration::from_secs);
    info!(
        pid_file = %pid_file.display(),
        wait_secs = wait.as_secs(),
        "a daemon holds the instance lock but has published no PID file; waiting for it"
    );
    let started = std::time::Instant::now();
    loop {
        if let Some(existing) = read_pid_file_opt(pid_file)
            .with_context(|| format!("reading daemon PID file {}", pid_file.display()))?
        {
            return Ok(Some(existing));
        }
        if !ah_server::pidfile::daemon_instance_running(pid_file) {
            return Ok(None);
        }
        if started.elapsed() >= wait {
            bail!(
                "a daemon holds the instance lock of {} but has published no PID file after \
                 {wait:?}: it is still starting, or an `ah` of another build started it, and \
                 it was not handed over. Nothing was activated; rerun the activation once it \
                 has published its PID file ({START_WAIT_ENV} sets the wait in seconds)",
                pid_file.display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

fn daemon_runs_installed_version(
    existing: &DaemonPidFile,
    installed_version_dir: &Path,
    daemon_bin: &Path,
    activation_store: &Path,
) -> bool {
    // The same path can hold another build: an app bundle is updated in place.
    // The identity records the file it ran from (device, inode, size, mtime).
    if binary_identity(&existing.version)
        != binary_identity(&super::payload_version_for_executable(daemon_bin))
    {
        return false;
    }
    runs_installed_version_given(
        existing,
        process_environment(existing.pid),
        installed_version_dir,
        daemon_bin,
        activation_store,
    )
}

/// [`daemon_runs_installed_version`] over the daemon's environment as read
/// (`environment`). Separate so that tests can refuse the read.
///
/// When the kernel refuses the environment (a non-dumpable daemon,
/// APR-AREQ6), the runtime root and activation store the daemon published in
/// its PID file ([`DaemonPidFile::runtime_root`],
/// [`DaemonPidFile::activation_store`]) stand in for `AH_RUNTIME_ROOT` and
/// `AH_ACTIVATION_STORE`, in a file new enough to publish them
/// ([`DaemonPidFile::executable`] present). A file that predates them leaves
/// the identity executable to decide, as an unreadable environment does.
fn runs_installed_version_given(
    existing: &DaemonPidFile,
    environment: ProcessEnvironment,
    installed_version_dir: &Path,
    daemon_bin: &Path,
    activation_store: &Path,
) -> bool {
    let same_file = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    let Some(identity) = ah_server::current_build::payload_identity_executable(&existing.version)
    else {
        return false;
    };
    if !same_file(&identity, daemon_bin) {
        return false;
    }
    // A client starts the daemon with the root the pointer names, which is
    // another one than the activated directory when that links its launcher.
    let installed_root = |root: &Path| {
        same_file(root, installed_version_dir)
            || ah_server::current_build::same_launcher(root, installed_version_dir)
    };
    match environment {
        ProcessEnvironment::Readable(environment) => {
            let names = |key: &str, expected: &Path| {
                environment
                    .iter()
                    .find(|(name, _)| name == key)
                    .is_some_and(|(_, value)| same_file(Path::new(value), expected))
            };
            let runs_root = environment
                .iter()
                .find(|(name, _)| name == "AH_RUNTIME_ROOT")
                .is_some_and(|(_, value)| installed_root(Path::new(value)));
            runs_root && names("AH_ACTIVATION_STORE", activation_store)
        }
        ProcessEnvironment::Refused if existing.executable.is_some() => {
            let names = |published: Option<&Path>, expected: &Path| {
                published.is_some_and(|published| same_file(published, expected))
            };
            existing.runtime_root.as_deref().is_some_and(installed_root)
                && names(existing.activation_store.as_deref(), activation_store)
        }
        ProcessEnvironment::Refused | ProcessEnvironment::Unavailable => true,
    }
}

/// The `|bin:` part of a payload identity (`super::payload_version_for_executable`):
/// the executable's path and file identity, without the display version or the
/// host-tool fingerprint.
fn binary_identity(payload_version: &str) -> Option<&str> {
    let (_, binary) = payload_version.split_once("|bin:")?;
    Some(binary.split_once("|runtime-tools:").map_or(binary, |(binary, _)| binary))
}

/// What reading a process's environment gave.
// Only Linux has `/proc/<pid>/environ`, so elsewhere `process_environment`
// constructs `Unavailable` alone; the match above still names every variant.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug)]
enum ProcessEnvironment {
    /// `/proc/<pid>/environ`, as `(name, value)` pairs.
    Readable(Vec<(std::ffi::OsString, std::ffi::OsString)>),
    /// The kernel refused the read (`EACCES`): the process is non-dumpable,
    /// or belongs to another user.
    Refused,
    /// It cannot be read otherwise (no such process here, not Linux).
    Unavailable,
}

/// The environment of process `pid` (`/proc/<pid>/environ`).
fn process_environment(pid: u32) -> ProcessEnvironment {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let environ = match fs::read(format!("/proc/{pid}/environ")) {
            Ok(environ) => environ,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return ProcessEnvironment::Refused;
            }
            Err(_) => return ProcessEnvironment::Unavailable,
        };
        ProcessEnvironment::Readable(
            environ
                .split(|byte| *byte == 0)
                .filter_map(|entry| {
                    let at = entry.iter().position(|byte| *byte == b'=')?;
                    Some((
                        std::ffi::OsStr::from_bytes(&entry[..at]).to_os_string(),
                        std::ffi::OsStr::from_bytes(&entry[at + 1..]).to_os_string(),
                    ))
                })
                .collect(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        ProcessEnvironment::Unavailable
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
    let mut probe = StdCommand::new(daemon_bin);
    probe.arg("--version");
    // The probed build may be an older one (the rollback's): it starts outside
    // any session this activation runs in, as the daemon it vets will
    // (specs/Live-Upgrades.md § Running an older build).
    ah_core::session_shim_environment::remove_session_shim_environment(&mut probe);
    // Bounded: a binary that never answers must fail the activation (and let
    // the rollback proceed), not hang it.
    let output = ah_proc_contain::bounded_output::probe_output(
        probe,
        crate::tool_probe::VERSION_PROBE_TIMEOUT,
    )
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

fn should_fail_activation_after_successor_before_publication() -> bool {
    matches!(
        std::env::var("AH_DAEMON_ACTIVATION_FAULT").ok().as_deref(),
        Some(ACTIVATION_FAULT_AFTER_SUCCESSOR_BEFORE_PUBLICATION)
    )
}

#[cfg(not(target_os = "macos"))]
fn rollback_to_previous_daemon_generation(
    previous_current: Option<&ah_activation_store::CurrentRuntime>,
    activation_store: &Path,
    pid_file_path: &Path,
) -> Result<DaemonPidFile> {
    let previous_current = previous_current
        .context("cannot restore previous daemon generation because no previous current runtime was captured")?;
    let runtime_root = launch_root(previous_current);
    let daemon_bin = runtime_root.join("bin/ah");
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
        runtime_root: &runtime_root,
        daemon_bin: &daemon_bin,
        activation_store,
        runtime_channel: previous_runtime_channel(previous_current),
        runtime_gc_root: previous_runtime_gc_root(previous_current).as_deref(),
        pid_file_path,
        existing: &current,
        control_sock_override: None,
        publish_on_commit: None,
    })
    .with_context(|| {
        format!(
            "restoring previous daemon generation from {}",
            previous_current.root.display()
        )
    })
}

/// The runtime root a daemon of `current` runs with: the directory that was
/// activated, when the pointer names the package its launcher links to. The
/// recorded runtime pin links to that directory, and a daemon refuses a pin of
/// another root.
#[cfg(not(target_os = "macos"))]
fn launch_root(current: &ah_activation_store::CurrentRuntime) -> PathBuf {
    current
        .metadata
        .get("installed_version_dir")
        .map(PathBuf::from)
        .filter(|activated| ah_server::current_build::same_launcher(activated, &current.root))
        .unwrap_or_else(|| current.root.clone())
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
            .activate_version_with_metadata(version, previous_current.metadata.clone())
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

#[cfg(not(target_os = "macos"))]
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

#[cfg(not(target_os = "macos"))]
fn previous_runtime_gc_root(current: &ah_activation_store::CurrentRuntime) -> Option<PathBuf> {
    current
        .metadata
        .get("runtime_gc_root")
        .or_else(|| current.metadata.get("runtime_pin"))
        .map(PathBuf::from)
}

#[cfg(not(target_os = "macos"))]
/// The installed-version root a rollback restored, for its report. The PID
/// file's `version` would not say which generation it is: it is the payload
/// identity (`super::own_payload_version`), whose display version is often the
/// same for both generations and whose rest is hundreds of characters.
fn restored_root_display(previous_current: Option<&ah_activation_store::CurrentRuntime>) -> String {
    previous_current.map_or_else(
        || "an unknown root".to_string(),
        |current| current.root.display().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_activation_store::{CurrentRuntime, VersionId};

    /// Issue `2026-11-17-a-client-cannot-tell-that-a-non-dumpable-daemon-runs-its-own-package`:
    /// a non-dumpable daemon's environment is refused, and the runtime root
    /// and activation store its PID file publishes decide in its place; a PID
    /// file that predates the fields leaves the identity to decide, as before.
    #[test]
    fn a_refused_environment_is_read_from_the_published_runtime_root() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("installed");
        let other = dir.path().join("other");
        let store = dir.path().join("store");
        for path in [&installed, &other, &store] {
            std::fs::create_dir_all(path).unwrap();
        }
        let daemon_bin = installed.join("bin").join("ah");
        let daemon = |runtime_root: Option<&Path>, publishes: bool| DaemonPidFile {
            pid: 4242,
            version: format!("0.6.16|bin:{}:1:2:3:4:5", daemon_bin.display()),
            executable: publishes.then_some(ah_server::pidfile::ExecutableIdentity {
                device: 1,
                inode: 2,
            }),
            runtime_root: runtime_root.map(Path::to_path_buf),
            activation_store: publishes.then(|| store.clone()),
            ..Default::default()
        };
        let given = |existing: &DaemonPidFile, environment| {
            runs_installed_version_given(existing, environment, &installed, &daemon_bin, &store)
        };
        assert!(given(
            &daemon(Some(&installed), true),
            ProcessEnvironment::Refused
        ));
        assert!(!given(
            &daemon(Some(&other), true),
            ProcessEnvironment::Refused
        ));
        assert!(!given(&daemon(None, true), ProcessEnvironment::Refused));
        assert!(given(&daemon(None, false), ProcessEnvironment::Refused));
        // The published activation store is checked as the environment's is:
        // another store, or none, is not the installed version's daemon.
        for store_published in [Some(other.clone()), None] {
            let elsewhere = DaemonPidFile {
                activation_store: store_published,
                ..daemon(Some(&installed), true)
            };
            assert!(!given(&elsewhere, ProcessEnvironment::Refused));
        }
        assert!(given(
            &daemon(Some(&other), true),
            ProcessEnvironment::Unavailable
        ));
        // A readable environment decides over what the file publishes.
        let readable = ProcessEnvironment::Readable(vec![
            ("AH_RUNTIME_ROOT".into(), other.clone().into_os_string()),
            ("AH_ACTIVATION_STORE".into(), store.clone().into_os_string()),
        ]);
        assert!(!given(&daemon(Some(&installed), true), readable));
        // Another identity executable is never the installed version.
        let elsewhere = DaemonPidFile {
            version: "0.6.16|bin:/elsewhere/ah:1:2:3:4:5".into(),
            ..daemon(Some(&installed), true)
        };
        assert!(!given(&elsewhere, ProcessEnvironment::Refused));
    }

    /// A pointer that names the package its launcher links to: repeating it and
    /// rolling back to it both run the activated directory, which the runtime
    /// pin links to, and the running daemon counts as the installed version
    /// under either root.
    #[cfg(unix)]
    #[test]
    fn a_pointer_to_the_linked_package_runs_the_activated_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("activation");
        let (linking, package) = (dir.path().join("linking"), dir.path().join("package"));
        for path in [&store, &linking.join("bin"), &package.join("bin")] {
            std::fs::create_dir_all(path).unwrap();
        }
        let launcher = package.join("bin/ah");
        std::fs::write(&launcher, b"ah").unwrap();
        let linked = linking.join("bin/ah");
        std::os::unix::fs::symlink(&launcher, &linked).unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut current = CurrentRuntime::immutable_package_root(
            "nix",
            &package,
            BTreeMap::from([
                ("installed_version_dir".to_string(), text(&linking)),
                ("daemon_bin".to_string(), text(&linked)),
                (RUNTIME_PIN_METADATA_KEY.to_string(), "/gc/daemon".into()),
            ]),
        );
        let pid_file = dir.path().join("server.pid");
        let (request, _) = ActivationRequest::repeating(&current, &store, &pid_file).unwrap();
        assert_eq!(request.installed_version_dir, linking);
        assert_eq!(request.daemon_bin.as_deref(), Some(linked.as_path()));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(launch_root(&current), linking);

        let daemon = DaemonPidFile {
            version: super::super::payload_version_for_executable(&launcher),
            ..Default::default()
        };
        let runs = |root: &Path| {
            let environment = ProcessEnvironment::Readable(vec![
                ("AH_RUNTIME_ROOT".into(), root.into()),
                ("AH_ACTIVATION_STORE".into(), store.clone().into()),
            ]);
            runs_installed_version_given(&daemon, environment, &linking, &linked, &store)
        };
        assert!(runs(&linking) && runs(&package));
        assert!(!runs(dir.path()));

        // A directory with another launcher is not this pointer's.
        let other = dir.path().join("other");
        std::fs::create_dir_all(other.join("bin")).unwrap();
        std::fs::write(other.join("bin/ah"), b"other").unwrap();
        current.metadata.insert("installed_version_dir".into(), text(&other));
        assert!(ActivationRequest::repeating(&current, &store, &pid_file).is_err());
        #[cfg(not(target_os = "macos"))]
        assert_eq!(launch_root(&current), package);
    }

    /// On macOS an activation hands the daemon over in place and never forks
    /// a successor (the fork is not even compiled there, see
    /// `super::super::upgrade_overlap`); elsewhere it starts an overlapping
    /// successor.
    #[test]
    fn macos_activation_hands_over_in_place_and_other_platforms_overlap() {
        let expected = if cfg!(target_os = "macos") {
            ActivationHandover::ExecInPlace
        } else {
            ActivationHandover::Overlap
        };
        assert_eq!(ActivationHandover::for_this_platform(), expected);
    }

    /// The binary part of a payload identity ignores the display version and
    /// the host-tool fingerprint, and changes with the file (an in-place
    /// update of an app bundle keeps the path).
    #[test]
    fn the_binary_identity_follows_the_file_not_the_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("ah");
        std::fs::write(&bin, b"one").unwrap();
        let first = super::super::payload_version_for_executable(&bin);
        let again = super::super::payload_version_for_executable(&bin);
        assert_eq!(binary_identity(&first), binary_identity(&again));
        let replacement = dir.path().join("ah.new");
        std::fs::write(&replacement, b"two-two").unwrap();
        std::fs::rename(&replacement, &bin).unwrap();
        let second = super::super::payload_version_for_executable(&bin);
        assert_ne!(binary_identity(&first), binary_identity(&second));
        assert_eq!(binary_identity("1.0"), None);
        assert_eq!(
            binary_identity("1.0|bin:/x/ah:1:2|runtime-tools:abc"),
            Some("/x/ah:1:2")
        );
    }

    /// `ah upgrade apply` repeats what the activation recorded, as the Home
    /// Manager module ran it, pin included; a pointer an older activation
    /// wrote, with no metadata, is repeated from its root and source, with no
    /// pin.
    #[test]
    fn repeating_an_activation_takes_what_the_pointer_recorded() {
        let store = Path::new("/state/activation");
        let pid_file = Path::new("/state/daemon.pid");
        let recorded = CurrentRuntime::immutable_package_root(
            "nix",
            "/nix/store/new-ah",
            BTreeMap::from([
                ("runtime_channel".to_string(), "nix".to_string()),
                (
                    "installed_version_dir".to_string(),
                    "/nix/store/new-ah".to_string(),
                ),
                (
                    "daemon_bin".to_string(),
                    "/nix/store/new-ah/bin/ah".to_string(),
                ),
                ("storage_mode".to_string(), "external-immutable".to_string()),
                (
                    RUNTIME_PIN_METADATA_KEY.to_string(),
                    "/state/gcroots/daemon".to_string(),
                ),
            ]),
        );
        let (request, pinned) = ActivationRequest::repeating(&recorded, store, pid_file).unwrap();
        assert!(pinned);
        assert_eq!(
            request.installed_version_dir,
            Path::new("/nix/store/new-ah")
        );
        assert_eq!(
            request.storage_mode,
            InstalledVersionStorageMode::ExternalImmutable
        );
        assert_eq!(request.version_id, None);
        assert_eq!(
            request.daemon_bin.as_deref(),
            Some(Path::new("/nix/store/new-ah/bin/ah"))
        );
        assert_eq!(request.activation_store, store);
        assert_eq!(request.runtime_channel, "nix");
        assert_eq!(
            request.runtime_pin.as_deref(),
            Some(Path::new("/state/gcroots/daemon"))
        );
        assert_eq!(request.pid_file.as_deref(), Some(pid_file));
        assert_eq!(request.control_sock, None);

        let bare = CurrentRuntime::activation_store_version(
            VersionId::new("v12").unwrap(),
            "/state/activation/versions/v12",
            BTreeMap::new(),
        );
        let (request, pinned) = ActivationRequest::repeating(&bare, store, pid_file).unwrap();
        assert!(!pinned);
        assert_eq!(
            request.installed_version_dir,
            Path::new("/state/activation/versions/v12")
        );
        assert_eq!(request.storage_mode, InstalledVersionStorageMode::Managed);
        assert_eq!(request.version_id.as_deref(), Some("v12"));
        assert_eq!(request.daemon_bin, None);
        assert_eq!(request.runtime_channel, "package");
        assert_eq!(request.runtime_pin, None);

        let mut unknown = bare.clone();
        unknown.metadata.insert("storage_mode".to_string(), "borrowed".to_string());
        assert!(ActivationRequest::repeating(&unknown, store, pid_file).is_err());

        // Only the pointer's own root and an executable under it run, and a
        // nix installation is never repeated without its pin.
        let mut elsewhere = bare.clone();
        elsewhere
            .metadata
            .insert("daemon_bin".to_string(), "/tmp/other/bin/ah".to_string());
        assert!(ActivationRequest::repeating(&elsewhere, store, pid_file).is_err());
        let mut other_dir = bare;
        other_dir.metadata.insert(
            "installed_version_dir".to_string(),
            "/state/activation/versions/v11".to_string(),
        );
        assert!(ActivationRequest::repeating(&other_dir, store, pid_file).is_err());
        let mut unpinned_nix = recorded;
        unpinned_nix.metadata.remove(RUNTIME_PIN_METADATA_KEY);
        let error = ActivationRequest::repeating(&unpinned_nix, store, pid_file).unwrap_err();
        assert!(error.to_string().contains("no runtime pin"), "{error}");
    }
}
