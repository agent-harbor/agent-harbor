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

pub use ah_daemon::pidfile::{
    DaemonPidFile, RestEndpoint, default_webui_pid_shim_path, is_pid_alive, read_pid_file,
    read_pid_file_opt, write_pid_file_atomic, write_webui_pid_shim,
};

pub mod activate;
pub mod footprint;
pub mod runtime;
pub mod serve;
pub mod status;
pub mod upgrade;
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
pub fn payload_version_for_executable(executable: &Path) -> String {
    let base = crate::version::version_string();
    let Ok(metadata) = std::fs::metadata(executable) else {
        return base;
    };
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
    pub async fn run(self, json: bool) -> Result<()> {
        match self.command {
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
    ah_daemon::paths::default_pid_file_path()
}

/// SC2 (B) discovery helper: prefer the new `server.pid` location;
/// fall back to the legacy `daemon.pid` location when only that
/// exists. Either path is honored via `AH_DAEMON_PID_FILE` so test
/// setups (and the auto-daemonization spawner that forwards env vars
/// from caller to child) keep working unchanged.
pub fn resolve_active_pid_file_path() -> PathBuf {
    if let Ok(p) = std::env::var("AH_DAEMON_PID_FILE") {
        return PathBuf::from(p);
    }
    let new_path = ah_daemon::paths::default_pid_file_path();
    if new_path.exists() {
        return new_path;
    }
    let legacy = ah_daemon::paths::legacy_default_pid_file_path();
    if legacy.exists() {
        return legacy;
    }
    new_path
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
        assert_ne!(
            first, second,
            "payload identity should change when executable metadata changes"
        );
    }
}
