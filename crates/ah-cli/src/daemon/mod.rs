// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon` subcommand group: lifecycle management for the unified
//! Agent Harbor daemon.
//!
//! M2 of the Auto-Daemonization plan introduces the skeleton: `serve`
//! binds the control socket via the `ah_server` lifecycle helper and
//! manages the PID file; `status` reports liveness based on the PID
//! file contents. The control socket has no business logic yet — it
//! accepts and immediately closes connections. Subsequent milestones
//! graft the TaskManager RPC, REST/SSE server, and ACP gateway onto
//! this skeleton.
//!
//! The implementation is split across submodules so each concern can
//! be reasoned about independently while the public API stays in
//! `crate::daemon`:
//!
//! - [`serve`] — `ah daemon serve` (the unified server loop).
//! - [`status`] — `ah daemon status` (PID-file inspection).
//! - [`activate`] — `ah daemon activate-installed-version` /
//!   `cleanup-installed-version` / `activate-root`.
//! - [`upgrade`] — hot-upgrade rendezvous + successor spawn.
//! - [`footprint`] — `ah daemon footprint` measurement subcommand.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum};

pub use ah_server::pidfile::{
    DaemonPidFile, RestEndpoint, default_webui_pid_shim_path, is_pid_alive, read_pid_file,
    read_pid_file_opt, write_pid_file_atomic, write_webui_pid_shim,
};

pub mod account_limits_import;
pub mod account_limits_scheduler;
pub mod account_limits_sync;
pub mod activate;
#[cfg(unix)]
pub mod agent_screen_collector;
pub mod browser_page_collector;
pub mod desktop_input;
pub(crate) mod direct_db_open;
pub(crate) mod displacement;
pub(crate) mod exec_in_place;
pub(crate) mod isolated;

/// Declare that this process exits once the daemon it runs returns, so the
/// shutdown watchdog also covers the runtime teardown after it. The `ah`
/// binary calls it at startup; a process that runs a daemon and goes on (a
/// test) must not (`shutdown::this_process_exits_after_the_daemon`).
pub fn this_process_exits_after_the_daemon() {
    shutdown::this_process_exits_after_the_daemon();
}
pub mod footprint;
pub mod handover;
#[cfg(test)]
mod host_config_tests;
pub mod hub_database;
pub mod idle;
pub mod launchd_start;
mod live_runners;
pub(crate) mod manifest_reads_log;
pub mod modes;
pub(crate) mod nofile;
pub mod queue_writer;
pub mod runtime;
pub mod serve;
pub mod server_pool;
pub mod session_writer;
pub(crate) mod shutdown;
pub(crate) mod startup_progress;
pub mod status;
pub mod supervision_settings;
pub mod test_run_binding;
pub mod upgrade;
// The activation coordinator's fork of an overlapping successor: not on
// macOS, where activation hands over in place (`exec_in_place`).
#[cfg(not(target_os = "macos"))]
pub(crate) mod upgrade_overlap;
pub mod vault_sync_startup;

pub use activate::{
    ActivateInstalledVersionArgs, ActivateRootArgs, CleanupInstalledVersionArgs,
    run_activate_installed_version, run_cleanup_installed_version,
};
pub use footprint::FootprintArgs;
pub use serve::ServeArgs;
pub use status::{StatusArgs, StatusOutcome, compute_status, render_status};

/// Payload identity used by local auto-daemon clients.
///
/// Display versions are not enough for development builds: repeated rebuilds
/// from the same dirty commit all report the same `...dirty` version while the
/// executable bytes have changed. Include stable file metadata so clients do
/// not reuse a daemon running a deleted or stale debug binary.
///
/// The identity also includes the resolved host helper tools used by daemon-
/// owned VM/devcontainer launchers. A daemon that was spawned before entering a
/// Nix devshell can otherwise be byte-current but unable to boot a VM because
/// its inherited `PATH` cannot resolve `cloud-localds`, QEMU, SSH, Docker, or
/// related helpers.
pub fn payload_version_for_executable(executable: &Path) -> String {
    let base = crate::version::version_string();
    let binary_identity = match std::fs::metadata(executable) {
        Ok(metadata) => {
            let canonical = executable.canonicalize().unwrap_or_else(|_| executable.to_path_buf());

            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                format!(
                    "{}|bin:{}:{}:{}:{}:{}:{}",
                    base,
                    canonical.display(),
                    metadata.dev(),
                    metadata.ino(),
                    metadata.len(),
                    metadata.mtime(),
                    metadata.mtime_nsec()
                )
            }

            #[cfg(not(unix))]
            {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|mtime| mtime.duration_since(std::time::UNIX_EPOCH).ok());
                match modified {
                    Some(modified) => format!(
                        "{}|bin:{}:{}:{}",
                        base,
                        canonical.display(),
                        metadata.len(),
                        modified.as_nanos()
                    ),
                    None => format!("{}|bin:{}:{}", base, canonical.display(), metadata.len()),
                }
            }
        }
        Err(_) => base,
    };

    format!(
        "{}|runtime-tools:{}",
        binary_identity,
        daemon_runtime_tool_fingerprint()
    )
}

/// The executable a process of this build identifies itself by: `AH_BIN`
/// when it is set, else the running executable.
///
/// This is the rule every strict client applies to itself before it compares
/// identities (`crate::rest_cli::local_daemon_ensure_options`), so a daemon
/// must apply the same rule to be recognised. They differ under the Nix
/// packages: the wrapper exports `AH_BIN=<pkg>/bin/ah`, a script, while the
/// running executable is the `.ah-wrapped` binary it execs
/// (`nix/lib/agent-harbor-wrapper.nix`).
pub fn identity_executable() -> std::io::Result<PathBuf> {
    match std::env::var_os("AH_BIN").filter(|value| !value.is_empty()) {
        Some(bin) => Ok(PathBuf::from(bin)),
        None => std::env::current_exe(),
    }
}

/// The commit this build embeds, for a PID file's `commit`: `None` for a
/// build given no `GIT_SHA` (a local `cargo build`, or a packaged build), which
/// `ah daemon status` prints as `not reported` (specs/Fleet-Observability.md
/// § 4.2).
pub fn own_build_commit() -> Option<String> {
    let commit = crate::version::GIT_SHA;
    (!commit.is_empty()).then(|| commit.to_string())
}

/// The file this process logs to, for a PID file's `log_file`; `None` when it
/// logs to stderr only, or when the path is not valid UTF-8 (the PID file is
/// JSON, and a path that cannot be written there must not stop the daemon).
pub fn own_log_file() -> Option<PathBuf> {
    ah_logging::get_current_log_file_path().filter(|path| path.to_str().is_some())
}

/// The payload identity this daemon publishes as its PID file's `version`.
///
/// Every strict client compares that field with
/// [`payload_version_for_executable`] of its [`identity_executable`] and
/// replaces a daemon that differs (`ah_server::client::ensure_daemon_running`).
/// So the daemon must publish exactly that identity, whoever started it:
///
/// * the CLI's own spawn computes it for the executable it starts and passes
///   it in `AH_DAEMON_PAYLOAD_VERSION`, which is used as given (here an empty
///   value counts as unset);
/// * anything else that starts a daemon passes nothing, and the daemon
///   computes it for its own [`identity_executable`]. That covers the daemon
///   a recorder respawns (its spawn env is the recorder's environment) and
///   the hot-upgrade successor, which used to be stamped with the
///   installed-version directory's name, a value no client computes.
///
/// Either way, the next `ah <agent>` launch of the same build keeps the
/// daemon instead of replacing it (issue
/// `2026-11-03-first-launch-after-a-hot-upgrade-replaces-the-upgraded-daemon`,
/// `specs/Live-Upgrades.md` § Daemon identity).
pub fn own_payload_version() -> String {
    if let Some(stamped) = std::env::var("AH_DAEMON_PAYLOAD_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
    {
        return stamped;
    }
    match identity_executable() {
        Ok(executable) => payload_version_for_executable(&executable),
        // No way to name our own executable: the bare version is the best
        // remaining identity, as before this function existed.
        Err(_) => env!("CARGO_PKG_VERSION").to_string(),
    }
}

fn daemon_runtime_tool_fingerprint() -> String {
    let mut tools = vec![
        "cloud-localds".to_string(),
        "genisoimage".to_string(),
        "mkisofs".to_string(),
        "qemu-img".to_string(),
        qemu_system_binary_for_host().to_string(),
        "ssh".to_string(),
        "scp".to_string(),
        "ssh-keygen".to_string(),
        "docker".to_string(),
        "podman".to_string(),
        "nerdctl".to_string(),
        "devcontainer".to_string(),
        "tart".to_string(),
        "limactl".to_string(),
    ];
    tools.sort();
    tools.dedup();

    tools
        .into_iter()
        .map(|tool| {
            let resolved = which::which(&tool)
                .ok()
                .map(|path| path.canonicalize().unwrap_or(path))
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<missing>".to_string());
            format!("{tool}={resolved}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn qemu_system_binary_for_host() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "qemu-system-aarch64",
        _ => "qemu-system-x86_64",
    }
}

/// Top-level `ah daemon` arguments.
#[derive(Args, Debug, Clone)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonSubcommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DaemonSubcommands {
    /// "Start Agent Harbor automatically when this computer starts."
    ///
    /// Activates the per-user login registration. Writes into the user's own
    /// login items, so it never prompts for a password.
    Autostart(modes::AutostartArgs),
    /// "Let me start tasks on this computer from anywhere."
    ///
    /// Sets `daemon.accept-remote-tasks` and asks the running daemon to
    /// reconcile now. A config key and a data row; no unit, no privilege.
    RemoteTasks(modes::RemoteTasksArgs),
    /// Run the per-user daemon. Hidden: it is the argv Agent Harbor's own
    /// on-demand spawn runs (`ah daemon serve --daemon-child`,
    /// `specs/Auto-Daemonization.md` AD-AREQ7); a person who
    /// runs it is told it is deprecated.
    #[command(hide = true)]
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
    Footprint(FootprintArgs),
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

impl DaemonArgs {
    pub async fn run(self, config: &crate::config::ConfigResult, json: bool) -> Result<()> {
        match self.command {
            DaemonSubcommands::Autostart(args) => args.run(config, json).await,
            DaemonSubcommands::RemoteTasks(args) => args.run(config, json).await,
            DaemonSubcommands::Serve(args) => args.run().await,
            DaemonSubcommands::Status(args) => args.run(json).await,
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
    ah_server::paths::default_pid_file_path()
}

/// SC2 (B) discovery helper: prefer the new `server.pid` location;
/// fall back to the legacy `daemon.pid` location when only that
/// exists. Either path is honored via `AH_DAEMON_PID_FILE` so test
/// setups (and the auto-daemonization spawner that forwards env vars
/// from caller to child) keep working unchanged.
pub fn resolve_active_pid_file_path() -> PathBuf {
    ah_server::paths::resolve_active_pid_file_path()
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
    ah_server::paths::default_control_socket_path()
}

/// Build a local daemon REST base URL from a PID-file endpoint.
///
/// PID files are local discovery hints, not remote-server configuration. The
/// daemon writes `rest.host` from an `IpAddr`, so clients reject hostnames and
/// URL-authority metacharacters here before the value is interpolated into a
/// URL or opened in a browser.
pub fn local_rest_base_url_from_pid_endpoint(
    pid_file_path: &Path,
    rest: &RestEndpoint,
) -> Result<String> {
    if rest.port == 0 {
        bail!(
            "local daemon PID file {} advertises an invalid REST endpoint: host='{}' port={}",
            pid_file_path.display(),
            rest.host,
            rest.port
        );
    }

    let host = rest.host.as_str();
    if host.trim() != host || host.is_empty() {
        bail!(
            "local daemon PID file {} advertises an invalid REST endpoint host '{}'",
            pid_file_path.display(),
            rest.host
        );
    }

    let ip: IpAddr = host.parse().map_err(|_| {
        anyhow::anyhow!(
            "local daemon PID file {} advertises an invalid REST endpoint host '{}'; expected an IP address",
            pid_file_path.display(),
            rest.host
        )
    })?;

    if !(ip.is_loopback() || ip.is_unspecified()) {
        bail!(
            "local daemon PID file {} advertises non-local REST host '{}'; expected a loopback or unspecified IP address",
            pid_file_path.display(),
            rest.host
        );
    }

    let host_for_url = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    Ok(format!("http://{host_for_url}:{}", rest.port))
}

/// Convert a relative path to an absolute one, anchored on the current
/// working directory. Falls back to the input on cwd error.
pub(crate) fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn payload_version_for_executable_changes_with_binary_metadata() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let executable = dir.path().join("ah-test-bin");

        std::fs::write(&executable, b"one").expect("write first fixture");
        let first = payload_version_for_executable(&executable);

        std::fs::write(&executable, b"two-two").expect("write second fixture");
        let second = payload_version_for_executable(&executable);

        assert!(
            first.starts_with(&crate::version::version_string()),
            "payload identity should retain the display version: {first}"
        );
        assert!(
            first.contains("|bin:"),
            "payload identity should include executable metadata: {first}"
        );
        assert!(
            first.contains("|runtime-tools:"),
            "payload identity should include daemon runtime helper resolution: {first}"
        );
        assert_ne!(
            first, second,
            "payload identity should change when executable metadata changes"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn payload_version_for_executable_changes_with_runtime_helper_resolution() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("create tempdir");
        let executable = dir.path().join("ah-test-bin");
        std::fs::write(&executable, b"ah").expect("write executable fixture");

        let first_bin_dir = dir.path().join("first-bin");
        let second_bin_dir = dir.path().join("second-bin");
        std::fs::create_dir_all(&first_bin_dir).expect("create first bin dir");
        std::fs::create_dir_all(&second_bin_dir).expect("create second bin dir");
        for helper in [
            first_bin_dir.join("cloud-localds"),
            second_bin_dir.join("cloud-localds"),
        ] {
            std::fs::write(&helper, b"#!/bin/sh\nexit 0\n").expect("write helper");
            let mut perms = std::fs::metadata(&helper).expect("helper metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&helper, perms).expect("chmod helper");
        }

        let original_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &first_bin_dir);
        let first = payload_version_for_executable(&executable);
        std::env::set_var("PATH", &second_bin_dir);
        let second = payload_version_for_executable(&executable);
        match original_path {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }
        let first_helper = first_bin_dir
            .join("cloud-localds")
            .canonicalize()
            .expect("canonical first helper");
        let second_helper = second_bin_dir
            .join("cloud-localds")
            .canonicalize()
            .expect("canonical second helper");

        assert!(
            first.contains(&format!("cloud-localds={}", first_helper.display())),
            "first identity should record first helper path: {first}"
        );
        assert!(
            second.contains(&format!("cloud-localds={}", second_helper.display())),
            "second identity should record second helper path: {second}"
        );
        assert_ne!(
            first, second,
            "payload identity must change when daemon runtime helper resolution changes"
        );
    }
}
