// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI-side daemon discovery and on-demand spawn helper.
//!
//! Implements the discovery sequence documented in
//! `Auto-Daemonization.md` §_Discovery sequence (CLI side)_:
//!
//! 1. Read PID file. On parse error or missing → spawn.
//! 2. `kill(pid, 0)` to verify liveness. On dead → spawn (with stale flag).
//! 3. Connect to `control_sock`. On `Ok(stream)` → return.
//! 4. On `ECONNREFUSED` / `ENOENT` for a live PID → terminate that
//!    unreachable daemon, unlink stale discovery files, spawn, retry.
//! 5. After spawn, poll for the PID file and a connectable socket up to
//!    `overall_timeout`. Return the connected stream on success.
//!
//! Every connect refuses a control socket whose listener is not attested to
//! run outside every sandbox below this process
//! (`ah_ipc::PeerProcess::trusted_listener`): a sandboxed agent that bound
//! the path would otherwise receive this client's requests and answer them.
//! The refusal is `PermissionDenied`, which is neither retried nor treated as
//! a missing daemon.
//!
//! Behavior parity target: the probe-then-respawn-once retry loop in
//! `crates/ah-cli/src/acp.rs:forward_uds`.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::BuildIdentity;
use ah_ipc::{BoxedIpcStream, ReadinessChannel, ReadinessError, ReadinessWaiter};
use anyhow::{Context, Result, anyhow, bail};
use fs2::FileExt;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::current_build::{
    CurrentBuild, CurrentLookup, RUNTIME_ROOT_ENV, Replacement, decide_replacement,
    payload_version_without_binary, runs_this_package,
};
use crate::pidfile::{
    daemon_instance_running, is_lock_contention, is_pid_alive, is_zombie, read_pid_file_opt,
};

/// Environment variable that, when set to a truthy value, forces tests to
/// use an in-process daemon entry instead of fork+exec. Generalized from
/// the prior `AH_ACP_TEST_INPROC_DAEMON` flag.
pub const INPROC_ENV_VAR: &str = "AH_DAEMON_INPROC";
/// When set, daemon discovery waits for an existing daemon instead of
/// fork-spawning one on missing/stale PID state. Runner processes use this
/// during hot-upgrade adoption so a transient SIGTERM/rebind gap cannot create
/// an unintended replacement daemon.
pub const NO_AUTOSPAWN_ENV_VAR: &str = "AH_DAEMON_CLIENT_NO_AUTOSPAWN";

/// Environment variable carrying the [`ah_ipc::readiness`] token from a launcher
/// (or upgrade coordinator) to the daemon it spawns. When set, the daemon
/// reconstructs a [`ah_ipc::ReadinessNotifier`] from it and signals the instant
/// it has written its PID file and is serving — letting the launcher wake on an
/// event instead of polling, and learn of a crash-during-init immediately (Unix
/// pipe EOF / Windows process-handle wait) rather than waiting out the backstop.
///
/// Opt-in by construction: a daemon binary that predates readiness signalling
/// simply ignores the variable, and the launcher falls back to PID-file polling
/// — so a mixed-version rollout (relevant only to the upgrade hand-off, since a
/// cold start always spawns `current_exe`) never regresses.
pub const READY_TOKEN_ENV: &str = "AH_DAEMON_READY_TOKEN";

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How long a single blocking readiness wait may run before it returns to the
/// async loop in [`wait_for_readiness`].
///
/// This is NOT a shortening of the readiness budget: the loop keeps re-issuing
/// slices until [`daemon_discovery_timeout`] (or whatever deadline the
/// caller set) is reached, and a readiness signal still wakes the wait
/// immediately. It bounds only how long an ABANDONED wait can keep a
/// `spawn_blocking` thread — and therefore Tokio runtime shutdown, and
/// therefore process exit — alive after every caller has already given up.
/// See the comment in `wait_for_readiness` for the failure this prevents.
///
/// 250 ms is small enough that process exit is never perceptibly delayed and
/// large enough that a two-minute cold start costs a few hundred cheap
/// re-arms rather than a busy loop.
const READINESS_WAIT_SLICE: Duration = Duration::from_millis(250);

/// Default budget a client waits for the daemon to become reachable (PID file
/// written + control socket accepting).
///
/// This must be **generous**: a cold daemon start runs the full sqlx migration
/// set (dozens of fsync-bound statements) before it binds and writes its PID
/// file, and on a host under heavy concurrent load that startup is CPU/IO
/// starved and can take tens of seconds. The daemon *is* making forward
/// progress the whole time, so a client that gives up early (the previous 5s
/// default) fails to reach its own healthy daemon in the field precisely when
/// the machine is busy — the worst time to fail. The daemon's own readiness
/// budget is on the same order, so callers should wait at least this long
/// before concluding the daemon is actually broken.
///
/// Callers use [`daemon_discovery_timeout`], which honours the
/// [`DAEMON_DISCOVERY_TIMEOUT_ENV`] override; this is its default.
pub const DEFAULT_DAEMON_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(120);

/// Environment variable that overrides [`DEFAULT_DAEMON_DISCOVERY_TIMEOUT`]
/// for every cross-process daemon discovery wait in this process, in the
/// configuration duration syntax (`45s`, `30m`, `2h`, `1d`, or a bare number
/// of seconds; [`ah_config_types::duration::parse_config_duration`]).
///
/// It exists for hosts where a daemon's cold start is slow by an order of
/// magnitude for a known reason, such as a harness that runs `ah` under a
/// recorder or tracer (`specs/Auto-Daemonization.md` § "Startup: what the PID
/// file waits for"). It is an environment variable rather than a
/// configuration key because the waits it bounds run before, or without, a
/// loaded configuration (auto-spawn, the recorder, the daemon's own instance
/// lock), and because a spawned daemon must inherit it.
pub const DAEMON_DISCOVERY_TIMEOUT_ENV: &str = "AH_DAEMON_DISCOVERY_TIMEOUT";

/// The longest [`DAEMON_DISCOVERY_TIMEOUT_ENV`] accepts: one year. Longer
/// values are refused rather than clamped. Nobody means them, and a deadline
/// computed as `Instant::now() + timeout` overflows (and panics) for values
/// near `u64::MAX` seconds, which the duration syntax otherwise accepts.
pub const MAX_DAEMON_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A [`DAEMON_DISCOVERY_TIMEOUT_ENV`] value that was set but cannot be used.
/// Its message names the variable, the value, why it was refused, and the
/// default used instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDaemonDiscoveryTimeout {
    raw: String,
    problem: String,
}

impl std::fmt::Display for InvalidDaemonDiscoveryTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{DAEMON_DISCOVERY_TIMEOUT_ENV}={:?} is not a usable daemon discovery timeout ({}); \
             using the default {DEFAULT_DAEMON_DISCOVERY_TIMEOUT:?}. Write a whole number \
             followed by s, m, h or d (45s, 30m, 2h, 1d), or a bare number of seconds, up to \
             365d",
            self.raw, self.problem
        )
    }
}

impl std::error::Error for InvalidDaemonDiscoveryTimeout {}

/// The effective budget for a cross-process wait on the daemon (discovery,
/// auto-spawn readiness, the REST readiness probe, the daemon's sockets, the
/// instance lock): [`DAEMON_DISCOVERY_TIMEOUT_ENV`] when it is set, otherwise
/// [`DEFAULT_DAEMON_DISCOVERY_TIMEOUT`].
///
/// The variable is read once per process, so every wait in it uses the same
/// budget. A value that is set but unusable
/// ([`InvalidDaemonDiscoveryTimeout`]) is an error: it is printed on stderr
/// (whatever the log level, and before a tracing subscriber may exist) and
/// logged, and the default applies. Every wait still has a budget, so the
/// waits keep working; the harness that set the value sees that it was not
/// honoured.
pub fn daemon_discovery_timeout() -> Duration {
    static TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        match resolve_daemon_discovery_timeout(|name| std::env::var(name).ok()) {
            Ok(timeout) => timeout,
            Err(invalid) => {
                tracing::error!(name = DAEMON_DISCOVERY_TIMEOUT_ENV, "{invalid}");
                // Not `eprintln!` (disallowed by clippy.toml); a failed write to
                // stderr has nowhere better to go.
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr().lock(),
                    format!("ah: error: {invalid}\n").as_bytes(),
                );
                DEFAULT_DAEMON_DISCOVERY_TIMEOUT
            }
        }
    })
}

/// [`daemon_discovery_timeout`] for an environment given as `lookup` (which
/// receives the variable name). Unset or blank is the default; a set value
/// must be a non-zero duration of at most [`MAX_DAEMON_DISCOVERY_TIMEOUT`].
fn resolve_daemon_discovery_timeout(
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<Duration, InvalidDaemonDiscoveryTimeout> {
    let Some(raw) = lookup(DAEMON_DISCOVERY_TIMEOUT_ENV).filter(|raw| !raw.trim().is_empty())
    else {
        return Ok(DEFAULT_DAEMON_DISCOVERY_TIMEOUT);
    };
    let invalid = |problem: String| InvalidDaemonDiscoveryTimeout {
        raw: raw.clone(),
        problem,
    };
    match ah_config_types::duration::parse_config_duration(&raw) {
        Ok(timeout) if timeout.is_zero() => Err(invalid(
            "zero would make every wait for the daemon fail at once".to_string(),
        )),
        Ok(timeout) if timeout > MAX_DAEMON_DISCOVERY_TIMEOUT => {
            Err(invalid("it is longer than one year".to_string()))
        }
        Ok(timeout) => Ok(timeout),
        Err(error) => Err(invalid(error.to_string())),
    }
}

/// Inputs for [`ensure_daemon_running`].
///
/// The caller is responsible for constructing the full `setsid()`-detached
/// argv (typically `[ah, --log-file, <log>, daemon, serve, --daemon-child,
/// --pid-file, ..., --control-sock, ..., --idle-timeout, <secs>]`) and any
/// env overrides required to point a freshly spawned daemon at the same
/// PID/socket paths the client is about to probe.
#[derive(Debug, Clone)]
pub struct EnsureDaemonOptions {
    pub pid_file_path: PathBuf,
    pub control_sock_path: PathBuf,
    pub spawn_args: Vec<OsString>,
    pub spawn_env: Vec<(OsString, OsString)>,
    /// Expected daemon payload version for warm discovery.
    ///
    /// When set, a live daemon whose PID file advertises a different version is
    /// treated as stale and replaced before clients reuse its REST/control
    /// surface. This is intentionally opt-in so tests and generic callers can
    /// still connect to externally managed daemons that do not share the
    /// caller's build identity.
    pub expected_version: Option<String>,
    /// How strictly a live daemon PID file version must match
    /// [`expected_version`].
    ///
    /// Launcher paths should keep the default exact policy so a daemon with a
    /// different binary identity or helper environment is replaced before it is
    /// asked to create new work. Read-only observers can opt into looser
    /// matching so monitoring commands do not kill an active daemon merely
    /// because the caller was rebuilt while the daemon is still serving a
    /// session.
    pub version_match: PayloadVersionMatch,
    pub overall_timeout: Duration,
    /// The per-user LaunchAgent to register when none is, for the launchd
    /// start of macOS (DMI-AREQ1 decision D6, [`crate::launchd_start`]). Only
    /// the `ah` CLI knows the recipe (`ah server autostart`'s); a caller
    /// without it starts the registration on disk as it is.
    pub launchd_registration: Option<ah_core::resident::autostart::AutostartSpec>,
}

impl EnsureDaemonOptions {
    pub fn new(pid_file_path: PathBuf, control_sock_path: PathBuf) -> Self {
        Self {
            pid_file_path,
            control_sock_path,
            spawn_args: Vec::new(),
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: daemon_discovery_timeout(),
            launchd_registration: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadVersionMatch {
    Exact,
    AllowRuntimeToolDrift,
    /// Accept any live daemon version advertised by a reachable PID file.
    ///
    /// For a client that must never end the running daemon (and with it the
    /// sessions the daemon runs) and whose request any compatible daemon
    /// serves from shared on-disk state: read-only monitoring clients, and
    /// the `ReconcileFleet` poke of `ah login` and `ah server remote-tasks`.
    /// It must not be used by launchers that create new sessions, which need
    /// a daemon of their own build.
    AllowAny,
}

/// Ensure the unified daemon is running and return a connected stream to
/// its control socket.
///
/// In production this fork+execs `spawn_args` via [`crate::spawn::spawn_detached`]
/// when no usable daemon is found. Tests that want to keep the daemon
/// in-process should use [`ensure_daemon_running_for_tests`] instead.
///
/// When [`INPROC_ENV_VAR`] is set, the production spawner deliberately
/// refuses to fork/exec a daemon — preventing tests from accidentally
/// starting a real daemon while still allowing warm-path discovery of an
/// already-running daemon.
pub async fn ensure_daemon_running(opts: EnsureDaemonOptions) -> Result<BoxedIpcStream> {
    ensure_daemon_running_inner(opts, ProductionSpawner).await
}

/// Test-only entry point. The `inproc_daemon` closure is invoked in place
/// of fork+exec when a spawn is required.
#[doc(hidden)]
pub async fn ensure_daemon_running_for_tests<F, Fut>(
    opts: EnsureDaemonOptions,
    inproc_daemon: F,
) -> Result<BoxedIpcStream>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    ensure_daemon_running_inner(
        opts,
        InProcSpawner {
            inproc_daemon: std::sync::Mutex::new(Some(inproc_daemon)),
        },
    )
    .await
}

/// A way to start the daemon that is not this module's own fork+exec: the
/// launchd start of macOS (DMI-AREQ1 decision D6,
/// `specs/Computer-Use/Computer-Use.md` § "Which process holds the grant"),
/// which lives with the caller that knows the LaunchAgent to start.
///
/// The discovery, the spawn lock, the replacement of a daemon of another
/// build and the wait for the PID file and the control socket are this
/// module's, unchanged, whichever spawner starts the daemon
/// ([`ensure_daemon_running_with_spawner`]).
pub trait DaemonSpawner: Send + Sync {
    /// Start the daemon `opts` describes and return without waiting for it.
    /// The daemon must publish the PID file and bind the control socket that
    /// `opts` names; readiness is observed by polling them. An error is
    /// returned to the caller as it is: there is no fallback to another way of
    /// starting the daemon.
    fn start_daemon(&self, opts: &EnsureDaemonOptions) -> Result<()>;
}

struct ExternalSpawner<'a>(&'a dyn DaemonSpawner);

impl Spawner for ExternalSpawner<'_> {
    fn spawn(&self, opts: &EnsureDaemonOptions) -> Result<Option<SpawnedDaemon>> {
        // The in-process test mode must never start a real daemon, whoever
        // would start it (the same refusal as [`ProductionSpawner`]).
        if std::env::var(INPROC_ENV_VAR).is_ok() {
            bail!(
                "{} is set but no in-process daemon entry was provided; \
                 use ensure_daemon_running_for_tests in test code",
                INPROC_ENV_VAR
            );
        }
        self.0.start_daemon(opts)?;
        Ok(None)
    }
}

/// [`ensure_daemon_running`], with `spawner` starting the daemon when none is
/// usable instead of this module's fork+exec of `spawn_args`.
pub async fn ensure_daemon_running_with_spawner(
    opts: EnsureDaemonOptions,
    spawner: &dyn DaemonSpawner,
) -> Result<BoxedIpcStream> {
    ensure_daemon_running_inner(opts, ExternalSpawner(spawner)).await
}

/// How the client learns whether a daemon it started came up or died during
/// initialisation.
pub enum SpawnedDaemon {
    /// The daemon signals readiness on a pipe it inherited; the pipe's EOF
    /// reports a death at once.
    Readiness(ReadinessWaiter),
    /// The daemon is the main process of a user unit of its own
    /// (`crate::daemon_placement`): no pipe crosses `systemd-run`, so the
    /// client watches that process while it waits for the PID file and the
    /// control socket ([`wait_for_unit_daemon`]).
    Unit(crate::daemon_placement::StartedUnit),
}

impl SpawnedDaemon {
    /// The readiness waiter, if the daemon was given one.
    pub fn readiness(self) -> Option<ReadinessWaiter> {
        match self {
            Self::Readiness(waiter) => Some(waiter),
            Self::Unit(_) => None,
        }
    }
}

trait Spawner {
    /// Spawn the daemon. Returns how to watch it come up: its readiness
    /// channel (the detached fork+exec path), or the unit it runs in (a user
    /// unit on Linux, watched by its process); `None` when readiness can only
    /// be observed by PID-file polling (in-process test spawner, launchd, or
    /// a readiness channel that could not be created).
    ///
    /// Takes `&self` (not `self`) so the discovery loop can respawn the daemon
    /// after a transient crash-during-initialisation without reconstructing the
    /// spawner — see the retry loop in [`ensure_daemon_running_after_lock`].
    fn spawn(&self, opts: &EnsureDaemonOptions) -> Result<Option<SpawnedDaemon>>;
}

struct ProductionSpawner;

impl Spawner for ProductionSpawner {
    fn spawn(&self, opts: &EnsureDaemonOptions) -> Result<Option<SpawnedDaemon>> {
        let launchd = crate::launchd_start::LaunchdRoute::for_this_process(
            opts.launchd_registration.clone(),
        )?;
        production_spawn(opts, launchd.as_ref())
    }
}

/// The production start of the daemon, in order: the in-process test mode
/// refuses; inside an agent session the session's recorder is asked
/// (`crate::daemon_spawn_route`); on macOS launchd is asked (`launchd`,
/// DMI-AREQ1 decision D6), with no fallback; elsewhere the daemon is
/// fork+exec'd detached. Split out of [`ProductionSpawner`] so a test can pass
/// a fake launchd.
#[doc(hidden)]
pub fn production_spawn(
    opts: &EnsureDaemonOptions,
    launchd: Option<&crate::launchd_start::LaunchdRoute>,
) -> Result<Option<SpawnedDaemon>> {
    if std::env::var(INPROC_ENV_VAR).is_ok() {
        bail!(
            "{} is set but no in-process daemon entry was provided; \
                 use ensure_daemon_running_for_tests in test code",
            INPROC_ENV_VAR
        );
    }
    if opts.spawn_args.is_empty() {
        bail!("ensure_daemon_running: spawn_args must not be empty");
    }
    // Inside an agent session the daemon must not become part of the
    // session's process tree (`crate::daemon_spawn_route`): the session's
    // recorder starts it, and readiness is observed by PID-file polling.
    if let Some(route) =
        crate::daemon_spawn_route::DaemonSpawnRoute::for_daemon(&opts.pid_file_path)
    {
        route.request_spawn()?;
        return Ok(None);
    }
    if let Some(launchd) = launchd {
        launchd.start(&opts.pid_file_path, None)?;
        return Ok(None);
    }
    let prepared = PreparedSpawn::for_options(opts);
    let opts = &EnsureDaemonOptions {
        spawn_args: prepared.args,
        spawn_env: prepared.env,
        ..opts.clone()
    };
    // On Linux the daemon runs in a user unit of its own, which carries its
    // memory limit, rather than in this process's cgroup (PMB-AREQ4,
    // `crate::daemon_placement`). The readiness pipe does not cross
    // `systemd-run`, so the caller watches the unit's main process instead
    // ([`SpawnedDaemon::Unit`]).
    if let Some(unit) = crate::daemon_placement::start(&crate::daemon_placement::DaemonSpawn {
        pid_file: &opts.pid_file_path,
        args: &opts.spawn_args,
        env: &opts.spawn_env,
        exact_env: prepared.exact_env,
    })? {
        return Ok(Some(SpawnedDaemon::Unit(unit)));
    }
    // Establish a readiness channel and hand its token to the daemon via the
    // environment. Best-effort: if channel creation fails, spawn without it
    // and let the caller fall back to PID-file polling.
    let channel = match ReadinessChannel::new() {
        Ok(ch) => Some(ch),
        Err(err) => {
            warn!(
                ?err,
                "could not create readiness channel; falling back to PID-file polling"
            );
            None
        }
    };

    // Drop any inherited stale token (its fd number / event name is
    // meaningless to the new child) and append the fresh one last so it wins.
    let mut env: Vec<(OsString, OsString)> = opts
        .spawn_env
        .iter()
        .filter(|(k, _)| k != OsString::from(READY_TOKEN_ENV).as_os_str())
        .cloned()
        .collect();
    if let Some(ch) = channel.as_ref() {
        env.push((READY_TOKEN_ENV.into(), ch.token().into()));
    }

    let child = if prepared.exact_env {
        crate::spawn::spawn_detached_exact_env(opts.spawn_args.clone(), env)?
    } else {
        crate::spawn::spawn_detached(opts.spawn_args.clone(), env)?
    };

    // After the fork+exec the child has inherited the (Unix) write FD, so we
    // can now drop the launcher's writer copy and hand back the waiter.
    let Some(channel) = channel else {
        return Ok(None);
    };
    let mut waiter = channel.into_waiter();
    // Arm death detection. On Unix the pipe's EOF already covers it and
    // this is a no-op; on Windows it is what makes a daemon that exits
    // during (or before) initialisation observable as `Died` immediately
    // instead of only after the full discovery budget has elapsed. Failing
    // to arm it is not fatal — we simply degrade to the timeout-only
    // behaviour — so log and continue rather than failing the spawn.
    if let Err(err) = waiter.watch_child(&child) {
        warn!(
            ?err,
            "could not watch spawned daemon for exit; a daemon that dies before \
                 signalling readiness will surface as a timeout instead of promptly"
        );
    }
    // Safe to drop now: `watch_child` kept its own duplicate of the handle.
    // Dropping the detached handle neither kills the daemon nor waits for
    // it here; it hands the daemon to a reaper thread, so a daemon that
    // exits — during initialisation, which the retry loop below respawns,
    // or hours later — does not stay a zombie of this launcher
    // (`specs/Auto-Daemonization.md` § "Reaping the spawned daemon").
    drop(child);
    Ok(Some(SpawnedDaemon::Readiness(waiter)))
}

/// Start the daemon `opts` describes, from the host's current build, without
/// taking the spawn lock and without waiting for it to be ready.
///
/// This answers a session process's `EnsureDaemon` request
/// ([`crate::daemon_spawn_route`]) in the recorder that process asked. The
/// asking client already holds the per-PID-file spawn lock (it is inside
/// [`ensure_daemon_running`]) and waits for the daemon's PID file itself, so
/// taking the lock here would deadlock against it until its budget ran out.
///
/// It refuses in the in-process test mode, as this process's own spawner
/// does, starts nothing when a daemon already holds the instance lock, and
/// runs one spawn at a time, so a process in the session cannot make it fork
/// daemons in a loop. `AH_DAEMON_CLIENT_NO_AUTOSPAWN` is the asking
/// client's to honour: a client with it set never asks
/// ([`ensure_daemon_running`]), and an operator who sets it for a session sets
/// it for the whole tree.
pub fn spawn_daemon_for_session_tree(opts: &EnsureDaemonOptions) -> Result<()> {
    let launchd =
        crate::launchd_start::LaunchdRoute::for_this_process(opts.launchd_registration.clone())?;
    spawn_daemon_for_session_tree_via(opts, launchd.as_ref())
}

/// [`spawn_daemon_for_session_tree`] with an explicit launchd route: on macOS
/// the recorder asks launchd too, never forking the daemon (DMI-AREQ1 decision
/// D6). Split out so a test can pass a fake launchd.
#[doc(hidden)]
pub fn spawn_daemon_for_session_tree_via(
    opts: &EnsureDaemonOptions,
    launchd: Option<&crate::launchd_start::LaunchdRoute>,
) -> Result<()> {
    static IN_FLIGHT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if opts.spawn_args.is_empty() {
        bail!("spawn_daemon_for_session_tree: spawn_args must not be empty");
    }
    if std::env::var_os(INPROC_ENV_VAR).is_some() {
        bail!("{INPROC_ENV_VAR} is set: this recorder starts no daemon");
    }
    let _one_at_a_time = IN_FLIGHT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if daemon_instance_running(&opts.pid_file_path) {
        return Ok(());
    }
    if let Some(launchd) = launchd {
        return launchd.start(&opts.pid_file_path, None);
    }
    let prepared = PreparedSpawn::for_options(opts);
    // No readiness channel: the asking client polls the PID file, and an
    // inherited token would name a descriptor this process does not hold.
    let spawn_env = prepared.env.into_iter().filter(|(key, _)| key != READY_TOKEN_ENV).collect();
    // Dropping the handle hands the child to a reaper thread; the daemon's
    // life does not depend on this process (`crate::spawn::DetachedChild`).
    let child = if prepared.exact_env {
        crate::spawn::spawn_detached_exact_env(prepared.args, spawn_env)?
    } else {
        crate::spawn::spawn_detached(prepared.args, spawn_env)?
    };
    drop(child);
    Ok(())
}

/// The argv and environment a daemon spawn uses: from the host's current
/// build when one governs this daemon ([`CurrentBuild::daemon_spawn`]; the
/// environment is then complete and replaces this process's), else as the
/// caller gave them.
struct PreparedSpawn {
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    exact_env: bool,
}

impl PreparedSpawn {
    fn for_options(opts: &EnsureDaemonOptions) -> Self {
        match CurrentBuild::for_daemon(&opts.pid_file_path)
            .and_then(|current| current.daemon_spawn(&opts.spawn_args, &opts.spawn_env))
        {
            Some(spawn) => {
                tracing::info!(
                    requested = ?opts.spawn_args.first(),
                    launcher = ?spawn.args.first(),
                    "starting the daemon from the host's current build"
                );
                Self {
                    args: spawn.args,
                    env: spawn.env,
                    exact_env: true,
                }
            }
            None => Self {
                args: opts.spawn_args.clone(),
                env: opts.spawn_env.clone(),
                exact_env: false,
            },
        }
    }
}

struct InProcSpawner<F> {
    // Wrapped in `Mutex<Option<..>>` so `spawn(&self)` can consume the
    // `FnOnce` entry on its first (and only) call. An in-process test daemon
    // does not crash during init, so the retry loop never asks it to respawn;
    // if it somehow did, a consumed spawner surfaces a clear error rather than
    // silently doing nothing.
    inproc_daemon: std::sync::Mutex<Option<F>>,
}

impl<F, Fut> Spawner for InProcSpawner<F>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    fn spawn(&self, opts: &EnsureDaemonOptions) -> Result<Option<SpawnedDaemon>> {
        let inproc_daemon = self
            .inproc_daemon
            .lock()
            .expect("in-process daemon spawner mutex poisoned")
            .take()
            .ok_or_else(|| {
                anyhow!(
                    "in-process daemon spawner already consumed; cannot respawn in-process daemon"
                )
            })?;
        let opts = opts.clone();
        let fut = (inproc_daemon)(opts);
        tokio::spawn(async move {
            if let Err(err) = fut.await {
                warn!(?err, "in-process daemon exited with error");
            }
        });
        // The in-process "daemon" shares this process — there is no exec to
        // inherit a readiness FD across — so readiness is observed by polling.
        Ok(None)
    }
}

async fn ensure_daemon_running_inner<S: Spawner>(
    opts: EnsureDaemonOptions,
    spawner: S,
) -> Result<BoxedIpcStream> {
    let deadline = Instant::now() + opts.overall_timeout;
    let no_autospawn = std::env::var_os(NO_AUTOSPAWN_ENV_VAR).is_some();

    if no_autospawn {
        debug!(
            pid_file = %opts.pid_file_path.display(),
            control_sock = %opts.control_sock_path.display(),
            "daemon auto-spawn disabled; waiting for daemon to publish pid/control socket"
        );
        return ensure_daemon_running_after_lock(opts, spawner, deadline, true).await;
    }

    let _spawn_lock = acquire_daemon_spawn_lock(&opts.pid_file_path, deadline).await?;
    ensure_daemon_running_after_lock(opts, spawner, deadline, false).await
}

async fn ensure_daemon_running_after_lock<S: Spawner>(
    opts: EnsureDaemonOptions,
    spawner: S,
    deadline: Instant,
    no_autospawn: bool,
) -> Result<BoxedIpcStream> {
    let mut live_pid_without_socket = None;
    // A daemon holding the instance lock is running, whatever `kill(pid, 0)`
    // says from this process's PID namespace (a sandboxed client cannot see
    // the host daemon's pid at all).
    let instance_running = daemon_instance_running(&opts.pid_file_path);
    let needs_spawn = match read_pid_file_opt(&opts.pid_file_path) {
        Ok(None) | Err(_) if instance_running => {
            // A daemon is starting and has not published its PID file yet, or
            // its file was lost. Either way a second daemon must not start:
            // wait for this one to (re)publish and talk to it.
            debug!(
                pid_file = %opts.pid_file_path.display(),
                "daemon instance lock is held but no readable PID file; waiting for the running daemon"
            );
            wait_for_pid_file(&opts.pid_file_path, deadline)
                .await
                .with_context(|| {
                    format!(
                        "a daemon holds {} but publishes no PID file; refusing to start a second daemon beside it",
                        crate::pidfile::instance_lock_path(&opts.pid_file_path).display()
                    )
                })?;
            return connect_with_retry(&opts.control_sock_path, deadline).await;
        }
        Ok(Some(pf)) => {
            if let Some(mismatch) =
                describe_build_identity_mismatch(pf.build.as_ref(), &BuildIdentity::current())
            {
                // DBISO-M1 records the difference only: both channels still
                // share the release endpoints, and the existing payload
                // version policy below decides what happens to the daemon.
                // Refusing it is DBISO-M2's, together with separate paths.
                // A daemon without an identity predates DBISO-M1; its old
                // payload version already gets it replaced, so that case is
                // only worth a debug line.
                if pf.build.is_some() {
                    warn!(pid = pf.pid, path = %opts.pid_file_path.display(), "{mismatch}");
                } else {
                    debug!(pid = pf.pid, path = %opts.pid_file_path.display(), "{mismatch}");
                }
            }
            let running = instance_running || is_pid_alive(pf.pid);
            let mismatched = opts.expected_version.as_deref().is_some_and(|expected_version| {
                !payload_version_matches(&pf.version, expected_version, opts.version_match)
            });
            // The previous build serving in place of this client's own build,
            // which failed to start in place (`crate::exec_handover`'s
            // known-bad record): replacing it would start this build's
            // program, which execs the same previous build again
            // (specs/Daemon-Hot-Upgrades.md § "In-place hand-over (macOS)").
            #[cfg(unix)]
            let substitute = if mismatched && running {
                opts.expected_version.as_deref().and_then(|expected_version| {
                    crate::exec_handover::serves_in_place_of_known_bad(
                        &opts.pid_file_path,
                        &pf.version,
                        expected_version,
                    )
                })
            } else {
                None
            };
            #[cfg(not(unix))]
            let substitute: Option<String> = None;
            // Never displace the bundle (operator decision of 2026-11-21,
            // specs/Computer-Use/Computer-Use.md beside decision D6): on macOS
            // a live daemon that runs the Agent Harbor app bundle's daemon
            // binary is never replaced by a client of another build (a
            // Nix-store or activation-store build), whose identity the
            // desktop grants do not follow.
            let substitute = substitute
                .or_else(|| {
                    bundle_daemon_kept(
                        cfg!(target_os = "macos"),
                        mismatched && running,
                        &opts,
                        &pf.version,
                    )
                })
                // Host tools alone never replace a macOS daemon
                // (specs/Live-Upgrades.md § Daemon replacement (LU-M2)).
                .or_else(|| {
                    host_tools_drift_kept(
                        cfg!(target_os = "macos"),
                        mismatched && running,
                        opts.expected_version.as_deref(),
                        &pf.version,
                    )
                });
            // A live daemon of another build is replaced only when that moves
            // the host to its current build (`crate::current_build`).
            let replacement = if mismatched && running && substitute.is_none() {
                let current = CurrentBuild::lookup_for_daemon(&opts.pid_file_path);
                if let CurrentLookup::Unreadable(reason) = &current {
                    warn!(%reason, "cannot read the activation store's current build");
                }
                let client_executable = opts.spawn_args.first().map(Path::new);
                // The package the client would start, whichever of its
                // launchers each side's identity names: `pf.pid` runs this
                // binary file under the runtime root the spawn would pass, and
                // the two identities agree on everything besides the launcher.
                // A daemon must hold the instance lock; that it is `pf.pid`
                // and not a reused pid is not proven, but a reused pid running
                // this package leaves the lock holder serving, which is what
                // keeping it means.
                let client_runtime_root = opts
                    .spawn_env
                    .iter()
                    .rev()
                    .find(|(key, _)| key == RUNTIME_ROOT_ENV)
                    .map(|(_, value)| value.as_os_str());
                let same_package = instance_running
                    && runs_this_package(&pf, client_runtime_root).unwrap_or(false)
                    && opts.expected_version.as_deref().is_some_and(|expected_version| {
                        payload_version_matches(
                            &payload_version_without_binary(&pf.version),
                            &payload_version_without_binary(expected_version),
                            opts.version_match,
                        )
                    });
                decide_replacement(&current, &pf.version, client_executable, same_package)
            } else {
                Replacement::Replace
            };
            if let Some(note) = substitute {
                warn!(
                    pid = pf.pid,
                    pid_version = %pf.version,
                    expected_version = opts.expected_version.as_deref().unwrap_or_default(),
                    "{note}"
                );
                live_pid_without_socket = Some(pf.pid);
                false
            } else if mismatched && replacement != Replacement::Replace {
                warn!(
                    pid = pf.pid,
                    pid_version = %pf.version,
                    expected_version = opts.expected_version.as_deref().unwrap_or_default(),
                    ?replacement,
                    "{}",
                    if replacement == Replacement::KeepSamePackage {
                        "live daemon names another launcher of this client's own package; using it"
                    } else {
                        "live daemon belongs to another build, but replacing it would not move the host to its current build; using it"
                    }
                );
                live_pid_without_socket = Some(pf.pid);
                false
            } else if mismatched {
                let expected_version =
                    opts.expected_version.as_deref().expect("checked Some above");
                warn!(
                    pid = pf.pid,
                    pid_version = %pf.version,
                    expected_version = %expected_version,
                    path = %opts.pid_file_path.display(),
                    "live daemon PID file belongs to a different payload version; terminating and respawning daemon"
                );
                if running {
                    terminate_unreachable_daemon(pf.pid).await;
                    ensure_daemon_stopped(&opts.pid_file_path, pf.pid, deadline).await?;
                }
                cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
                true
            } else if running {
                live_pid_without_socket = Some(pf.pid);
                false
            } else {
                debug!(
                    pid = pf.pid,
                    path = %opts.pid_file_path.display(),
                    "stale PID file (process not alive); will respawn"
                );
                cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
                true
            }
        }
        Ok(None) => true,
        Err(err) => {
            warn!(
                error = %err,
                path = %opts.pid_file_path.display(),
                "PID file unparseable; treating as stale"
            );
            cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
            true
        }
    };

    if !needs_spawn {
        match ah_ipc::connect_trusted(&opts.control_sock_path).await {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                warn!(
                    sock = %opts.control_sock_path.display(),
                    pid = live_pid_without_socket,
                    error = %err,
                    "live daemon PID has no reachable control socket; terminating and respawning daemon"
                );
                if let Some(pid) = live_pid_without_socket {
                    terminate_unreachable_daemon(pid).await;
                    ensure_daemon_stopped(&opts.pid_file_path, pid, deadline).await?;
                }
                cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to connect to daemon control socket {}",
                        opts.control_sock_path.display()
                    )
                });
            }
        }
    }

    // Spawn the daemon and wait for it to signal readiness, retrying a bounded
    // number of times if it exits *during initialisation* before signalling.
    //
    // Under heavy host load the freshly forked daemon can lose an
    // initialisation race — e.g. constructing its tmux-backed LocalTaskManager
    // or binding its IPC listeners can fail transiently when fork/thread/socket
    // resources are momentarily exhausted — and exit before writing its PID
    // file or signalling readiness. The launcher observes this as
    // `ReadinessError::Died` (readiness-pipe EOF). That is a *transient* fault,
    // not a permanent one: the next fork almost always succeeds once the
    // momentary pressure passes. Historically the launcher failed the whole
    // discovery call on the first unlucky spawn, which is exactly the
    // load-induced flake that blocked the SSH real-agent cells (many concurrent
    // command-exec recordings each spawning a daemon that died during init).
    //
    // We hold the per-PID-file spawn lock for the whole loop, so no other
    // client races us; each retry cleans up any residue the dead daemon left
    // and respawns after a short capped backoff, bounded by the overall
    // deadline. A *hang* (`TimedOut`) is NOT retried here — the generous
    // `overall_timeout` already covers a slow-but-alive cold start, and a
    // genuinely wedged daemon should surface rather than be respawned in a
    // loop.
    let mut attempt: u32 = 0;
    // The daemon's home (the directory of its PID file) as this discovery
    // found it. A home that existed then and is gone before a later attempt
    // was removed while the daemon kept dying (a test that ended dropped it):
    // a respawn would rebuild it for a daemon nobody asks for any more. The
    // check before each attempt closes the gap the `Died` arm's own check
    // leaves between one attempt and the next (AH-MEM-CAP MEM8: on
    // nixos-ci-bare-003, 2026-11-26, a respawn 0.3 s after its test removed
    // its root rebuilt it and came up on the test's database path).
    let home_at_discovery = existing_state_dir(&opts.pid_file_path);
    loop {
        attempt += 1;
        if let Some(removed) = home_at_discovery.as_deref().filter(|dir| state_dir_removed(dir)) {
            return Err(anyhow!(
                "the daemon's state directory {} was removed while it was being started; not \
                 starting another one there (attempt {attempt}){}",
                removed.display(),
                daemon_log_excerpt(&opts.spawn_args, DaemonFate::Exited)
            ));
        }
        // Whether the daemon's home (the directory of its PID file) is there
        // before this attempt: see the `Died` arm below.
        let state_dir_before_spawn = existing_state_dir(&opts.pid_file_path);
        let waiter = if no_autospawn {
            None
        } else {
            spawner.spawn(&opts)?
        };

        // A unit's daemon is watched by its process; how its unit ended goes
        // into the report of a death.
        let mut unit_end = String::new();
        let outcome = match waiter {
            Some(SpawnedDaemon::Readiness(w)) => {
                Some(wait_for_readiness(w, &opts.pid_file_path, deadline).await?)
            }
            Some(SpawnedDaemon::Unit(unit)) => {
                let outcome = wait_for_unit_daemon(
                    &unit,
                    &opts.pid_file_path,
                    &opts.control_sock_path,
                    deadline,
                )
                .await;
                if matches!(outcome, ReadinessOutcome::Died) {
                    let state = unit.end_state();
                    unit_end = format!(
                        "; its unit {}.service ended{}",
                        unit.unit,
                        if state.is_empty() {
                            String::new()
                        } else {
                            format!(" ({state})")
                        }
                    );
                }
                Some(outcome)
            }
            None => None,
        };
        match outcome {
            Some(outcome) => match outcome {
                ReadinessOutcome::Ready => {}
                ReadinessOutcome::Died => {
                    if daemon_instance_running(&opts.pid_file_path) {
                        // Our spawn lost to a daemon that holds the instance
                        // lock (a daemon refuses to start beside a running
                        // one). Talk to the winner instead of respawning.
                        wait_for_pid_file(&opts.pid_file_path, deadline).await?;
                        return connect_with_retry(&opts.control_sock_path, deadline).await;
                    }
                    if let Some(removed) =
                        state_dir_before_spawn.as_deref().filter(|dir| state_dir_removed(dir))
                    {
                        // The home was removed while the daemon started (a
                        // test that ended dropped it, or the user deleted
                        // it): that, not load, is why it died. A respawn
                        // would recreate the home for a daemon nobody asked
                        // to live there (`specs/Auto-Daemonization.md`
                        // § On-demand spawn).
                        return Err(anyhow!(
                            "daemon exited during initialisation after its state directory {} \
                             was removed; not starting another one there{}",
                            removed.display(),
                            daemon_log_excerpt(&opts.spawn_args, DaemonFate::Exited)
                        ));
                    }
                    if attempt < MAX_SPAWN_ATTEMPTS && Instant::now() < deadline {
                        warn!(
                            attempt,
                            pid_file = %opts.pid_file_path.display(),
                            unit = %unit_end,
                            "daemon exited during initialisation before signalling readiness; \
                             cleaning up and respawning after backoff (transient under load)"
                        );
                        cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
                        let backoff = spawn_retry_backoff(attempt)
                            .min(deadline.saturating_duration_since(Instant::now()));
                        tokio::time::sleep(backoff).await;
                        continue;
                    }
                    return Err(anyhow!(
                        "daemon exited during initialisation before signalling readiness \
                         after {attempt} attempt(s) (PID file {}{unit_end}){}",
                        opts.pid_file_path.display(),
                        daemon_log_excerpt(&opts.spawn_args, DaemonFate::Exited)
                    ));
                }
                ReadinessOutcome::TimedOut(timeout) => {
                    return Err(anyhow!(
                        "timed out after {:?} waiting for the daemon to signal readiness \
                         (PID file {}){}",
                        timeout,
                        opts.pid_file_path.display(),
                        daemon_log_excerpt(&opts.spawn_args, DaemonFate::ReadinessTimedOut)
                    ));
                }
            },
            None => {
                wait_for_pid_file(&opts.pid_file_path, deadline).await?;
            }
        }
        return connect_with_retry(&opts.control_sock_path, deadline).await;
    }
}

/// The directory holding `pid_file` when it exists, as the daemon's home whose
/// removal [`ensure_daemon_running_after_lock`] does not undo.
fn existing_state_dir(pid_file: &Path) -> Option<PathBuf> {
    pid_file.parent().filter(|dir| dir.is_dir()).map(Path::to_path_buf)
}

/// Whether `dir`, seen to exist before, is now gone. Only a definite
/// `NotFound` counts: a directory that cannot be read for another reason is
/// not taken for one that was removed.
fn state_dir_removed(dir: &Path) -> bool {
    matches!(std::fs::metadata(dir), Err(error) if error.kind() == ErrorKind::NotFound)
}

/// Maximum number of times [`ensure_daemon_running_after_lock`] respawns a
/// daemon that exited during initialisation before signalling readiness. Small
/// enough to fail fast on a genuinely-broken daemon binary, large enough to ride
/// out a burst of transient load-induced init failures.
const MAX_SPAWN_ATTEMPTS: u32 = 5;

/// How much of the spawned daemon's own log to quote when reporting a daemon
/// that died or hung during initialisation.
///
/// [`crate::spawn::spawn_detached`] points the child's stderr at the
/// `--log-file` path and its stdin/stdout at the null device, so that file is
/// the ONLY record of why a daemon exited. Naming the path alone was enough for
/// a developer standing next to the failure and useless everywhere else: on a
/// CI worker the workspace is discarded when the job ends, and the transcript —
/// the one artifact that survives — carried a path to a file nobody can open.
/// Quote a bounded tail so the reason travels with the error.
const DAEMON_LOG_EXCERPT_BYTES: u64 = 4096;

/// Why the client stopped waiting for the spawned daemon, as far as the client
/// actually knows. It decides how an empty log is described.
///
/// `ReadinessTimedOut` deliberately claims nothing about liveness: the deadline
/// passing proves only that neither the ready byte nor readiness-pipe EOF
/// arrived. The daemon may be wedged in initialisation (seen under rr, blocked
/// on its own migration `flock`), or it may have died while a helper it started
/// still holds the pipe's write end. Saying "exited" sent readers looking for a
/// crash that had not happened; saying "still running" would be the same
/// mistake the other way round.
///
/// Whichever variant applies, the log is opened in append mode and shared
/// across retries and earlier runs, so a non-empty excerpt may be an earlier
/// daemon's last words.
#[derive(Clone, Copy)]
enum DaemonFate {
    /// The readiness pipe reached EOF: every holder of its write end, the
    /// daemon included, is gone.
    Exited,
    /// The readiness deadline passed with neither a ready byte nor EOF.
    ReadinessTimedOut,
}

/// Render the tail of the spawned daemon's log as a suffix for an error
/// message, or say why there is nothing to quote.
///
/// Every outcome is a message, never an error: this runs on a path that is
/// already failing, and a diagnostic that can itself fail would replace the
/// real cause with its own.
fn daemon_log_excerpt(spawn_args: &[OsString], fate: DaemonFate) -> String {
    let Some(path) = crate::spawn::daemon_log_file_from_args(spawn_args) else {
        return String::new();
    };
    match read_file_tail(&path, DAEMON_LOG_EXCERPT_BYTES) {
        Ok(tail) if tail.trim().is_empty() => match fate {
            DaemonFate::Exited => format!(
                "; the daemon wrote nothing to its log {} before exiting",
                path.display()
            ),
            DaemonFate::ReadinessTimedOut => format!(
                "; the daemon wrote nothing to its log {} before the readiness timeout",
                path.display()
            ),
        },
        Ok(tail) => format!(
            "; last {} byte(s) of daemon log {}:\n{}",
            tail.len(),
            path.display(),
            tail.trim_end()
        ),
        Err(err) => format!("; daemon log {} is unreadable: {err}", path.display()),
    }
}

/// Read at most `max_bytes` from the END of `path`.
///
/// Reading the tail rather than the head keeps the excerpt on the part that
/// matters — a daemon that fails during initialisation says so last — and
/// bounds what a long-lived reused log can inject into an error message. The
/// tail may begin mid-character, which is why the bytes are decoded lossily
/// instead of being rejected.
fn read_file_tail(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > max_bytes {
        file.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut buf = Vec::with_capacity(max_bytes.min(len) as usize);
    file.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Capped exponential backoff between daemon respawn attempts: 100ms, 200ms,
/// 400ms, 800ms, … capped at 2s. Keeps the retry responsive while avoiding a
/// tight respawn spin if the daemon keeps dying under sustained pressure.
fn spawn_retry_backoff(attempt: u32) -> Duration {
    let base = Duration::from_millis(100);
    let shift = attempt.saturating_sub(1).min(5);
    (base * 2u32.saturating_pow(shift)).min(Duration::from_secs(2))
}

/// Outcome of a single readiness wait, distinguishing the retryable
/// crash-during-init case from a hang and from success.
enum ReadinessOutcome {
    /// The daemon signalled readiness (or the PID-file fallback observed it).
    Ready,
    /// The daemon exited before signalling — a transient, retryable init crash.
    Died,
    /// The backstop deadline elapsed without a signal (carries the timeout used).
    TimedOut(Duration),
}

/// The daemon handshake's build comparison
/// ([Local-State-Channels.md § Runtime endpoints and the handshake](../../../specs/Local-State-Channels.md#runtime-endpoints-and-the-handshake)):
/// `None` when the daemon that wrote the PID file has the client's channel
/// and checkout id, else a message naming both. A daemon whose PID file
/// carries no identity predates the channels and is reported as such.
pub fn describe_build_identity_mismatch(
    daemon: Option<&BuildIdentity>,
    client: &BuildIdentity,
) -> Option<String> {
    match daemon {
        Some(daemon) if daemon == client => None,
        Some(daemon) => Some(format!(
            "daemon build ({daemon}) differs from this client's ({client})"
        )),
        None => Some(format!(
            "daemon reports no build channel (it predates build channels); this client is {client}"
        )),
    }
}

/// Why a live daemon of another build (`live_mismatch`) is kept rather than
/// replaced under "never displace the bundle", when it is: only where the
/// rule applies (`bundle_rule_applies`, macOS), and then as
/// [`bundle_daemon_keep_reason`] says. A separate function so the decision is
/// tested on every Unix host, not only on a Mac.
fn bundle_daemon_kept(
    bundle_rule_applies: bool,
    live_mismatch: bool,
    opts: &EnsureDaemonOptions,
    daemon_version: &str,
) -> Option<String> {
    (bundle_rule_applies && live_mismatch)
        .then(|| bundle_daemon_keep_reason(opts, daemon_version))
        .flatten()
}

/// Why a strict client keeps a live daemon whose payload identity differs
/// from its own (`live_mismatch`) only in the host tools (the
/// `runtime-tools` part), when it does: only where the rule applies
/// (`macos_rule_applies`), and then with the difference to log.
/// specs/Live-Upgrades.md § Daemon replacement (LU-M2), "Host tools alone
/// never replace a macOS daemon" (approved 2026-12-12): launchd starts the
/// replacement with the LaunchAgent's environment, not the client's, so the
/// replacement would resolve the same tools as the daemon it replaced, and
/// every launch from a shell with other tools on its `PATH` would restart the
/// daemon again. Elsewhere the "same package" rule (OD-18) decides. A
/// separate function so the macOS decision is tested on every host.
fn host_tools_drift_kept(
    macos_rule_applies: bool,
    live_mismatch: bool,
    expected_version: Option<&str>,
    daemon_version: &str,
) -> Option<String> {
    if !(macos_rule_applies && live_mismatch) {
        return None;
    }
    let expected_version = expected_version?;
    if !payload_version_matches(
        daemon_version,
        expected_version,
        PayloadVersionMatch::AllowRuntimeToolDrift,
    ) {
        return None;
    }
    Some(format!(
        "live daemon differs from this client's build only in the host tools on PATH ({}); \
         keeping it: on macOS launchd would start a replacement with the LaunchAgent's \
         environment, which resolves the same tools as this daemon",
        runtime_tool_differences(daemon_version, expected_version)
    ))
}

/// The host tools the `runtime-tools` parts of two payload identities resolve
/// differently, as `tool: daemon <path>, client <path>` (`<missing>` where a
/// side resolves none), for the log line of [`host_tools_drift_kept`].
fn runtime_tool_differences(daemon_version: &str, client_version: &str) -> String {
    fn tools(version: &str) -> std::collections::BTreeMap<&str, &str> {
        version
            .split_once("|runtime-tools:")
            .map(|(_, tools)| tools)
            .unwrap_or_default()
            .split(',')
            .filter_map(|entry| entry.split_once('='))
            .collect()
    }
    let daemon = tools(daemon_version);
    let client = tools(client_version);
    let names: std::collections::BTreeSet<&str> =
        daemon.keys().chain(client.keys()).copied().collect();
    let differences: Vec<String> = names
        .into_iter()
        .filter(|name| daemon.get(name) != client.get(name))
        .map(|name| {
            format!(
                "{name}: daemon {}, client {}",
                daemon.get(name).copied().unwrap_or("<missing>"),
                client.get(name).copied().unwrap_or("<missing>")
            )
        })
        .collect();
    differences.join("; ")
}

/// [`crate::exec_handover::app_bundle_keep_reason`] for the build the client
/// identifies itself by (its expected payload identity, else the program it
/// would spawn). Off Unix there is no app bundle.
fn bundle_daemon_keep_reason(opts: &EnsureDaemonOptions, daemon_version: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let candidate = opts
            .expected_version
            .as_deref()
            .and_then(crate::current_build::payload_identity_executable)
            .or_else(|| opts.spawn_args.first().map(PathBuf::from));
        crate::exec_handover::app_bundle_keep_reason(
            &opts.pid_file_path,
            daemon_version,
            candidate.as_deref(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (opts, daemon_version);
        None
    }
}

fn payload_version_matches(
    pid_file_version: &str,
    expected_version: &str,
    policy: PayloadVersionMatch,
) -> bool {
    if pid_file_version == expected_version {
        return true;
    }
    if policy == PayloadVersionMatch::AllowAny {
        return true;
    }
    if policy != PayloadVersionMatch::AllowRuntimeToolDrift {
        return false;
    }

    let Some((pid_payload, _)) = pid_file_version.split_once("|runtime-tools:") else {
        return false;
    };
    let Some((expected_payload, _)) = expected_version.split_once("|runtime-tools:") else {
        return false;
    };
    pid_payload == expected_payload
}

/// Block on the event-driven readiness channel rather than polling for the PID
/// file. The daemon we spawn in the production path is always `current_exe`
/// (same build as this launcher), so it always signals — readiness arrives as an
/// event and a crash during initialisation surfaces as [`ReadinessError::Died`]
/// immediately instead of stalling until the backstop. The PID-file poll is kept
/// only as a fallback for an unexpected channel I/O error.
///
/// Returns the classified [`ReadinessOutcome`] so the caller can decide whether
/// to respawn (a transient `Died`) or fail (`TimedOut`). Only a genuine channel
/// I/O fault — where the fallback PID-file poll itself fails — surfaces as
/// `Err`.
async fn wait_for_readiness(
    mut waiter: ReadinessWaiter,
    pid_file_path: &Path,
    deadline: Instant,
) -> Result<ReadinessOutcome> {
    let budget = deadline.saturating_duration_since(Instant::now());
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(ReadinessOutcome::TimedOut(budget));
        }
        // The readiness wait is a blocking syscall (poll/read on Unix,
        // WaitForSingleObject on Windows); run it off the async runtime so it
        // cannot stall other tasks.
        //
        // It is issued in SLICES rather than as one `remaining`-long call, for
        // a reason that is invisible until something abandons this future.
        // `spawn_blocking` work is NOT cancelled when the future awaiting it is
        // dropped, and Tokio's runtime shutdown waits for the blocking pool to
        // drain. So a single full-budget blocking wait outlives its caller and
        // pins PROCESS EXIT for the whole backstop, even though every caller
        // above already gave up. That is exactly what happened to the recorder:
        // `send_daemon_session_event_best_effort` caps each send at 2 s, but
        // the abandoned 120 s readiness wait underneath kept the process alive,
        // making `ah agent record -- cmd /c "echo hello"` take 124.6 s (~0.3 s
        // of work) whenever the daemon failed to come up — and that cost was
        // paid by every cell of the agent version matrices.
        //
        // Slicing keeps the total backstop and the event-driven wake-up
        // identical (both backends are level-triggered, so a signal arriving
        // between slices is picked up by the next one) while capping how long
        // an abandoned wait can hold a blocking thread at one slice.
        let slice = remaining.min(READINESS_WAIT_SLICE);
        let (outcome, returned) = tokio::task::spawn_blocking(move || {
            let outcome = waiter.wait(slice);
            (outcome, waiter)
        })
        .await
        .context("readiness wait task panicked")?;
        waiter = returned;
        match outcome {
            Ok(()) => return Ok(ReadinessOutcome::Ready),
            Err(ReadinessError::Died) => return Ok(ReadinessOutcome::Died),
            // This slice expired, not the caller's budget. Loop and re-check
            // the real deadline.
            Err(ReadinessError::TimedOut) => continue,
            Err(ReadinessError::Io(err)) => {
                // The channel itself faulted; fall back to the PID-file poll so
                // a healthy daemon is still discovered.
                warn!(%err, "readiness channel error; falling back to PID-file polling");
                return wait_for_pid_file(pid_file_path, deadline)
                    .await
                    .map(|()| ReadinessOutcome::Ready);
            }
        }
    }
}

/// Wait for a daemon started in a user unit ([`SpawnedDaemon::Unit`]): ready
/// once its PID file exists and its control socket accepts a connection; died
/// as soon as its process is gone, so the caller cleans up and respawns it
/// like a detached daemon whose readiness pipe reported its death. Before,
/// such a daemon was waited for until the discovery deadline (AH-MEM-CAP
/// MEM7: about 133 s instead of 23 s for a daemon that died during
/// initialisation on nixos-ci-bare-003, 2026-11-26).
async fn wait_for_unit_daemon(
    unit: &crate::daemon_placement::StartedUnit,
    pid_file_path: &Path,
    control_sock_path: &Path,
    deadline: Instant,
) -> ReadinessOutcome {
    let budget = deadline.saturating_duration_since(Instant::now());
    loop {
        if pid_file_path.exists() && ah_ipc::connect_trusted(control_sock_path).await.is_ok() {
            return ReadinessOutcome::Ready;
        }
        if !unit.alive() {
            // It may have published both just before it exited, or handed
            // over to a daemon that won the instance lock: the caller checks
            // the instance lock before respawning.
            return ReadinessOutcome::Died;
        }
        if Instant::now() >= deadline {
            return ReadinessOutcome::TimedOut(budget);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

struct DaemonSpawnLock {
    _file: File,
}

/// Path of the lock a client holds while it discovers, spawns or respawns the
/// daemon for `pid_file` (`server.pid` → `server.pid.lock`); see
/// [`ensure_daemon_running`].
pub fn daemon_spawn_lock_path(pid_file: &Path) -> PathBuf {
    pid_file.with_extension("pid.lock")
}

/// What a process waiting for something a daemon will publish — a socket it
/// binds, a PID file it writes — can learn about that daemon without talking
/// to it: from the daemon's instance lock, the clients' spawn lock and the PID
/// file. See [`observe_daemon_start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonStartState {
    /// A daemon is running for the PID file: it holds the instance lock (from
    /// any PID namespace), or, for a daemon that predates the lock, the PID
    /// file's process is alive. `published` is its PID file once it has
    /// written one; a daemon writes it only after binding its sockets.
    Running {
        /// Boxed: the parsed PID file is far larger than the other variants
        /// (clippy `large_enum_variant`).
        published: Option<Box<crate::pidfile::DaemonPidFile>>,
    },
    /// No daemon runs, but a client holds the spawn lock: it is starting one,
    /// or backing off between respawns of one that died during
    /// initialisation ([`ensure_daemon_running`] holds the lock throughout).
    Starting,
    /// No daemon runs and nobody is starting one.
    Absent,
    /// Neither lock file exists, so this process cannot tell "nobody ever
    /// started a daemon here" from "the daemon's state directory is not
    /// visible from here" (a sandbox that hides it). Callers must not read
    /// this as [`DaemonStartState::Absent`].
    Unobservable,
}

/// Observe whether a daemon for `pid_file` is running, being started, or
/// neither. Cheap and side-effect free apart from momentary shared-lock
/// probes, which a client taking the spawn lock rides out like any other
/// contention.
pub fn observe_daemon_start(pid_file: &Path) -> DaemonStartState {
    let published = read_pid_file_opt(pid_file).ok().flatten();
    let instance_lock = crate::pidfile::instance_lock_path(pid_file);
    let pid_running = published.as_ref().is_some_and(|published| {
        published.pid != std::process::id()
            && is_pid_alive(published.pid)
            && !is_zombie(published.pid)
    });
    if daemon_instance_running(pid_file) || pid_running {
        return DaemonStartState::Running {
            published: published.map(Box::new),
        };
    }
    let spawn_lock = daemon_spawn_lock_path(pid_file);
    match lock_is_held(&spawn_lock) {
        Some(true) => DaemonStartState::Starting,
        Some(false) => DaemonStartState::Absent,
        None if instance_lock.exists() => DaemonStartState::Absent,
        None => DaemonStartState::Unobservable,
    }
}

/// Whether another open file description holds an exclusive lock on `path`;
/// `None` when the file cannot be opened.
fn lock_is_held(path: &Path) -> Option<bool> {
    let file = OpenOptions::new().read(true).open(path).ok()?;
    match FileExt::try_lock_shared(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            Some(false)
        }
        Err(err) => Some(is_lock_contention(&err)),
    }
}

async fn acquire_daemon_spawn_lock(pid_file: &Path, deadline: Instant) -> Result<DaemonSpawnLock> {
    let lock_path = daemon_spawn_lock_path(pid_file);
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create daemon client lock directory {}",
                parent.display()
            )
        })?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("failed to open daemon client lock {}", lock_path.display()))?;

    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(DaemonSpawnLock { _file: file }),
            Err(err) if is_lock_contention(&err) => {
                if Instant::now() >= deadline {
                    bail!(
                        "timed out waiting for daemon client lock {}",
                        lock_path.display()
                    );
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to lock daemon client lock {}", lock_path.display())
                });
            }
        }
    }
}

/// After asking `pid` to stop, make sure the daemon is really gone before the
/// caller deletes its PID file and socket and starts a replacement. A daemon
/// that is still running (it still holds the instance lock, or its pid is
/// alive) is an error: starting a second daemon beside it is what left two
/// daemons sharing one PID file and socket paths.
async fn ensure_daemon_stopped(pid_file: &Path, pid: u32, deadline: Instant) -> Result<()> {
    let stop_deadline = deadline.min(Instant::now() + DAEMON_STOP_GRACE);
    loop {
        // The current process is never the daemon being replaced (that PID
        // file is stale by construction), and a zombie has exited: neither is
        // a daemon still running. The instance lock is checked regardless.
        let pid_running = pid != std::process::id() && is_pid_alive(pid) && !is_zombie(pid);
        if !daemon_instance_running(pid_file) && !pid_running {
            return Ok(());
        }
        if Instant::now() >= stop_deadline {
            bail!(
                "the daemon recorded in {} (pid {pid}) is still running and cannot be reached \
                 or replaced from here; refusing to start a second daemon beside it",
                pid_file.display()
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// How long [`ensure_daemon_stopped`] waits for a daemon asked to stop.
const DAEMON_STOP_GRACE: Duration = Duration::from_secs(10);

async fn cleanup_stale(pid_file: &Path, control_sock: &Path) {
    // Never delete the coordinates of a running daemon: it would keep running,
    // unreachable, beside whatever replaces it.
    if daemon_instance_running(pid_file) {
        warn!(
            pid_file = %pid_file.display(),
            "not removing the PID file and control socket of a daemon that holds its instance lock"
        );
        return;
    }
    let _ = tokio::fs::remove_file(control_sock).await;
    let _ = tokio::fs::remove_file(pid_file).await;
}

async fn terminate_unreachable_daemon(pid: u32) {
    if pid == std::process::id() {
        warn!(
            pid,
            "PID file points at the current process; skipping SIGTERM before respawn"
        );
        return;
    }

    #[cfg(unix)]
    {
        if pid == std::process::id() {
            warn!(
                pid,
                "refusing to signal current process while cleaning up unreachable daemon PID file"
            );
            return;
        }
        // The PID came from Agent Harbor's owner-only PID file. If that
        // process cannot be reached through its advertised control socket, it
        // is no longer manageable by clients; terminate it before respawning so
        // subsequent cleanup guards cannot unlink the replacement socket.
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            warn!(
                pid,
                error = %std::io::Error::last_os_error(),
                "failed to signal unreachable daemon"
            );
            return;
        }
        for _ in 0..20 {
            if !is_pid_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        warn!(
            pid,
            "unreachable daemon still alive after SIGTERM grace period"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

async fn wait_for_pid_file(path: &Path, deadline: Instant) -> Result<()> {
    loop {
        if path.exists() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "timed out waiting for daemon PID file at {}",
                path.display()
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn connect_with_retry(path: &Path, deadline: Instant) -> Result<BoxedIpcStream> {
    loop {
        match ah_ipc::connect_trusted(path).await {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(err).with_context(|| {
                        format!(
                            "timed out waiting for daemon control socket {} to become connectable",
                            path.display()
                        )
                    });
                }
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to connect to daemon control socket {}",
                        path.display()
                    )
                });
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::process::Command;
    #[cfg(unix)]
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A unique log file for one test (AGENTS.md § Test writing guidelines).
    fn discovery_timeout_test_log(test_name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-server-client-{test_name}-{}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("starting {test_name}\n")).expect("write test log");
        path
    }

    fn append_discovery_timeout_test_log(path: &Path, line: &str) {
        use std::io::Write as _;
        let mut file = OpenOptions::new().append(true).open(path).expect("open test log");
        writeln!(file, "{line}").expect("append test log");
    }

    /// Resolve the override from a fake environment holding `value` under
    /// exactly the name `AH_DAEMON_DISCOVERY_TIMEOUT`, so a renamed or
    /// misspelled variable makes the lookup miss and the tests fail.
    fn resolve_with(value: &str) -> Result<Duration, InvalidDaemonDiscoveryTimeout> {
        let value = value.to_string();
        resolve_daemon_discovery_timeout(move |name| {
            (name == "AH_DAEMON_DISCOVERY_TIMEOUT").then_some(value)
        })
    }

    /// `AH_DAEMON_DISCOVERY_TIMEOUT` takes the configuration duration syntax
    /// (`specs/Configuration.md`): a bare number is seconds, `s`/`m`/`h`/`d`
    /// are units. A recorder slows a daemon's cold start by an order of
    /// magnitude (a hub recorded under MCR took about 20 minutes to listen),
    /// so the harness that records it must be able to raise every
    /// cross-process discovery wait at once.
    #[test]
    fn daemon_discovery_timeout_override_accepts_the_config_duration_syntax() {
        let log = discovery_timeout_test_log(
            "daemon_discovery_timeout_override_accepts_the_config_duration_syntax",
        );
        for (raw, expected) in [
            ("45m", Duration::from_secs(45 * 60)),
            ("1800", Duration::from_secs(1800)),
            (" 2h ", Duration::from_secs(2 * 60 * 60)),
            ("365d", Duration::from_secs(365 * 24 * 60 * 60)),
        ] {
            let resolved = resolve_with(raw);
            append_discovery_timeout_test_log(&log, &format!("{raw:?} -> {resolved:?}"));
            assert_eq!(resolved, Ok(expected), "{raw:?} (log: {})", log.display());
        }
    }

    /// Unset or blank keeps the 120 s default; that is not an error.
    #[test]
    fn daemon_discovery_timeout_unset_or_blank_is_the_default() {
        let log =
            discovery_timeout_test_log("daemon_discovery_timeout_unset_or_blank_is_the_default");
        assert_eq!(
            resolve_daemon_discovery_timeout(|_| None),
            Ok(DEFAULT_DAEMON_DISCOVERY_TIMEOUT)
        );
        for raw in ["", "   "] {
            assert_eq!(
                resolve_with(raw),
                Ok(DEFAULT_DAEMON_DISCOVERY_TIMEOUT),
                "{raw:?}"
            );
        }
        assert_eq!(DEFAULT_DAEMON_DISCOVERY_TIMEOUT, Duration::from_secs(120));
        append_discovery_timeout_test_log(&log, "unset and blank resolve to 120s");
    }

    /// A value the operator set but that cannot be used (malformed, zero, or
    /// past the one-year ceiling, which also keeps `Instant + timeout` from
    /// overflowing) is an error naming the variable, not a quiet fallback: a
    /// harness that wrote `2hours` must learn it is running with 120 s.
    #[test]
    fn an_unusable_daemon_discovery_timeout_is_an_error_naming_the_variable() {
        let log = discovery_timeout_test_log(
            "an_unusable_daemon_discovery_timeout_is_an_error_naming_the_variable",
        );
        for raw in [
            "2hours",
            "1.5h",
            "ten minutes",
            "0",
            "0s",
            "366d",
            "18446744073709551615",
        ] {
            let resolved = resolve_with(raw);
            append_discovery_timeout_test_log(&log, &format!("{raw:?} -> {resolved:?}"));
            let error = resolved.expect_err(&format!(
                "{raw:?} must be rejected (log: {})",
                log.display()
            ));
            let message = error.to_string();
            assert!(
                message.contains("AH_DAEMON_DISCOVERY_TIMEOUT") && message.contains("120s"),
                "the error names the variable and the default it falls back to: {message}"
            );
        }
    }

    /// `observe_daemon_start` tells a running daemon (instance lock held), a
    /// daemon being started (spawn lock held), neither (once the lock files
    /// exist) and "cannot tell" (no lock file is visible) apart — what a
    /// process waiting for the daemon's socket decides on.
    #[tokio::test]
    async fn observe_daemon_start_reads_the_daemon_and_spawn_locks() {
        let directory = tempfile::tempdir().expect("daemon directory");
        let pid_file = directory.path().join("server.pid");
        let deadline = || std::time::Instant::now() + Duration::from_secs(5);

        assert_eq!(
            observe_daemon_start(&pid_file),
            DaemonStartState::Unobservable
        );

        let spawning =
            acquire_daemon_spawn_lock(&pid_file, Instant::now() + Duration::from_secs(5))
                .await
                .expect("take the spawn lock");
        assert_eq!(observe_daemon_start(&pid_file), DaemonStartState::Starting);

        let daemon = crate::pidfile::acquire_instance_lock(&pid_file, deadline())
            .await
            .expect("take the instance lock")
            .expect("no other daemon holds it");
        assert_eq!(
            observe_daemon_start(&pid_file),
            DaemonStartState::Running { published: None }
        );
        drop(spawning);
        let published = crate::pidfile::DaemonPidFile {
            pid: std::process::id(),
            version: "test".into(),
            started_at: "now".into(),
            control_sock: directory.path().join("control.sock"),
            task_manager_sock: Some(directory.path().join("task-manager.sock")),
            ..Default::default()
        };
        crate::pidfile::write_pid_file_atomic(&pid_file, &published).expect("publish");
        assert_eq!(
            observe_daemon_start(&pid_file),
            DaemonStartState::Running {
                published: Some(Box::new(published.clone()))
            }
        );

        // The daemon exits: its PID file names this very process, which is
        // never the daemon, so only the released lock speaks.
        drop(daemon);
        assert_eq!(observe_daemon_start(&pid_file), DaemonStartState::Absent);
    }

    /// A real contended `try_lock_exclusive` must be classified as contention on
    /// every platform, and a genuine failure must not be.
    ///
    /// This pins the platform difference `is_lock_contention` exists for: on
    /// Windows the contention error is `ERROR_LOCK_VIOLATION`, which `std`
    /// decodes to `Uncategorized`, so a `WouldBlock`-only guard makes the first
    /// contended daemon-spawn lock a hard error instead of a retry — and two
    /// clients then each fork their own daemon rather than one waiting for the
    /// other's PID file.
    #[test]
    fn contended_daemon_spawn_lock_is_classified_as_contention_not_failure() {
        let directory = tempfile::tempdir().expect("create lock directory");
        let lock_path = directory.path().join("daemon.pid.lock");

        let open_lock = || {
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open daemon spawn lock file")
        };
        let holder = open_lock();
        let contender = open_lock();

        holder.try_lock_exclusive().expect("uncontended lock must be granted");
        let error = contender
            .try_lock_exclusive()
            .expect_err("a second exclusive lock on a held file must fail");
        assert!(
            is_lock_contention(&error),
            "contended daemon spawn lock reported kind {:?} / os error {:?}, which the retry \
             loop would treat as a hard failure and skip the wait entirely",
            error.kind(),
            error.raw_os_error()
        );

        // The predicate must stay narrow. Pin *real* raw OS codes, not just a
        // synthetic `io::Error::from(ErrorKind::...)` — a synthetic error has no
        // `raw_os_error()`, so a predicate broadened to "any OS-level error is
        // contention" would still satisfy it. Misclassifying one of these would
        // spin until `deadline` and then report a timeout, discarding the cause.
        #[cfg(windows)]
        let hard_failures: &[(i32, &str)] = &[
            (5, "ERROR_ACCESS_DENIED"),
            (2, "ERROR_FILE_NOT_FOUND"),
            (6, "ERROR_INVALID_HANDLE"),
            (112, "ERROR_DISK_FULL"),
            (123, "ERROR_INVALID_NAME"),
            (1224, "ERROR_USER_MAPPED_FILE"),
        ];
        #[cfg(unix)]
        let hard_failures: &[(i32, &str)] = &[
            (libc::EACCES, "EACCES"),
            (libc::ENOENT, "ENOENT"),
            (libc::EBADF, "EBADF"),
            (libc::ENOSPC, "ENOSPC"),
            (libc::EROFS, "EROFS"),
        ];
        for (raw, name) in hard_failures {
            let hard = std::io::Error::from_raw_os_error(*raw);
            assert!(
                !is_lock_contention(&hard),
                "{name} ({raw}) was classified as lock contention, so a genuine failure would \
                 be retried until the discovery deadline and then reported as a timeout \
                 instead of as {hard}"
            );
        }
        assert!(
            !is_lock_contention(&std::io::Error::from(ErrorKind::PermissionDenied)),
            "a permission failure must not be retried as contention"
        );

        FileExt::unlock(&holder).expect("release the holder lock");
        contender.try_lock_exclusive().expect("lock must be grantable once released");
        FileExt::unlock(&contender).expect("release the contender lock");
    }

    /// Build the `--log-file <path>` shape [`spawn_detached`] recognises.
    fn spawn_args_with_log_file(path: &Path) -> Vec<OsString> {
        vec![
            OsString::from("ah"),
            OsString::from("--log-file"),
            path.as_os_str().to_os_string(),
            OsString::from("server"),
            OsString::from("start"),
        ]
    }

    /// A daemon that dies during initialisation must report WHY, not just where
    /// the answer was written.
    ///
    /// Regression: the launcher used to say "check the daemon log" and name a
    /// path. On a CI worker that path is inside a workspace that is discarded
    /// with the job, so the failure transcript — the only surviving record —
    /// described the symptom and pointed at a file nobody could open.
    #[test]
    fn daemon_log_excerpt_quotes_the_reason_the_daemon_exited() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("daemon.log");
        std::fs::write(
            &log,
            "thread 'main' panicked: binding IPC listener failed\n",
        )
        .unwrap();

        let excerpt = daemon_log_excerpt(&spawn_args_with_log_file(&log), DaemonFate::Exited);

        assert!(
            excerpt.contains("binding IPC listener failed"),
            "the daemon's own last words must appear in the excerpt, got: {excerpt}"
        );
        assert!(
            excerpt.contains(&log.display().to_string()),
            "the excerpt must still name the log it quotes, got: {excerpt}"
        );
    }

    /// The excerpt is bounded, and bounded from the END: a daemon says why it
    /// is failing last, and a reused log must not be able to push an arbitrary
    /// amount of text into an error message.
    #[test]
    fn daemon_log_excerpt_is_a_bounded_tail() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("daemon.log");
        let mut contents = "EARLIEST-LINE\n".to_string();
        contents.push_str(&"filler line that is not the interesting one\n".repeat(400));
        contents.push_str("LATEST-LINE\n");
        assert!(
            contents.len() as u64 > DAEMON_LOG_EXCERPT_BYTES,
            "the fixture must exceed the excerpt bound to test it"
        );
        std::fs::write(&log, &contents).unwrap();

        let excerpt = daemon_log_excerpt(&spawn_args_with_log_file(&log), DaemonFate::Exited);

        assert!(
            excerpt.contains("LATEST-LINE"),
            "the tail must retain the most recent output, got: {excerpt}"
        );
        assert!(
            !excerpt.contains("EARLIEST-LINE"),
            "the excerpt must be bounded, not the whole log, got: {excerpt}"
        );
    }

    /// DBISO-M1: the handshake compares the daemon's recorded build identity
    /// with the client's and names both when they differ.
    #[test]
    fn build_identity_mismatch_names_both_builds() {
        use ah_domain_types::BuildChannel;
        let dev = |id: &str| BuildIdentity {
            channel: BuildChannel::Dev,
            checkout_id: Some(id.to_string()),
        };
        let release = BuildIdentity {
            channel: BuildChannel::Release,
            checkout_id: None,
        };

        assert_eq!(
            describe_build_identity_mismatch(Some(&release), &release),
            None
        );
        assert_eq!(
            describe_build_identity_mismatch(Some(&dev("0123456789ab")), &dev("0123456789ab")),
            None
        );

        let channel = describe_build_identity_mismatch(Some(&release), &dev("0123456789ab"))
            .expect("channels differ");
        assert!(channel.contains("channel release"), "{channel}");
        assert!(
            channel.contains("channel dev, checkout 0123456789ab"),
            "{channel}"
        );

        let checkout =
            describe_build_identity_mismatch(Some(&dev("aaaaaaaaaaaa")), &dev("bbbbbbbbbbbb"))
                .expect("checkouts differ");
        assert!(
            checkout.contains("aaaaaaaaaaaa") && checkout.contains("bbbbbbbbbbbb"),
            "{checkout}"
        );

        let legacy = describe_build_identity_mismatch(None, &release).expect("no identity");
        assert!(legacy.contains("predates"), "{legacy}");
    }

    /// The diagnostic never masks the failure it is annotating: an absent,
    /// empty or unreadable log yields a message, not an error.
    #[test]
    fn daemon_log_excerpt_degrades_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();

        let missing = dir.path().join("never-written.log");
        let missing_excerpt =
            daemon_log_excerpt(&spawn_args_with_log_file(&missing), DaemonFate::Exited);
        assert!(
            missing_excerpt.contains("unreadable"),
            "a missing log must be reported, not swallowed, got: {missing_excerpt}"
        );

        let empty = dir.path().join("empty.log");
        std::fs::write(&empty, "").unwrap();
        let empty_excerpt =
            daemon_log_excerpt(&spawn_args_with_log_file(&empty), DaemonFate::Exited);
        assert!(
            empty_excerpt.contains("wrote nothing"),
            "an empty log is itself a finding and must be stated, got: {empty_excerpt}"
        );

        assert_eq!(
            daemon_log_excerpt(
                &[OsString::from("ah"), OsString::from("server")],
                DaemonFate::Exited
            ),
            "",
            "a spawn without --log-file must add no suffix at all"
        );
    }

    /// The two fates word an empty log differently, and the timed-out wording
    /// asserts nothing the client did not observe. The call-site mapping is
    /// covered end to end by `ensure_daemon_timeout_does_not_claim_the_daemon_exited`
    /// in `tests/readiness_handshake.rs`.
    #[test]
    fn daemon_log_excerpt_words_an_empty_log_by_fate() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.log");
        std::fs::write(&empty, "").unwrap();
        let args = spawn_args_with_log_file(&empty);

        assert_eq!(
            daemon_log_excerpt(&args, DaemonFate::ReadinessTimedOut),
            format!(
                "; the daemon wrote nothing to its log {} before the readiness timeout",
                empty.display()
            )
        );
        assert_eq!(
            daemon_log_excerpt(&args, DaemonFate::Exited),
            format!(
                "; the daemon wrote nothing to its log {} before exiting",
                empty.display()
            )
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn production_entry_refuses_when_inproc_env_set() {
        let prev = std::env::var(INPROC_ENV_VAR).ok();
        // SAFETY: tests in this module are gated by `#[serial_test::serial]`.
        std::env::set_var(INPROC_ENV_VAR, "1");

        let dir = tempfile::tempdir().unwrap();
        let opts = EnsureDaemonOptions::new(
            dir.path().join("daemon.pid"),
            dir.path().join("daemon.sock"),
        );
        let res = ensure_daemon_running(opts).await;

        match prev {
            Some(v) => std::env::set_var(INPROC_ENV_VAR, v),
            None => std::env::remove_var(INPROC_ENV_VAR),
        }

        // Use `.err().expect()` rather than `.expect_err()` because the Ok
        // type (`BoxedIpcStream` = `Box<dyn IpcStream>`) is not `Debug`,
        // which `Result::expect_err` requires for the Ok branch.
        let err = res.err().expect("production entry must refuse with INPROC env set");
        let msg = format!("{err:#}");
        assert!(
            msg.contains(INPROC_ENV_VAR),
            "expected INPROC env mention in error, got: {msg}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn production_entry_connects_to_existing_daemon_when_inproc_env_set() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let prev = std::env::var(INPROC_ENV_VAR).ok();
        // SAFETY: tests in this module are gated by `#[serial_test::serial]`.
        std::env::set_var(INPROC_ENV_VAR, "1");

        let opts = EnsureDaemonOptions::new(pid_file, control_sock);
        let res = ensure_daemon_running(opts).await;

        match prev {
            Some(v) => std::env::set_var(INPROC_ENV_VAR, v),
            None => std::env::remove_var(INPROC_ENV_VAR),
        }
        accept_task.abort();
        let _ = accept_task.await;

        drop(res.expect("INPROC guard must not block warm daemon discovery"));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn concurrent_clients_spawn_only_one_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count = Arc::new(AtomicUsize::new(0));

        fn spawner(
            spawn_count: Arc<AtomicUsize>,
        ) -> impl FnOnce(
            EnsureDaemonOptions,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + 'static {
            move |opts: EnsureDaemonOptions| {
                let spawn_count = spawn_count.clone();
                Box::pin(async move {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    if let Some(parent) = opts.control_sock_path.parent() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                    let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                    tokio::spawn(async move {
                        while let Ok(stream) = listener.accept().await {
                            drop(stream);
                        }
                    });
                    crate::pidfile::write_pid_file_atomic(
                        &opts.pid_file_path,
                        &crate::pidfile::DaemonPidFile {
                            pid: std::process::id(),
                            version: "test".to_string(),
                            started_at: chrono::Utc::now().to_rfc3339(),
                            control_sock: opts.control_sock_path,
                            ..Default::default()
                        },
                    )?;
                    Ok(())
                })
            }
        }

        let first = ensure_daemon_running_for_tests(opts.clone(), spawner(spawn_count.clone()));
        let second = ensure_daemon_running_for_tests(opts.clone(), spawner(spawn_count.clone()));
        let (first, second) = tokio::join!(first, second);

        drop(first.expect("first client connects"));
        drop(second.expect("second client connects"));
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            1,
            "concurrent foreground launchers must converge on one daemon spawn"
        );
    }

    /// A client in another PID namespace (an agent sandbox) cannot see the
    /// host daemon's pid, so `kill(pid, 0)` says "dead". Observed 2026-10-07:
    /// discovery then deleted the running daemon's PID file and socket and a
    /// second daemon started beside it. The instance lock, which the daemon
    /// holds and every process can test, must win over the pid probe.
    /// The "daemon" here is a real listener plus the real instance lock; only
    /// its pid is replaced by one that is gone, exactly what the sandbox sees.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn a_daemon_holding_its_instance_lock_is_not_replaced_when_its_pid_looks_dead() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");

        let mut listener = ah_ipc::IpcListener::bind(&control_sock).expect("bind control socket");
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        let _instance_lock = crate::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(1),
        )
        .await
        .expect("lock")
        .expect("instance lock is free");

        let mut gone = Command::new("true").spawn().expect("spawn short-lived process");
        let invisible_pid = gone.id();
        gone.wait().expect("reap");
        assert!(
            !is_pid_alive(invisible_pid),
            "the premise: the recorded pid looks dead"
        );
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: invisible_pid,
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .expect("write pid file");

        let spawned = Arc::new(AtomicUsize::new(0));
        let counter = spawned.clone();
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let res = ensure_daemon_running_for_tests(opts, move |_opts| async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await;

        drop(res.expect("discovery connects to the running daemon"));
        assert_eq!(
            spawned.load(Ordering::SeqCst),
            0,
            "no second daemon may be spawned"
        );
        assert!(
            pid_file.exists(),
            "the running daemon's PID file must survive discovery"
        );
        assert!(
            control_sock.exists(),
            "the running daemon's socket must survive discovery"
        );
        accept_task.abort();
    }

    /// The daemon's startup gate: while one process holds the instance lock,
    /// a second acquisition reports the daemon as running instead of taking it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_second_daemon_instance_lock_is_refused_while_the_first_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let deadline = || std::time::Instant::now() + Duration::from_millis(200);
        let first = crate::pidfile::acquire_instance_lock(&pid_file, deadline())
            .await
            .unwrap()
            .expect("first instance takes the lock");
        assert!(crate::pidfile::daemon_instance_running(&pid_file));
        assert!(
            crate::pidfile::acquire_instance_lock(&pid_file, deadline())
                .await
                .unwrap()
                .is_none(),
            "a second instance must not start while the first holds the lock"
        );
        drop(first);
        assert!(!crate::pidfile::daemon_instance_running(&pid_file));
        assert!(
            crate::pidfile::acquire_instance_lock(&pid_file, deadline())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn live_pid_with_missing_control_socket_is_terminated_before_respawn() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder live daemon pid");
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count_for_spawner = spawn_count.clone();
        let res = ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        drop(stream);
                    }
                });
                crate::pidfile::write_pid_file_atomic(
                    &opts.pid_file_path,
                    &crate::pidfile::DaemonPidFile {
                        pid: std::process::id(),
                        version: "test".to_string(),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
        })
        .await;

        drop(res.expect("client should respawn after replacing unreachable live daemon"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

        let mut terminated = false;
        for _ in 0..20 {
            if child.try_wait().expect("poll child").is_some() {
                terminated = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !terminated {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            terminated,
            "unreachable live daemon pid should be terminated before respawn"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn live_pid_with_missing_control_socket_does_not_signal_current_process() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count_for_spawner = spawn_count.clone();
        let res = ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        drop(stream);
                    }
                });
                crate::pidfile::write_pid_file_atomic(
                    &opts.pid_file_path,
                    &crate::pidfile::DaemonPidFile {
                        pid: std::process::id(),
                        version: "test".to_string(),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
        })
        .await;

        drop(res.expect("client should respawn without signalling itself"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

        let parsed =
            crate::pidfile::read_pid_file(&pid_file).expect("replacement PID file should exist");
        assert_eq!(parsed.pid, std::process::id());
        assert!(
            control_sock.exists(),
            "replacement daemon should publish a control socket"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn live_pid_with_runtime_tool_drift_is_reused_by_observer_policy() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder live daemon pid");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: "same-build|bin:/opt/ah:1:2:3|runtime-tools:qemu=/old".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: Some(
                "same-build|bin:/opt/ah:1:2:3|runtime-tools:qemu=/new".to_string(),
            ),
            version_match: PayloadVersionMatch::AllowRuntimeToolDrift,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count_for_spawner = spawn_count.clone();
        let res = ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        drop(stream);
                    }
                });
                crate::pidfile::write_pid_file_atomic(
                    &opts.pid_file_path,
                    &crate::pidfile::DaemonPidFile {
                        pid: std::process::id(),
                        version: opts.expected_version.unwrap_or_else(|| "test".to_string()),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
        })
        .await;

        drop(res.expect("observer discovery should reuse runtime-tool-drift daemon"));
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            0,
            "observer discovery must not respawn on runtime-tool-only drift"
        );
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "runtime-tool drift must not terminate the live daemon"
        );

        let _ = child.kill();
        let _ = child.wait();
        accept_task.abort();
        let _ = accept_task.await;
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn live_pid_with_mismatched_version_is_reused_by_allow_any_policy() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder live daemon pid");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: "old-build".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: Some("new-build".to_string()),
            version_match: PayloadVersionMatch::AllowAny,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count_for_spawner = spawn_count.clone();
        let res = ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        drop(stream);
                    }
                });
                crate::pidfile::write_pid_file_atomic(
                    &opts.pid_file_path,
                    &crate::pidfile::DaemonPidFile {
                        pid: std::process::id(),
                        version: opts.expected_version.unwrap_or_else(|| "test".to_string()),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
        })
        .await;

        drop(res.expect("observer discovery should reuse reachable mismatched daemon"));
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            0,
            "observer discovery must not respawn on payload drift"
        );
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "payload drift must not terminate the live daemon"
        );

        let _ = child.kill();
        let _ = child.wait();
        accept_task.abort();
        let _ = accept_task.await;
    }

    /// Never displace the bundle, decided on any Unix host: a client that
    /// runs through another launcher (here the identities of the m4 incident
    /// of 2026-12-11: a client identifying by a Homebrew wrapper script, which
    /// is not an app bundle's daemon binary) keeps a live daemon whose
    /// identity names the app bundle's daemon binary, whatever its host tools.
    /// Only where the rule applies (macOS), and only for a live daemon of
    /// another build. The paths are generic and need not exist.
    #[cfg(unix)]
    #[test]
    fn a_client_through_another_launcher_keeps_the_bundle_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let bundle_daemon = "0.6.26-dev|bin:/Applications/Agent Harbor.app/Contents/Resources/cli/ah:16777232:5:9000:1765400000:0|runtime-tools:docker=<missing>,limactl=<missing>";
        let wrapper_client = "0.6.26-dev|bin:/opt/homebrew/bin/ah:16777232:7:403:1765300000:0|runtime-tools:docker=/opt/homebrew/bin/docker,limactl=/opt/homebrew/bin/limactl";
        let mut opts = EnsureDaemonOptions::new(
            dir.path().join("server.pid"),
            dir.path().join("daemon.sock"),
        );
        opts.spawn_args = vec!["/opt/homebrew/bin/ah".into()];
        opts.expected_version = Some(wrapper_client.to_string());

        let kept = bundle_daemon_kept(true, true, &opts, bundle_daemon);
        assert!(
            kept.as_deref()
                .is_some_and(|note| note
                    .contains("/Applications/Agent Harbor.app/Contents/Resources/cli/ah")),
            "the bundle's daemon must be kept, got {kept:?}"
        );
        assert_eq!(
            bundle_daemon_kept(false, true, &opts, bundle_daemon),
            None,
            "the rule is macOS's only"
        );
        assert_eq!(
            bundle_daemon_kept(true, false, &opts, bundle_daemon),
            None,
            "a matching or dead daemon needs no keep decision"
        );
        // A client of the bundle build itself is not a non-bundle client, so
        // this rule does not keep the daemon for it.
        opts.expected_version = Some(bundle_daemon.replace("<missing>", "/x"));
        opts.spawn_args = vec!["/Applications/Agent Harbor.app/Contents/Resources/cli/ah".into()];
        assert_eq!(bundle_daemon_kept(true, true, &opts, bundle_daemon), None);
    }

    /// "Host tools alone never replace a macOS daemon" (specs/Live-Upgrades.md
    /// § Daemon replacement (LU-M2), approved 2026-12-12), decided on any
    /// host: the identities of the m4 incident of 2026-12-11 once the daemon
    /// names the bundle, a client of the same bundle build whose `PATH`
    /// resolves Docker and Lima while launchd's does not. A strict client on
    /// macOS keeps that daemon and logs which tools differ; off macOS the
    /// decision is left to the rules there (OD-18), and a daemon that differs
    /// in more than the host tools is not kept by this rule.
    #[test]
    fn host_tools_alone_never_replace_a_macos_daemon() {
        let daemon = "0.6.26-dev|bin:/Applications/Agent Harbor.app/Contents/Resources/cli/ah:16777232:5:9000:1765400000:0|runtime-tools:docker=<missing>,limactl=<missing>,ssh=/usr/bin/ssh";
        let client = "0.6.26-dev|bin:/Applications/Agent Harbor.app/Contents/Resources/cli/ah:16777232:5:9000:1765400000:0|runtime-tools:docker=/opt/homebrew/bin/docker,limactl=/opt/homebrew/bin/limactl,ssh=/usr/bin/ssh";

        let kept = host_tools_drift_kept(true, true, Some(client), daemon);
        let note =
            kept.expect("a strict macOS client must keep a daemon differing only in host tools");
        assert!(
            note.contains("docker") && note.contains("/opt/homebrew/bin/docker"),
            "the note names each differing tool and both resolutions: {note}"
        );
        assert!(note.contains("limactl"), "{note}");
        assert!(
            !note.contains("ssh"),
            "a tool both resolve alike is not a difference: {note}"
        );

        assert_eq!(
            host_tools_drift_kept(false, true, Some(client), daemon),
            None,
            "off macOS the OD-18 rules decide, unchanged"
        );
        assert_eq!(
            host_tools_drift_kept(true, false, Some(client), daemon),
            None,
            "a matching or dead daemon needs no keep decision"
        );
        assert_eq!(host_tools_drift_kept(true, true, None, daemon), None);
        // Another binary (another build) is not a host-tool difference.
        let other_build = client.replace(":9000:", ":9001:");
        assert_eq!(
            host_tools_drift_kept(true, true, Some(&other_build), daemon),
            None
        );
        let other_version = client.replace("0.6.26-dev", "0.6.27");
        assert_eq!(
            host_tools_drift_kept(true, true, Some(&other_version), daemon),
            None
        );
    }

    /// AQ7 review, defect 2: after an in-place hand-over fell back, the daemon
    /// is the retained previous build serving in place of the build that
    /// failed, and it publishes its own identity. A strict client of that
    /// failed build keeps it instead of replacing it: a replacement would
    /// start the failed build's program, which execs the same previous build,
    /// so every client launch would restart the daemon for nothing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn a_client_of_a_build_that_failed_in_place_keeps_the_previous_build_serving() {
        use crate::exec_handover::{BuildRecord, KnownBadBuild, previous_build_dir};
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let bundle = dir.path().join("App.app/Contents/Resources/cli/ah");
        std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
        std::fs::write(&bundle, b"the failed build").unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(previous_build_dir(&pid_file))
            .unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        std::fs::write(&retained, b"the previous build").unwrap();
        let identity = |path: &Path| {
            let record = BuildRecord::of_target(path).unwrap();
            let payload = format!(
                "0.6.17|bin:{}:{}:{}:{}:{}:{}|runtime-tools:qemu=/x",
                path.canonicalize().unwrap().display(),
                record.dev,
                record.ino,
                record.len,
                record.mtime,
                record.mtime_nsec
            );
            (record, payload)
        };
        let (bad, client_version) = identity(&bundle);
        let (good, daemon_version) = identity(&retained);
        crate::exec_handover::write_known_bad(
            &pid_file,
            &KnownBadBuild {
                bad,
                good,
                reason: "the new build was not ready within 2s".to_string(),
                request_id: "r".to_string(),
                recorded_at_ms: 0,
            },
        )
        .unwrap();
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder daemon pid");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: daemon_version,
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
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
        .unwrap();
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let spawn_count_for_spawner = spawn_count.clone();
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec![bundle.clone().into_os_string()],
            spawn_env: Vec::new(),
            expected_version: Some(client_version),
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let res = ensure_daemon_running_for_tests(opts, move |_opts| {
            spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { anyhow::bail!("the test spawner must not be called") })
        })
        .await;
        drop(res.expect("the previous build serving in place of the failed one is used"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 0, "no replacement");
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "the daemon serving in place of the failed build must not be terminated"
        );
        let _ = child.kill();
        let _ = child.wait();
        accept_task.abort();
        let _ = accept_task.await;
    }

    /// Never displace the bundle (operator decision of 2026-11-21): on macOS
    /// a strict client of a non-bundle build (here a Nix-store path; the
    /// paths are generic and need not exist) keeps a live daemon that runs an
    /// app bundle's daemon binary instead of replacing it.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[serial_test::serial]
    async fn a_client_of_a_non_bundle_build_keeps_the_app_bundle_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder daemon pid");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: "0.6.17|bin:/Applications/Agent Harbor.app/Contents/Resources/cli/ah:1:2:3:4:5|runtime-tools:q=/x".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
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
        .unwrap();
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let spawn_count_for_spawner = spawn_count.clone();
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["/nix/store/abc-agent-harbor/bin/ah".into()],
            spawn_env: Vec::new(),
            expected_version: Some(
                "0.6.17|bin:/nix/store/abc-agent-harbor/bin/ah:6:7:8:9:10|runtime-tools:q=/x"
                    .to_string(),
            ),
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let res = ensure_daemon_running_for_tests(opts, move |_opts| {
            spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { anyhow::bail!("the test spawner must not be called") })
        })
        .await;
        drop(res.expect("the app bundle's daemon is used"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 0, "no replacement");
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "the app bundle's daemon must not be terminated"
        );
        let _ = child.kill();
        let _ = child.wait();
        accept_task.abort();
        let _ = accept_task.await;
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn live_pid_with_mismatched_version_is_replaced_before_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec sleep 30")
            .spawn()
            .expect("spawn placeholder stale daemon pid");
        let mut listener = ah_ipc::IpcListener::bind(&control_sock).unwrap();
        let accept_task = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                drop(stream);
            }
        });
        crate::pidfile::write_pid_file_atomic(
            &pid_file,
            &crate::pidfile::DaemonPidFile {
                pid: child.id(),
                version: "old-build".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                ..Default::default()
            },
        )
        .unwrap();

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            expected_version: Some("new-build".to_string()),
            version_match: PayloadVersionMatch::Exact,
            overall_timeout: Duration::from_secs(5),
            launchd_registration: None,
        };
        let spawn_count_for_spawner = spawn_count.clone();
        let res = ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                spawn_count_for_spawner.fetch_add(1, Ordering::SeqCst);
                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        drop(stream);
                    }
                });
                crate::pidfile::write_pid_file_atomic(
                    &opts.pid_file_path,
                    &crate::pidfile::DaemonPidFile {
                        pid: std::process::id(),
                        version: opts.expected_version.unwrap_or_else(|| "test".to_string()),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
        })
        .await;

        drop(res.expect("client should respawn after replacing version-mismatched daemon"));
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

        let mut terminated = false;
        for _ in 0..20 {
            if child.try_wait().expect("poll child").is_some() {
                terminated = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !terminated {
            let _ = child.kill();
            let _ = child.wait();
        }
        accept_task.abort();
        let _ = accept_task.await;
        assert!(
            terminated,
            "version-mismatched daemon pid should be terminated before respawn"
        );
    }
}
