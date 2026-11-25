// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The grant service: where `ah health` reads the desktop grants and asks for
//! them (GA8, HLTH-AREQ2; `specs/CLI/repo.md` § "The grant service (the
//! platform seam)" and § "One grant target: Agent Harbor").
//!
//! On macOS the grants belong to the daemon, not to the terminal that ran
//! `ah`: the daemon holds the Accessibility and Screen Recording grants of
//! Agent Harbor, so [`DaemonGrants`] reads them over the control socket and
//! asks the daemon to raise the prompt. Nothing here calls the OS grant APIs
//! for this purpose, so the answer is the same from tmux, a script or any
//! terminal. Elsewhere [`NotApplicableGrants`] answers that no such grant
//! exists.
//!
//! The reads never start a daemon: [`GrantService::read`] reports
//! `NotRunning` for a stopped one. Only the fix actions call
//! [`GrantService::start_daemon`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::desktop_input::{Grant, GrantSnapshot, RequestOutcome};
use async_trait::async_trait;

/// How long the daemon may take to answer a grant read before the check reports
/// it unreachable. The check runs on every `ah health`, so it stays short.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// What a read of the daemon's grants found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRead {
    /// The daemon answered with its snapshot.
    Snapshot(GrantSnapshot),
    /// No daemon is running (its PID file names no live instance).
    NotRunning,
    /// A daemon is running, but it did not answer; the reason is the detail.
    Unreachable(String),
    /// This platform has no such grants.
    NotApplicable,
}

impl GrantRead {
    /// The state of `grant`, or `None` when it is not known (no answer).
    pub fn state(&self, grant: Grant) -> Option<ah_core::desktop_input::GrantState> {
        match self {
            GrantRead::Snapshot(snapshot) => Some(match grant {
                Grant::Accessibility => snapshot.accessibility,
                Grant::ScreenRecording => snapshot.screen_recording,
            }),
            GrantRead::NotApplicable => Some(ah_core::desktop_input::GrantState::NotApplicable),
            GrantRead::NotRunning | GrantRead::Unreachable(_) => None,
        }
    }
}

/// Which build the running daemon is, against this `ah`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonBuild {
    /// No daemon is running.
    Stopped,
    /// The running daemon is this build (channel and checkout id match).
    Current,
    /// The running daemon is another build; the detail says how.
    Other(String),
}

/// The platform seam for the desktop grants. The checks and the fix actions
/// depend only on this trait; the OS calls happen behind it.
///
/// Implementations: [`DaemonGrants`] (macOS), [`NotApplicableGrants`] (Linux and
/// Windows), and, in debug builds, the scripted fake of `scripted_grants`.
#[async_trait]
pub trait GrantService: Send + Sync {
    /// Whether this platform has the desktop grants at all.
    fn applicable(&self) -> bool;

    /// Read the daemon's grants. Read-only: a stopped daemon is never started.
    async fn read(&self) -> GrantRead;

    /// Which build the running daemon is. Read-only.
    async fn daemon_build(&self) -> DaemonBuild;

    /// Make the daemon the one the grants belong to: start it from this build
    /// if none is running (on macOS through launchd), and on macOS hand a
    /// daemon launchd did not start over to one it did (DMI-AREQ1 decision
    /// D6). A no-op for a launchd-started daemon. Fix actions only.
    async fn start_daemon(&self) -> Result<(), String>;

    /// Stop the running daemon (SIGTERM, its graceful shutdown) and wait for it
    /// to exit. Fix actions only, and only after the operator agreed.
    async fn stop_daemon(&self) -> Result<(), String>;

    /// Whether the running daemon is one launchd did not start, on a platform
    /// where the daemon is started by launchd (DMI-AREQ1 decision D6). Asks
    /// launchd; changes nothing. `false` where it does not apply.
    async fn started_outside_launchd(&self) -> bool {
        false
    }

    /// Hand the running daemon over to a successor launchd starts, through
    /// the hot-upgrade hand-over, and wait until the successor serves. Fix
    /// actions only.
    async fn hand_over_to_launchd(&self) -> Result<(), String> {
        Err("the daemon is not started by launchd on this platform".to_string())
    }

    /// Ask the daemon to raise the OS prompt for `grant`.
    async fn request(&self, grant: Grant) -> Result<RequestOutcome, String>;

    /// Open the System Settings pane where `grant` is switched on.
    fn open_settings(&self, grant: Grant) -> Result<(), String>;
}

/// The System Settings address of a grant's pane (the documented
/// `x-apple.systempreferences` URLs).
pub fn settings_url(grant: Grant) -> &'static str {
    match grant {
        Grant::Accessibility => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        }
        Grant::ScreenRecording => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
    }
}

/// The grants of the daemon this host runs, over its control socket (macOS).
pub struct DaemonGrants {
    pid_file: PathBuf,
    control_sock: PathBuf,
}

impl DaemonGrants {
    /// The service for the daemon whose PID file and control socket are given.
    pub fn new(pid_file: PathBuf, control_sock: PathBuf) -> Self {
        Self {
            pid_file,
            control_sock,
        }
    }

    async fn snapshot_over_socket(&self) -> Result<GrantSnapshot, String> {
        let mut stream = ah_ipc::connect_trusted(&self.control_sock)
            .await
            .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
        let reply = ah_server::rpc::client::desktop_grants_on_stream(&mut stream).await?;
        if !reply.ok {
            return Err(String::from_utf8_lossy(&reply.error).into_owned());
        }
        serde_json::from_slice(&reply.grants_json)
            .map_err(|error| format!("the daemon's grant status does not decode: {error}"))
    }

    async fn connected(&self) -> Result<ah_ipc::BoxedIpcStream, String> {
        ah_ipc::connect_trusted(&self.control_sock)
            .await
            .map_err(|error| format!("cannot connect to the daemon: {error}"))
    }

    fn running(&self) -> bool {
        ah_server::pidfile::daemon_instance_running(&self.pid_file)
    }
}

#[async_trait]
impl GrantService for DaemonGrants {
    fn applicable(&self) -> bool {
        cfg!(target_os = "macos")
    }

    async fn read(&self) -> GrantRead {
        if !self.applicable() {
            return GrantRead::NotApplicable;
        }
        if !self.running() {
            return GrantRead::NotRunning;
        }
        match tokio::time::timeout(READ_TIMEOUT, self.snapshot_over_socket()).await {
            Ok(Ok(snapshot)) => GrantRead::Snapshot(snapshot),
            Ok(Err(detail)) => GrantRead::Unreachable(detail),
            Err(_) => GrantRead::Unreachable("the daemon did not answer in time".to_string()),
        }
    }

    async fn daemon_build(&self) -> DaemonBuild {
        if !self.running() {
            return DaemonBuild::Stopped;
        }
        let pid_file = ah_server::pidfile::read_pid_file_opt(&self.pid_file).ok().flatten();
        let daemon_identity = pid_file.and_then(|file| file.build);
        let client = ah_domain_types::BuildIdentity::current();
        match ah_server::client::describe_build_identity_mismatch(daemon_identity.as_ref(), &client)
        {
            None => DaemonBuild::Current,
            Some(detail) => DaemonBuild::Other(detail),
        }
    }

    async fn start_daemon(&self) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|error| format!("no own executable: {error}"))?;
        let mut opts = ah_server::client::EnsureDaemonOptions::new(
            self.pid_file.clone(),
            self.control_sock.clone(),
        );
        // The on-demand spawn's argv (`specs/Auto-Daemonization.md`
        // AD-AREQ7): the hidden `ah daemon serve --daemon-child`.
        opts.spawn_args = vec![
            exe.into_os_string(),
            "daemon".into(),
            "serve".into(),
            "--daemon-child".into(),
        ];
        opts.spawn_env = std::env::vars_os().collect();
        // A running daemon of another build is not replaced here: that is
        // `ah health fix-daemon`, which asks first. One launchd did not start
        // is handed over, so the request reaches the process the OS
        // attributes the grant to.
        opts.version_match = ah_server::client::PayloadVersionMatch::AllowAny;
        crate::daemon::launchd_start::ensure_daemon_running(opts)
            .await
            .map(|_stream| ())
            .map_err(|error| format!("{error:#}"))
    }

    async fn stop_daemon(&self) -> Result<(), String> {
        #[cfg(unix)]
        {
            let pid = ah_server::pidfile::read_pid_file_opt(&self.pid_file)
                .map_err(|error| format!("cannot read the daemon's PID file: {error:#}"))?
                .map(|file| file.pid)
                .ok_or_else(|| "no daemon PID file names a running daemon".to_string())?;
            // SAFETY: `kill` only sends a signal; the pid came from the daemon's
            // own PID file. SIGTERM starts the daemon's graceful shutdown.
            let sent = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            if sent != 0 {
                return Err(format!(
                    "cannot signal the daemon (pid {pid}): {}",
                    std::io::Error::last_os_error()
                ));
            }
            for _ in 0..75 {
                if !self.running() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(format!(
                "the daemon (pid {pid}) did not stop within 15 seconds"
            ))
        }
        #[cfg(not(unix))]
        {
            Err("stopping the daemon is implemented on Unix only".to_string())
        }
    }

    async fn started_outside_launchd(&self) -> bool {
        let Ok(Some(route)) = crate::daemon::launchd_start::launchd_route_for_this_process() else {
            return false;
        };
        let Some(pid) = ah_server::pidfile::read_pid_file_opt(&self.pid_file)
            .ok()
            .flatten()
            .map(|file| file.pid)
        else {
            return false;
        };
        route.job_pid() != Some(pid)
    }

    async fn hand_over_to_launchd(&self) -> Result<(), String> {
        let route = crate::daemon::launchd_start::launchd_route_for_this_process()
            .map_err(|error| format!("{error:#}"))?
            .ok_or_else(|| "the daemon is not started by launchd in this process".to_string())?;
        let pid = ah_server::pidfile::read_pid_file_opt(&self.pid_file)
            .map_err(|error| format!("cannot read the daemon's PID file: {error:#}"))?
            .map(|file| file.pid)
            .ok_or_else(|| "no daemon PID file names a running daemon".to_string())?;
        ah_server::launchd_start::hand_over(
            &route,
            &self.pid_file,
            pid,
            ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
        )
        .await
        .map(|_successor| ())
        .map_err(|error| format!("{error:#}"))
    }

    async fn request(&self, grant: Grant) -> Result<RequestOutcome, String> {
        let mut retried = false;
        let reply = loop {
            let serving = ah_server::pidfile::read_pid_file_opt(&self.pid_file)
                .ok()
                .flatten()
                .map(|file| file.pid);
            let mut stream = self.connected().await?;
            let reply = ah_server::rpc::client::desktop_request_grant_on_stream(
                &mut stream,
                1,
                grant.as_str(),
            )
            .await?;
            let error = String::from_utf8_lossy(&reply.error).into_owned();
            // A daemon launchd did not start hands over before it raises the
            // prompt (DMI-AREQ1 decision D6): wait for the successor and ask
            // it, once.
            let handing_over = !reply.ok
                && error.starts_with(&format!("{}:", ah_core::desktop_input::CODE_HANDING_OVER));
            match (handing_over, retried, serving) {
                (true, false, Some(predecessor)) => {
                    retried = true;
                    ah_server::launchd_start::wait_for_successor(
                        &self.pid_file,
                        predecessor,
                        ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
                    )
                    .await
                    .map_err(|error| format!("{error:#}"))?;
                }
                _ if !reply.ok => return Err(error),
                _ => break reply,
            }
        };
        let name = String::from_utf8_lossy(&reply.outcome).into_owned();
        RequestOutcome::parse(&name)
            .ok_or_else(|| format!("the daemon answered an unknown outcome `{name}`"))
    }

    fn open_settings(&self, grant: Grant) -> Result<(), String> {
        if !self.applicable() {
            return Err("System Settings is available on macOS only".to_string());
        }
        let status = std::process::Command::new("open")
            .arg(settings_url(grant))
            .status()
            .map_err(|error| format!("cannot open System Settings: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("`open` exited with {status}"))
        }
    }
}

/// The service on a platform with no desktop grants (Linux and Windows).
pub struct NotApplicableGrants;

#[async_trait]
impl GrantService for NotApplicableGrants {
    fn applicable(&self) -> bool {
        false
    }

    async fn read(&self) -> GrantRead {
        GrantRead::NotApplicable
    }

    async fn daemon_build(&self) -> DaemonBuild {
        DaemonBuild::Stopped
    }

    async fn start_daemon(&self) -> Result<(), String> {
        Err("this platform has no desktop grant daemon".to_string())
    }

    async fn stop_daemon(&self) -> Result<(), String> {
        Err("this platform has no desktop grant daemon".to_string())
    }

    async fn request(&self, _grant: Grant) -> Result<RequestOutcome, String> {
        Ok(RequestOutcome::NotApplicable)
    }

    fn open_settings(&self, _grant: Grant) -> Result<(), String> {
        Err("this platform has no desktop grants".to_string())
    }
}

/// The grant service this process uses: the scripted fake when a debug build
/// is pointed at a script (see `scripted_grants`), else the platform's.
pub fn grant_service_for_process(pid_file: &Path, control_sock: &Path) -> Arc<dyn GrantService> {
    #[cfg(debug_assertions)]
    {
        if let Some(script) = super::scripted_grants::script_path_from_env() {
            match super::scripted_grants::ScriptedGrants::from_file(&script) {
                Ok(fake) => return Arc::new(fake),
                Err(error) => {
                    eprintln!("AH_TEST_HEALTH_FAKE_GRANTS: {error}");
                    std::process::exit(2);
                }
            }
        }
    }
    if cfg!(target_os = "macos") {
        Arc::new(DaemonGrants::new(
            pid_file.to_path_buf(),
            control_sock.to_path_buf(),
        ))
    } else {
        Arc::new(NotApplicableGrants)
    }
}
