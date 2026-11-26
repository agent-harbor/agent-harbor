// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! On macOS the daemon is started by launchd, never as a child of the process
//! that needs it (DMI-AREQ1 decision D6).
//!
//! `specs/Computer-Use/Computer-Use.md` § "Which process holds the grant
//! (decision D6, operator 2026-11-12)": the process that calls the
//! accessibility, input and capture APIs must have an identity the OS does not
//! attribute to the caller's terminal or to `tmux`. That is the daemon launchd
//! starts from Agent Harbor's registered LaunchAgent, the startup-service
//! registration of `ah server autostart` (Auto-Daemonization.md M8). So:
//!
//! * **Cold start.** Every start of the daemon on macOS goes to launchd: the
//!   production spawner of [`crate::client`] (which `ensure_daemon_running`
//!   and the session recorder's `spawn_daemon_for_session_tree` use, and with
//!   them the `ah` CLI, the background process and every other client) asks
//!   [`LaunchdRoute::start`] instead of forking. A launchd refusal is an error;
//!   nothing falls back to a child process.
//! * **Hand-over before a desktop request.** A daemon that launchd did not
//!   start (one an older build spawned) answers its first desktop request or
//!   grant request by asking launchd for a successor ([`LaunchdIdentity`]) and
//!   refusing that one request with the retry hint
//!   `ah_core::desktop_input::CODE_HANDING_OVER`. The successor takes over
//!   through the hot-upgrade hand-over of `specs/Daemon-Hot-Upgrades.md`, and
//!   the client waits for it and sends the request again once
//!   ([`desktop_request_with_handover`]). The client itself never runs
//!   `launchctl` for this, so an agent's `ah` inside its macOS sandbox (which
//!   denies Mach lookups, process execution outside its allowances and writes
//!   to the user's `Library`, `crates/ah-cli/src/sandbox.rs`
//!   `create_macos_sandbox`) needs nothing more than the control socket it
//!   already reaches. A hand-over that fails is refused with
//!   `CODE_HANDOVER_FAILED`, which names what to check.
//!
//! # The launchd request
//!
//! The registered LaunchAgent runs `ah server start --no-access-point-loop
//! --at-startup`. At login, `--at-startup` makes it exit 0 unless the user
//! turned "run at startup" on (`daemon.autostart`). A start asked for here
//! must run whatever that setting says, and a successor must know whose PID
//! file to take over. launchd passes nothing per start, so the asker writes a
//! [`LaunchdStartRequest`] beside the daemon's PID file before it asks launchd,
//! and the started service consumes it ([`take_launchd_request`],
//! [`predecessor_to_take_over`]). A request counts for [`REQUEST_FRESH_FOR`]
//! after it was written and for one start.
//!
//! # The seam
//!
//! [`LaunchdRoute`] drives launchd through `ah_core::resident`'s
//! [`AutostartEngine`]: its command runner (`launchctl print`, `bootstrap`,
//! `kickstart`) and its paths (the plist location) are injected. Tests build a
//! route with a fake launchd that starts the plist's program as a process of
//! its own, the way launchd does. Production builds a route only through
//! [`LaunchdRoute::for_this_process`], which reads no input that selects a
//! fake. Under the test harness (`NEXTEST`, `AH_TEST_HARNESS`) it builds none,
//! so no test process reaches the user's real launchd domain and daemons
//! started by tests start as before; that rule can only turn launchd off,
//! never make a daemon report input it did not perform.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::control_plane_wire::DesktopResponse;
use ah_core::desktop_input::{CODE_HANDING_OVER, CODE_HANDOVER_FAILED, DesktopOp};
use ah_core::resident::DAEMON_APP;
use ah_core::resident::autostart::{
    AutostartEngine, AutostartPaths, AutostartPlatform, AutostartSpec, CommandRunner,
    SystemCommandRunner,
};
use ah_ipc::BoxedIpcStream;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::client::{DaemonSpawner, EnsureDaemonOptions};
use crate::desktop_input::{DesktopRefusal, LaunchIdentity};
use crate::pidfile::{is_pid_alive, is_zombie, read_pid_file_opt};

/// How long a [`LaunchdStartRequest`] is honoured after it was written: the
/// client's own discovery budget, after which the asker has given up.
pub const REQUEST_FRESH_FOR: Duration = crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;

/// How often a wait for the successor looks at the PID file.
const SUCCESSOR_POLL: Duration = Duration::from_millis(100);

/// What the process that asked launchd for a start wants the started service
/// to do. Written next to the daemon's PID file ([`launchd_request_path`]),
/// read and removed by the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchdStartRequest {
    /// When the request was written (Unix milliseconds).
    pub requested_at_ms: i64,
    /// The daemon to take over, when the start is a hand-over: the pid its PID
    /// file names. `None` for a cold start.
    #[serde(default)]
    pub predecessor_pid: Option<u32>,
}

/// Where the request for the daemon of `pid_file` lives:
/// `<pid file>.launchd-request`.
pub fn launchd_request_path(pid_file: &Path) -> PathBuf {
    crate::private_request::sibling_path(pid_file, ".launchd-request")
}

fn now_ms() -> i64 {
    crate::private_request::now_ms()
}

/// Write the request atomically, readable by its owner only
/// ([`crate::private_request::write_private_file`]): the directory of the PID
/// file is the daemon's own.
fn write_launchd_request(pid_file: &Path, predecessor_pid: Option<u32>) -> Result<()> {
    let request = LaunchdStartRequest {
        requested_at_ms: now_ms(),
        predecessor_pid,
    };
    let body = serde_json::to_vec(&request).context("encoding the launchd start request")?;
    crate::private_request::write_private_file(&launchd_request_path(pid_file), &body, false)
        .context("writing the launchd start request")
}

/// Read and remove the request for the daemon of `pid_file`. `None` when there
/// is none, it is not this user's own private file
/// ([`crate::private_request::read_own_private_file`]), it does not decode, or
/// it is older than [`REQUEST_FRESH_FOR`] (a request left by a start that
/// failed must not change what a later login start does). Removing it first
/// makes each request count for one start.
pub fn take_launchd_request(pid_file: &Path) -> Option<LaunchdStartRequest> {
    crate::private_request::take_fresh_request(
        &launchd_request_path(pid_file),
        REQUEST_FRESH_FOR,
        |request: &LaunchdStartRequest| request.requested_at_ms,
        "launchd start request",
    )
}

/// The pid a launchd-started service takes over, if `request` is a hand-over
/// and its predecessor still owns `pid_file` and is alive. A predecessor that
/// is gone or was replaced meanwhile is not taken over: the service then starts
/// as a cold start would.
pub fn predecessor_to_take_over(pid_file: &Path, request: &LaunchdStartRequest) -> Option<u32> {
    let predecessor = request.predecessor_pid?;
    let current = read_pid_file_opt(pid_file).ok().flatten()?;
    (current.pid == predecessor && is_pid_alive(predecessor)).then_some(predecessor)
}

pub use ah_core::resident::autostart::{launchd_route_applies, launchd_route_applies_here};

/// The launchd the daemon is started through: the per-user LaunchAgent of the
/// daemon ([`DAEMON_APP`]), driven by an [`AutostartEngine`] over an injected
/// command runner and plist location.
pub struct LaunchdRoute {
    paths: AutostartPaths,
    runner: Arc<dyn CommandRunner + Send + Sync>,
    uid: Option<u32>,
    registration: Option<AutostartSpec>,
    sandboxed: fn() -> bool,
}

/// Whether this process runs inside a sandbox (an agent's Seatbelt profile).
fn this_process_is_sandboxed() -> bool {
    matches!(
        ah_ipc::this_process_sandbox_attestation(),
        ah_ipc::SandboxAttestation::Sandboxed(_)
    )
}

impl LaunchdRoute {
    /// A route over `runner` (which answers `launchctl`) and `paths` (whose
    /// home holds `Library/LaunchAgents`). `registration` is the LaunchAgent
    /// to write when none is registered (the `ah` CLI knows it); without it
    /// the registration on disk is started as it is.
    pub fn new(
        paths: AutostartPaths,
        runner: Arc<dyn CommandRunner + Send + Sync>,
        registration: Option<AutostartSpec>,
    ) -> Self {
        Self {
            paths,
            runner,
            uid: None,
            registration,
            sandboxed: this_process_is_sandboxed,
        }
    }

    /// The check of whether this process is sandboxed, replaced by a test.
    #[doc(hidden)]
    #[must_use]
    pub fn with_sandbox_check(mut self, sandboxed: fn() -> bool) -> Self {
        self.sandboxed = sandboxed;
        self
    }

    /// The route of this process: on macOS outside the test harness, launchd
    /// of the real user's `gui/<uid>` domain; `None` elsewhere (Linux and
    /// Windows keep the detached spawn).
    ///
    /// # Errors
    /// On macOS, the real user's home cannot be resolved.
    pub fn for_this_process(registration: Option<AutostartSpec>) -> Result<Option<Self>> {
        if !launchd_route_applies_here() {
            return Ok(None);
        }
        let paths = AutostartPaths::from_env()
            .context("resolving the per-user LaunchAgents directory of the real user")?;
        Ok(Some(Self::new(
            paths,
            Arc::new(SystemCommandRunner),
            registration,
        )))
    }

    /// The uid whose `gui/<uid>` domain is addressed (the current one by
    /// default).
    #[must_use]
    pub fn with_uid(mut self, uid: u32) -> Self {
        self.uid = Some(uid);
        self
    }

    fn engine(&self) -> AutostartEngine<'_> {
        let runner: &dyn CommandRunner = &*self.runner;
        let engine = AutostartEngine::new(
            AutostartPlatform::Macos,
            self.paths.clone(),
            DAEMON_APP,
            runner,
        );
        match self.uid {
            Some(uid) => engine.with_uid(uid),
            None => engine,
        }
    }

    /// The plist launchd loads the daemon from.
    pub fn plist_path(&self) -> PathBuf {
        self.paths.macos_plist_path(&DAEMON_APP)
    }

    /// The pid launchd runs the daemon's job as, by launchd's own answer.
    pub fn job_pid(&self) -> Option<u32> {
        self.engine().macos_job_pid()
    }

    /// Ask launchd to start the daemon of `pid_file`: write the request (a
    /// hand-over from `predecessor_pid`, or a cold start), then register (when
    /// this route knows the registration), load and kickstart the LaunchAgent.
    /// Returns once launchd accepted the start; the caller waits for the
    /// daemon.
    ///
    /// # Errors
    /// The request cannot be written, or launchd refused a step. The message
    /// says what to check; the daemon is not started any other way.
    pub fn start(&self, pid_file: &Path, predecessor_pid: Option<u32>) -> Result<()> {
        // An agent's sandbox denies Mach lookups, process execution outside
        // its allowances and writes to the user's `Library`
        // (`crates/ah-cli/src/sandbox.rs`, `create_macos_sandbox`), so launchd
        // cannot be asked from there. Refuse before running anything, and name
        // what the operator does instead. (Inside a session the recorder,
        // outside the sandbox, normally starts the daemon; a desktop request
        // never needs this, the daemon hands itself over.)
        if (self.sandboxed)() {
            bail!(
                "this process runs inside a sandbox (an agent session), where launchd cannot \
                 be asked to start the Agent Harbor daemon, so nothing was started; start it \
                 outside the sandbox: run the same `ah` command in a terminal outside the \
                 agent session, or turn on run at startup with `ah server autostart enable`"
            );
        }
        write_launchd_request(pid_file, predecessor_pid)?;
        info!(
            plist = %self.plist_path().display(),
            ?predecessor_pid,
            "asking launchd to start the Agent Harbor daemon"
        );
        let engine = self.engine();
        let started = match &self.registration {
            Some(spec) => engine.macos_start_now(spec),
            None => engine.macos_start_registered(),
        };
        if let Err(error) = started {
            let _ = std::fs::remove_file(launchd_request_path(pid_file));
            return Err(anyhow!(error)).context(format!(
                "launchd could not start the Agent Harbor daemon from {} (on macOS the daemon is \
                 started by launchd only, never as a child of another process, so nothing else \
                 was tried). Check `ah server autostart status` and `launchctl print gui/<uid>/{}`, \
                 then try again",
                self.plist_path().display(),
                DAEMON_APP.app_id,
            ));
        }
        Ok(())
    }
}

/// The daemon spawner of a launchd route: a cold start asks launchd.
pub struct LaunchdSpawner<'a> {
    route: &'a LaunchdRoute,
}

impl<'a> LaunchdSpawner<'a> {
    pub fn new(route: &'a LaunchdRoute) -> Self {
        Self { route }
    }
}

impl DaemonSpawner for LaunchdSpawner<'_> {
    fn start_daemon(&self, opts: &EnsureDaemonOptions) -> Result<()> {
        self.route.start(&opts.pid_file_path, None)
    }
}

fn live(pid: u32) -> bool {
    is_pid_alive(pid) && !is_zombie(pid)
}

/// Wait until the PID file of `pid_file` names a live daemon other than
/// `predecessor`: the successor has taken over. Needs only the PID file, so it
/// works from inside a sandbox.
///
/// # Errors
/// No successor within `timeout`; the message carries the hand-over record.
pub async fn wait_for_successor(
    pid_file: &Path,
    predecessor: u32,
    timeout: Duration,
) -> Result<u32> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(Some(current)) = read_pid_file_opt(pid_file) {
            if current.pid != predecessor && live(current.pid) {
                return Ok(current.pid);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "no successor of the Agent Harbor daemon (pid {predecessor}) took over within \
                 {timeout:?}; the hand-over record {} and the daemon log say where it stopped",
                {
                    let mut record = pid_file.as_os_str().to_os_string();
                    record.push(".handover");
                    PathBuf::from(record).display().to_string()
                }
            );
        }
        tokio::time::sleep(SUCCESSOR_POLL).await;
    }
}

/// Hand the daemon `predecessor` of `pid_file` over to a successor launchd
/// starts, and wait until the successor serves (its pid is launchd's job).
///
/// # Errors
/// launchd refused the start, or no successor took over within `timeout`.
pub async fn hand_over(
    route: &LaunchdRoute,
    pid_file: &Path,
    predecessor: u32,
    timeout: Duration,
) -> Result<u32> {
    route.start(pid_file, Some(predecessor))?;
    let successor = wait_for_successor(pid_file, predecessor, timeout).await?;
    if route.job_pid() != Some(successor) {
        bail!(
            "the daemon that took over (pid {successor}) is not the job launchd started; \
             check `launchctl print gui/<uid>/{}`",
            DAEMON_APP.app_id
        );
    }
    info!(predecessor, successor, "a launchd-started daemon took over");
    Ok(successor)
}

/// The daemon side of the hand-over before a desktop request: answers whether
/// this daemon may serve a desktop request now (launchd started it), and asks
/// launchd for a successor once when it may not.
pub struct LaunchdIdentity {
    route: LaunchdRoute,
    pid_file: PathBuf,
    own_pid: u32,
    /// When this daemon last asked launchd for a successor that launchd
    /// accepted. `None`: it has not asked, or the last ask failed.
    asked_at: Mutex<Option<Instant>>,
    /// How long an accepted ask stands before a later request may ask again
    /// ([`REQUEST_FRESH_FOR`]: after that the request file is stale and no
    /// successor will take over from it).
    ask_again_after: Duration,
    /// The program this daemon runs as: its executable, or for a preserved
    /// copy run after an in-place hand-over the bundle path it stands in for
    /// (`crate::exec_handover::program_path`). A program that is not an app
    /// bundle's daemon binary cannot hold the grants.
    program: Option<PathBuf>,
}

impl LaunchdIdentity {
    /// The check for the daemon of `pid_file`, running as this process.
    pub fn new(route: LaunchdRoute, pid_file: PathBuf) -> Self {
        Self {
            route,
            pid_file,
            own_pid: std::process::id(),
            asked_at: Mutex::new(None),
            program: own_program(),
            ask_again_after: REQUEST_FRESH_FOR,
        }
    }

    /// The check with another wait before a repeated ask, for a test.
    #[doc(hidden)]
    #[must_use]
    pub fn with_ask_again_after(mut self, after: Duration) -> Self {
        self.ask_again_after = after;
        self
    }
}

/// The program this process runs as: the in-place hand-over's program path
/// (which names the bundle a preserved copy stands in for), else its own
/// executable.
fn own_program() -> Option<PathBuf> {
    #[cfg(unix)]
    if let Some(program) = crate::exec_handover::program_path() {
        return Some(program);
    }
    std::env::current_exe().ok()
}

/// The refusal of a daemon whose program is not an app bundle's daemon binary
/// (the operator's decision of 2026-11-21: on a Mac without the Agent Harbor
/// app bundle the daemon runs a Nix-store or activation-store build, started
/// by launchd all the same, and that build cannot hold the grants).
pub fn app_bundle_required_refusal(program: Option<&Path>) -> Option<DesktopRefusal> {
    if program.is_some_and(ah_core::resident::autostart::is_app_bundle_daemon_binary) {
        return None;
    }
    Some(DesktopRefusal::new(
        ah_core::desktop_input::CODE_APP_BUNDLE_REQUIRED,
        format!(
            "the Agent Harbor daemon runs {}, which is not the Agent Harbor app bundle's daemon \
             binary, and the macOS Accessibility and Screen Recording permissions can only be \
             given to the signed app bundle; install the Agent Harbor app bundle (\"{}\" in \
             Applications), then run any `ah` command so the daemon is started from it, and \
             retry; nothing was performed",
            program.map_or_else(
                || "an unknown program".to_string(),
                |p| p.display().to_string()
            ),
            ah_core::resident::autostart::MACOS_APP_BUNDLE_NAME
        ),
    ))
}

impl LaunchdIdentity {
    /// The same check, as if this daemon ran `program` (a test names the
    /// program its fake daemon stands for).
    #[must_use]
    pub fn with_program(mut self, program: Option<PathBuf>) -> Self {
        self.program = program;
        self
    }
}

impl LaunchIdentity for LaunchdIdentity {
    fn app_bundle_required(&self) -> Option<DesktopRefusal> {
        app_bundle_required_refusal(self.program.as_deref())
    }

    fn ready(&self) -> Result<(), DesktopRefusal> {
        if self.route.job_pid() == Some(self.own_pid) {
            // launchd's job, but the grants follow the app bundle: a daemon of
            // another build is refused with the operator's action.
            return match self.app_bundle_required() {
                Some(refusal) => Err(refusal),
                None => Ok(()),
            };
        }
        // One ask per hand-over: requests while the successor starts and this
        // daemon drains get the same retry hint without asking launchd again.
        // The lock is held across the ask so concurrent requests cannot ask
        // twice. Once an accepted ask is older than the request it wrote can
        // be honoured, no successor will come from it, so a later request asks
        // again rather than this daemon refusing desktop requests for good.
        let mut asked_at = self.asked_at.lock().unwrap_or_else(|poison| poison.into_inner());
        if asked_at.is_some_and(|at| at.elapsed() < self.ask_again_after) {
            return Err(DesktopRefusal::new(
                CODE_HANDING_OVER,
                "the Agent Harbor daemon is handing over to one launchd starts; retry",
            ));
        }
        match self.route.start(&self.pid_file, Some(self.own_pid)) {
            Ok(()) => {
                *asked_at = Some(Instant::now());
                info!(
                    pid = self.own_pid,
                    "this daemon was not started by launchd; asked launchd for a successor before a desktop request"
                );
                Err(DesktopRefusal::new(
                    CODE_HANDING_OVER,
                    "the Agent Harbor daemon is handing over to one launchd starts; retry",
                ))
            }
            Err(error) => {
                // A later request may try again.
                *asked_at = None;
                Err(DesktopRefusal::new(
                    CODE_HANDOVER_FAILED,
                    format!(
                        "the Agent Harbor daemon was not started by launchd and could not be \
                         handed over to one that is ({error:#}); nothing was performed"
                    ),
                ))
            }
        }
    }
}

/// Send one desktop request to the daemon, and when it answers with the
/// hand-over retry hint, wait for the launchd-started successor and send it
/// again, once. `ensure` connects to the daemon (`ensure_daemon_running` in
/// production, with whatever start route the caller uses).
///
/// # Errors
/// The daemon cannot be reached, the request cannot be sent, or the
/// successor did not take over within `opts.overall_timeout`.
pub async fn desktop_request_with_handover<F, Fut>(
    opts: &EnsureDaemonOptions,
    ensure: F,
    session_id: &str,
    capability: &str,
    op: &DesktopOp,
) -> Result<DesktopResponse>
where
    F: Fn(EnsureDaemonOptions) -> Fut,
    Fut: Future<Output = Result<BoxedIpcStream>>,
{
    let mut retried = false;
    loop {
        let mut stream = ensure(opts.clone()).await?;
        // The daemon this stream reached: the one the PID file names now.
        let serving = read_pid_file_opt(&opts.pid_file_path).ok().flatten().map(|pf| pf.pid);
        let response =
            crate::rpc::client::desktop_on_stream(&mut stream, 1, session_id, capability, op)
                .await
                .map_err(|error| anyhow!("the desktop request was not answered ({error})"))?;
        if response.ok || response.code != CODE_HANDING_OVER.as_bytes() || retried {
            return Ok(response);
        }
        drop(stream);
        retried = true;
        let predecessor =
            serving.context("the daemon is handing over but publishes no PID file")?;
        wait_for_successor(&opts.pid_file_path, predecessor, opts.overall_timeout)
            .await
            .context("the Agent Harbor daemon was handing over to a launchd-started one")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid_file_in(dir: &Path) -> PathBuf {
        dir.join("server.pid")
    }

    /// A request is consumed by the first reader, and the path sits beside the
    /// PID file so it shares the daemon's own directory.
    #[test]
    fn a_launchd_request_is_read_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        assert_eq!(
            launchd_request_path(&pid_file),
            dir.path().join("server.pid.launchd-request")
        );
        write_launchd_request(&pid_file, Some(42)).expect("write the request");
        let request = take_launchd_request(&pid_file).expect("a fresh request is honoured");
        assert_eq!(request.predecessor_pid, Some(42));
        assert!(
            take_launchd_request(&pid_file).is_none(),
            "a request counts for one start"
        );
    }

    /// A request older than the client's discovery budget is dropped, so a
    /// failed start does not make the next login start ignore "run at
    /// startup".
    #[test]
    fn a_stale_launchd_request_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let stale = LaunchdStartRequest {
            requested_at_ms: now_ms() - REQUEST_FRESH_FOR.as_millis() as i64 - 1_000,
            predecessor_pid: None,
        };
        std::fs::write(
            launchd_request_path(&pid_file),
            serde_json::to_vec(&stale).expect("encode"),
        )
        .expect("write");
        assert!(take_launchd_request(&pid_file).is_none());
        assert!(
            !launchd_request_path(&pid_file).exists(),
            "a stale request is removed too"
        );
    }

    /// Only this user's own private request file is honoured: one another
    /// user could have written (group or world access), or a symlink planted
    /// in its place, is ignored and removed, so it cannot make a login start
    /// ignore "run at startup" or take over a running daemon.
    #[cfg(unix)]
    #[test]
    fn a_launchd_request_this_user_did_not_write_privately_is_ignored() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let path = launchd_request_path(&pid_file);
        let fresh = serde_json::to_vec(&LaunchdStartRequest {
            requested_at_ms: now_ms(),
            predecessor_pid: Some(42),
        })
        .expect("encode");

        // The writer leaves an owner-only file.
        write_launchd_request(&pid_file, Some(42)).expect("write the request");
        let mode = std::fs::metadata(&path).expect("request").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the request is owner-only: {mode:o}");
        assert!(take_launchd_request(&pid_file).is_some());

        for loose in [0o620, 0o604, 0o644, 0o666] {
            std::fs::write(&path, &fresh).expect("write");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(loose)).expect("chmod");
            assert!(
                take_launchd_request(&pid_file).is_none(),
                "a request with mode {loose:o} was honoured"
            );
            assert!(!path.exists(), "an ignored request is removed ({loose:o})");
        }

        let elsewhere = dir.path().join("planted");
        std::fs::write(&elsewhere, &fresh).expect("write");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
        std::os::unix::fs::symlink(&elsewhere, &path).expect("symlink");
        assert!(
            take_launchd_request(&pid_file).is_none(),
            "a symlinked request was honoured"
        );
        assert!(
            path.symlink_metadata().is_err(),
            "the planted link is removed"
        );
        assert!(elsewhere.exists(), "the link's target is left alone");
    }

    /// Answers `launchctl` as launchd does for a job it accepts but never
    /// runs: `print` finds nothing, `bootstrap` and `kickstart` succeed.
    #[derive(Default)]
    struct AcceptingLaunchd {
        starts: std::sync::Mutex<usize>,
    }

    impl CommandRunner for AcceptingLaunchd {
        fn capture(
            &self,
            command: &ah_core::resident::autostart::CommandSpec,
        ) -> anyhow::Result<ah_core::resident::autostart::CommandOutput> {
            let verb = command.args.first().map(String::as_str);
            if verb == Some("kickstart") {
                *self.starts.lock().expect("starts") += 1;
            }
            Ok(ah_core::resident::autostart::CommandOutput {
                code: Some(if verb == Some("print") { 113 } else { 0 }),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    /// Answers `launchctl print` as launchd does for a running job whose pid
    /// is this process.
    struct RunningJobLaunchd;

    impl CommandRunner for RunningJobLaunchd {
        fn capture(
            &self,
            _command: &ah_core::resident::autostart::CommandSpec,
        ) -> anyhow::Result<ah_core::resident::autostart::CommandOutput> {
            Ok(ah_core::resident::autostart::CommandOutput {
                code: Some(0),
                stdout: format!(
                    "gui/501/com.agent-harbor.daemon = {{\n\tstate = running\n\tpid = {}\n}}\n",
                    std::process::id()
                ),
                stderr: String::new(),
            })
        }
    }

    /// The operator's decision of 2026-11-21: launchd's own job serves a
    /// desktop request only when it runs the app bundle's daemon binary. A
    /// daemon of another build (a Mac without the app bundle) is refused with
    /// `app-bundle-required`, whose message names the operator's action, and
    /// the grant status carries the same refusal.
    #[test]
    fn launchds_job_of_a_non_bundle_build_is_refused_naming_the_app_bundle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner: Arc<dyn CommandRunner + Send + Sync> = Arc::new(RunningJobLaunchd);
        let route = || {
            LaunchdRoute::new(
                AutostartPaths::for_test(dir.path().join("home"), None),
                runner.clone(),
                None,
            )
            .with_sandbox_check(|| false)
        };
        let nix = LaunchdIdentity::new(route(), pid_file_in(dir.path()))
            .with_program(Some(PathBuf::from("/nix/store/abc-agent-harbor/bin/ah")));
        let refusal = nix.ready().expect_err("a non-bundle build");
        assert_eq!(
            refusal.code,
            ah_core::desktop_input::CODE_APP_BUNDLE_REQUIRED
        );
        assert!(
            refusal.message.contains("install the Agent Harbor app bundle"),
            "{}",
            refusal.message
        );
        assert!(nix.app_bundle_required().is_some());
        let bundle = LaunchdIdentity::new(route(), pid_file_in(dir.path())).with_program(Some(
            PathBuf::from("/Applications/Agent Harbor.app/Contents/Resources/cli/ah"),
        ));
        bundle.ready().expect("the bundle's daemon serves");
        assert!(bundle.app_bundle_required().is_none());
    }

    /// A daemon launchd did not start asks launchd for a successor once per
    /// hand-over: further requests get the retry hint without another ask.
    /// When no successor took over within the request's lifetime, a later
    /// request asks again instead of the daemon refusing desktop requests
    /// for good.
    #[test]
    fn a_hand_over_is_asked_once_and_again_only_after_its_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let launchd = Arc::new(AcceptingLaunchd::default());
        let runner: Arc<dyn CommandRunner + Send + Sync> = launchd.clone();
        let registration = AutostartSpec::new(DAEMON_APP, "/bin/sh").with_args(["-c", "exit 0"]);
        let route = || {
            LaunchdRoute::new(
                AutostartPaths::for_test(dir.path().join("home"), None),
                runner.clone(),
                Some(registration.clone()),
            )
            .with_sandbox_check(|| false)
        };
        let starts = || *launchd.starts.lock().expect("starts");

        let identity = LaunchdIdentity::new(route(), pid_file_in(dir.path()));
        for attempt in 0..3 {
            let refusal = identity.ready().expect_err("not launchd's job");
            assert_eq!(refusal.code, CODE_HANDING_OVER, "attempt {attempt}");
        }
        assert_eq!(starts(), 1, "one ask for one hand-over");

        let identity = LaunchdIdentity::new(route(), pid_file_in(dir.path()))
            .with_ask_again_after(Duration::ZERO);
        let before = starts();
        for _ in 0..2 {
            assert_eq!(
                identity.ready().expect_err("not launchd's job").code,
                CODE_HANDING_OVER
            );
        }
        assert_eq!(
            starts() - before,
            2,
            "an ask whose budget is spent is made again"
        );
    }

    /// A hand-over request names a predecessor that is taken over only while
    /// it still owns the PID file and lives.
    #[test]
    fn only_a_live_owner_of_the_pid_file_is_taken_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let me = std::process::id();
        let request = LaunchdStartRequest {
            requested_at_ms: now_ms(),
            predecessor_pid: Some(me),
        };
        assert_eq!(
            predecessor_to_take_over(&pid_file, &request),
            None,
            "no PID file"
        );
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: me,
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: dir.path().join("control.sock"),
                rest: None,
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
                database: None,
                build: None,
                commit: None,
                log_file: None,
                ..Default::default()
            },
        )
        .expect("write PID file");
        assert_eq!(predecessor_to_take_over(&pid_file, &request), Some(me));
        let other = LaunchdStartRequest {
            predecessor_pid: Some(me.wrapping_add(1)),
            ..request.clone()
        };
        assert_eq!(predecessor_to_take_over(&pid_file, &other), None);
        let cold = LaunchdStartRequest {
            predecessor_pid: None,
            ..request
        };
        assert_eq!(
            predecessor_to_take_over(&pid_file, &cold),
            None,
            "a cold start"
        );
    }

    /// Production starts the daemon through launchd on macOS only, and never
    /// under the test harness, so no test touches the real user's launchd
    /// domain.
    #[test]
    fn the_launchd_route_applies_on_macos_outside_the_test_harness() {
        assert!(launchd_route_applies(true, false));
        assert!(!launchd_route_applies(true, true));
        assert!(!launchd_route_applies(false, false));
        assert!(!launchd_route_applies(false, true));
        // This process runs under the harness: whatever the host, it gets no
        // production route.
        assert!(LaunchdRoute::for_this_process(None).expect("route selection").is_none());
    }
}
