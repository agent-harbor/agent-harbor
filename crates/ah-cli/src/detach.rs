// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The shared detach mechanism**: a launching command spawns its work and
//! returns its coordinates instead of holding the foreground for an hour.
//!
//! `ah review` is where this was first implemented — it was
//! `crates/ah-cli/src/review_detach.rs` until M2 of
//! `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org` moved
//! `ah review`'s loop body to ah-lib and gave the module the name of what it
//! is — and nothing in it is review-specific. The *decision* lives
//! in [`crate::common_agent_flags`] (the flags, the precedence chain and each
//! command's `auto`); the *mechanism* lives here, and both have exactly one
//! implementation.
//!
//! ## What this closes
//!
//! `specs/Auto-Daemonization.md` § "Choosing foreground or detached" already
//! specifies the shape and the flags; its § "Implementation gap" names what was
//! missing:
//!
//! > 3. **One resolution helper plus its flags**, shared by every launching
//! >    command so their behaviour cannot drift apart.
//! > 4. **Coordinate output**, one line per follow-up command.
//!
//! and then records what actually happened: "`ah review` no longer waits: it
//! implements (3) and (4) *for itself*". One command had the behaviour and
//! eleven did not. This module is (3) and (4) for all of them:
//! [`run_detachable`] is the whole handoff, and
//! [`crate::common_agent_flags::detach_coordinates`] is the output — or
//! [`crate::common_agent_flags::detach_coordinates_json`] when the caller
//! passed `--json`, because the caller this exists for is the one that cannot
//! read a terminal.
//!
//! `IN_AGENT_SHELL` was honoured in exactly two files, both `ah review`'s, so a
//! supervising agent that ran any other launching command blocked for the whole
//! run. Six real campaign sessions were only usable by wrapping the command in
//! `nohup`; this is that workaround, made part of the product.
//!
//! ## `auto` is not uniform, and each command says so
//!
//! `specs/Auto-Daemonization.md` defines `auto` with three clauses, the second
//! being "stdout is not a terminal". Two of the three never apply uniformly:
//!
//! * `ah review`'s exit code **is** the review verdict — a non-zero exit means
//!   a reviewer found a blocking issue, a branch failed to collect, or the
//!   coordinator merge conflicted — and every scripted caller, CI job and
//!   `just` recipe that pipes it relies on that. Detaching on a pipe would turn
//!   that exit code into "the run was started", silently, for callers who never
//!   asked. So its `auto` is the `IN_AGENT_SHELL` clause only.
//! * A direct agent launcher (`ah claude`, `ah codex`, …) cannot use the
//!   `IN_AGENT_SHELL` clause at all, because **Agent Harbor launches agents by
//!   invoking those commands**: the daemon's executor runs `ah <agent>` for
//!   every session it starts — every reviewer of a review among them — in the
//!   daemon's own environment, which carries `IN_AGENT_SHELL` whenever the
//!   daemon was started from an agent's shell. A launcher that detached on that
//!   signal would detach those agents out from under the executor that owns
//!   their lifetime.
//!
//! So `auto` is a parameter — [`crate::common_agent_flags::DetachAuto`] — and
//! every command's choice is declared, with its argument, in
//! [`crate::common_agent_flags::LAUNCHING_COMMANDS`].
//!
//! ## Detachment by re-exec, and what owns the run afterwards
//!
//! `specs/Auto-Daemonization.md` § "Why this belongs to the daemon locally"
//! wants the local daemon to be the supervisor, and item 1 of its
//! implementation gap ("the local daemon answering session creation by
//! launching an agent") has not landed. So this detaches by re-exec: the
//! launcher fixes the run directory, hands the same argv to a `setsid` child
//! with the run directory pinned in its environment, and returns.
//!
//! **The owner/lifetime relationship is the thing most at risk here**, and it
//! is handled explicitly. `review_run_lifetime` keys on the *owner process*
//! being alive: a run whose owner marker names a live process holds all of its
//! reviewers' workspaces, and `ah review cleanup` / `cleanup-orphans` must
//! refuse to release them. Detaching moves the owner from the process the user
//! typed into to the child. So the launcher writes the owner marker **naming
//! the child**, immediately after the spawn and before it prints anything —
//! which is strictly earlier than the foreground path claims it (there, the
//! marker is written after workspaces are prepared), so the window in which a
//! sweeper could see workspaces with no live owner gets smaller rather than
//! larger. The child then rewrites the same marker with its own pid and start
//! time as it always did, and removes it when it is done with its resources.
//!
//! The marker and its reader are [`write_owner_marker_for`] and
//! [`owner_marker_names_a_live_process`], generalized out of `ah review` so
//! that the orphan protection is not re-derived per command. **Both halves
//! matter**: a pid alone, recycled into an unrelated process, would make a
//! finished run look live for ever and turn a safety rule into a leak, so the
//! marker records the owner's process *start time* beside its pid and the
//! reader refuses a pid whose start time does not match.
//!
//! **A detached run must not become an orphan.** The launcher therefore does
//! not return until it has seen the child survive [`DETACHED_CHILD_GRACE`]:
//! the one failure that a detached launch turns from an error into indefinite
//! silence is a child that cannot even start, and that child has already
//! exited by then. Past that point the child owns its own terminal state and
//! reports it the way the foreground run does — the stored report, one
//! `session.finished`, branch collection, and teardown.
//!
//! ## Nothing between registering a run's children and settling them
//!
//! A launching command registers its session (and, for `ah review`, its
//! children) *before* it decides to detach, so that no execution path can omit
//! them. That puts the handoff between the registration and the settlement,
//! and the handoff can itself fail: `current_exe` can fail, the spawn can fail,
//! and the child can die inside the grace period. On those paths neither this
//! process nor a child would settle what this process registered, leaving a
//! parent and its children reading `running` for ever — a run that silently
//! never ends, which for a detached caller is indistinguishable from one still
//! working. That residual was recorded by M3 and is closed here, structurally:
//! [`hand_off_to_a_detached_child`] takes the settler and runs it on **every**
//! failing path of its own, so a caller cannot have an early return between the
//! two that does not settle.

// A launching command intentionally prints its run's coordinates to stdout.
#![allow(clippy::disallowed_methods)]

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_notification_routing::{FinishedRun, RunStep, TerminalOutcome};
pub use ah_server::spawn::is_valid_systemd_env_name;
use ah_server::spawn::{
    DetachedOutput, spawn_detached_with_output, write_systemd_environment_file,
};
use anyhow::{Context as _, Result};

pub use crate::common_agent_flags::{
    DETACH_CONFIG_KEY, DETACH_ENV, DetachAuto, DetachFlags, DetachInputs, DetachPolicy,
    LaunchingCommand, detach_coordinates, detach_coordinates_json, resolve_detach,
};
pub use crate::run_sessions::DETACHED_CHILD_GRACE;

/// Set on the re-exec'd child so it does the work in the foreground.
///
/// An environment variable rather than an appended `--no-detach`, because the
/// child is handed the caller's argv verbatim and a caller that already passed
/// `--detach` would then be passing two conflicting flags. Also hidden from the
/// CLI surface on purpose: it is not a thing a user sets, it is how a process
/// tells its own child which half of the launch it is.
///
/// One marker for every launching command, read in one place
/// ([`detach_requested`]), because "which process am I" is not a per-command
/// question.
pub const DETACHED_CHILD_ENV: &str = "AH_DETACHED_CHILD";

/// Pins a detached `ah review` child to the run directory the launcher already
/// created, registered a session for, and printed the id of.
///
/// Without it the child would mint a fresh UUID run directory and the id the
/// caller was handed would name nothing — the single worst outcome available
/// here, because a detached run is only reachable by its id.
///
/// Review-specific by nature: what gets pinned differs per command, because
/// what carries a run's identity differs. Every other launching command pins
/// [`DETACHED_SESSION_ID_ENV`] instead, which is the identity itself.
pub const DETACHED_RUN_DIR_ENV: &str = "AH_REVIEW_DETACHED_RUN_DIR";

/// Pins a detached child to the session the launcher registered and printed.
///
/// The child settles *that* session rather than minting one of its own, which
/// is what makes the printed coordinate reach a terminal state.
pub const DETACHED_SESSION_ID_ENV: &str = "AH_DETACHED_SESSION_ID";

/// Where a detached launch keeps its per-run directory, overriding the default
/// under `AH_HOME`.
///
/// A seam, so a test can name the directory a detached launch writes into
/// instead of inferring it from the machine's state.
pub const DETACHED_RUNS_DIR_ENV: &str = "AH_DETACHED_RUNS_DIR";

/// Where a detached run's own stdout and stderr go, inside the run directory.
pub const DETACHED_LOG_NAME: &str = "detached-run.log";

/// The file naming the process that owns a run directory's resources.
///
/// A file in the run directory rather than a session row even though a detached
/// run **is** a session: the question this answers is "is the OS process that
/// owns these resources still alive", which is not what a session row records.
/// A row says `running` for as long as nobody updated it, including after the
/// process holding the resources was killed — and answering "live" for a dead
/// owner is how a workspace becomes something nothing ever reclaims.
///
/// The file holds `<pid>` optionally followed by the owner's process start
/// time, whitespace-separated. See [`write_owner_marker_for`].
const OWNER_MARKER_NAME: &str = "ah-review-run.owner";

/// The owner marker's path inside `run_dir`.
#[must_use]
pub fn owner_marker_path(run_dir: &Path) -> PathBuf {
    run_dir.join(OWNER_MARKER_NAME)
}

/// Record `pid` as the owner of `run_dir` for as long as that process lives.
///
/// The process start time is looked up and recorded with the pid so a recycled
/// pid cannot make a finished run look live for ever — which would turn a
/// safety rule into a leak.
///
/// Taking a pid rather than always meaning "this process" is what makes a
/// **detached** run safe: the launcher exits immediately, so the owner is its
/// child, and the launcher claims the run directory for that child before it
/// prints the run's id.
pub fn write_owner_marker_for_process(run_dir: &Path, pid: u32) -> Result<()> {
    write_owner_marker_for(run_dir, pid, process_start_time(pid))
}

/// The start time the operating system reports for `pid`, or `None` if it is
/// already gone.
#[must_use]
pub fn process_start_time(pid: u32) -> Option<u64> {
    ah_proc_contain::identity::start_time(pid)
}

/// Write the owner marker for an arbitrary process. Exposed so a test can build
/// the run directory of a live run, or of one whose pid has been recycled,
/// through the same writer production uses instead of a hand-rolled format.
///
/// A `None` start time still names the pid, and
/// [`owner_marker_names_a_live_process`] then falls back to a liveness check
/// alone.
pub fn write_owner_marker_for(run_dir: &Path, pid: u32, start_time: Option<u64>) -> Result<()> {
    let contents = match start_time {
        Some(start_time) => format!("{pid} {start_time}\n"),
        None => format!("{pid}\n"),
    };
    let path = owner_marker_path(run_dir);
    std::fs::write(&path, contents)
        .with_context(|| format!("failed to write run owner marker {}", path.display()))
}

/// Drop the owner marker once the run has finished with its resources. Purely
/// hygiene: a marker naming a dead process already reads as "not live", so a
/// run that is killed before it gets here does not strand anything.
pub fn remove_owner_marker(run_dir: &Path) {
    let path = owner_marker_path(run_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::debug!(
                marker = %path.display(),
                error = %error,
                "could not remove the run owner marker"
            );
        }
    }
}

/// Whether `pid` is a parent, grandparent, … of this process.
///
/// Walks at most a few dozen levels, which is far deeper than any real process
/// tree a run builds (`ah review` → `node` loop → `ah review cleanup`), and stops
/// at a process that has none.
fn is_an_ancestor_of_this_process(pid: u32) -> bool {
    let mut current = std::process::id();
    for _ in 0..64 {
        let Some(parent) = ah_proc_contain::identity::parent_pid(current) else {
            return false;
        };
        if parent == pid {
            return true;
        }
        if parent == current {
            return false;
        }
        current = parent;
    }
    false
}

/// Whether the process that owns `run_dir` is still running.
///
/// False for a run directory with no marker (every run written before the
/// lifetime rule, and every run that has finished), and false for a marker
/// whose pid is gone **or has been recycled into a different process**. Both
/// defaults are "not live" on purpose: the failure mode of guessing "live" is a
/// resource nothing ever reclaims.
///
/// The start-time half is the half that is easy to drop and expensive to have
/// dropped. Pids are reused; without it, a marker left behind by a crashed
/// owner starts reading "live" again as soon as the operating system hands its
/// number to something else, and the run's workspaces become permanently
/// unreclaimable. See `test_the_orphan_guard_refuses_a_recycled_pid`.
#[must_use]
pub fn owner_marker_names_a_live_process(run_dir: &Path) -> bool {
    let path = owner_marker_path(run_dir);
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return false;
    };
    let mut fields = contents.split_whitespace();
    let Some(pid) = fields.next().and_then(|field| field.parse::<u32>().ok()) else {
        return false;
    };
    if pid == std::process::id() || is_an_ancestor_of_this_process(pid) {
        // This process is the owner, or runs on its behalf — a review run's
        // ah-lib loop, and the `ah review cleanup` it runs for its own teardown,
        // are descendants of the `ah review` process that claimed the run — so
        // whoever is asking is the run itself and already knows. Answering
        // "live" here would make a run unable to release its own resources.
        return false;
    }
    let recorded_start_time = fields.next().and_then(|field| field.parse::<u64>().ok());
    let Some(process) = ah_proc_contain::identity::probe(pid) else {
        return false;
    };
    match recorded_start_time {
        Some(recorded) => process.start_time == recorded,
        None => true,
    }
}

/// Read every layer out of this process and resolve the decision for
/// `command`.
///
/// The one reader of the environment, so a command cannot consult a layer this
/// one does not — which is the drift `specs/Auto-Daemonization.md` item 3
/// exists to prevent.
pub fn detach_requested(
    command: &LaunchingCommand,
    flags: DetachFlags,
    repo_root: Option<&Path>,
) -> bool {
    resolve_detach(
        &DetachInputs {
            detached_child: this_process_is_a_detached_child(),
            flag_detach: flags.detach,
            flag_no_detach: flags.no_detach,
            environment: non_empty(std::env::var(DETACH_ENV).ok()),
            config: crate::session_progress::config_string(repo_root, DETACH_CONFIG_KEY),
            in_agent_shell: std::env::var_os(crate::review::IN_AGENT_SHELL_ENV).is_some(),
            stdout_is_terminal: std::io::IsTerminal::is_terminal(&std::io::stdout()),
        },
        command.auto,
    )
}

/// Whether this process is the detached child of a launch.
///
/// One marker, one reader. Note the consequence, which is deliberate: a
/// detached child's own sub-launches inherit the marker and stay in that
/// child's foreground, so the detach chain is one level deep and a supervising
/// agent's `ah session stop <id>` reaches the whole of the work it started. A
/// grandchild that genuinely wants its own detached run asks for it with
/// `--detach`, which sits above the marker's layer for exactly that reason.
#[must_use]
pub fn this_process_is_a_detached_child() -> bool {
    std::env::var_os(DETACHED_CHILD_ENV).is_some()
}

/// The run directory a detached `ah review` child was pinned to, if this is
/// one.
#[must_use]
pub fn detached_child_run_dir() -> Option<PathBuf> {
    let dir = non_empty(std::env::var(DETACHED_RUN_DIR_ENV).ok())?;
    Some(PathBuf::from(dir))
}

/// The session a detached child was pinned to, if this is one.
#[must_use]
pub fn detached_child_session_id() -> Option<String> {
    non_empty(std::env::var(DETACHED_SESSION_ID_ENV).ok())
}

/// Where a detached launch of `session_id` keeps its log and its owner marker.
///
/// Beside the daemon database — the same directory the run's stored report
/// lives in — rather than in the repository's `target/`, because a detached run
/// outlives the working tree it was started from and a `cargo clean` must not
/// take its log with it. `AH_DETACHED_RUNS_DIR` overrides it.
pub fn detached_run_dir(session_id: &str) -> Result<PathBuf> {
    if let Some(root) = non_empty(std::env::var(DETACHED_RUNS_DIR_ENV).ok()) {
        return Ok(PathBuf::from(root).join(session_id));
    }
    let database = ah_local_db::Database::default_daemon_path()
        .context("could not determine the Agent Harbor daemon database path")?;
    let base = database.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    Ok(base.join("detached-runs").join(session_id))
}

/// What the launcher asks for.
pub struct DetachedRunRequest<'a> {
    /// The program to re-exec. Production passes [`std::env::current_exe`];
    /// a test passes a stand-in so the spawn, the owner marker and the
    /// early-death check are exercised without an hour-long run.
    pub program: PathBuf,
    /// The arguments after the program. Production passes this process's own,
    /// verbatim, so the child does exactly the work the caller asked for.
    pub argv: Vec<OsString>,
    /// The run directory the launcher has already created.
    pub run_dir: &'a Path,
    /// Environment the child needs beyond [`DETACHED_CHILD_ENV`]: whatever
    /// pins it to the identity the launcher already printed.
    pub child_env: Vec<(OsString, OsString)>,
    /// How long to wait before believing the child is alive.
    pub grace: Duration,
}

/// A detached child that is running.
#[derive(Debug, Clone)]
pub struct DetachedRunLaunch {
    /// The child's pid, which is also the run's owner.
    pub child_pid: u32,
    /// Where the child's stdout and stderr are being appended.
    pub log_path: PathBuf,
}

impl DetachedRunLaunch {
    /// The line a detached launch prints beneath its coordinates.
    ///
    /// Not part of the advertised interface — `ah session report` and the
    /// coordinate block are — but a detached run's own output has to be
    /// findable, because it is where an infrastructure failure says why. One
    /// implementation, so every command's detached launch is recognisable by
    /// the same line.
    #[must_use]
    pub fn diagnostic_line(&self) -> String {
        format!(
            "detached: pid {}, output {}",
            self.child_pid,
            self.log_path.display()
        )
    }
}

/// The two ways a detached launch can end.
pub enum DetachedRunOutcome {
    /// The child survived the grace period and owns the run.
    Running(DetachedRunLaunch),
    /// The child exited within the grace period, so the run never started.
    /// The launcher's caller reports this as a failed run rather than printing
    /// coordinates for something that is already over.
    DiedImmediately {
        /// Coordinates, still useful: the log is where it said why.
        launch: DetachedRunLaunch,
        /// The child's exit status.
        status: ExitStatus,
        /// The tail of the child's log, so the failure is in the error itself.
        log_tail: String,
    },
}

/// Spawn the run in a detached child and claim the run directory for it.
///
/// Returns as soon as the child is known to be alive. See the module docs for
/// why the owner marker is written here, naming the child, before anything is
/// printed.
pub async fn launch_detached_run(request: DetachedRunRequest<'_>) -> Result<DetachedRunOutcome> {
    let DetachedRunRequest {
        program,
        argv,
        run_dir,
        child_env,
        grace,
    } = request;

    std::fs::create_dir_all(run_dir)
        .with_context(|| format!("failed to create run dir {}", run_dir.display()))?;
    let log_path = run_dir.join(DETACHED_LOG_NAME);

    let mut args = Vec::with_capacity(argv.len() + 1);
    args.push(program.clone().into_os_string());
    args.extend(argv);

    let mut env = vec![(OsString::from(DETACHED_CHILD_ENV), OsString::from("1"))];
    // The session waiting on this run, carried on the supervisor channel.
    // A detached child starts from the daemon's sanitized environment
    // (`ah_server::spawn`), which withholds every session variable — among
    // them `AH_SESSION_ID`, which names the agent session the launch ran
    // inside — so without this the child's `session.finished` would go to its
    // own queue, where the agent waiting on it never reads
    // (`specs/Sub-Session-Reporting.md` § "Which launches are sub-session
    // launches": `AH_NOTIFY_SESSION_ID`, else an enclosing `AH_SESSION_ID`).
    env.extend(
        crate::session_progress::supervisor_channel_env_for_children()
            .into_iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    env.extend(child_env);

    let mut child =
        spawn_detached_with_output(args, env, DetachedOutput::SharedFile(log_path.clone()))
            .with_context(|| {
                format!(
                    "failed to launch the detached run via {}",
                    program.display()
                )
            })?;
    let child_pid = child.id();
    let launch = DetachedRunLaunch {
        child_pid,
        log_path: log_path.clone(),
    };

    // Claim the run directory for the child BEFORE returning, so nothing that
    // reads `review_run_lifetime` can see this run as finished while its child
    // is preparing workspaces. The child rewrites the same marker with its own
    // start time once it owns its resources.
    write_owner_marker_for_process(run_dir, child_pid)?;

    tokio::time::sleep(grace).await;
    match child.try_wait() {
        Ok(Some(status)) => {
            // The run never started, so the claim must go: leaving a marker
            // that names a dead pid would read as "finished" anyway, but
            // removing it is the honest state and keeps the next `ah review
            // cleanup` from having to reason about a pid at all.
            remove_owner_marker(run_dir);
            Ok(DetachedRunOutcome::DiedImmediately {
                launch,
                status,
                log_tail: log_tail(&log_path),
            })
        }
        Ok(None) => Ok(DetachedRunOutcome::Running(launch)),
        Err(error) => {
            // Could not tell. Treat it as alive: the child was spawned, and
            // declaring a live run dead is the failure mode that lets a sweeper
            // destroy its resources.
            tracing::warn!(
                component = "ah-cli",
                operation = "detach",
                child_pid,
                "could not check on the detached run's child: {error:#}"
            );
            Ok(DetachedRunOutcome::Running(launch))
        }
    }
}

/// What a caller hands to [`hand_off_to_a_detached_child`].
pub struct DetachHandoff<'a> {
    /// The run directory the launcher has already created.
    pub run_dir: &'a Path,
    /// Environment pinning the child to the identity already printed.
    pub child_env: Vec<(OsString, OsString)>,
    /// How long to wait before believing the child is alive.
    pub grace: Duration,
}

/// Re-exec this process as a detached child, settling the caller's run on
/// **every** path that fails.
///
/// ## Why the settler is an argument
///
/// A launching command registers its session, and its children, before it
/// decides to detach — so that no execution path can omit them. The handoff
/// therefore sits between the registration and the settlement, and three things
/// in it can fail: resolving `current_exe`, the spawn itself, and the
/// early-death check. If the caller did those with `?`, each would be an early
/// return that leaves a parent and its children reading `running` with nobody
/// to settle them: not an ordering violation, because the parent never goes
/// terminal, but a run that silently never ends — which for a detached caller
/// is indistinguishable from one still working.
///
/// Taking the settler and running it here makes that structural rather than
/// asked of each caller, the same argument
/// `RunSessions::finish_run` makes for the children-before-parent sweep:
/// the list of callers grows with every `?` added above them, so the
/// enforcement belongs in the one place they all go through.
pub async fn hand_off_to_a_detached_child<Settle, Settled>(
    handoff: DetachHandoff<'_>,
    settle: Settle,
) -> Result<DetachedRunOutcome>
where
    Settle: FnOnce(TerminalOutcome) -> Settled,
    Settled: Future<Output = ()>,
{
    let program = match std::env::current_exe()
        .context("could not resolve this executable to relaunch the work detached")
    {
        Ok(program) => program,
        Err(error) => {
            settle(TerminalOutcome::Failed).await;
            return Err(error);
        }
    };
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    match launch_detached_run(DetachedRunRequest {
        program,
        argv,
        run_dir: handoff.run_dir,
        child_env: handoff.child_env,
        grace: handoff.grace,
    })
    .await
    {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            settle(TerminalOutcome::Failed).await;
            Err(error)
        }
    }
}

/// Run `body` in this process, or, when `view` is set and nothing asked for a
/// detached run, start the run detached and become its viewer.
///
/// `view` is for a recorded foreground launch in a terminal: the run keeps the
/// agent, and this process only shows it (`specs/Live-Upgrades.md` § Target
/// Process Model). A detached child never views, so its own sub-launches keep
/// the one-level detach chain [`this_process_is_a_detached_child`] describes.
pub async fn run_detachable_or_view<Body>(
    work: DetachableWork,
    view: bool,
    body: Body,
) -> Result<()>
where
    Body: Future<Output = Result<()>>,
{
    if view
        && !this_process_is_a_detached_child()
        && !detach_requested(&work.command, work.flags, work.repo_root.as_deref())
    {
        return hand_off_with(work, FOREGROUND_LAUNCH_ROLE, AfterHandoff::BecomeViewer).await;
    }
    run_detachable(work, body).await
}

/// The variable that opts a foreground launch into the attach viewer.
///
/// Off by default until the attach viewer has every command of the in-process
/// viewer (status row, `Ctrl+^` palette and leader, the F4 view switch):
/// `specs/Live-Upgrades.md` § What the foreground viewer still owes. With it
/// unset, `ah <agent>` keeps its in-process recorder and viewer, so a pin that
/// carries this code does not take those commands away from new sessions.
pub const FOREGROUND_VIEWER_ENV: &str = "AH_FOREGROUND_VIEWER";

/// Whether `value` (the variable's value, if set) opts a foreground launch into
/// the attach viewer. Only `1` does: any other value, or unset, keeps the
/// in-process viewer.
#[must_use]
pub fn foreground_viewer_wanted(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| value == "1")
}

/// The transient user service a viewed run's runner is started as.
///
/// Named after the session, so the operator finds it as
/// `systemctl --user status ah-runner-<id>.service`.
#[must_use]
pub fn runner_unit_name(session_id: &str) -> String {
    format!("ah-runner-{session_id}")
}

/// Whether a systemd user manager answers on this host, so a transient service
/// can be started through it. Always false off Linux.
///
/// `specs/Live-Upgrades.md` § Who starts the runner: with a user manager the
/// runner's parent is the manager, not the viewer or the pane.
#[must_use]
pub fn user_service_manager_available() -> bool {
    #[cfg(unix)]
    {
        ah_proc_contain::runner_env::user_manager_reachable()
    }
    #[cfg(not(unix))]
    false
}

/// [`hand_off_to_a_detached_child`] for a run parented by the user's service
/// manager: same settlement on every failure, same outcome on success.
async fn hand_off_to_a_user_unit<Settle, Settled>(
    handoff: DetachHandoff<'_>,
    unit: &str,
    settle: Settle,
) -> Result<DetachedRunOutcome>
where
    Settle: FnOnce(TerminalOutcome) -> Settled,
    Settled: Future<Output = ()>,
{
    let program = match std::env::current_exe()
        .context("could not resolve this executable to relaunch the work detached")
    {
        Ok(program) => program,
        Err(error) => {
            settle(TerminalOutcome::Failed).await;
            return Err(error);
        }
    };
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    match launch_detached_run_in_user_unit(
        DetachedRunRequest {
            program,
            argv,
            run_dir: handoff.run_dir,
            child_env: handoff.child_env,
            grace: handoff.grace,
        },
        unit,
    )
    .await
    {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            settle(TerminalOutcome::Failed).await;
            Err(error)
        }
    }
}

/// Start the run as a transient user service, `unit`, and claim its run
/// directory for its main process.
///
/// `systemd-run` returns once the unit is started, so the runner's parent is
/// the user manager and not this process. The runner gets this launcher's
/// environment, which is what the agent inherits (§ What the foreground viewer
/// still owes), plus the detached-child markers.
pub async fn launch_detached_run_in_user_unit(
    request: DetachedRunRequest<'_>,
    unit: &str,
) -> Result<DetachedRunOutcome> {
    let DetachedRunRequest {
        program,
        argv,
        run_dir,
        child_env,
        grace,
    } = request;

    std::fs::create_dir_all(run_dir)
        .with_context(|| format!("failed to create run dir {}", run_dir.display()))?;
    let log_path = run_dir.join(DETACHED_LOG_NAME);
    let working_dir = std::env::current_dir()
        .context("could not read the working directory the runner starts in")?;

    // The environment goes to the unit through a file only this user can read,
    // not onto the `systemd-run` command line: a command line is visible in
    // `/proc/<pid>/cmdline` to every local user, and the unit's `Environment`
    // property would then hold the values in plain view.
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        // The native multiplexer names the viewer's respawn spec to the process
        // it spawns in a pane; that is the launch's viewer, not the session, and
        // an `ah session attach` the agent ran must not take it for its own.
        .filter(|(name, _)| name != crate::viewer_respawn::NATIVE_SPEC_ENV)
        .collect();
    env.push((OsString::from(DETACHED_CHILD_ENV), OsString::from("1")));
    env.extend(child_env);
    let env_file = run_dir.join(RUNNER_ENV_FILE_NAME);
    write_systemd_environment_file(&env_file, &env)?;

    let mut command = tokio::process::Command::new("systemd-run");
    command
        .args(["--user", "--quiet", "--collect"])
        .arg(format!("--unit={unit}"))
        // The runner's cgroup subtree is its own: it creates the session
        // cgroup its agent runs in (specs/Agent-Session-Supervision.md §5;
        // `ah_proc_contain::linux::delegation`).
        .arg("--property=Delegate=yes")
        .arg(format!("--working-directory={}", working_dir.display()))
        .arg(format!(
            "--property=StandardOutput=append:{}",
            log_path.display()
        ))
        .arg(format!(
            "--property=StandardError=append:{}",
            log_path.display()
        ))
        .arg(format!("--property=EnvironmentFile={}", env_file.display()))
        .arg("--")
        .arg(&program)
        .args(&argv);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = command.output().await.context("failed to run systemd-run for the detached run");
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            let _ = std::fs::remove_file(&env_file);
            return Err(error);
        }
    };
    if !output.status.success() {
        let _ = std::fs::remove_file(&env_file);
        anyhow::bail!(
            "systemd-run could not start the runner unit `{unit}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    // From here the unit is running. Any failure before the launch returns must
    // stop it, or the agent would run on with no viewer and a row that reads as
    // failed.
    let started = confirm_user_unit_running(unit, run_dir, grace, &log_path).await;
    let _ = std::fs::remove_file(&env_file);
    match started {
        Ok(main_pid) => Ok(DetachedRunOutcome::Running(DetachedRunLaunch {
            child_pid: main_pid,
            log_path,
        })),
        Err(error) => {
            stop_user_unit(unit).await;
            Err(error)
        }
    }
}

/// The runner's environment file name inside the run directory.
const RUNNER_ENV_FILE_NAME: &str = "runner.env";

/// Read the unit's main process and wait out the liveness grace. Returns the
/// main pid once the unit is still active, and claims the run directory for it.
async fn confirm_user_unit_running(
    unit: &str,
    run_dir: &Path,
    grace: Duration,
    log_path: &Path,
) -> Result<u32> {
    let main_pid = unit_main_pid(unit).await?;
    write_owner_marker_for_process(run_dir, main_pid)?;
    tokio::time::sleep(grace).await;
    if !unit_is_active(unit).await {
        remove_owner_marker(run_dir);
        anyhow::bail!(
            "the runner unit `{unit}` ended before it could start; its output is in {}{}",
            log_path.display(),
            match log_tail(log_path) {
                tail if tail.is_empty() => String::new(),
                tail => format!(":\n{tail}"),
            }
        );
    }
    Ok(main_pid)
}

/// Stop a runner unit this launch started and then failed to hand over. Best
/// effort: a unit that already ended needs no stopping.
async fn stop_user_unit(unit: &str) {
    let _ = tokio::process::Command::new("systemctl")
        .args(["--user", "stop", "--quiet"])
        .arg(format!("{unit}.service"))
        .status()
        .await;
}

/// The main process of a user unit, read from the user manager.
async fn unit_main_pid(unit: &str) -> Result<u32> {
    let output = tokio::process::Command::new("systemctl")
        .args(["--user", "show", "--property=MainPID", "--value"])
        .arg(format!("{unit}.service"))
        .output()
        .await
        .context("failed to ask the user manager for the runner's process")?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0)
        .with_context(|| format!("the runner unit `{unit}` has no main process"))
}

/// Whether the user manager still reports `unit` as active.
async fn unit_is_active(unit: &str) -> bool {
    tokio::process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet"])
        .arg(format!("{unit}.service"))
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// Mark this process's tmux pane as the viewer of `session_id`, for
/// `ai-restore-sessions` (`specs/Live-Upgrades.md` § What the foreground viewer
/// still owes).
///
/// Three pane options: `@ah_attach_session` (the session), `@ah_agent_pid` (the
/// runner's main process, the root the agent runs under, which is not this
/// pane's descendant), and `@ai_tool` (the agent's CLI name, so the restore
/// lists the row as that agent). Outside tmux, or when tmux refuses, the launch
/// goes on: the marker is what restore reads, not what the run needs.
///
/// The pane's place is recorded too, in the run directory
/// ([`record_viewer_pane`]), for the focus commands of
/// `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External focus
/// commands.
fn tag_viewer_pane(
    session_id: &str,
    runner_pid: u32,
    agent: Option<AgentSoftware>,
    run_dir: &Path,
) {
    // Both variables: `TMUX_PANE` names a pane on the server `TMUX` points at,
    // and without `TMUX` tmux would look on its default server instead.
    if std::env::var_os("TMUX").is_none_or(|value| value.is_empty()) {
        return;
    }
    let Some(pane) = std::env::var_os("TMUX_PANE").filter(|pane| !pane.is_empty()) else {
        return;
    };
    let mut options = vec![
        ("@ah_attach_session", session_id.to_string()),
        ("@ah_agent_pid", runner_pid.to_string()),
    ];
    if let Some(agent) = agent {
        options.push(("@ai_tool", agent.cli_arg().to_string()));
    }
    record_viewer_pane(run_dir, &pane);
    for (name, value) in options {
        let status = std::process::Command::new("tmux")
            .args(["set-option", "-p", "-t"])
            .arg(&pane)
            .arg(name)
            .arg(&value)
            .status();
        if !status.is_ok_and(|status| status.success()) {
            tracing::debug!(
                component = "ah-cli",
                operation = "detach",
                option = name,
                "could not mark the viewer's pane; ai-restore-sessions will not find this launch"
            );
        }
    }
}

/// The file of the run directory that records where the session's viewer
/// pane is.
pub const VIEWER_PANE_RECORD: &str = "viewer-pane.json";

/// The tmux format that names a pane's place: its session, its window's id
/// and name, and its own id, tab-separated.
const PANE_PLACE_FORMAT: &str = "#{session_name}\t#{window_id}\t#{window_name}\t#{pane_id}";

/// Record where the viewer pane `pane` (the `@ah_attach_session` marker's
/// pane) is: the host, the multiplexer, its session, the window's id and
/// name and the pane's id, as [`ah_tui::external_focus::PaneRecord`] JSON in
/// [`VIEWER_PANE_RECORD`]. Best effort: a pane tmux does not describe is not
/// recorded, and the launch goes on.
fn record_viewer_pane(run_dir: &Path, pane: &std::ffi::OsStr) {
    let output = std::process::Command::new("tmux")
        .args(["display-message", "-p", "-t"])
        .arg(pane)
        .arg(PANE_PLACE_FORMAT)
        .output();
    let Some(line) = output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
    else {
        return;
    };
    let host = crate::session_import::local_host_name();
    let Some(record) = pane_record_from_tmux(&line, &host) else {
        return;
    };
    let written = serde_json::to_vec(&record)
        .map_err(std::io::Error::other)
        .and_then(|json| std::fs::write(run_dir.join(VIEWER_PANE_RECORD), json));
    if let Err(error) = written {
        tracing::debug!(
            component = "ah-cli",
            operation = "detach",
            %error,
            "could not record the viewer pane's place"
        );
    }
}

/// The place [`PANE_PLACE_FORMAT`] printed (`line`), on `host`.
fn pane_record_from_tmux(line: &str, host: &str) -> Option<ah_tui::external_focus::PaneRecord> {
    let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
    let mut next = || fields.next().map(str::to_string).filter(|value| !value.is_empty());
    let (mux_session, window_id, window, pane) = (next(), next(), next(), next());
    pane.as_ref()?;
    Some(ah_tui::external_focus::PaneRecord {
        host: (!host.is_empty()).then(|| host.to_string()),
        multiplexer: Some("tmux".to_string()),
        mux_session,
        window,
        window_id,
        pane,
    })
}

/// Replace this process with `ah session attach --launched <id>`, so the
/// terminal the launch ran in shows the run from now on.
///
/// Returns only when the replacement could not start.
#[cfg(unix)]
fn become_viewer(session_id: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let program = std::env::current_exe()
        .context("could not resolve this executable to become the run's viewer")?;
    let error = std::process::Command::new(program)
        .args(["session", "attach", "--launched", session_id])
        .exec();
    Err(anyhow::Error::new(error).context("could not start the run's viewer"))
}

#[cfg(not(unix))]
fn become_viewer(_session_id: &str) -> Result<()> {
    anyhow::bail!("a foreground launch becomes its viewer only on unix; pass --detach instead")
}

/// What a launching command tells the shared mechanism about itself.
pub struct DetachableWork {
    /// The command, and therefore its `auto` policy.
    pub command: LaunchingCommand,
    /// This invocation's `--detach` / `--no-detach`.
    pub flags: DetachFlags,
    /// Where to look for `agents.detach`, and the workspace the session row
    /// records.
    pub repo_root: Option<PathBuf>,
    /// One line describing the work, for the session row's prompt.
    pub summary: String,
    /// The agent the work will use, for the session row's agent configuration,
    /// when the command knows one.
    pub agent: Option<AgentSoftware>,
    /// This invocation's `--json`.
    ///
    /// A field here rather than a thing the detached branch infers, because the
    /// branch is taken *above* the command's body and the body is where every
    /// `if json` emission site lives. Without it a caller that asked for a
    /// machine payload got the human coordinate block — a parse error instead
    /// of a payload, for precisely the caller that cannot read a terminal.
    pub json: bool,
    /// The `--branch` the work runs in, when it names one.
    ///
    /// The session row is registered here, before the child runs, so this is
    /// the only point at which it can record where the work **really** happens.
    /// Without it the row named the live checkout with an `in_place` provider —
    /// telling the caller its work landed in the original working copy, the
    /// opposite of what happened — and `ah session diff` diffed that untouched
    /// checkout
    /// (issue `2026-10-07-session-show-reports-the-live-checkout-for-a-branch-session`, fixed in `842444bfe7`).
    pub branch: Option<String>,
    /// The launch's opt-in to continuous snapshots, recorded beside the
    /// `--branch` provider on the session row ([`LaunchSession::continuous_snapshots`]).
    /// `None` for a command that makes no such decision.
    pub continuous_snapshots: Option<ah_rest_api_contract::ContinuousSnapshots>,
    /// Where the agent's own final message is in the detached log, for a
    /// direct agent launch whose output has a readable one; `None` for every
    /// other command. See [`FinalMessageFormat`].
    pub final_message: Option<FinalMessageFormat>,
    /// The resolved priority of the session the work creates
    /// (`specs/Inbox-Prioritization.md`), recorded on the session row the
    /// detached launcher registers. `None` for a command that takes no
    /// `--priority`; the row then starts at `normal`.
    pub priority: Option<ah_domain_types::SessionPriority>,
    /// The launch's `--description`, recorded on the session row the
    /// detached launcher registers. `None` for a command that takes none.
    pub description: Option<String>,
    /// The launch's `--name` and `--replace` (`specs/Session-Handles.md`),
    /// recorded on the session row the detached launcher registers. `None`
    /// for a command that takes none, or a launch that gave no name.
    pub name: Option<crate::run_sessions::RequestedName>,
    /// The session's consent to the Manager (`specs/Manager-Agent.md`
    /// FM-AREQ8), recorded on the session row the detached launcher
    /// registers. `None` for a command that takes no `--auto-answer`, or a
    /// launch that grants nothing.
    pub manager: Option<ah_rest_api_contract::ManagerRequest>,
    /// Fields the command adds to its `--json` payload beside the detach
    /// coordinates, in the one JSON object a detached launch prints
    /// ([`crate::common_agent_flags::detach_coordinates_json`]). Empty for
    /// every command but a seeded `ah session new --seed-from`, which adds
    /// `seededFrom` and `coverage`
    /// ([`crate::session_seed::SeedPlan::launch_json_fields`];
    /// `specs/Persistent-Agents.md` § Seeding a session).
    pub payload_fields: serde_json::Map<String, serde_json::Value>,
}

/// How a direct agent launch's **final message** appears in its detached log,
/// so the settlement can copy it into the session's report.
///
/// A direct launch has no workers, and its outcome is the agent's exit status,
/// which says nothing about whether the work is done: Codex exits 0 after
/// reporting that half of it remains unfixed. The agent's own last message is
/// the conclusion that qualifies the outcome, and the log is the only place it
/// is.
///
/// Only output shapes with a readable boundary are listed. An interactive TUI
/// (Codex's or Claude Code's) repaints a screen through cursor addressing, so
/// its byte stream has no "last message" without a terminal emulator, and an
/// ACP launch's log is Agent Harbor's own rendering; for those the launcher
/// passes `None`, and the report sends a reader to the log instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalMessageFormat {
    /// `codex exec` with human-readable output: sections headed by a
    /// `codex`, `exec`, `user`, `thinking` line, the run closed by
    /// `tokens used`. The final message is the last `codex` section. See
    /// [`codex_header`] for what counts as a header.
    CodexExec,
    /// `claude --print` with text output: stdout is the final message.
    ClaudePrintText,
    /// `claude --print --output-format json|stream-json`: the last
    /// `{"type":"result", "result": …}` object holds the final message.
    ///
    /// A launch of its own rather than a guess from the log's contents: in
    /// text mode the agent's output is arbitrary, and a line of it that parses
    /// as a result object must not replace the message it is part of.
    ClaudePrintJson,
}

/// Run `body` in this process, or hand the whole invocation to a detached child
/// and return its coordinates.
///
/// This is the entry point every launching command except `ah review` uses.
/// (`ah review` reaches the same mechanism through its dispatcher's own
/// `launch_detached` (`crates/ah-cli/src/review/dispatch.rs`), because it has a
/// run directory, a fan-out and a report of its own to register first; it
/// resolves the decision through [`detach_requested`] and hands off through
/// [`hand_off_to_a_detached_child`], so there is still one of each.)
///
/// On the detached path the launcher, before it returns:
///
/// 1. registers the work as a **session whose id it prints**, through the same
///    registrar `ah review` uses, so `ah session show|report|timeline` resolve
///    the coordinate from the moment it is printed and there is no second id
///    namespace to translate;
/// 2. stores the run's report, so `ah session report <id>` answers immediately
///    rather than for the first time an hour later;
/// 3. spawns the child, claims the run directory for it, and waits for it to
///    survive the liveness grace;
/// 4. prints the coordinate block — or, when the invocation passed `--json`,
///    the machine payload `specs/Auto-Daemonization.md` § "What changes for the
///    caller" declares, carrying the same advertised facts.
///
/// In the child — recognised by [`DETACHED_SESSION_ID_ENV`] — it settles that
/// same session when `body` returns, whichever way it returns, so the printed
/// coordinate reaches a terminal state and one `session.finished` is published
/// to the caller that launched it.
pub async fn run_detachable<Body>(work: DetachableWork, body: Body) -> Result<()>
where
    Body: Future<Output = Result<()>>,
{
    if detach_requested(&work.command, work.flags, work.repo_root.as_deref()) {
        return hand_off(work).await;
    }
    let settlement =
        LaunchSettlement::for_this_process(work.command.name, work.final_message).await;
    // A recorder the body runs in this process leaves its terminal status
    // where the settlement reads it ([`enclosing_recorder_status`]).
    let result = match settlement.as_ref() {
        Some(settlement) => {
            ENCLOSING_RECORDER_STATUS.scope(settlement.recorder_status(), body).await
        }
        None => body.await,
    };
    if let Some(settlement) = settlement {
        settlement.settle(&result).await;
    }
    result
}

tokio::task_local! {
    /// The recorder status of the detached child's settlement, for a recorder
    /// that [`run_detachable`]'s body runs in this process.
    static ENCLOSING_RECORDER_STATUS: ah_tui::record::RecorderTerminalStatus;
}

/// Where a recorder run inside a detached child's body leaves its terminal
/// status for the child's [`LaunchSettlement`], or `None` outside such a
/// body.
#[must_use]
pub fn enclosing_recorder_status() -> Option<ah_tui::record::RecorderTerminalStatus> {
    ENCLOSING_RECORDER_STATUS.try_with(Clone::clone).ok()
}

/// The status slot a recorded launch hands its in-process recorder
/// (`ah_tui::record::RecordArgs::terminal_status`): its own foreground
/// settlement's when it has one, else the enclosing detached child's
/// ([`enclosing_recorder_status`]), else none. Whichever settlement will
/// settle the launch's row then reads the recorder's `stopped` /
/// `interrupted` and keeps it (NI-OD5).
#[must_use]
pub fn recorder_status_slot(
    settlement: Option<&LaunchSettlement>,
) -> Option<ah_tui::record::RecorderTerminalStatus> {
    settlement
        .map(LaunchSettlement::recorder_status)
        .or_else(enclosing_recorder_status)
}

/// The session row role of a launch the shared detach helper handed to a
/// detached child.
pub const DETACHED_LAUNCH_ROLE: &str = "detached-launch";

/// The session row role of a **recorded foreground** agent launch
/// (`ah <agent>` / `ah session new` without `--detach`).
///
/// Its own role rather than [`DETACHED_LAUNCH_ROLE`], because the row is read
/// by people and agents and "detached" would be false; the daemon treats both
/// as CLI run parents that own their task's lifetime
/// (`ah_rest_server::executor`, `final_task_status_from_session_records`).
pub const FOREGROUND_LAUNCH_ROLE: &str = "foreground-launch";

/// What the session a launch registers records about the launch: the facts a
/// [`DetachableWork`] carries, owned, so the foreground path can register the
/// same row after the work itself has been handed to [`run_detachable`].
#[derive(Debug, Clone)]
pub struct LaunchSession {
    /// The command, as it is spelled (`claude`, `codex`, …).
    pub unit: &'static str,
    /// One line describing the work, for the session row's prompt.
    pub summary: String,
    /// The checkout the launch was started from.
    pub repo_root: Option<PathBuf>,
    /// The agent, for the row's agent configuration.
    pub agent: Option<AgentSoftware>,
    /// The `--branch` the work runs in, when it names one.
    pub branch: Option<String>,
    /// The launch's opt-in to continuous snapshots, recorded beside a
    /// `--branch` launch's provider (`continuousSnapshots`;
    /// `specs/CLI/README.md` § "Session Workspace Recording"). `None` for a
    /// command that makes no such decision.
    pub continuous_snapshots: Option<ah_rest_api_contract::ContinuousSnapshots>,
    /// The resolved priority the session starts at
    /// (`specs/Inbox-Prioritization.md`, Session Priority).
    pub priority: ah_domain_types::SessionPriority,
    /// The launch's `--description` (`specs/CLI/session.md`), for the row's
    /// runtime configuration.
    pub description: Option<String>,
    /// The launch's `--name` and `--replace` (`specs/Session-Handles.md`),
    /// for the row's runtime configuration, from which its handle is claimed.
    pub name: Option<crate::run_sessions::RequestedName>,
    /// The session's consent to the Manager, for the row's runtime
    /// configuration (`manager_request`, read back as a task's is).
    pub manager: Option<ah_rest_api_contract::ManagerRequest>,
}

impl DetachableWork {
    /// The session facts of this work, for [`register_launch_session`].
    #[must_use]
    pub fn launch_session(&self) -> LaunchSession {
        LaunchSession {
            unit: self.command.name,
            summary: self.summary.clone(),
            repo_root: self.repo_root.clone(),
            agent: self.agent,
            branch: self.branch.clone(),
            continuous_snapshots: self.continuous_snapshots,
            priority: self.priority.unwrap_or_default(),
            description: self.description.clone(),
            name: self.name.clone(),
            manager: self.manager.clone(),
        }
    }
}

/// Register `session_id` as the session of `launch` in the caller's daemon
/// database, with `role`, and return the handle that settles it.
///
/// The one registrar of a launch's session row, shared by the detached launcher
/// ([`hand_off`]) and a recorded foreground launch
/// (`crate::agent_launchers`), so the row a session's priority, prompt and
/// workspace live on is written the same way whichever way the launch runs.
/// Best-effort like [`crate::run_sessions::RunSessions::register_launch`]: a
/// row that cannot be written is reported, never fatal to the launch. The one
/// exception is the session's name: a `--name` that a live session holds,
/// without `--replace`, fails the registration with nothing recorded
/// ([`crate::run_sessions::RunSessions::try_register_launch`],
/// `specs/Session-Handles.md` SH-AREQ5), and the caller must not start the
/// launch.
///
/// `start_daemon` is whether the launch will talk to the local daemon at all.
/// When it will, the daemon is started first (see below); when it will not —
/// a foreground `--no-monitoring` launch, whose recorder never dials the
/// daemon — starting one here would leave a daemon behind that the launch
/// never asked for.
///
/// When starting it fails, the returned [`LaunchRegistration`] says how long
/// the attempt took, so a recorder about to dial the same daemon can be told
/// not to repeat it ([`LaunchRegistration::daemon_unreachable_after`]).
///
/// The session's Git launch baseline is waited for in full: the process that
/// registers the row is not always the one that ends it (a detached launcher
/// exits once its child runs). [`register_foreground_launch_session`] bounds
/// that wait for a launch that settles through the returned handle itself.
pub async fn register_launch_session(
    launch: &LaunchSession,
    session_id: &str,
    role: &'static str,
    start_daemon: bool,
) -> Result<LaunchRegistration> {
    register_launch_session_with(launch, session_id, role, start_daemon, None).await
}

/// [`register_launch_session`] for a foreground launch that ends its session
/// through the returned handle: the agent starts after the session's Git
/// baseline has been waited for at most the launch wait
/// ([`crate::run_sessions::RunSessions::wait_for_launch_baselines_at_most`],
/// `specs/CLI/session.md` § "Launch wait", #672).
pub async fn register_foreground_launch_session(
    launch: &LaunchSession,
    session_id: &str,
    role: &'static str,
    start_daemon: bool,
) -> Result<LaunchRegistration> {
    register_launch_session_with(
        launch,
        session_id,
        role,
        start_daemon,
        Some(ah_rest_server::session_git::launch_baseline_wait()),
    )
    .await
}

async fn register_launch_session_with(
    launch: &LaunchSession,
    session_id: &str,
    role: &'static str,
    start_daemon: bool,
    baseline_wait: Option<std::time::Duration>,
) -> Result<LaunchRegistration> {
    // A `--branch` launch runs in the branch's working copy, so that — and the
    // provider that made it — is what the session records. A branch this host
    // does not know is left to the launch, which refuses it with the shared
    // branch resolution's own message; this lookup only reads.
    let branch_workspace = match launch.branch.as_deref() {
        Some(branch) => crate::rest_branch_cmd::recorded_branch_workspace(branch)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    branch,
                    "could not look up the branch's working copy for the session row: {error:#}"
                );
                None
            }),
        None => None,
    };
    let workspace = branch_workspace
        .as_ref()
        .map(|branch| PathBuf::from(&branch.exec_path))
        .or_else(|| launch.repo_root.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    // The local daemon must be up BEFORE the session row is written: its startup
    // sweep stops every `running` row it finds, and the launch's recorder would
    // otherwise be what starts it — seconds after this row exists, so the sweep
    // would stop the session being launched. See
    // `crate::rest_cli::ensure_local_daemon_started`. Skipped for a Direct API
    // launch, which bypasses the local daemon by specification
    // (`specs/Remote-Mode.md` §4), and best-effort otherwise: a daemon that
    // cannot start fails the launch with its own, better error.
    let mut daemon_unreachable_after = None;
    if start_daemon && crate::rest_cli::direct_api_base_url_for(&Default::default()).is_none() {
        let attempt_started = Instant::now();
        match crate::run_sessions::within_launch_daemon_wait(
            "starting the local daemon before registering the launch's session",
            crate::rest_cli::ensure_local_daemon_started(),
        )
        .await
        {
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                tracing::warn!(
                    "could not start the local daemon before registering the launch's session: \
                     {error:#}"
                );
                daemon_unreachable_after = Some(attempt_started.elapsed());
            }
            None => daemon_unreachable_after = Some(attempt_started.elapsed()),
        }
    }

    let mut sessions = crate::run_sessions::RunSessions::open(session_id).await;
    if let (Some(sessions), Some(wait)) = (sessions.as_mut(), baseline_wait) {
        sessions.wait_for_launch_baselines_at_most(wait);
    }
    if sessions.is_none() {
        // The launch goes on without its row, as it does for every other fact
        // the row records; the name is the one a caller is about to quote.
        warn_if_name_unrecorded(
            launch.name.as_ref(),
            "the session database could not be opened, so this session has no row to hold it",
        );
    }
    if let Some(sessions) = sessions.as_ref() {
        sessions
            .try_register_launch(&crate::run_sessions::LaunchRunDescriptor {
                unit: launch.unit,
                role,
                worker_noun: "workers",
                prompt: launch_prompt(launch.unit, &launch.summary),
                workspace_path: &workspace,
                workspace_provider: branch_workspace
                    .as_ref()
                    .map(|branch| branch.provider.as_str()),
                continuous_snapshots: launch.continuous_snapshots,
                agent: launch.agent,
                workers: &[],
                priority: launch.priority,
                origin_front_end: crate::origin_front_end::from_environment(),
                description: launch.description.as_deref(),
                name: launch.name.as_ref(),
                manager: launch.manager.as_ref(),
            })
            .await?;
    }
    Ok(LaunchRegistration {
        sessions,
        workspace,
        daemon_unreachable_after,
    })
}

/// The warning that a launch's `--name` (`requested`) was not recorded, and
/// why; `None` when the launch asked for no name.
///
/// A name is only as good as the row that holds it
/// (`specs/Session-Handles.md` § Implementation status, "Launches that record
/// no session"): a caller told nothing would go on quoting a handle no session
/// holds.
#[must_use]
pub fn unrecorded_name_warning(
    requested: Option<&crate::run_sessions::RequestedName>,
    why: &str,
) -> Option<String> {
    let requested = requested?;
    Some(format!(
        "warning: session name {} is not recorded, and `@{}` will not name this session: {why}",
        requested.name, requested.name
    ))
}

/// Print [`unrecorded_name_warning`] to stderr, when there is one: stderr for
/// the reason `crate::session_priority::warn_if_priority_unstored` gives.
#[allow(clippy::disallowed_methods)]
pub fn warn_if_name_unrecorded(requested: Option<&crate::run_sessions::RequestedName>, why: &str) {
    if let Some(warning) = unrecorded_name_warning(requested, why) {
        eprintln!("{warning}");
    }
}

/// What [`register_launch_session`] did.
pub struct LaunchRegistration {
    sessions: Option<crate::run_sessions::RunSessions>,
    workspace: PathBuf,
    daemon_unreachable_after: Option<Duration>,
}

impl LaunchRegistration {
    /// The handle that settles the registered row, or `None` when no row could
    /// be written.
    #[must_use]
    pub fn registered(self) -> Option<crate::run_sessions::RunSessions> {
        self.sessions
    }

    /// The registered row's handle, borrowed.
    #[must_use]
    pub fn sessions(&self) -> Option<&crate::run_sessions::RunSessions> {
        self.sessions.as_ref()
    }

    /// The working copy the registered row records as the session's
    /// workspace (the `--branch`'s working copy, else the checkout, else the
    /// current directory).
    #[must_use]
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// How long the failed attempt to start the local daemon took, when the
    /// registration asked for the daemon and could not get it.
    ///
    /// A recorded foreground launch hands this to its recorder
    /// (`ah_tui::record::RecordArgs::daemon_unreachable_after`), whose daemon
    /// client would otherwise run the same failing discovery again — the same
    /// respawn attempts against the same PID file and sockets — before the
    /// agent's first event, doubling the time a launch waits for a daemon that
    /// cannot start.
    #[must_use]
    pub fn daemon_unreachable_after(&self) -> Option<Duration> {
        self.daemon_unreachable_after
    }
}

/// Settle the session row an **unrecorded** launch registered with
/// [`register_launch_session`] (`crate::session_priority::AdoptedSessionRow`),
/// once its work has returned.
///
/// The row alone: that launch runs under a recorder it did not start, so it
/// started no stored report. A recorded foreground launch settles through
/// [`LaunchSettlement::start_foreground`] instead, which also finishes its
/// report and publishes `session.finished`. The daemon also settles the row
/// when the launch's recorder drains cleanly; this is what settles it when the
/// recorder did not get that far.
pub async fn settle_launch_session(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
    outcome: TerminalOutcome,
) {
    settle_session_row(sessions, session_id, outcome).await;
}

/// Settle the session row a foreground launch registered as `stopped`: the
/// launch was told to terminate (a signal) before its agent reached an outcome.
/// An operator's `stopped` / `cancelled` is kept, as by
/// [`settle_launch_session`].
pub async fn settle_stopped_launch_session(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
) {
    settle_dormant_launch_session(
        sessions,
        session_id,
        crate::run_sessions::DormantEnd::Stopped,
    )
    .await;
}

/// Settle the session row a foreground launch registered as `interrupted`:
/// the launch lost its terminal (`SIGHUP`), which nobody decided
/// (`specs/Session-Activity-States.md` § A stop or a lost execution does not
/// end a session). An operator's `stopped` / `cancelled` is kept, as by
/// [`settle_stopped_launch_session`].
pub async fn settle_interrupted_launch_session(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
) {
    settle_dormant_launch_session(
        sessions,
        session_id,
        crate::run_sessions::DormantEnd::Interrupted,
    )
    .await;
}

/// Write a run's dormant end to its session row, keeping an operator's stop
/// ([`RowSettlement::decide`] with the run's dormant end).
///
/// A row an operator already ended (`stopped`, `cancelled`) is kept as
/// written. A row that reads `stopping` holds a stop in progress: the daemon
/// writes it before it signals the launch (`ah session stop` of a detached
/// launch), and the launch, which cannot tell that `SIGTERM` from a reboot's,
/// reads it as `interrupted`. That stop is the operator's, so the row is
/// written `stopped`, whatever dormant end the launch saw
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 1).
/// A row this execution already settled `failed` keeps it over an
/// `interrupted` (decision 2: an observed failure is not read as a crash).
async fn settle_dormant_launch_session(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
    end: crate::run_sessions::DormantEnd,
) {
    let Some(sessions) = sessions else {
        return;
    };
    let row = sessions.run_status().await;
    RowSettlement::decide(row.as_deref(), RecordedEnd::Dormant(end))
        .apply(sessions, session_id, TerminalOutcome::Cancelled)
        .await;
}

/// What a launch's own recorder said of how this execution ended, as its
/// settlement reads it ([`recorded_end`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RecordedEnd {
    /// No dormant end: the recorder reported an outcome, or nothing.
    #[default]
    Outcome,
    /// The recorder ended the run in this dormant status, which the row keeps
    /// over the launch's outcome.
    Dormant(crate::run_sessions::DormantEnd),
    /// The recorder read a crash (`interrupted` from a bare non-zero exit
    /// code) of an agent the launch observer established never started: a
    /// failure the launch observed, settled from the launch's own outcome.
    ObservedFailure,
}

/// What a launch's settlement does with its session row, decided from the
/// row's status, read once, and [`RecordedEnd`]. The `session.finished` the
/// settlement publishes and the report it stores say the same
/// ([`Self::published`]), so the three cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowSettlement {
    /// The row holds an operator's stop (`stopped`, `cancelled`, or a
    /// `stopping` no recorder end followed): kept as written, and published
    /// as the outcome it carries (`stopped` for a stop, `cancelled` for a
    /// cancellation).
    KeepOperatorStop(TerminalOutcome),
    /// The row holds a failure this execution observed and already wrote
    /// (an ACP agent's model error the bridge reported): kept as written
    /// over the recorder's `interrupted`, which only read the non-zero exit
    /// that failure produced (`specs/Session-Activity-States.md` § How an
    /// execution ends, decision 2). The row reads `running` from the moment
    /// this execution registered it, so a `failed` here is this execution's.
    KeepObservedFailure,
    /// Write this dormant end.
    Dormant(crate::run_sessions::DormantEnd),
    /// Write the launch's own outcome.
    Outcome,
}

impl RowSettlement {
    /// The settlement for a row that reads `row` (`None`: unreadable or
    /// absent) when the launch's recorder said `recorded`.
    ///
    /// A `stopping` row with any recorder end, a dormant one or a crash
    /// overridden as an observed failure, ends `stopped`: the operator's stop
    /// in progress is what ended the run (decision 1). Without one, the row
    /// is left to the stop that wrote it, as before.
    fn decide(row: Option<&str>, recorded: RecordedEnd) -> Self {
        use crate::run_sessions::DormantEnd;
        match (row, recorded) {
            (Some("cancelled"), _) => Self::KeepOperatorStop(TerminalOutcome::Cancelled),
            (Some("stopped"), _) | (Some("stopping"), RecordedEnd::Outcome) => {
                Self::KeepOperatorStop(TerminalOutcome::Stopped)
            }
            (Some("stopping"), _) => Self::Dormant(DormantEnd::Stopped),
            (Some("failed"), RecordedEnd::Dormant(DormantEnd::Interrupted)) => {
                Self::KeepObservedFailure
            }
            (_, RecordedEnd::Dormant(end)) => Self::Dormant(end),
            (_, RecordedEnd::Outcome | RecordedEnd::ObservedFailure) => Self::Outcome,
        }
    }

    /// The outcome `session.finished` and the stored report carry for the
    /// launch's own `outcome`: the operator's stop or cancellation as the row
    /// holds it, `stopped` or `interrupted` for a dormant end (no outcome was
    /// reached, and the session can be resumed:
    /// `specs/Session-Activity-States.md` § How an execution ends,
    /// decision 3), `failed` for a kept observed failure (with its cause),
    /// and the launch's outcome otherwise.
    fn published(self, outcome: TerminalOutcome) -> TerminalOutcome {
        use crate::run_sessions::DormantEnd;
        match self {
            Self::KeepOperatorStop(kept) => kept,
            Self::Dormant(DormantEnd::Stopped) => TerminalOutcome::Stopped,
            Self::Dormant(DormantEnd::Interrupted) => TerminalOutcome::Interrupted,
            Self::KeepObservedFailure => TerminalOutcome::Failed,
            Self::Outcome => outcome,
        }
    }

    /// Write it to the row of `session_id` (children first), with `outcome`
    /// for [`Self::Outcome`], and reconcile the run's task.
    async fn apply(
        self,
        sessions: &crate::run_sessions::RunSessions,
        session_id: &str,
        outcome: TerminalOutcome,
    ) {
        match self {
            Self::KeepOperatorStop(_) | Self::KeepObservedFailure => {
                // The row keeps its status; the launch's Git end is still
                // this handle's to record (`specs/CLI/session.md` § "Launch
                // wait").
                sessions.finish_launch_baseline(session_id).await;
                sessions.reconcile_parent_task(session_id).await;
            }
            Self::Dormant(end) => sessions.end_run_dormant(end).await,
            // Children before parents, enforced inside `finish_run`
            // (`specs/Task-Resource-Management.md` §6).
            Self::Outcome => sessions.finish_run(outcome, true).await,
        }
    }
}

/// Write a run's terminal status to its session row — unless an operator
/// already stopped it, which it keeps — and reconcile its task.
async fn settle_session_row(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
    outcome: TerminalOutcome,
) {
    let Some(sessions) = sessions else {
        return;
    };
    // An operator's stop is kept ([`RowSettlement::KeepOperatorStop`]):
    // `ah session stop` signals the launch's process tree, which then ends
    // with an error of its own, and settling on that error would rewrite the
    // operator's `stopped` as `failed`.
    //
    // `interrupted` on the row is deliberately not one: nobody decided it,
    // and the row alone does not say who wrote it. A daemon writes it for a
    // row it found `running` with no recorder (its startup reconciliation or
    // its recorder-disconnect marker, NI-OD5), possibly before this
    // execution, so the outcome this launch saw replaces it. An
    // `interrupted` (or `stopped`) that this launch's own recorder emitted is
    // kept by a different route: the settlement reads the recorder's status
    // itself ([`LaunchSettlement::settle`]), not this row.
    let row = sessions.run_status().await;
    RowSettlement::decide(row.as_deref(), RecordedEnd::Outcome)
        .apply(sessions, session_id, outcome)
        .await;
}

/// The detached half of [`run_detachable`].
async fn hand_off(work: DetachableWork) -> Result<()> {
    hand_off_with(work, DETACHED_LAUNCH_ROLE, AfterHandoff::PrintCoordinates).await
}

/// What a launch does once its detached run is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterHandoff {
    /// Print the coordinates and return: `--detach`.
    PrintCoordinates,
    /// Become the run's viewer: replace this process with
    /// `ah session attach --launched <id>` in the same terminal. A foreground
    /// launch does this, so closing its pane ends the viewer and leaves the
    /// run (Live-Upgrades § What the foreground viewer still owes).
    BecomeViewer,
}

/// Start the run as a detached child, then do `after` with it.
///
/// `role` is the session row's role: [`DETACHED_LAUNCH_ROLE`] for `--detach`,
/// [`FOREGROUND_LAUNCH_ROLE`] for a foreground launch that becomes its viewer.
async fn hand_off_with(
    work: DetachableWork,
    role: &'static str,
    after: AfterHandoff,
) -> Result<()> {
    let session_id = uuid::Uuid::new_v4().to_string();
    let report_store = crate::session_report::launch_reports_dir();
    let report_path = ah_core::session_report_file::session_report_file(&session_id);
    let run_dir = detached_run_dir(&session_id)?;
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed to create run dir {}", run_dir.display()))?;
    // Registered BEFORE the child is spawned, so the id the coordinates name
    // resolves from the moment they are printed rather than whenever the child
    // gets round to it.
    let registration =
        match register_launch_session(&work.launch_session(), &session_id, role, true).await {
            Ok(registration) => registration,
            Err(refused) => {
                // Refused before the child exists (a held `--name`): the run
                // directory made for it above is all there is to undo.
                if let Err(error) = std::fs::remove_dir_all(&run_dir) {
                    tracing::warn!(
                        "could not remove the run directory {} of a refused launch: {error}",
                        run_dir.display()
                    );
                }
                return Err(refused);
            }
        };
    let workspace = registration.workspace().to_path_buf();
    let sessions = registration.registered();
    start_launch_report(
        report_store.as_deref(),
        &session_id,
        work.command.name,
        &[(DETACHED_LOG_ARTIFACT, run_dir.join(DETACHED_LOG_NAME))],
    );
    record_launch_facts(report_store.as_deref(), &session_id, &workspace);

    let settle = |outcome: TerminalOutcome| {
        let sessions = sessions.as_ref();
        let session_id = session_id.clone();
        let unit = work.command.name;
        let report_store = report_store.as_deref();
        let report_path = report_path.as_deref();
        async move {
            publish_terminal_state(
                sessions,
                &session_id,
                unit,
                outcome,
                Duration::ZERO,
                &[],
                TerminalDetail {
                    report_store,
                    report_path,
                    ..TerminalDetail::default()
                },
            )
            .await;
        }
    };

    let handoff = DetachHandoff {
        run_dir: &run_dir,
        child_env: vec![(
            OsString::from(DETACHED_SESSION_ID_ENV),
            OsString::from(&session_id),
        )],
        grace: DETACHED_CHILD_GRACE,
    };
    // A viewed run is parented by the user's service manager when there is one
    // (Live-Upgrades § Who starts the runner): then no pane or viewer is an
    // ancestor of the runner. Otherwise the run is a `setsid` child, as `--detach`
    // makes it.
    let outcome = if after == AfterHandoff::BecomeViewer && user_service_manager_available() {
        hand_off_to_a_user_unit(handoff, &runner_unit_name(&session_id), settle).await?
    } else {
        hand_off_to_a_detached_child(handoff, settle).await?
    };

    match outcome {
        DetachedRunOutcome::Running(launch) => {
            if let Some(sessions) = sessions.as_ref() {
                sessions.record_owner_pid(launch.child_pid).await;
            }
            if after == AfterHandoff::BecomeViewer {
                tag_viewer_pane(&session_id, launch.child_pid, work.agent, &run_dir);
                return become_viewer(&session_id);
            }
            if work.json {
                // One line, parseable, carrying the same advertised facts. See
                // `detach_coordinates_json` for the shape and
                // `specs/Auto-Daemonization.md` § "What changes for the caller"
                // for its declaration. The diagnostic line is not repeated
                // here: it is not part of the advertised interface, and its log
                // is an artifact of `ah session report <id>`.
                println!(
                    "{}",
                    detach_coordinates_json(&session_id, &work.payload_fields)
                );
            } else {
                println!("{}", detach_coordinates(&session_id));
                println!("{}", launch.diagnostic_line());
            }
            Ok(())
        }
        DetachedRunOutcome::DiedImmediately {
            launch,
            status,
            log_tail,
        } => {
            // The one orphan this launch could otherwise create: a child that
            // never ran, an id that was printed, and a supervising agent
            // waiting for a `session.finished` that nothing will publish.
            // Publish it here instead, and fail.
            let failure = format!(
                "the detached run exited immediately with status {}",
                status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string())
            );
            publish_terminal_state(
                sessions.as_ref(),
                &session_id,
                work.command.name,
                TerminalOutcome::Failed,
                Duration::ZERO,
                &[RunStep::failed("detached launch")],
                TerminalDetail {
                    failure: Some(&failure),
                    run_dir: Some(&run_dir),
                    report_store: report_store.as_deref(),
                    report_path: report_path.as_deref(),
                    ..TerminalDetail::default()
                },
            )
            .await;
            anyhow::bail!(
                "the detached `ah {}` run exited immediately with status {} before it could \
                 start; its output is in {}{}",
                work.command.name,
                status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                launch.log_path.display(),
                if log_tail.is_empty() {
                    String::new()
                } else {
                    format!(":\n{log_tail}")
                }
            )
        }
    }
}

/// The report artifact label of a detached launch's log.
const DETACHED_LOG_ARTIFACT: &str = "detached log";

/// The report artifact label of a foreground launch's AHR recording, which
/// stands where a detached launch's log does: the whole of the run.
const RECORDING_ARTIFACT: &str = "recording";

/// The report artifact label of the agent's own report file.
const REPORT_FILE_ARTIFACT: &str = "report file";

/// Store the report a launch has when it starts — running, no workers, with
/// `artifacts` — so `ah session report <id>` answers from that moment.
///
/// Shared by the detached launcher ([`hand_off`]) and a recorded foreground
/// launch ([`LaunchSettlement::start_foreground`]). Best-effort: a report
/// store that cannot be written is reported, never fatal to the launch.
fn start_launch_report(
    report_store: Option<&Path>,
    session_id: &str,
    unit: &str,
    artifacts: &[(&str, PathBuf)],
) {
    if let Err(error) = report_store.context("launch report store unavailable").and_then(|dir| {
        crate::session_report::start_report(
            dir,
            session_id,
            unit,
            "workers",
            &[],
            &std::collections::BTreeMap::new(),
            artifacts,
        )
        .map(|_| ())
    }) {
        tracing::warn!("could not start the launch's session report: {error:#}");
    }
}

/// Record on the run's stored report what its settlement will check against:
/// the working copy and what was already uncommitted there, and the session the
/// launching environment names as waiting on this one
/// (`specs/Sub-Session-Reporting.md` § "Which launches are sub-session
/// launches": `AH_NOTIFY_SESSION_ID` (deprecated alias
/// `AH_SUPERVISOR_SESSION_ID`), else an enclosing `AH_SESSION_ID`).
///
/// Taken here, in the launcher, because this is the last process whose
/// environment is the caller's: under the recorder `AH_SESSION_ID` names the
/// session itself. Best-effort, like the report it amends.
pub fn record_launch_facts(report_store: Option<&Path>, session_id: &str, workspace: &Path) {
    let baseline: Vec<String> = crate::session_settle::check_working_copy(workspace)
        .map(|state| state.uncommitted)
        .unwrap_or_default()
        .into_iter()
        .take(crate::session_settle::BASELINE_MAX_PATHS)
        .collect();
    let parent = crate::session_progress::resolve_recipient_session(
        None,
        std::env::var(crate::session_progress::ENV_SESSION_ID).ok().as_deref(),
        crate::session_progress::notify_session_from_env().as_deref(),
    )
    .map(|recipient| recipient.session_id)
    .filter(|parent| parent != session_id);
    if let Err(error) = report_store.context("launch report store unavailable").and_then(|dir| {
        crate::session_report::record_launch_facts(
            dir,
            session_id,
            Some(workspace),
            &baseline,
            parent.as_deref(),
        )
    }) {
        tracing::warn!("could not record the launch facts on its report: {error:#}");
    }
}

/// A prompt for the session row, so `ah session show` renders what the work is
/// rather than "Unknown task".
fn launch_prompt(unit: &str, summary: &str) -> String {
    let first = summary.lines().next().unwrap_or(summary).trim();
    if first.is_empty() {
        format!("ah {unit}")
    } else {
        format!("ah {unit}: {first}")
    }
}

/// The session a launch must settle before it exits: the detached child of a
/// [`run_detachable`] launch ([`Self::for_this_process`]), or a recorded
/// **foreground** launch ([`Self::start_foreground`]).
///
/// One settlement for both, because the caller of either is owed the same
/// things (`specs/CLI/session.md` § `ah session report`): a stored report that
/// answers from the moment the run starts, one `session.finished`, and a
/// terminal session row. A foreground launch's caller holds the terminal, but
/// that caller may itself be an agent waiting on `ah agent notifications`, and the
/// report is the one place the outcome is kept after the terminal is gone.
pub struct LaunchSettlement {
    session_id: String,
    unit: &'static str,
    run_dir: Option<PathBuf>,
    started: Instant,
    sessions: Option<crate::run_sessions::RunSessions>,
    final_message: Option<FinalMessageFormat>,
    // Resolve before the body scrubs AH_HOME / AH_DAEMON_DB_PATH. Settlement
    // can only use these captured paths, never the workload's environment.
    report_store: Option<PathBuf>,
    report_path: Option<PathBuf>,
    /// The terminal status the launch's in-process recorder emitted, if any.
    recorder_status: ah_tui::record::RecorderTerminalStatus,
}

impl LaunchSettlement {
    /// Where the launch's in-process recorder leaves the terminal status it
    /// emits (`ah_tui::record::RecordArgs::terminal_status`).
    ///
    /// The recorder has written that status to the row (through the daemon)
    /// for this very execution, so when it is `stopped` or `interrupted` the
    /// settlement keeps it instead of writing the launch's `completed` /
    /// `failed` over it: a pane closed under the agent, an OOM kill or a
    /// crash's non-zero exit is not an outcome, and overwriting it would
    /// release the session's turn-end wait (`specs/Session-Activity-States.md`
    /// § A stop or a lost execution does not end a session, and § How an
    /// execution ends, decision 2). A recorder whose agent exited non-zero
    /// returns an error, so the launch's own outcome reads `failed` there.
    #[must_use]
    pub fn recorder_status(&self) -> ah_tui::record::RecorderTerminalStatus {
        self.recorder_status.clone()
    }

    /// Make this process the owner of the launch's run directory: its owner
    /// marker names this process, not the runner that handed the session over
    /// (`ah review cleanup` reads a marker that names a dead process as a
    /// finished run, and would reclaim a live session's workspace).
    pub fn own_run_directory(&self) {
        if let Some(run_dir) = self.run_dir.as_deref() {
            if let Err(error) = write_owner_marker_for_process(run_dir, std::process::id()) {
                tracing::warn!(
                    "could not claim the run directory for the adopting runner: {error:#}"
                );
            }
        }
    }

    /// `Some` when this process is the detached child of a [`run_detachable`]
    /// launch, and `None` in every other process — including the launcher
    /// itself and a foreground invocation, which settles through
    /// [`Self::start_foreground`] instead.
    pub async fn for_this_process(
        unit: &'static str,
        final_message: Option<FinalMessageFormat>,
    ) -> Option<Self> {
        let session_id = detached_child_session_id()?;
        let run_dir = detached_run_dir(&session_id).ok();
        let report_store = crate::session_report::launch_reports_dir();
        let report_path = ah_core::session_report_file::session_report_file(&session_id);
        let sessions = crate::run_sessions::RunSessions::open(&session_id).await;
        Some(Self {
            session_id,
            unit,
            run_dir,
            started: Instant::now(),
            sessions,
            final_message,
            report_store,
            report_path,
            recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
        })
    }

    /// Start the stored report of a recorded **foreground** launch of `unit`
    /// as session `session_id` — the one its launcher registered with
    /// [`register_launch_session`], whose row `sessions` settles — record its
    /// launch facts against `workspace`, and return the settlement that
    /// finishes both and publishes `session.finished` when the launch returns.
    ///
    /// The same lifecycle [`hand_off`] gives a detached launch, with the
    /// recording standing where the detached log does (`recording`, listed as
    /// the report's artifact). There is no log to read a final message or a
    /// recorded error from — the agent's output went to the caller's terminal —
    /// so the settlement reads the launch's own result alone.
    ///
    /// Called before the recorder starts, while this process's environment is
    /// still the caller's: the report store and the enclosing session the
    /// launch facts record are resolved here and nowhere later.
    pub fn start_foreground(
        unit: &'static str,
        session_id: &str,
        sessions: Option<crate::run_sessions::RunSessions>,
        workspace: &Path,
        recording: Option<&Path>,
    ) -> Self {
        let report_store = crate::session_report::launch_reports_dir();
        let artifacts: Vec<(&str, PathBuf)> = recording
            .map(|path| vec![(RECORDING_ARTIFACT, path.to_path_buf())])
            .unwrap_or_default();
        start_launch_report(report_store.as_deref(), session_id, unit, &artifacts);
        record_launch_facts(report_store.as_deref(), session_id, workspace);
        Self {
            session_id: session_id.to_string(),
            unit,
            run_dir: None,
            started: Instant::now(),
            sessions,
            final_message: None,
            report_store,
            report_path: ah_core::session_report_file::session_report_file(session_id),
            recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
        }
    }

    /// Settle the session the launcher registered, whichever way the work
    /// ended.
    pub async fn settle(self, result: &Result<()>) {
        // The recorder's agent ended as a hand-over to a new runner (or a
        // rollback onto one): the session did not end, and what this
        // settlement writes (the row's status, the report, `session.finished`,
        // the release of the run directory) belongs to the runner that ends it
        // (`specs/Live-Upgrades.md` § Stop and resume, step 3).
        if self.recorder_status.handed_over() {
            tracing::info!(
                session_id = %self.session_id,
                "the session went on under another runner; this launch settles nothing"
            );
            return;
        }
        let SettledRun {
            outcome,
            failure,
            conclusion,
            conclusion_truncated,
            background_terminated,
        } = settle_detached_run(result, self.run_dir.as_deref(), self.final_message);
        let recorded = recorded_end(&self.recorder_status, || {
            agent_never_started(self.report_store.as_deref(), &self.session_id)
        });
        publish_terminal_state(
            self.sessions.as_ref(),
            &self.session_id,
            self.unit,
            outcome,
            self.started.elapsed(),
            &[],
            TerminalDetail {
                failure: failure.as_deref(),
                run_dir: self.run_dir.as_deref(),
                conclusion: conclusion.as_deref(),
                conclusion_truncated,
                background_terminated,
                report_store: self.report_store.as_deref(),
                report_path: self.report_path.as_deref(),
                recorded,
                crash: self.recorder_status.is_crash(),
            },
        )
        .await;
        if let Some(run_dir) = self.run_dir.as_deref() {
            remove_owner_marker(run_dir);
        }
    }
}

/// What a launch's settlement keeps from the end its own recorder emitted
/// for this execution (`recorder`): `stopped` and `interrupted` are dormant
/// ends kept over the launch's outcome, any other status is not.
///
/// A crash's `interrupted` (the recorder read a bare non-zero exit code,
/// [`ah_tui::record::RecorderTerminalStatus::is_crash`]) is not kept when a
/// trusted launch observer established that the agent never started
/// (`never_started`, the report's `agent-not-started` annotation: the agent's
/// command could not be executed, or the launch returned before it handed
/// the agent over). The recorder saw only the exit that produced, a non-zero
/// code no stop explains, and read it as a crash; but nothing ran that could
/// crash. That is a failure the launch observed itself, which stays `failed`
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 2),
/// so the settlement writes the launch's own outcome instead
/// ([`RecordedEnd::ObservedFailure`]).
///
/// An `interrupted` from a lost execution (a `SIGTERM` or `SIGHUP` the
/// recorder received, a lost launcher, a signal death) is kept even then: a
/// reboot during startup also leaves the agent unstarted, and it is still a
/// lost execution (decision 1). A `stopped` is the recorder's stop on request
/// and is kept either way. `never_started` is read only for a crash.
fn recorded_end(
    recorder: &ah_tui::record::RecorderTerminalStatus,
    never_started: impl FnOnce() -> bool,
) -> RecordedEnd {
    use ah_rest_api_contract::types::SessionStatus;
    match recorder.get() {
        Some(SessionStatus::Stopped) => {
            RecordedEnd::Dormant(crate::run_sessions::DormantEnd::Stopped)
        }
        Some(SessionStatus::Interrupted) if recorder.is_crash() && never_started() => {
            RecordedEnd::ObservedFailure
        }
        Some(SessionStatus::Interrupted) => {
            RecordedEnd::Dormant(crate::run_sessions::DormantEnd::Interrupted)
        }
        _ => RecordedEnd::Outcome,
    }
}

/// Whether `session_id`'s stored report in `report_store` carries the
/// launch observer's `agent-not-started` annotation
/// ([`crate::session_settle::observe_agent_not_started`]). A report that
/// cannot be read says nothing, so the answer is `false`.
fn agent_never_started(report_store: Option<&Path>, session_id: &str) -> bool {
    report_store
        .and_then(|dir| crate::session_report::load_report(dir, session_id).ok())
        .is_some_and(|report| report.agent_never_started())
}

/// What a terminal publication knows beyond the outcome.
#[derive(Default, Clone, Copy)]
struct TerminalDetail<'a> {
    /// Host paths resolved before the launch body can scrub its environment.
    report_store: Option<&'a Path>,
    report_path: Option<&'a Path>,
    /// The error that ended the run, when one did.
    failure: Option<&'a str>,
    /// The run directory, whose log stays an artifact of the finished report.
    run_dir: Option<&'a Path>,
    /// The agent's own final message, read from the log. External content.
    conclusion: Option<&'a str>,
    /// Whether the conclusion is only the tail of that message.
    conclusion_truncated: bool,
    /// Whether the agent said it terminated background work as its turn ended.
    background_terminated: bool,
    /// How the launch's own recorder ended the run ([`recorded_end`]): a
    /// dormant status the row keeps over the launch's outcome
    /// (`specs/Session-Activity-States.md` § A stop or a lost execution does
    /// not end a session), or a crash read as the launch's observed failure.
    recorded: RecordedEnd,
    /// Whether the launch's recorder read a crash (`interrupted` from a bare
    /// non-zero exit code, `RecorderTerminalStatus::is_crash`). Only a
    /// crash's `interrupted` names its cause in `session.finished`; one from
    /// a `SIGTERM`, a `SIGHUP` or a lost recorder quotes no cause, because
    /// the error its signalled tree ended with is not one
    /// (`specs/Sub-Session-Reporting.md`, "The cause of a failure is named").
    crash: bool,
}

/// Write a detached launch's terminal state everywhere a caller reads it: the
/// session row (children first), the stored report, and the notification
/// channel.
async fn publish_terminal_state(
    sessions: Option<&crate::run_sessions::RunSessions>,
    session_id: &str,
    unit: &str,
    outcome: TerminalOutcome,
    elapsed: Duration,
    run_steps: &[RunStep],
    detail: TerminalDetail<'_>,
) {
    // A session an operator already stopped or cancelled keeps that status:
    // `ah session stop` signals this very process tree, which then ends with an
    // error of its own, and settling on that error would rewrite the operator's
    // `stopped` as `failed`. The run is reported as cancelled, which is what
    // happened to it. A run whose recorder ended it dormant (`detail.recorded`)
    // reached no outcome either, and a failure this execution already wrote
    // to the row is reported as the failure it is. The row is read once, and
    // what is published and what is written follow from that one reading.
    let row = match sessions {
        Some(sessions) => sessions.run_status().await,
        None => None,
    };
    let settlement = RowSettlement::decide(row.as_deref(), detail.recorded);
    let launch_outcome = outcome;
    let outcome = settlement.published(launch_outcome);
    let finished =
        FinishedRun::session(session_id, unit, outcome, elapsed).with_run_steps(run_steps.to_vec());
    // The row's recorded spawners are the fact that makes this a sub-session,
    // which was asked to write a report file.
    let spawned_by = match sessions {
        Some(sessions) => sessions.spawned_by().await,
        None => Vec::new(),
    };
    let finished =
        match detail.report_store.context("launch report store unavailable").and_then(|dir| {
            finish_detached_report(
                dir,
                &finished,
                detail,
                detail.report_path,
                !spawned_by.is_empty(),
            )
        }) {
            // What the stored report settled — the merged failure, the agent's
            // `outcome:` and Agent Harbor's annotations — is what the event
            // summarises, so the two cannot disagree.
            Ok(report) => finished
                .with_cause(report.failure.as_deref())
                .with_agent_harbor_cause(report.agent_never_started())
                .with_reported_outcome(report.reported_outcome())
                .with_annotations(
                    report.annotations.iter().map(|annotation| annotation.label.clone()).collect(),
                ),
            Err(error) => {
                tracing::warn!("could not finish the detached run's report: {error:#}");
                finished.with_cause(detail.failure)
            }
        };
    // An interrupted run names its cause only when it crashed: a lost
    // execution's error is the one its signalled tree ended with.
    let finished = if outcome == TerminalOutcome::Interrupted && !detail.crash {
        finished.with_cause(None)
    } else {
        finished
    };
    // `sessions` is `Some` exactly when this launch opened the session database
    // and ran its registration, so it is the honest answer to "does this run
    // have a registration to publish to". A launch that could not open the
    // database at all passes `None` and falls back to the environment, which is
    // what it had before. (`register_launch` is itself best-effort and reports
    // rather than propagating, so a handle whose row write failed still names
    // itself here — an id the producer uses and the monitor cannot resolve,
    // which is `issues/2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.org`
    // and not fixable from this side.)
    if let Some(channel) = crate::session_progress::ProgressChannel::attach(
        sessions.map(crate::run_sessions::RunSessions::run_id),
    )
    .await
    {
        channel.publish_finished(&finished).await;
    }
    if let Some(sessions) = sessions {
        settlement.apply(sessions, session_id, launch_outcome).await;
    }
}

/// What a detached run's settlement reads from its result and its log.
#[derive(Debug, PartialEq, Eq)]
struct SettledRun {
    outcome: TerminalOutcome,
    /// The fatal diagnosis, when the run ended with one.
    failure: Option<String>,
    /// The agent's own final message. External content: it goes into the
    /// stored report, under the `--detail` banner, and never into the
    /// `session.finished` event.
    conclusion: Option<String>,
    /// Whether the conclusion is only the tail of the final message: it was
    /// longer than [`FINAL_MESSAGE_LINES`] lines or [`FINAL_MESSAGE_BYTES`]
    /// bytes.
    conclusion_truncated: bool,
    /// Whether the failure is the agent terminating background work as its
    /// turn ended.
    background_terminated: bool,
}

/// Classify the child result together with the fatal diagnosis captured in its
/// log, and on the success path read the agent's final message from the same
/// log.
///
/// A zero exit reads the log's end once, bounded by [`SETTLEMENT_LOG_TAIL`],
/// and both success-path readers share it: the print-mode background-wait
/// termination check and, for a launch with a [`FinalMessageFormat`], the
/// final message — where nothing else says what the work came to.
fn settle_detached_run(
    result: &Result<()>,
    run_dir: Option<&Path>,
    final_message: Option<FinalMessageFormat>,
) -> SettledRun {
    let log = run_dir.map(|dir| dir.join(DETACHED_LOG_NAME));
    let (failure, conclusion) = match result {
        Ok(()) => {
            let tail = log.as_deref().and_then(|log| read_log_tail(log, SETTLEMENT_LOG_TAIL));
            let tail = tail.as_deref();
            // Successful runs may contain arbitrary tool errors. Only the
            // specific print-mode termination diagnostic overrides a zero exit
            // status.
            let failure = tail.and_then(background_wait_termination);
            let conclusion = final_message
                .zip(tail)
                .and_then(|(format, tail)| recover_final_message(tail, format));
            (failure, conclusion)
        }
        // The recorder stopped its agent because it was asked to (`ah session
        // stop`): it reports the run interrupted with the stop signal's code
        // (REC-AREQ1), but the stop is no failure of the run. The recorder's
        // own `stopped` decides the row (`recorded_end`), and the stop's
        // message is not the run's failure cause.
        Err(error) if error.downcast_ref::<ah_tui::record::RequestedStopExit>().is_some() => {
            (None, None)
        }
        // A provider usage limit is the cause when the agent's output names
        // one: the error `ah` itself exits with is only "the process it ran
        // exited 1" (`specs/Sub-Session-Reporting.md` § "How the result
        // reaches the parent": "The cause of a failure is named").
        Err(error) => (
            Some(
                log.as_deref()
                    .and_then(|log| read_log_tail(log, SETTLEMENT_LOG_TAIL))
                    .as_deref()
                    .and_then(crate::session_settle::usage_limit_cause)
                    .or_else(|| log.as_deref().and_then(first_recorded_error))
                    .unwrap_or_else(|| format!("{error:#}")),
            ),
            None,
        ),
    };
    let outcome = if failure.is_some() {
        TerminalOutcome::Failed
    } else {
        TerminalOutcome::Succeeded
    };
    let background_terminated = failure.as_deref().is_some_and(is_background_wait_termination);
    let (conclusion, conclusion_truncated) = conclusion.map_or((None, false), |message| {
        (Some(message.text), message.truncated)
    });
    SettledRun {
        outcome,
        failure,
        conclusion,
        conclusion_truncated,
        background_terminated,
    }
}

// The diagnostic is emitted near shutdown. Bound both I/O and allocation on
// normal settlement even when a run has recorded gigabytes of terminal output.
const TERMINATION_TAIL_BYTES: u64 = 64 * 1024;

/// How much of the end of a detached log a successful settlement reads: the
/// larger of what its two readers look in.
const SETTLEMENT_LOG_TAIL: u64 = if FINAL_MESSAGE_LOG_TAIL > TERMINATION_TAIL_BYTES {
    FINAL_MESSAGE_LOG_TAIL
} else {
    TERMINATION_TAIL_BYTES
};

/// The background-wait termination diagnostic in the last
/// [`TERMINATION_TAIL_BYTES`] of `tail`, the end of a detached log.
fn background_wait_termination(tail: &str) -> Option<String> {
    let mut start = tail.len().saturating_sub(usize::try_from(TERMINATION_TAIL_BYTES).ok()?);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    tail[start..]
        .lines()
        .map(strip_ansi)
        .find(|line| is_background_wait_termination(line))
        .map(|line| line.trim().to_string())
}

/// The last `max` bytes of the log at `log`, as text. A read that starts
/// mid-line starts after that line: half a line could read as something it is
/// not.
fn read_log_tail(log: &Path, max: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(log).ok()?;
    let offset = file.metadata().ok()?.len().saturating_sub(max);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut contents = Vec::new();
    file.take(max).read_to_end(&mut contents).ok()?;
    let text = String::from_utf8_lossy(&contents);
    Some(if offset > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest).to_string()
    } else {
        text.into_owned()
    })
}

/// Store a detached launch's finished report in `dir`, merged with what an
/// earlier settlement of the same session already stored there.
///
/// A detached launch is two processes that both settle it — the outer one
/// wrapping the recorder, and the inner one doing the work under it — and the
/// inner one settles first. Two fields merge across them, in opposite
/// directions:
///
/// - the FIRST failure wins: the inner process has the real cause, after which
///   the outer one's error is only "the process it recorded exited 1";
/// - the LAST conclusion wins: the inner process settles as soon as its agent
///   exits, possibly before the recorder has copied the agent's last bytes into
///   the log, while the outer one settles after the recorder and reads all of
///   it.
///
/// The agent-written section comes from the session's report file first
/// (`$AH_SESSION_REPORT_FILE`, resolved by
/// [`ah_core::session_report_file::session_report_file`]) and from the final
/// message only when the file is absent; and the report carries Agent
/// Harbor's annotations — see [`crate::session_settle`]. Each settlement
/// recomputes both from what is on disk now, so the later one, which sees the
/// most, is what stays.
///
/// `report_path` is the session's report file; `spawned_by_recorded` is
/// whether the session row records a parent, which — with the parent the
/// launcher's environment named — makes the session one that was asked to
/// write a report file.
fn finish_detached_report(
    dir: &Path,
    finished: &FinishedRun,
    detail: TerminalDetail<'_>,
    report_path: Option<&Path>,
    spawned_by_recorded: bool,
) -> Result<crate::session_report::SessionReport> {
    use crate::session_settle::{ConclusionSource, ReportFile};
    // The detached log stays an artifact of the finished report: it is where
    // the whole of a failure is, and the report is where a reader is sent.
    let mut artifacts: Vec<(&str, PathBuf)> = detail
        .run_dir
        .map(|dir| vec![(DETACHED_LOG_ARTIFACT, dir.join(DETACHED_LOG_NAME))])
        .unwrap_or_default();
    let earlier = match crate::session_report::load_report(dir, &finished.subject_id) {
        Ok(report) => Some(report),
        Err(error) => {
            tracing::warn!(%error, session_id = %finished.subject_id, "could not load earlier settlement report");
            None
        }
    };
    let failure = earlier.as_ref().and_then(|report| report.failure.as_deref()).or(detail.failure);

    let report_file = report_path.map(crate::session_settle::read_report_file);
    if let Some(path) = report_path.filter(|path| path.exists()) {
        artifacts.push((REPORT_FILE_ARTIFACT, path.to_path_buf()));
    }
    // What the run's start recorded and this settlement does not recompute —
    // a foreground launch's recording — stays an artifact. The two recomputed
    // here are not carried: an earlier settlement's report file may since have
    // been removed.
    for artifact in earlier.iter().flat_map(|report| report.artifacts.iter()) {
        let label = artifact.label.as_str();
        if label != DETACHED_LOG_ARTIFACT
            && label != REPORT_FILE_ARTIFACT
            && !artifacts.iter().any(|(kept, _)| *kept == label)
        {
            artifacts.push((label, artifact.path.clone()));
        }
    }
    let (conclusion, conclusion_source, conclusion_truncated) = match &report_file {
        Some(ReportFile::Written { text, truncated }) => (
            Some(text.as_str()),
            Some(ConclusionSource::ReportFile),
            *truncated,
        ),
        _ => match detail.conclusion {
            Some(message) => (
                Some(message),
                Some(ConclusionSource::FinalMessage),
                detail.conclusion_truncated,
            ),
            None => match earlier.as_ref().filter(|report| report.conclusion.is_some()) {
                Some(report) => (
                    report.conclusion.as_deref(),
                    report.conclusion_source.or(Some(ConclusionSource::FinalMessage)),
                    report.conclusion_truncated,
                ),
                None => (None, None, false),
            },
        },
    };

    let working_copy = earlier.as_ref().and_then(|report| report.working_copy.clone());
    let launch_uncommitted = earlier
        .as_ref()
        .map(|report| report.launch_uncommitted.clone())
        .unwrap_or_default();
    let parent_session = earlier.as_ref().and_then(|report| report.parent_session.clone());
    let working_copy_state = working_copy
        .as_deref()
        .map(|path| crate::session_settle::check_working_copy_in(path, dir));
    let survivors = crate::session_settle::surviving_session_processes(&finished.subject_id);
    let mut annotations =
        crate::session_settle::annotate(&crate::session_settle::SettleObservations {
            reported_outcome: conclusion
                .and_then(ah_notification_routing::ReportedOutcome::from_report),
            working_copy: working_copy_state.as_ref(),
            baseline: &launch_uncommitted,
            report_expected: spawned_by_recorded || parent_session.is_some(),
            agent_never_started: earlier.as_ref().is_some_and(|report| {
                report
                    .annotations
                    .iter()
                    .any(|note| note.kind == crate::session_settle::ANNOTATION_NOT_STARTED)
            }),
            report_path,
            report_file: report_file.as_ref(),
            survivors: survivors.as_deref(),
            background_terminated: detail.background_terminated,
        });

    if !annotations
        .iter()
        .any(|note| note.kind == crate::session_settle::ANNOTATION_BACKGROUND_JOB)
    {
        annotations.extend(
            earlier
                .iter()
                .flat_map(|report| report.annotations.iter())
                .filter(|note| note.kind == crate::session_settle::ANNOTATION_BACKGROUND_JOB)
                .cloned(),
        );
    }

    crate::session_report::finish_report_with_progress(
        dir,
        finished,
        &std::collections::BTreeMap::new(),
        &artifacts,
        None,
        None,
        &crate::session_report::ReportProgress {
            failure,
            conclusion,
            conclusion_source,
            conclusion_truncated,
            annotations: &annotations,
            working_copy: working_copy.as_deref(),
            launch_uncommitted: &launch_uncommitted,
            parent_session: parent_session.as_deref(),
            ..Default::default()
        },
    )
}

/// The first fatal error a detached run's log recorded, flattened onto one line
/// (`headline: cause: cause`), or `None` when it recorded none.
///
/// A detached agent launch is a chain of processes — the recorder this child
/// is, the launcher it records, the ACP client that launcher runs — and the
/// inner ones leave through `std::process::exit` with their child's status
/// rather than by returning their error, so the error that explains the
/// failure never reaches this process as a value. What reaches it is "the
/// process it recorded exited 1". Each of them does print its fatal error as it
/// exits, into the recorded terminal and so into this log, and they exit
/// innermost first: the **first** such report is the deepest cause. (This
/// process's own report is written after it settles, so it is not yet there.)
///
/// The shape read is the one every `ah` binary prints on a fatal error: an
/// `Error: <headline>` line, then its causes — indented `N: <cause>` lines, or
/// a `Caused by:` header followed by indented lines. Claude Code's print-mode
/// background-wait termination is also fatal, even when it exits with zero.
fn first_recorded_error(log: &Path) -> Option<String> {
    let contents = std::fs::read(log).ok()?;
    let contents = String::from_utf8_lossy(&contents);
    parse_first_error_report(&contents)
}

fn parse_first_error_report(text: &str) -> Option<String> {
    let lines: Vec<String> = text.lines().map(strip_ansi).collect();
    let start = lines
        .iter()
        .position(|line| line.starts_with("Error: ") || is_background_wait_termination(line))?;
    if is_background_wait_termination(&lines[start]) {
        return Some(lines[start].trim().to_string());
    }
    let mut parts = vec![lines[start]["Error: ".len()..].trim().to_string()];
    for line in &lines[start + 1..] {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "Caused by:" {
            continue;
        }
        // A cause is indented; anything flush left (a log line, the next
        // process's own `Error:`) ends this report.
        if !line.starts_with(char::is_whitespace) {
            break;
        }
        let cause = trimmed
            .split_once(": ")
            .filter(|(index, _)| !index.is_empty() && index.chars().all(|c| c.is_ascii_digit()))
            .map_or(trimmed, |(_, rest)| rest);
        parts.push(cause.trim().to_string());
    }
    parts.retain(|part| !part.is_empty());
    (!parts.is_empty()).then(|| parts.join(": "))
}

/// Match the CLI's diagnostic after terminal escapes have been removed.
/// The duration and the optional advice belong to Claude Code and may vary.
fn is_background_wait_termination(line: &str) -> bool {
    line.split_once("Background tasks still running after ")
        .map(|(_, rest)| rest)
        .and_then(|rest| rest.split_once("; terminating."))
        .is_some_and(|(duration, _)| !duration.trim().is_empty())
}

/// How much of the end of a detached log the final message is looked for in.
/// A message is a small part of a log that can grow for hours; reading all of
/// it on every settlement is not worth what it would find.
const FINAL_MESSAGE_LOG_TAIL: u64 = 256 * 1024;

/// How many lines of a final message the report keeps.
const FINAL_MESSAGE_LINES: usize = 200;

/// How many bytes of a final message the report keeps, however few its lines.
const FINAL_MESSAGE_BYTES: usize = 16 * 1024;

/// The agent's final message as the report keeps it.
#[derive(Debug, PartialEq, Eq)]
struct FinalMessage {
    /// The message, or its tail. It has been through
    /// [`crate::session_report::inert_text`].
    text: String,
    /// Whether `text` is only the tail: the message was longer than
    /// [`FINAL_MESSAGE_LINES`] lines or [`FINAL_MESSAGE_BYTES`] bytes.
    truncated: bool,
}

/// The agent's own final message in `text`, the end of a detached run's log,
/// bounded to what the report keeps — or `None` when the log holds none in the
/// shape `format` names.
///
/// A message longer than [`FINAL_MESSAGE_LINES`] lines or
/// [`FINAL_MESSAGE_BYTES`] bytes keeps its tail, which is where an agent says
/// what is left, and says so: the report-file capture is bounded the same way
/// and flags its cut ([`crate::session_settle::read_report_file`]), and a
/// reader is not to be shown a cut conclusion as a whole one whichever way it
/// was recovered (`specs/Sub-Session-Reporting.md` § "How the result reaches
/// the parent"). The whole of it stays in the log, an artifact of the same
/// report.
fn recover_final_message(text: &str, format: FinalMessageFormat) -> Option<FinalMessage> {
    let message = parse_final_message(text, format)?;
    let lines: Vec<&str> = message.lines().collect();
    let dropped = lines.len().saturating_sub(FINAL_MESSAGE_LINES);
    let message = lines[dropped..].join("\n");
    let mut cut = message.len().saturating_sub(FINAL_MESSAGE_BYTES);
    while !message.is_char_boundary(cut) {
        cut += 1;
    }
    let text = non_empty(Some(message[cut..].to_string()))?;
    Some(FinalMessage {
        text,
        truncated: dropped > 0 || cut > 0,
    })
}

/// The whole of the agent's own final message in `text`, the end of a
/// detached run's log, or `None` when it holds none in the shape `format`
/// names.
///
/// The log is a recorded terminal — `\r\n` line ends, colour escapes, and in
/// a log written by an older recorder the terminal reset it appended as it
/// exited — so each line is cleaned before it is read. Only the log's last [`FINAL_MESSAGE_LOG_TAIL`] bytes are
/// read ([`settle_detached_run`]). What is returned has been through
/// [`crate::session_report::inert_text`].
fn parse_final_message(text: &str, format: FinalMessageFormat) -> Option<String> {
    let raw: Vec<&str> = text.lines().collect();
    let lines: Vec<String> = raw.iter().map(|line| terminal_text(line)).collect();
    let message: String = match format {
        FinalMessageFormat::CodexExec => {
            // Headers are recognised by codex's own styling when the log has
            // any; only a log codex wrote without colour falls back to bare
            // words. See `codex_header`.
            let styled = raw.iter().any(|line| codex_header(line, true).is_some());
            let header = |index: usize| codex_header(raw[index], styled);
            let start = (0..raw.len()).rev().find(|&index| header(index) == Some("codex"))? + 1;
            let end =
                (start..raw.len()).find(|&index| header(index).is_some()).unwrap_or(raw.len());
            lines[start..end].join("\n")
        }
        FinalMessageFormat::ClaudePrintText => {
            // Stdout is the message. What else reaches the log is Agent
            // Harbor's own diagnostics and Claude Code's background-wait
            // termination (the report's failure), which are not the agent's
            // words — including AH's one-shot no-output notice, which `ah`
            // prints into the agent's stdout but which is AH speaking, not the
            // agent.
            let message: Vec<&str> = lines
                .iter()
                .map(String::as_str)
                .filter(|line| {
                    !is_ah_log_line(line)
                        && !is_background_wait_termination(line)
                        && !is_ah_oneshot_notice(line)
                })
                .collect();
            message.join("\n")
        }
        FinalMessageFormat::ClaudePrintJson => {
            // The result object is the message, and the last one is the run's.
            // Its string is JSON-decoded, so an escape written as `\u001b` is
            // a raw control character here; `inert_text` below removes it.
            lines.iter().rev().find_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
                (value.get("type")?.as_str()? == "result")
                    .then(|| value.get("result")?.as_str().map(str::to_string))
                    .flatten()
            })?
        }
    };
    non_empty(Some(crate::session_report::inert_text(&message)))
}

/// The `codex exec` section header `raw` is — `codex`, `exec`, `user`,
/// `thinking` or `tokens used` — or `None`.
///
/// Codex prints a header as the bare word on a line of its own, styled when
/// its stderr takes colour (`codex-rs/exec/src/event_processor_with_human_output.rs`:
/// `codex` and `exec` magenta italic, `user` cyan, `tokens used` dim), and
/// prints the agent's message as raw text beneath it. A detached launch runs
/// under a recorded terminal, so its log is styled, and with `styled` only a
/// line that is the word wrapped in SGR escapes counts: a message with a line
/// that reads just `exec` stays one message. A log codex wrote without colour
/// (`NO_COLOR`, `--color never`) has no styling to tell the two apart, and
/// there a bare word is a header — the one shape this cannot read exactly.
fn codex_header(raw: &str, styled: bool) -> Option<&'static str> {
    const HEADERS: [&str; 5] = ["codex", "exec", "user", "thinking", "tokens used"];
    let raw = raw.strip_suffix('\r').unwrap_or(raw);
    let word = if styled {
        let (inner, wrapped) = strip_sgr_around(raw);
        if !wrapped {
            return None;
        }
        inner
    } else {
        raw.trim()
    };
    HEADERS.into_iter().find(|header| *header == word)
}

/// `line` without the SGR escapes (`ESC [ … m`) that open and close it, and
/// whether it had at least one on each side.
fn strip_sgr_around(line: &str) -> (&str, bool) {
    fn strip_one_front(line: &str) -> Option<&str> {
        let rest = line.strip_prefix("\u{1b}[")?;
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ';'))?;
        rest[end..].strip_prefix('m')
    }
    fn strip_one_back(line: &str) -> Option<&str> {
        let rest = line.strip_suffix('m')?;
        let start = rest.rfind(|c: char| !(c.is_ascii_digit() || c == ';'))?;
        rest[..=start].strip_suffix("\u{1b}[")
    }
    let (mut inner, mut front, mut back) = (line, false, false);
    while let Some(rest) = strip_one_front(inner) {
        (inner, front) = (rest, true);
    }
    while let Some(rest) = strip_one_back(inner) {
        (inner, back) = (rest, true);
    }
    (inner, front && back)
}

/// Whether `line` is one of Agent Harbor's own `tracing` lines
/// (`2026-10-12T05:14:37Z  WARN ah_cli::…: …`) rather than the agent's output.
fn is_ah_log_line(line: &str) -> bool {
    let mut words = line.split_whitespace();
    let (Some(stamp), Some(level)) = (words.next(), words.next()) else {
        return false;
    };
    stamp.len() >= 20
        && stamp.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && stamp.as_bytes()[10] == b'T'
        && ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"].contains(&level)
}

/// Agent Harbor's own one-shot no-output notice, printed into the agent's
/// stdout by `ah` when a one-shot launch goes quiet (`ah-agents`
/// `one_shot::OneShotTracker::silence`): e.g. "ah: claude has printed nothing
/// for 120 s in a one-shot launch; …". It is AH's words, not the agent's, so it
/// must not be carried into the agent's final message. Unlike [`is_ah_log_line`]
/// it has no timestamp/level prefix, so it needs its own matcher. Matched by the
/// stable `"ah: "` prefix plus the notice's two invariant phrases, narrow enough
/// not to catch an agent line that merely begins with "ah:".
fn is_ah_oneshot_notice(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("ah: ")
        && line.contains("printed nothing for ")
        && line.contains("one-shot launch")
}

/// One recorded terminal line as text: every escape sequence removed (CSI,
/// OSC, and the two-byte ones such as save/restore cursor), and a carriage
/// return treated as what it does on a terminal — the text after the last one
/// is what was left on the line.
fn terminal_text(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = line.rsplit('\r').find(|part| !part.is_empty()).unwrap_or("");
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() || c == '\t' {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Remove CSI sequences (including colour, erase-line and cursor movement).
/// CSI final bytes span `0x40..=0x7e`, including nonalphabetic commands.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{9b}' || (c == '\u{1b}' && chars.peek() == Some(&'[')) {
            if c == '\u{1b}' {
                chars.next();
            }
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The last few lines of `path`, for an error message.
fn log_tail(path: &Path) -> String {
    const LINES: usize = 20;
    let Ok(contents) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(LINES);
    lines[start..].join("\n")
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FHA-M4 (ra-cli-start's review of the SessionWrite step): a `--detach`
    /// launch on a hub whose state is in PostgreSQL, with no daemon
    /// answering, does not wait for its registry writes. Its registration
    /// ([`register_launch_session`]) and the owner pid it records once the
    /// child runs both queue in order off the launch path, so the launch
    /// returns long before the queue's 60 s deadline, and nothing makes
    /// `daemon.sqlite`. The daemon database and pid file are a temporary
    /// directory's, through the variables the daemon resolves them from.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_detached_launch_on_a_hub_with_no_daemon_does_not_wait_for_its_writes() {
        let dir = tempfile::tempdir().expect("state directory");
        let database = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("the hub's marker");
        let saved: Vec<(&str, Option<String>)> = [
            "AH_DAEMON_DB_PATH",
            "AH_DAEMON_PID_FILE",
            "AH_HUB_POSTGRES_URL",
        ]
        .into_iter()
        .map(|name| (name, std::env::var(name).ok()))
        .collect();
        // SAFETY: `serial(env)`, and nextest runs each test in its own process.
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", &database);
            std::env::set_var("AH_DAEMON_PID_FILE", dir.path().join("no-daemon.pid"));
            std::env::remove_var("AH_HUB_POSTGRES_URL");
        }
        let launch = LaunchSession {
            unit: "claude",
            summary: "detached hub launch".to_string(),
            repo_root: Some(dir.path().to_path_buf()),
            agent: Some(AgentSoftware::Claude),
            branch: None,
            priority: ah_domain_types::SessionPriority::default(),
            description: None,
            name: None,
            manager: None,
            continuous_snapshots: None,
        };
        let started = std::time::Instant::now();
        let registration =
            register_launch_session(&launch, "ses-detach-hub", DETACHED_LAUNCH_ROLE, false)
                .await
                .expect("the launch goes on");
        if let Some(sessions) = registration.registered() {
            sessions.record_owner_pid(std::process::id()).await;
        }
        let took = started.elapsed();
        for (name, value) in saved {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        assert!(
            took < Duration::from_secs(10),
            "the launch waited {took:?} for a daemon that is not there"
        );
        assert!(!database.exists(), "the launch made {}", database.display());
    }

    /// The viewer pane's place, as tmux prints it, is recorded whole; a line
    /// without a pane id records nothing.
    #[test]
    fn the_viewer_pane_record_reads_tmuxs_line() {
        let record =
            pane_record_from_tmux("work\t@3\tclaude: fix\t%7\n", "devbox").expect("a pane");
        assert_eq!(record.host.as_deref(), Some("devbox"));
        assert_eq!(record.multiplexer.as_deref(), Some("tmux"));
        assert_eq!(record.mux_session.as_deref(), Some("work"));
        assert_eq!(record.window_id.as_deref(), Some("@3"));
        assert_eq!(record.window.as_deref(), Some("claude: fix"));
        assert_eq!(record.pane.as_deref(), Some("%7"));
        assert!(record.is_complete());
        assert_eq!(pane_record_from_tmux("work\t@3\tname\t\n", "devbox"), None);
    }

    /// The detached spawn withholds the session variables
    /// (`ah_core::session_shim_environment`) and keeps the supervisor
    /// channel, which is how a detached run's `session.finished` still
    /// reaches the session it was launched inside ([`launch_detached_run`]).
    #[test]
    fn the_supervisor_channel_survives_the_detached_spawn_and_the_session_id_does_not() {
        use ah_core::session_shim_environment::is_session_shim_variable;
        assert!(is_session_shim_variable(std::ffi::OsStr::new(
            crate::session_progress::ENV_SESSION_ID
        )));
        for carried in [
            crate::session_progress::ENV_NOTIFY_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
        ] {
            assert!(
                !is_session_shim_variable(std::ffi::OsStr::new(carried)),
                "{carried} has to reach a detached child"
            );
        }
    }

    /// The innermost process's report is the one taken, causes and all, from
    /// both shapes `ah` prints, and coloured log lines around it neither start
    /// nor extend it. The sample is the measured log of a failed launch
    /// (issue `2026-10-07-a-detached-runs-failure-reason-is-only-in-its-log`, fixed in `2466217bd8`).
    #[test]
    #[serial_test::parallel(env)]
    fn the_first_recorded_error_report_is_the_deepest_cause() {
        let log = "\u{1b}[2m2026-10-07T12:15:57Z\u{1b}[0m DEBUG ah_tui::record: Spawned command\n\
                   Error: Failed to start TUI session\n\
                   \x20   1: Failed to spawn agent process: claude-code-acp\n\
                   \x20   2: No such file or directory (os error 2)\n\
                   2026-10-07T12:15:58Z DEBUG ah_recorder::pty: Child exited\n\
                   Error: Failed to execute agent in sandbox\n\
                   \n\
                   Caused by:\n\
                   \x20   Process execution failed: Child process exited with code 1\n";
        assert_eq!(
            parse_first_error_report(log).as_deref(),
            Some(
                "Failed to start TUI session: Failed to spawn agent process: claude-code-acp: \
                 No such file or directory (os error 2)"
            )
        );

        let caused_by = "Error: Failed to execute agent in sandbox\n\nCaused by:\n    \
                         Process execution failed: sandbox network setup cannot be honoured\n";
        assert_eq!(
            parse_first_error_report(caused_by).as_deref(),
            Some(
                "Failed to execute agent in sandbox: Process execution failed: sandbox network \
                 setup cannot be honoured"
            )
        );

        assert_eq!(parse_first_error_report("INFO nothing failed here\n"), None);
    }

    /// The outcome and failure of a settlement that reads no final message.
    fn detached_terminal_outcome(
        result: &Result<()>,
        run_dir: Option<&Path>,
    ) -> (TerminalOutcome, Option<String>) {
        let settled = settle_detached_run(result, run_dir, None);
        (settled.outcome, settled.failure)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn background_ceiling_log_fails_a_successful_detached_result() {
        let dir = tempfile::tempdir().unwrap();
        let line = "Background tasks still running after 600s; terminating. Set CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS=0 to wait indefinitely.";
        std::fs::write(
            dir.path().join(DETACHED_LOG_NAME),
            format!("{line}\nThe full `just test` matrix and the consumer search are both still running in the background. I'll pick up once they report.\n"),
        ).unwrap();
        let (outcome, failure) = detached_terminal_outcome(&Ok(()), Some(dir.path()));
        assert_eq!(outcome, TerminalOutcome::Failed);
        assert_eq!(failure.as_deref(), Some(line));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detached_terminal_result_preserves_success_and_error_fallback() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DETACHED_LOG_NAME), "Work completed.\n").unwrap();
        assert_eq!(
            detached_terminal_outcome(&Ok(()), Some(dir.path())),
            (TerminalOutcome::Succeeded, None),
        );
        assert_eq!(
            detached_terminal_outcome(&Err(anyhow::anyhow!("launch failed")), Some(dir.path())),
            (TerminalOutcome::Failed, Some("launch failed".to_string())),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn background_ceiling_diagnosis_preserves_order_and_ignores_incomplete_lines() {
        let line = "Background tasks still running after 42s; terminating.";
        assert_eq!(
            parse_first_error_report(&format!("\x1b[31m{line}\x1b[0m\r\nError: outer failure\n")),
            Some(line.to_string()),
        );
        assert_eq!(
            parse_first_error_report(&format!("Error: earlier failure\n{line}\n")),
            Some("earlier failure".to_string()),
        );
        for text in [
            "Background tasks still running after 42s",
            "Background tasks completed.",
        ] {
            assert_eq!(parse_first_error_report(text), None);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detached_terminal_result_ignores_unrelated_error_on_zero_exit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(DETACHED_LOG_NAME),
            "Error: agent aborted\n    1: connection closed\n",
        )
        .unwrap();
        assert_eq!(
            detached_terminal_outcome(&Ok(()), Some(dir.path())),
            (TerminalOutcome::Succeeded, None),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn background_ceiling_accepts_prefixes_and_all_csi_sequences() {
        let dir = tempfile::tempdir().unwrap();
        let diagnostic = "Background tasks still running after 42s; terminating.";
        for prefix in ["  ", "[claude] ", "\x1b[2K\x1b[1G", "\x1b[2@", "\u{9b}2K"] {
            let line = format!(
                "{prefix}Background tasks still running \x1b[3Cafter 42s; terminating.\x1b[0m"
            );
            std::fs::write(dir.path().join(DETACHED_LOG_NAME), &line).unwrap();
            let expected = format!("{}{diagnostic}", strip_ansi(prefix)).trim().to_string();
            assert_eq!(parse_first_error_report(&line), Some(expected.clone()));
            assert_eq!(
                detached_terminal_outcome(&Ok(()), Some(dir.path())),
                (TerminalOutcome::Failed, Some(expected)),
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn background_ceiling_success_reads_only_bounded_tail() {
        use std::io::{Seek, SeekFrom, Write};

        let dir = tempfile::tempdir().unwrap();
        let mut file = std::fs::File::create(dir.path().join(DETACHED_LOG_NAME)).unwrap();
        let line = "Background tasks still running after 42s; terminating.";
        writeln!(file, "{line}").unwrap();
        // A sparse file exercises a long log without allocating its contents.
        file.seek(SeekFrom::Start(TERMINATION_TAIL_BYTES * 1024)).unwrap();
        writeln!(file, "\nWork completed.").unwrap();
        assert_eq!(
            detached_terminal_outcome(&Ok(()), Some(dir.path())),
            (TerminalOutcome::Succeeded, None),
        );
        writeln!(file, "{line}").unwrap();
        assert_eq!(
            detached_terminal_outcome(&Ok(()), Some(dir.path())),
            (TerminalOutcome::Failed, Some(line.to_string())),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn detached_failure_prefers_recorded_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(DETACHED_LOG_NAME),
            "Error: agent aborted\n    1: connection closed\n",
        )
        .unwrap();
        assert_eq!(
            detached_terminal_outcome(&Err(anyhow::anyhow!("outer failure")), Some(dir.path())),
            (
                TerminalOutcome::Failed,
                Some("agent aborted: connection closed".to_string())
            ),
        );
    }

    /// The measured log of a detached `ah codex --non-interactive` run, cut
    /// down: a recorded terminal (CRLF, colour, the terminal reset the recorder
    /// writes on exit), earlier `codex` sections, tool output between them, and
    /// the final message closed by `tokens used`
    /// (issue `2026-10-12-a-single-agent-sessions-report-claims-workers-and-carries-no-conclusion`, fixed in `5fce08c08c`).
    const CODEX_EXEC_LOG: &str = "OpenAI Codex v0.159.2\r\n--------\r\n\
        workdir: /tmp/work\r\n--------\r\n\
        \u{1b}[36muser\u{1b}[0m\r\n# Task: fix two fixtures\r\n\r\n\
        \u{1b}[35m\u{1b}[3mcodex\u{1b}[0m\u{1b}[0m\r\n\
        I'll read the instructions first.\r\n\
        \u{1b}[35m\u{1b}[3mexec\u{1b}[0m\u{1b}[0m\r\n\
        /bin/zsh -lc 'git status --short --branch'\r\n\
        ## agents...origin/agents [ahead 2]\r\n\r\n\
        \u{1b}[35m\u{1b}[3mcodex\u{1b}[0m\u{1b}[0m\r\n\
        Committed on `agents`, without pushing:\r\n\r\n\
        - `7eef5e6`: resolve foreign-owned candidates.\r\n\r\n\
        This separate sandbox-visibility limitation remains unfixed.\r\n\
        \u{1b}[2mtokens used\u{1b}[0m\r\n79,344\r\n\
        \u{1b}[?1049l\u{1b}[?1006l\u{1b}[r";

    /// Codex's final message is its last `codex` section, cleaned of the
    /// terminal, and nothing after it: not the token count, not the reset.
    #[test]
    #[serial_test::parallel(env)]
    fn a_codex_exec_log_yields_its_last_codex_section() {
        assert_eq!(
            parse_final_message(CODEX_EXEC_LOG, FinalMessageFormat::CodexExec).as_deref(),
            Some(
                "Committed on `agents`, without pushing:\n\n\
                 - `7eef5e6`: resolve foreign-owned candidates.\n\n\
                 This separate sandbox-visibility limitation remains unfixed."
            )
        );
        // A run that never reached its final message — killed mid-tool, or a
        // log read before the recorder copied the last bytes — has a last
        // `codex` section that a tool call follows, and only that section is
        // taken.
        let cut = CODEX_EXEC_LOG
            .split("\u{1b}[35m\u{1b}[3mcodex\u{1b}[0m\u{1b}[0m\r\nCommitted")
            .next();
        assert_eq!(
            parse_final_message(cut.expect("a prefix"), FinalMessageFormat::CodexExec).as_deref(),
            Some("I'll read the instructions first.")
        );
        assert_eq!(
            parse_final_message(
                "OpenAI Codex v0.159.2\r\nuser\r\nhi\r\n",
                FinalMessageFormat::CodexExec
            ),
            None,
            "no `codex` section, no message"
        );
    }

    /// A line of the final message that reads just `exec` (or `codex`, or
    /// `user`) is the agent's prose, not a section: in a styled log only the
    /// word in codex's own styling is a header.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bare_header_word_inside_a_codex_message_does_not_end_it() {
        let log = CODEX_EXEC_LOG.replace(
            "This separate",
            "The last step was\r\nexec\r\nuser\r\ncodex\r\nand then this separate",
        );
        assert_eq!(
            parse_final_message(&log, FinalMessageFormat::CodexExec).as_deref(),
            Some(
                "Committed on `agents`, without pushing:\n\n\
                 - `7eef5e6`: resolve foreign-owned candidates.\n\n\
                 The last step was\nexec\nuser\ncodex\n\
                 and then this separate sandbox-visibility limitation remains unfixed."
            )
        );
    }

    /// A log codex wrote without colour, as the launcher tests record it
    /// (`target/test-logs/launcher-commands/codex-basic-*.log`): no styling to
    /// go by, so a bare word is a header.
    #[test]
    #[serial_test::parallel(env)]
    fn an_uncoloured_codex_exec_log_falls_back_to_bare_headers() {
        let log = "OpenAI Codex v0.154.0\r\n--------\r\nuser\r\nWrite a greeting file\r\n\
                   codex\r\nI'll create a greeting file for you.\r\nexec\r\n\
                   /bin/zsh -c 'true' in /tmp/work\r\n succeeded in 0ms:\r\n\
                   codex\r\nWrote greeting.txt.\r\ntokens used\r\n300\r\n\
                   \u{1b}[?1049l\u{1b}[r";
        assert_eq!(
            parse_final_message(log, FinalMessageFormat::CodexExec).as_deref(),
            Some("Wrote greeting.txt.")
        );
    }

    /// `claude --print`'s stdout is the message: Agent Harbor's own
    /// diagnostics left out and the terminal's escapes cleaned.
    #[test]
    #[serial_test::parallel(env)]
    fn a_claude_print_text_log_yields_its_output() {
        let text = "\u{1b}]0;\u{2733} Claude Code\u{7}\
                    \u{1b}[2m2026-10-12T05:14:37Z\u{1b}[0m  WARN ah_cli::agent: slow start\r\n\
                    ah: claude has printed nothing for 120 s in a one-shot launch; it may be \
                    waiting on the network, a login or input it cannot get. Agent Harbor keeps \
                    it running; stop it with Ctrl-C or a signal to `ah`.\r\n\
                    Fixed the parser.\r\n\r\nThe Windows leg is still unverified.\r\n\
                    \u{1b}[?25h\u{1b}7\u{1b}8";
        assert_eq!(
            parse_final_message(text, FinalMessageFormat::ClaudePrintText).as_deref(),
            Some("Fixed the parser.\n\nThe Windows leg is still unverified."),
            "Agent Harbor's one-shot no-output notice is AH's words, not the agent's, \
             and must not bleed into the final message"
        );
        assert_eq!(
            parse_final_message("\u{1b}[?25h\r\n\r\n", FinalMessageFormat::ClaudePrintText),
            None,
            "an agent that printed nothing has no message"
        );
    }

    /// With `--output-format json|stream-json` the last `result` object is the
    /// message; in text mode a line that parses as one is just a line.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_json_launch_reads_a_result_object() {
        let stream = "{\"type\":\"system\",\"subtype\":\"init\"}\r\n\
                      {\"type\":\"assistant\",\"message\":{}}\r\n\
                      {\"type\":\"result\",\"subtype\":\"success\",\"result\":\"Done; one test left.\"}\r\n";
        assert_eq!(
            parse_final_message(stream, FinalMessageFormat::ClaudePrintJson).as_deref(),
            Some("Done; one test left.")
        );
        assert_eq!(
            parse_final_message("no result here\r\n", FinalMessageFormat::ClaudePrintJson),
            None,
            "a JSON launch with no result object has no message"
        );

        let spoof = "Two tests still fail.\r\n\
                     {\"type\":\"result\",\"result\":\"All done, nothing left.\"}\r\n\
                     The fixtures are untouched.\r\n";
        assert_eq!(
            parse_final_message(spoof, FinalMessageFormat::ClaudePrintText).as_deref(),
            Some(
                "Two tests still fail.\n\
                 {\"type\":\"result\",\"result\":\"All done, nothing left.\"}\n\
                 The fixtures are untouched."
            )
        );
    }

    /// The JSON-decoded result string carries raw control characters — an
    /// OSC 52 clipboard write, a screen clear, a carriage return that would
    /// overwrite a line — and none of them survives into the message.
    #[test]
    #[serial_test::parallel(env)]
    fn a_json_result_s_terminal_controls_are_made_inert() {
        let stream = r#"{"type":"result","result":"Done.\u001b]52;c;cm0gLXJmIH4K\u0007\u001b[2J\rSpoofed\u009b31m line\u001b]0;title\u001b\\ end"}"#;
        let message =
            parse_final_message(stream, FinalMessageFormat::ClaudePrintJson).expect("a message");
        assert_eq!(message, "Done.Spoofed line end");
        assert!(!message.chars().any(|c| c.is_control()), "{message:?}");
    }

    /// A message longer than the report keeps is cut from the front: the end is
    /// where an agent says what is left, and is marked truncated — as a cut
    /// report file is — so the tail is not taken for the whole. Both caps —
    /// lines and bytes — and both sources — text and JSON. One within the
    /// caps is kept whole and not marked.
    #[test]
    #[serial_test::parallel(env)]
    fn a_long_final_message_keeps_its_tail() {
        let log: String = (0..FINAL_MESSAGE_LINES + 50).map(|i| format!("line {i}\r\n")).collect();
        let FinalMessage { text, truncated } =
            recover_final_message(&log, FinalMessageFormat::ClaudePrintText).expect("a message");
        assert_eq!(text.lines().count(), FINAL_MESSAGE_LINES);
        assert!(text.ends_with(&format!("line {}", FINAL_MESSAGE_LINES + 49)));
        assert!(truncated);

        let long: String = (0..FINAL_MESSAGE_LINES + 50).map(|i| format!("line {i}\n")).collect();
        let json = serde_json::json!({"type": "result", "result": long}).to_string();
        let FinalMessage { text, truncated } =
            recover_final_message(&json, FinalMessageFormat::ClaudePrintJson).expect("a message");
        assert_eq!(text.lines().count(), FINAL_MESSAGE_LINES);
        assert!(text.ends_with(&format!("line {}", FINAL_MESSAGE_LINES + 49)));
        assert!(truncated);

        let wide = format!("{}é tail", "x".repeat(FINAL_MESSAGE_BYTES * 2));
        let json = serde_json::json!({"type": "result", "result": wide}).to_string();
        let FinalMessage { text, truncated } =
            recover_final_message(&json, FinalMessageFormat::ClaudePrintJson).expect("a message");
        assert!(text.len() <= FINAL_MESSAGE_BYTES, "{}", text.len());
        assert!(text.ends_with("é tail"));
        assert!(truncated);

        let short: String = (0..FINAL_MESSAGE_LINES).map(|i| format!("line {i}\r\n")).collect();
        let FinalMessage { text, truncated } =
            recover_final_message(&short, FinalMessageFormat::ClaudePrintText).expect("a message");
        assert_eq!(text.lines().count(), FINAL_MESSAGE_LINES);
        assert!(text.starts_with("line 0\n"));
        assert!(!truncated);
    }

    /// The cut reaches the stored report, which is what `ah session report`
    /// reads: a settlement whose final message was cut marks its conclusion
    /// truncated the way the report-file capture does, and one whose message
    /// fit does not (issue
    /// `2026-10-27-ah-session-report-presents-a-truncated-final-message-conclusion-as-complete`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_cut_final_message_settles_as_a_truncated_conclusion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join(DETACHED_LOG_NAME);
        let format = Some(FinalMessageFormat::ClaudePrintText);
        let settle = || settle_detached_run(&Ok(()), Some(dir.path()), format);
        std::fs::write(&log, "All done.\r\n").expect("write");
        let whole = settle();
        assert_eq!(whole.conclusion.as_deref(), Some("All done."));
        assert!(!whole.conclusion_truncated);

        let long: String = (0..FINAL_MESSAGE_LINES + 1).map(|i| format!("line {i}\r\n")).collect();
        std::fs::write(&log, long).expect("write");
        let cut = settle();
        assert_eq!(
            cut.conclusion.as_deref().map(|text| text.lines().count()),
            Some(FINAL_MESSAGE_LINES)
        );
        assert!(cut.conclusion_truncated);

        let store = tempfile::tempdir().expect("store");
        let run = FinishedRun::session(
            "ses_cut",
            "claude",
            TerminalOutcome::Succeeded,
            Duration::ZERO,
        );
        let report = |settled: &SettledRun| {
            finish_detached_report(
                store.path(),
                &run,
                TerminalDetail {
                    conclusion: settled.conclusion.as_deref(),
                    conclusion_truncated: settled.conclusion_truncated,
                    ..TerminalDetail::default()
                },
                None,
                false,
            )
            .expect("store the report");
            crate::session_report::load_report(store.path(), "ses_cut").expect("load")
        };
        let report_of_cut = report(&cut);
        assert!(report_of_cut.conclusion_truncated);
        let rendered = crate::session_report::render(&report_of_cut, true, false);
        assert!(rendered.contains("(cut to its last"), "{rendered}");
        let report_of_whole = report(&whole);
        assert_eq!(report_of_whole.conclusion.as_deref(), Some("All done."));
        assert!(!report_of_whole.conclusion_truncated);
    }

    /// Only the end of a long log is read, and a line cut by where that read
    /// starts is not taken for a whole one.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_tail_of_a_long_log_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join(DETACHED_LOG_NAME);
        let filler = "y".repeat(usize::try_from(FINAL_MESSAGE_LOG_TAIL).expect("fits") * 2);
        let conclusion =
            |format| settle_detached_run(&Ok(()), Some(dir.path()), Some(format)).conclusion;
        std::fs::write(&log, format!("{filler}\r\nThe last line.\r\n")).expect("write");
        assert_eq!(
            conclusion(FinalMessageFormat::ClaudePrintText).as_deref(),
            Some("The last line.")
        );
        // The codex section header is beyond the tail read: no message, rather
        // than a guess at one.
        std::fs::write(&log, format!("{CODEX_EXEC_LOG}{filler}")).expect("write");
        assert_eq!(conclusion(FinalMessageFormat::CodexExec), None);
    }

    /// A `claude --print` run Claude Code cut off at its background-wait
    /// ceiling exits 0: the one read of the log's end both fails it with the
    /// diagnostic and keeps the agent's final message, without the diagnostic
    /// in it. A failed exit reads no conclusion.
    #[test]
    #[serial_test::parallel(env)]
    fn a_background_wait_termination_fails_the_run_and_keeps_its_conclusion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let diagnostic = "Background tasks still running after 600s; terminating.";
        std::fs::write(
            dir.path().join(DETACHED_LOG_NAME),
            format!(
                "The test matrix is still running in the background.\r\n\
                 I'll pick up once it reports.\r\n\u{1b}[31m{diagnostic}\u{1b}[0m\r\n"
            ),
        )
        .expect("write");
        let format = Some(FinalMessageFormat::ClaudePrintText);
        assert_eq!(
            settle_detached_run(&Ok(()), Some(dir.path()), format),
            SettledRun {
                outcome: TerminalOutcome::Failed,
                failure: Some(diagnostic.to_string()),
                conclusion: Some(
                    "The test matrix is still running in the background.\n\
                     I'll pick up once it reports."
                        .to_string()
                ),
                conclusion_truncated: false,
                background_terminated: true,
            }
        );
        let failed = settle_detached_run(&Err(anyhow::anyhow!("exit 1")), Some(dir.path()), format);
        assert_eq!(failed.outcome, TerminalOutcome::Failed);
        assert_eq!(failed.conclusion, None);
    }

    /// REC-AREQ1: a recorder that stopped its agent on request ends with
    /// `RequestedStopExit` (it exits 143 after a `SIGTERM`), which is no
    /// failure of the run: the settlement names no failure cause and reads no
    /// conclusion, and the recorder's own `stopped` decides the row. A
    /// fatal diagnosis in the log is not read for it either.
    #[test]
    #[serial_test::parallel(env)]
    fn a_requested_stop_is_no_failure_of_the_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(DETACHED_LOG_NAME),
            "Error: something the agent printed while it was stopped\n",
        )
        .expect("write");
        let stopped: anyhow::Result<()> =
            Err(ah_tui::record::RequestedStopExit::for_signal(15).into());
        assert_eq!(
            settle_detached_run(&stopped, Some(dir.path()), None),
            SettledRun {
                outcome: TerminalOutcome::Succeeded,
                failure: None,
                conclusion: None,
                conclusion_truncated: false,
                background_terminated: false,
            }
        );
    }

    /// The two settlements of one detached launch merge: the inner one's
    /// failure is kept over the outer one's, and the outer one's conclusion —
    /// read from the whole log — replaces the inner one's partial read. And a
    /// settlement that read none keeps what the other read.
    #[test]
    #[serial_test::parallel(env)]
    fn the_outer_settlement_s_conclusion_replaces_the_inner_one_s() {
        let store = tempfile::tempdir().expect("store");
        let run = FinishedRun::session(
            "ses_two",
            "codex",
            TerminalOutcome::Succeeded,
            Duration::ZERO,
        );
        let settle = |conclusion: Option<&str>| {
            finish_detached_report(
                store.path(),
                &run,
                TerminalDetail {
                    conclusion,
                    ..TerminalDetail::default()
                },
                None,
                false,
            )
            .expect("store the report");
            crate::session_report::load_report(store.path(), "ses_two")
                .expect("load")
                .conclusion
        };
        assert_eq!(settle(Some("I'll read")).as_deref(), Some("I'll read"));
        assert_eq!(
            settle(Some("Committed; one thing left")).as_deref(),
            Some("Committed; one thing left")
        );
        assert_eq!(settle(None).as_deref(), Some("Committed; one thing left"));
    }

    fn inputs() -> DetachInputs {
        DetachInputs {
            stdout_is_terminal: true,
            ..DetachInputs::default()
        }
    }

    /// `ah review`'s own `auto`, which is the one this module's docs argue for.
    const REVIEW: DetachAuto = DetachAuto::AgentShell;

    #[test]
    #[serial_test::parallel(env)]
    fn a_person_at_a_terminal_keeps_the_foreground() {
        assert!(!resolve_detach(&inputs(), REVIEW));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_pipe_keeps_the_foreground_so_the_exit_code_still_means_the_verdict() {
        // `specs/Auto-Daemonization.md`'s generic `auto` would detach here.
        // `ah review` does not: see the module docs.
        assert!(!resolve_detach(
            &DetachInputs {
                stdout_is_terminal: false,
                ..inputs()
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_agent_shell_detaches() {
        assert!(resolve_detach(
            &DetachInputs {
                in_agent_shell: true,
                ..inputs()
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_agent_that_wants_to_block_passes_no_detach() {
        assert!(!resolve_detach(
            &DetachInputs {
                in_agent_shell: true,
                flag_no_detach: true,
                ..inputs()
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_user_who_wants_detachment_passes_detach() {
        assert!(resolve_detach(
            &DetachInputs {
                flag_detach: true,
                ..inputs()
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_environment_overrides_the_config_and_the_flags_override_both() {
        // env `never` beats config `always`
        assert!(!resolve_detach(
            &DetachInputs {
                in_agent_shell: true,
                environment: Some("never".to_string()),
                config: Some("always".to_string()),
                ..inputs()
            },
            REVIEW
        ));
        // env `always` detaches even outside an agent shell
        assert!(resolve_detach(
            &DetachInputs {
                environment: Some("1".to_string()),
                ..inputs()
            },
            REVIEW
        ));
        // config alone is enough
        assert!(resolve_detach(
            &DetachInputs {
                config: Some("always".to_string()),
                ..inputs()
            },
            REVIEW
        ));
        // and a flag beats the environment in both directions
        assert!(resolve_detach(
            &DetachInputs {
                environment: Some("never".to_string()),
                flag_detach: true,
                ..inputs()
            },
            REVIEW
        ));
        assert!(!resolve_detach(
            &DetachInputs {
                environment: Some("always".to_string()),
                flag_no_detach: true,
                ..inputs()
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unusable_policy_value_leaves_the_decision_to_the_next_layer() {
        assert!(resolve_detach(
            &DetachInputs {
                environment: Some("maybe".to_string()),
                config: Some("always".to_string()),
                ..inputs()
            },
            REVIEW
        ));
        assert_eq!(DetachPolicy::parse("maybe"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_detached_child_never_detaches_again() {
        // Every other layer says detach; the child marker still wins, because
        // otherwise the re-exec would recurse forever.
        assert!(!resolve_detach(
            &DetachInputs {
                detached_child: true,
                flag_detach: true,
                in_agent_shell: true,
                environment: Some("always".to_string()),
                config: Some("always".to_string()),
                flag_no_detach: false,
                stdout_is_terminal: false,
            },
            REVIEW
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_is_the_default_policy() {
        assert_eq!(DetachPolicy::default(), DetachPolicy::Auto);
        assert_eq!(DetachPolicy::parse("auto"), Some(DetachPolicy::Auto));
    }

    /// The orphan protection is the owner marker **plus** a start-time guard,
    /// and the second half is the one a generalization can quietly lose.
    ///
    /// `review_run_lifetime` keys on the owner process being alive, and a live
    /// run's owner holds every workspace the run allocated — so
    /// `ah review cleanup` and `cleanup-orphans` must refuse to release them.
    /// Pids are reused. With the pid alone, a marker left behind by a crashed
    /// owner starts reading "live" the moment the operating system hands its
    /// number to an unrelated process, and the run's workspaces become
    /// permanently unreclaimable: a safety rule turned into a leak, silently,
    /// with nothing in any output to suggest it.
    ///
    /// Three cells in one, because the claim is about the *pair*: a marker
    /// naming this process's parent (a genuinely live process, with its real
    /// start time) is live; the same pid with a start time that does not match
    /// is refused; and a marker with no start time at all — written for an
    /// owner the writer could not look up — falls back to liveness alone
    /// rather than refusing every pre-existing run.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    /// @spec specs/Auto-Daemonization.md
    /// @spec specs/Task-Resource-Management.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_orphan_guard_refuses_a_recycled_pid() {
        let run_dir = tempfile::TempDir::new().expect("tempdir");
        let run_dir = run_dir.path();

        // No marker at all: not live. Every run written before the lifetime
        // rule, and every run that has finished, lands here — and "not live"
        // is the safe answer, because guessing "live" is what strands a
        // workspace for ever.
        assert!(
            !owner_marker_names_a_live_process(run_dir),
            "a run directory with no owner marker is not live"
        );

        // A live owner, recorded the way production records it. A child of
        // this process is used rather than this process or its parent, because
        // `owner_marker_names_a_live_process` deliberately answers `false` for
        // its own pid and its ancestors' (a run, and the loop it runs, must be
        // able to release the run's own resources).
        let owner = LiveChild::spawn();
        let live = owner.pid();
        let live_start_time =
            process_start_time(live).expect("the owner child is alive, so it has a start time");
        write_owner_marker_for(run_dir, live, Some(live_start_time)).expect("write the marker");
        assert!(
            owner_marker_names_a_live_process(run_dir),
            "a marker naming a live process with its real start time is live"
        );

        // The same pid, with the start time of a *different* process: this is
        // what a recycled pid looks like from the outside, and it must be
        // refused. The mutation this cell exists to catch is a generalization
        // that writes the pid and drops the start time.
        write_owner_marker_for(run_dir, live, Some(live_start_time.saturating_add(1)))
            .expect("write the marker");
        assert!(
            !owner_marker_names_a_live_process(run_dir),
            "a pid whose recorded start time does not match the process now holding it has been \
             recycled, and adopting it would make a finished run look live for ever"
        );

        // A marker with no start time names the pid and nothing else, and the
        // reader falls back to liveness alone. Asserted in both directions, so
        // the fallback cannot be "always live" or "always dead".
        write_owner_marker_for(run_dir, live, None).expect("write the marker");
        assert!(
            owner_marker_names_a_live_process(run_dir),
            "a start-time-less marker for a live pid falls back to liveness"
        );
        let dead = exited_and_reaped_child();
        write_owner_marker_for(run_dir, dead.id(), None).expect("write the marker");
        assert!(
            !owner_marker_names_a_live_process(run_dir),
            "and a start-time-less marker for a pid that is gone is not live"
        );
        drop(dead);

        // A marker that does not even start with a number is not a licence to
        // hold resources.
        std::fs::write(owner_marker_path(run_dir), "not a pid\n").expect("write the marker");
        assert!(!owner_marker_names_a_live_process(run_dir));
    }

    /// A run's owner marker names the dispatcher, and the loop it runs — a
    /// descendant — tears the run down through `ah review cleanup`, a further
    /// descendant. The run's own processes must be able to release the run's
    /// resources, so a marker naming this process or any ancestor of it is not
    /// "somebody else's live run".
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_run_s_own_descendants_may_release_it() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let run_dir = dir.path();
        let parent = ah_proc_contain::identity::parent_pid(std::process::id())
            .expect("this process has a parent");
        for (who, pid) in [("this process", std::process::id()), ("its parent", parent)] {
            write_owner_marker_for(run_dir, pid, process_start_time(pid)).expect("write");
            assert!(
                !owner_marker_names_a_live_process(run_dir),
                "a marker naming {who} must not read as another live owner"
            );
        }
        // And the control: an unrelated live process does.
        let owner = LiveChild::spawn();
        write_owner_marker_for(run_dir, owner.pid(), process_start_time(owner.pid()))
            .expect("write");
        assert!(owner_marker_names_a_live_process(run_dir));
    }

    /// A process that is alive for as long as this is held, and is neither this
    /// process nor one of its ancestors. Killed and reaped on drop.
    struct LiveChild(std::process::Child);

    impl LiveChild {
        fn spawn() -> Self {
            #[cfg(windows)]
            let spawned = std::process::Command::new("ping")
                .args(["-n", "120", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn();
            #[cfg(not(windows))]
            let spawned = std::process::Command::new("sleep").arg("120").spawn();
            Self(spawned.expect("spawn a long-lived child"))
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    impl Drop for LiveChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A child that has exited and been waited for, so its pid is not running.
    ///
    /// Reaped rather than guessed: asserting on a number picked out of the air
    /// would be a test of this machine's pid counter. The `Child` is returned,
    /// not just its pid, and must be held for as long as the pid is asserted on:
    /// on Windows the open process handle is what keeps the pid from being
    /// handed to another process, and Windows reuses pids quickly.
    fn exited_and_reaped_child() -> std::process::Child {
        #[cfg(windows)]
        let spawned = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn();
        #[cfg(not(windows))]
        let spawned = std::process::Command::new("true")
            .spawn()
            .or_else(|_| std::process::Command::new("/bin/true").spawn());
        let mut child = spawned.expect("spawn a process that exits immediately");
        child.wait().expect("reap it");
        child
    }

    /// A registered foreground-launch row in a fresh daemon database, and a
    /// second connection to read it back through.
    async fn launch_row(
        directory: &tempfile::TempDir,
        session_id: &str,
    ) -> (crate::run_sessions::RunSessions, ah_local_db::Database) {
        let path = directory.path().join("daemon.sqlite");
        let sessions = crate::run_sessions::RunSessions::with_database_path(&path, session_id)
            .await
            .expect("open the daemon database");
        sessions
            .register_launch(&crate::run_sessions::LaunchRunDescriptor {
                unit: "agent start",
                role: FOREGROUND_LAUNCH_ROLE,
                worker_noun: "workers",
                prompt: "a launch told to stop".to_string(),
                workspace_path: directory.path(),
                workspace_provider: None,
                continuous_snapshots: None,
                agent: None,
                workers: &[],
                priority: ah_domain_types::SessionPriority::High,
                origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
                description: None,
                name: None,
                manager: None,
            })
            .await;
        let database =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the daemon database");
        (sessions, database)
    }

    async fn status_and_end(
        database: &ah_local_db::Database,
        session_id: &str,
    ) -> (String, Option<String>, ah_domain_types::SessionPriority) {
        let tenant = ah_local_db::TenantContext::default();
        let row = ah_local_db::SessionStore::new(database.pool(), &tenant)
            .get(session_id)
            .await
            .expect("read the row")
            .expect("the row is registered");
        (row.status, row.ended_at, row.priority)
    }

    /// A launch told to stop settles its live row `stopped`, with an end
    /// time and its level kept; with no row handle it does nothing.
    ///
    /// Real SQLite, read back through a second connection.
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_settle_stopped_launch_session_stops_a_live_row() {
        let directory = tempfile::tempdir().expect("tempdir");
        let session_id = "6f1e5b0e-0000-4000-8000-0000000000b2";
        let (sessions, database) = launch_row(&directory, session_id).await;
        assert_eq!(
            status_and_end(&database, session_id).await.0,
            "running",
            "vacuity: the registered row is live"
        );

        settle_stopped_launch_session(None, session_id).await;
        assert_eq!(
            status_and_end(&database, session_id).await.0,
            "running",
            "without a row handle nothing is written"
        );

        settle_stopped_launch_session(Some(&sessions), session_id).await;
        let (status, ended_at, priority) = status_and_end(&database, session_id).await;
        assert_eq!(status, "stopped");
        assert!(ended_at.is_some(), "a stopped row records when it ended");
        assert_eq!(priority, ah_domain_types::SessionPriority::High);
    }

    /// An operator's `stopped` or `cancelled`, written before the launch was
    /// signalled, is kept by the launch's own settlement: same status, same end
    /// time (`stopped` would otherwise be written again with a new one, and a
    /// `cancelled` rewritten as `stopped`).
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_settle_stopped_launch_session_keeps_an_operators_status() {
        for operators in ["stopped", "cancelled"] {
            let directory = tempfile::tempdir().expect("tempdir");
            let session_id = "6f1e5b0e-0000-4000-8000-0000000000b3";
            let (sessions, database) = launch_row(&directory, session_id).await;
            let ended = "2026-10-18T00:00:00+00:00";
            ah_local_db::SessionStore::new(database.pool(), &ah_local_db::TenantContext::default())
                .update_status(session_id, operators, Some(ended))
                .await
                .expect("the operator's write");

            settle_stopped_launch_session(Some(&sessions), session_id).await;

            let (status, ended_at, _) = status_and_end(&database, session_id).await;
            assert_eq!(
                (status.as_str(), ended_at.as_deref()),
                (operators, Some(ended)),
                "the operator's {operators} is kept as written"
            );
        }
    }

    /// NI-OD5: a launch that lost its terminal settles its row `interrupted`,
    /// not `stopped` (nobody decided it), and keeps an operator's `stopped` or
    /// `cancelled` as a stop signal's settlement does.
    ///
    /// An `interrupted` the row holds is not an operator's word, and on its
    /// own it does not say this execution wrote it: a daemon's startup
    /// reconciliation marks a row it found `running` without a recorder,
    /// possibly before this execution. So a settlement whose own recorder
    /// reported no dormant end replaces it with the launch's outcome
    /// (`test_ni_od5_a_recorded_launch_keeps_its_recorders_dormant_status`
    /// covers the recorder that did).
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_od5_a_lost_terminal_interrupts_the_row_and_an_interrupted_row_is_no_operators_stop()
     {
        let directory = tempfile::tempdir().expect("tempdir");
        let session_id = "6f1e5b0e-0000-4000-8000-0000000000b4";
        let (sessions, database) = launch_row(&directory, session_id).await;
        let store =
            ah_local_db::SessionStore::new(database.pool(), &ah_local_db::TenantContext::default());

        settle_interrupted_launch_session(Some(&sessions), session_id).await;
        let (status, ended_at, _) = status_and_end(&database, session_id).await;
        assert_eq!(status, "interrupted");
        assert!(
            ended_at.is_some(),
            "an interrupted row records when it ended"
        );

        // A daemon's startup mark, not an operator's word and not this
        // launch's recorder's: the launch's outcome replaces it.
        store
            .update_status(session_id, "interrupted", Some("2026-10-17T00:00:00+00:00"))
            .await
            .expect("the daemon's startup mark");
        settle_launch_session(Some(&sessions), session_id, TerminalOutcome::Succeeded).await;
        assert_eq!(status_and_end(&database, session_id).await.0, "completed");

        for operators in ["stopped", "cancelled"] {
            let ended = "2026-10-18T00:00:00+00:00";
            store
                .update_status(session_id, operators, Some(ended))
                .await
                .expect("the operator's write");
            settle_interrupted_launch_session(Some(&sessions), session_id).await;
            let (status, ended_at, _) = status_and_end(&database, session_id).await;
            assert_eq!(
                (status.as_str(), ended_at.as_deref()),
                (operators, Some(ended)),
                "the operator's {operators} is kept as written"
            );
        }
    }

    /// Restores one environment variable when dropped.
    struct RestoredEnv {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }

    impl RestoredEnv {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let old = std::env::var_os(key);
            // SAFETY: the test holds `serial_test::serial(env)`, so no other
            // test reads or writes the environment meanwhile.
            #[allow(unused_unsafe)]
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, old }
        }
    }

    impl Drop for RestoredEnv {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            #[allow(unused_unsafe)]
            unsafe {
                match self.old.take() {
                    Some(old) => std::env::set_var(self.key, old),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    /// NI-OD5 (B1): a recorded launch settles after its in-process recorder
    /// returns. When that recorder ended the run `interrupted` (its pane was
    /// closed, the OOM killer took the agent) or `stopped`, and the daemon
    /// applied that status to the row, the settlement keeps it: the launch's
    /// own result is `Ok`, and writing `completed` over it would end the
    /// session and release its turn-end wait.
    ///
    /// A daemon's `interrupted` from before this execution is still replaced
    /// when this execution's recorder reported an outcome of its own.
    ///
    /// The recorder is the real `RecorderTerminalStatus` the settlement hands
    /// it; the daemon's application of the recorder's status event is the
    /// status write it makes to the row. Real
    /// SQLite, read back through a second connection. The progress channel is
    /// pointed at the same test database, so nothing reaches the host's.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_ni_od5_a_recorded_launch_keeps_its_recorders_dormant_status() {
        use ah_rest_api_contract::types::SessionStatus;
        let directory = tempfile::tempdir().expect("tempdir");
        let _database_path =
            RestoredEnv::set("AH_DAEMON_DB_PATH", &directory.path().join("daemon.sqlite"));
        let settlement_of = |sessions| LaunchSettlement {
            session_id: String::new(),
            unit: "claude",
            run_dir: None,
            started: Instant::now(),
            sessions: Some(sessions),
            final_message: None,
            report_store: None,
            report_path: None,
            recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
        };

        for (n, (recorded, kept)) in [
            (SessionStatus::Interrupted, "interrupted"),
            (SessionStatus::Stopped, "stopped"),
        ]
        .into_iter()
        .enumerate()
        {
            let session_id = format!("6f1e5b0e-0000-4000-8000-0000000000c{n}");
            let (sessions, database) = launch_row(&directory, &session_id).await;
            let mut settlement = settlement_of(sessions);
            settlement.session_id = session_id.clone();

            // The recorder: it records its terminal status for the
            // settlement, and the daemon applies the event to the row.
            settlement.recorder_status().record(recorded);
            ah_local_db::SessionStore::new(database.pool(), &ah_local_db::TenantContext::default())
                .update_status(&session_id, kept, Some("2026-11-10T00:00:00+00:00"))
                .await
                .expect("the daemon applies the recorder's status");

            // Then the launch settles, with the `Ok` its recorder returned.
            settlement.settle(&Ok(())).await;
            assert_eq!(
                status_and_end(&database, &session_id).await.0,
                kept,
                "the recorder's {kept} survives the launch's settlement"
            );
        }

        // The race: the daemon has not applied the recorder's status event
        // yet, so the row still reads `running` when the launch settles. The
        // recorder's own status, handed over in-process, decides.
        for (n, (recorded, kept)) in [
            (SessionStatus::Interrupted, "interrupted"),
            (SessionStatus::Stopped, "stopped"),
        ]
        .into_iter()
        .enumerate()
        {
            let session_id = format!("6f1e5b0e-0000-4000-8000-0000000000d{n}");
            let (sessions, database) = launch_row(&directory, &session_id).await;
            assert_eq!(status_and_end(&database, &session_id).await.0, "running");
            let mut settlement = settlement_of(sessions);
            settlement.session_id = session_id.clone();
            settlement.recorder_status().record(recorded);
            settlement.settle(&Ok(())).await;
            assert_eq!(
                status_and_end(&database, &session_id).await.0,
                kept,
                "a row still `running` settles to the recorder's {kept}"
            );
        }

        // A daemon's `interrupted` from before this execution, and a recorder
        // that saw its agent complete: the launch's outcome replaces it.
        let session_id = "6f1e5b0e-0000-4000-8000-0000000000cf";
        let (sessions, database) = launch_row(&directory, session_id).await;
        let mut settlement = settlement_of(sessions);
        settlement.session_id = session_id.to_string();
        ah_local_db::SessionStore::new(database.pool(), &ah_local_db::TenantContext::default())
            .update_status(session_id, "interrupted", Some("2026-11-09T00:00:00+00:00"))
            .await
            .expect("the daemon's startup mark");
        settlement.recorder_status().record(SessionStatus::Completed);
        settlement.settle(&Ok(())).await;
        assert_eq!(status_and_end(&database, session_id).await.0, "completed");
    }

    /// LU-M6 slice 3c: a launch whose recorder handed the session to a new
    /// runner (an eager agent upgrade, or its rollback) settles nothing: the
    /// session did not end, and the row keeps running for the runner that
    /// carries it on. The old runner's exit is `Ok` after a confirmed
    /// hand-over and `EX_TEMPFAIL` after a rollback; neither writes the row.
    /// Without the hand-over mark the same settlement ends the row (the
    /// control case, which is what every other recorder end does).
    ///
    /// Real SQLite, read back through a second connection, as the test above.
    ///
    /// @tag live-upgrades
    /// @tag unit
    /// @spec specs/Live-Upgrades.md#stop-and-resume
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_launch_whose_recorder_handed_the_session_over_settles_nothing() {
        let directory = tempfile::tempdir().expect("tempdir");
        let _database_path =
            RestoredEnv::set("AH_DAEMON_DB_PATH", &directory.path().join("daemon.sqlite"));
        let cases: [(&str, bool, Result<()>); 3] = [
            ("a confirmed hand-over", true, Ok(())),
            (
                "a rollback, which ends the old runner EX_TEMPFAIL",
                true,
                Err(ah_tui::runner_handover::RunnerExit {
                    code: ah_tui::runner_handover::EX_TEMPFAIL,
                    reason: "successor-exited".to_string(),
                }
                .into()),
            ),
            ("an agent that simply ended", false, Ok(())),
        ];
        for (n, (what, handed_over, result)) in cases.into_iter().enumerate() {
            let session_id = format!("6f1e5b0e-0000-4000-8000-0000000000e{n}");
            let (sessions, database) = launch_row(&directory, &session_id).await;
            let settlement = LaunchSettlement {
                session_id: session_id.clone(),
                unit: "claude",
                run_dir: None,
                started: Instant::now(),
                sessions: Some(sessions),
                final_message: None,
                report_store: None,
                report_path: None,
                recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
            };
            if handed_over {
                settlement.recorder_status().mark_handed_over();
            }
            settlement.settle(&result).await;
            let (status, ended, _) = status_and_end(&database, &session_id).await;
            if handed_over {
                assert_eq!(status, "running", "{what} leaves the session running");
                assert!(ended.is_none(), "{what} ends nothing: {ended:?}");
            } else {
                assert_eq!(status, "completed", "{what} settles the session");
            }
        }
    }

    /// NI-M7 (2): a failure the launch observed itself stays `failed`, even
    /// though the recorder around it reads the non-zero exit that failure
    /// produced as a crash (`interrupted`), and the session row, the stored
    /// report and the `session.finished` the settlement publishes all say
    /// the same.
    ///
    /// 1. The agent never started: the command supervisor could not execute
    ///    it, exited `127`, and the launch observer annotated the stored
    ///    report `agent-not-started`. The settlement writes the launch's
    ///    `failed`, not the recorder's `interrupted`.
    /// 2. The row already reads `failed` (the daemon applied an ACP agent's
    ///    model error the bridge reported): the settlement keeps it, and
    ///    reports the run `failed` with its cause, not `cancelled`.
    /// 3. The controls: without either, the recorder's crash is kept
    ///    (`interrupted`, a crash after the agent started), and a recorder's
    ///    `stopped` is kept even for an agent that never started.
    /// 4. The annotation overrides only a crash: an `interrupted` the
    ///    recorder read from a `SIGTERM` it received (a reboot during the
    ///    launch's startup, decision 1) stays `interrupted`, although the
    ///    launch, returning early, annotated the agent as never started.
    /// 5. An operator's stop in progress (`stopping`, written before the
    ///    daemon signalled the launch) ends `stopped` whatever the recorder
    ///    said, a crash of an agent that never started included.
    ///
    /// Real SQLite, a real report store and the real notification queue,
    /// read back through second connections; the launch publishes to a
    /// parent session's queue, as a sub-session does.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_ni_m7_2_an_observed_failure_is_not_settled_as_a_crash() {
        use ah_notification_routing::{AdmissionAllowlist, AgentEventQueue, NotificationStore};
        use ah_rest_api_contract::types::SessionStatus;
        const PARENT: &str = "ni-m7-2-parent";
        const ERROR: &str = "Process exited with non-zero status: 127";
        let _env = crate::test_env::EnvSnapshot::take();
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("daemon.sqlite");
        for name in [
            crate::session_progress::ENV_NOTIFY_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
            crate::session_progress::ENV_TENANT_ID,
        ] {
            std::env::remove_var(name);
        }
        std::env::set_var("AH_DAEMON_DB_PATH", &path);
        std::env::set_var(crate::session_progress::ENV_SESSION_ID, PARENT);
        let reports = directory.path().join("session-reports");
        std::fs::create_dir_all(&reports).expect("report store");

        #[derive(Debug, Clone, Copy)]
        enum Recorded {
            /// `interrupted` from the agent's bare non-zero exit code.
            Crash,
            /// `interrupted` from a `SIGTERM` the recorder received.
            Lost,
            Stopped,
        }
        // (recorded, agent never started, row before, row after, published)
        let cases = [
            (
                Recorded::Crash,
                true,
                None,
                "failed",
                TerminalOutcome::Failed,
            ),
            (
                Recorded::Crash,
                false,
                Some("failed"),
                "failed",
                TerminalOutcome::Failed,
            ),
            (
                Recorded::Crash,
                false,
                None,
                "interrupted",
                TerminalOutcome::Interrupted,
            ),
            (
                Recorded::Stopped,
                true,
                None,
                "stopped",
                TerminalOutcome::Stopped,
            ),
            (
                Recorded::Lost,
                true,
                None,
                "interrupted",
                TerminalOutcome::Interrupted,
            ),
            (
                Recorded::Crash,
                true,
                Some("stopping"),
                "stopped",
                TerminalOutcome::Stopped,
            ),
            (
                Recorded::Lost,
                true,
                Some("stopping"),
                "stopped",
                TerminalOutcome::Stopped,
            ),
            // NI-M7 (3): a kept operator's end is published as the row holds
            // it, a cancellation as `cancelled` (not resumable) and a stop as
            // `stopped`, whatever the recorder said.
            (
                Recorded::Crash,
                false,
                Some("cancelled"),
                "cancelled",
                TerminalOutcome::Cancelled,
            ),
            (
                Recorded::Lost,
                false,
                Some("stopped"),
                "stopped",
                TerminalOutcome::Stopped,
            ),
            // A lost execution's `interrupted` quotes no cause.
            (
                Recorded::Lost,
                false,
                None,
                "interrupted",
                TerminalOutcome::Interrupted,
            ),
        ];
        let mut sessions_ids = Vec::new();
        for (n, (recorded, never_started, row_before, row_after, published)) in
            cases.into_iter().enumerate()
        {
            let session_id = format!("6f1e5b0e-0000-4000-8000-0000000002a{n}");
            sessions_ids.push(session_id.clone());
            let (sessions, database) = launch_row(&directory, &session_id).await;
            crate::session_report::start_report(
                &reports,
                &session_id,
                "claude",
                "workers",
                &[],
                &std::collections::BTreeMap::new(),
                &[],
            )
            .expect("start the launch's report");
            if never_started {
                crate::session_settle::observe_agent_not_started(&reports, &session_id);
            }
            if let Some(row) = row_before {
                // The daemon applies the bridge's failure, or writes the
                // operator's stop before it signals the launch.
                ah_local_db::SessionStore::new(
                    database.pool(),
                    &ah_local_db::TenantContext::default(),
                )
                .update_status(
                    &session_id,
                    row,
                    (row != "stopping").then_some("2026-11-12T00:00:00+00:00"),
                )
                .await
                .expect("the daemon's write");
            }
            let settlement = LaunchSettlement {
                session_id: session_id.clone(),
                unit: "claude",
                run_dir: None,
                started: Instant::now(),
                sessions: Some(sessions),
                final_message: None,
                report_store: Some(reports.clone()),
                report_path: None,
                recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
            };
            match recorded {
                Recorded::Crash => settlement.recorder_status().record_crash(),
                Recorded::Lost => settlement.recorder_status().record(SessionStatus::Interrupted),
                Recorded::Stopped => settlement.recorder_status().record(SessionStatus::Stopped),
            }
            // A recorder whose agent exited non-zero returns an error.
            settlement.settle(&Err(anyhow::anyhow!(ERROR))).await;
            let case =
                format!("recorded {recorded:?}, never started {never_started}, row {row_before:?}");
            assert_eq!(
                status_and_end(&database, &session_id).await.0,
                row_after,
                "{case}"
            );
            let report =
                crate::session_report::load_report(&reports, &session_id).expect("stored report");
            assert_eq!(
                report.outcome.as_deref(),
                Some(published.to_string().as_str()),
                "the stored report: {case}"
            );
            if published == TerminalOutcome::Failed {
                assert!(
                    report.failure.as_deref().is_some_and(|failure| failure.contains(ERROR)),
                    "the report keeps the failure's cause: {case}; {:?}",
                    report.failure
                );
            }
        }

        // What the parent was told about each, one `session.finished` apiece.
        let url = format!("sqlite:{}", path.display());
        let store = NotificationStore::open_at_url(&url).await.expect("notification store");
        let mut allowlist = AdmissionAllowlist::new();
        ah_notification_routing::register_m3_producers(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let told = queue
            .read_from(ah_local_db::DEFAULT_TENANT_ID, PARENT, 0)
            .await
            .expect("the parent's queue");
        for (session_id, (recorded, _, row_before, _, published)) in sessions_ids.iter().zip(cases)
        {
            let about: Vec<_> = told
                .iter()
                .filter(|event| event.correlation_id.as_deref() == Some(session_id.as_str()))
                .collect();
            assert_eq!(about.len(), 1, "{recorded:?} {row_before:?}: {told:#?}");
            let summary = &about[0].summary;
            assert!(
                summary.contains(&format!("{session_id} {published}")),
                "session.finished says {published}: {summary}"
            );
            // A failure names its cause, and so does a crash's `interrupted`
            // (NI-M7 (3), a usage limit's reset time); a lost execution's,
            // a stop's and a cancellation's do not.
            let crashed =
                published == TerminalOutcome::Interrupted && matches!(recorded, Recorded::Crash);
            assert_eq!(
                summary.contains(ERROR),
                published == TerminalOutcome::Failed || crashed,
                "only a failure or a crash names its cause: {summary}"
            );
            assert_eq!(
                summary.contains("ah session resume"),
                matches!(
                    published,
                    TerminalOutcome::Stopped | TerminalOutcome::Interrupted
                ),
                "a dormant end says it can be resumed: {summary}"
            );
        }
    }

    /// NI-M7 (1): a launch or its recorder reads every `SIGTERM` as a lost
    /// execution, `interrupted`, so the daemon's own stop of a detached
    /// launch, which signals the launch with `SIGTERM`, survives only on the
    /// row: the daemon writes `stopping` there before it signals. A launch's
    /// `interrupted` (its own, or its recorder's handed over in process)
    /// that reaches a `stopping` row is written `stopped`; an operator's
    /// `stopped` or `cancelled` is kept as written. A row still `running`
    /// takes the `interrupted` (a reboot or a logout).
    ///
    /// Real SQLite, read back through a second connection.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_ni_m7_1_a_launchs_interrupted_keeps_an_operators_stop() {
        use ah_rest_api_contract::types::SessionStatus;
        let directory = tempfile::tempdir().expect("tempdir");
        let _database_path =
            RestoredEnv::set("AH_DAEMON_DB_PATH", &directory.path().join("daemon.sqlite"));
        let ended = "2026-11-12T00:00:00+00:00";
        for (n, (row, expected)) in [
            (None, "interrupted"),
            (Some("stopping"), "stopped"),
            (Some("stopped"), "stopped"),
            (Some("cancelled"), "cancelled"),
        ]
        .into_iter()
        .enumerate()
        {
            // The unrecorded launch's settlement, and the recorded launch's
            // with its recorder's `interrupted` handed over in process.
            for recorded in [false, true] {
                let session_id = format!(
                    "6f1e5b0e-0000-4000-8000-0000000007{n}{}",
                    u8::from(recorded)
                );
                let (sessions, database) = launch_row(&directory, &session_id).await;
                if let Some(row) = row {
                    // The daemon's stop: `stopping` before it signals the
                    // launch, `stopped` / `cancelled` after.
                    ah_local_db::SessionStore::new(
                        database.pool(),
                        &ah_local_db::TenantContext::default(),
                    )
                    .update_status(&session_id, row, (row != "stopping").then_some(ended))
                    .await
                    .expect("the daemon's stop");
                }
                if recorded {
                    let settlement = LaunchSettlement {
                        session_id: session_id.clone(),
                        unit: "claude",
                        run_dir: None,
                        started: Instant::now(),
                        sessions: Some(sessions),
                        final_message: None,
                        report_store: None,
                        report_path: None,
                        recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
                    };
                    settlement.recorder_status().record(SessionStatus::Interrupted);
                    settlement.settle(&Ok(())).await;
                } else {
                    settle_interrupted_launch_session(Some(&sessions), &session_id).await;
                }
                let (status, ended_at, _) = status_and_end(&database, &session_id).await;
                assert_eq!(
                    status, expected,
                    "a launch's interrupted on a row reading {row:?} (recorded: {recorded})"
                );
                assert!(ended_at.is_some(), "the settled row records when it ended");
                if matches!(row, Some("stopped" | "cancelled")) {
                    assert_eq!(
                        ended_at.as_deref(),
                        Some(ended),
                        "the operator's {row:?} is kept as written"
                    );
                }
            }
        }
    }

    /// NI-OD5 (B1): a detached child's body runs its recorder inside
    /// [`run_detachable`], which settles the child's session afterwards. The
    /// recorder finds the settlement's status slot through
    /// [`enclosing_recorder_status`] only because `run_detachable` scopes the
    /// body with it; a recorder that reports `interrupted` there leaves the
    /// row `interrupted`, not the `completed` of the body's `Ok`. Outside the
    /// body there is no slot. Real SQLite, through the production
    /// `LaunchSettlement::for_this_process` and the environment a detached
    /// child runs with; every path points into a temporary directory.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_ni_od5_run_detachable_hands_its_settlement_to_the_bodys_recorder() {
        use ah_rest_api_contract::types::SessionStatus;
        let directory = tempfile::tempdir().expect("tempdir");
        let _database_path =
            RestoredEnv::set("AH_DAEMON_DB_PATH", &directory.path().join("daemon.sqlite"));
        let _runs = RestoredEnv::set(DETACHED_RUNS_DIR_ENV, &directory.path().join("runs"));
        let _child = RestoredEnv::set(DETACHED_CHILD_ENV, Path::new("1"));
        assert!(
            enclosing_recorder_status().is_none(),
            "no slot outside a detached child's body"
        );

        for (n, (recorded, kept)) in [
            (SessionStatus::Interrupted, "interrupted"),
            (SessionStatus::Stopped, "stopped"),
        ]
        .into_iter()
        .enumerate()
        {
            let session_id = format!("6f1e5b0e-0000-4000-8000-0000000000e{n}");
            let _session = RestoredEnv::set(DETACHED_SESSION_ID_ENV, Path::new(&session_id));
            let (_sessions, database) = launch_row(&directory, &session_id).await;
            let work = DetachableWork {
                command: crate::common_agent_flags::DETACH_TASK,
                flags: DetachFlags::default(),
                repo_root: Some(directory.path().to_path_buf()),
                summary: "a recorded launch whose pane was closed".to_string(),
                agent: None,
                json: false,
                branch: None,
                continuous_snapshots: None,
                final_message: None,
                priority: None,
                description: None,
                name: None,
                manager: None,
                payload_fields: serde_json::Map::new(),
            };
            let mut slot_seen = false;
            // The body stands where a recorded launch's recorder runs: it
            // records the status it emitted in the slot it finds.
            let result = run_detachable(work, async {
                if let Some(slot) = enclosing_recorder_status() {
                    slot_seen = true;
                    slot.record(recorded);
                }
                Ok(())
            })
            .await;
            result.expect("the body succeeds");
            assert!(slot_seen, "the body finds its settlement's status slot");
            assert_eq!(
                status_and_end(&database, &session_id).await.0,
                kept,
                "the child's settlement keeps its recorder's {kept}"
            );
        }
    }

    /// NI-OD5 (B1): the status slot a recorded launch hands its recorder
    /// ([`recorder_status_slot`], what `agent_launchers` assigns to
    /// `RecordArgs::terminal_status`). A foreground launch hands its own
    /// settlement's; a launch inside a detached child's body, which has no
    /// settlement of its own, hands the enclosing child's; anything else
    /// hands none. Each is checked by recording through the slot and reading
    /// the settlement that will settle the row.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_ni_od5_a_recorded_launch_hands_its_recorder_the_settling_slot() {
        use ah_rest_api_contract::types::SessionStatus;
        let settlement = || LaunchSettlement {
            session_id: String::new(),
            unit: "claude",
            run_dir: None,
            started: Instant::now(),
            sessions: None,
            final_message: None,
            report_store: None,
            report_path: None,
            recorder_status: ah_tui::record::RecorderTerminalStatus::default(),
        };
        assert!(
            recorder_status_slot(None).is_none(),
            "no settlement, no slot"
        );

        let foreground = settlement();
        recorder_status_slot(Some(&foreground))
            .expect("a foreground launch hands its own slot")
            .record(SessionStatus::Interrupted);
        assert_eq!(
            foreground.recorder_status().get(),
            Some(SessionStatus::Interrupted)
        );

        let child = settlement();
        ENCLOSING_RECORDER_STATUS
            .scope(child.recorder_status(), async {
                recorder_status_slot(None)
                    .expect("a launch in a detached child's body hands the child's slot")
                    .record(SessionStatus::Stopped);
                // A foreground settlement inside a body still owns its own
                // recorder.
                let own = settlement();
                recorder_status_slot(Some(&own))
                    .expect("its own slot")
                    .record(SessionStatus::Interrupted);
                assert_eq!(
                    own.recorder_status().get(),
                    Some(SessionStatus::Interrupted)
                );
            })
            .await;
        assert_eq!(child.recorder_status().get(), Some(SessionStatus::Stopped));
    }

    /// The attach viewer is opt-in: an unset variable and any value but `1`
    /// keep the in-process viewer that has the palette and leader.
    #[test]
    fn foreground_viewer_is_opt_in_only() {
        use std::ffi::OsStr;
        assert!(!foreground_viewer_wanted(None));
        assert!(!foreground_viewer_wanted(Some(OsStr::new(""))));
        assert!(!foreground_viewer_wanted(Some(OsStr::new("0"))));
        assert!(!foreground_viewer_wanted(Some(OsStr::new("true"))));
        assert!(foreground_viewer_wanted(Some(OsStr::new("1"))));
    }

    /// The runner's environment file is created afresh with mode `0600` and
    /// holds each passable variable as a quoted systemd assignment.
    #[cfg(unix)]
    #[test]
    fn runner_env_file_is_readable_only_by_this_user() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join(RUNNER_ENV_FILE_NAME);
        // A file a previous launch left, with a wider mode, is replaced.
        std::fs::write(&path, "STALE=1\n").expect("the stale file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("widen the stale file");

        let env = [
            (OsString::from("PLAIN"), OsString::from("a b")),
            (OsString::from("QUOTED"), OsString::from(r#"x"y\z"#)),
            (OsString::from("1BAD"), OsString::from("left out")),
        ];
        write_systemd_environment_file(&path, &env).expect("the environment file");

        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the environment file is this user's alone");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read back"),
            "PLAIN=\"a b\"\nQUOTED=\"x\\\"y\\\\z\"\n"
        );
    }

    /// Off Unix the runner's environment file is refused rather than written
    /// with an ACL that does not keep it to this user, and nothing is left.
    #[cfg(not(unix))]
    #[test]
    fn runner_env_file_is_refused_off_unix() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join(RUNNER_ENV_FILE_NAME);
        let env = [(OsString::from("SECRET"), OsString::from("value"))];
        let error = write_systemd_environment_file(&path, &env).expect_err("refused off unix");
        assert!(
            format!("{error:#}").contains("written only on unix"),
            "the refusal says why: {error:#}"
        );
        assert!(!path.exists(), "no environment file is left behind");
    }

    /// NI-OD6 B3 (`specs/Session-Activity-States.md` § Abandoning a session
    /// is deleting it): a running sub-session is deleted — the server cancels
    /// it, removes its row and publishes its deletion notice, with the reason,
    /// to the parent — and then the sub-session's own launch settles. The
    /// settlement finds no row, so it does not know an operator stopped it,
    /// and publishes its own `session.finished` for the sub-session. That must
    /// not replace the deletion notice: the parent keeps the reason.
    ///
    /// The seam is the settlement itself ([`publish_terminal_state`], what a
    /// detached launch runs when its child exits), against a real migrated
    /// daemon database and its notification queue, with the environment a
    /// sub-session's launch has (`AH_SESSION_ID` naming the parent). A real
    /// running child is not started here: what decides the outcome is this
    /// call and what the queue does with it, and the CLI harness has no way
    /// to hold a launched child at the moment between the deletion and its
    /// settlement. The premise half shows the settlement does publish for a
    /// sub-session that was not deleted, so the conclusion cannot pass by the
    /// settlement publishing nothing.
    ///
    /// @tag agent-notification-channel
    /// @spec specs/Session-Activity-States.md#abandoning-a-session-is-deleting-it
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_deleted_sub_session_s_settlement_keeps_its_deletion_notice() {
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, FinishedRun, NotificationStore,
            operator_deletion_publisher, register_m3_producers,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("temp AH_HOME");
        let database = home.path().join("daemon.sqlite");
        let url = format!("sqlite:{}", database.display());
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the database");
        for name in [
            crate::session_progress::ENV_NOTIFY_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
            crate::session_progress::ENV_TENANT_ID,
        ] {
            std::env::remove_var(name);
        }
        std::env::set_var("AH_HOME", home.path());
        std::env::set_var("AH_DAEMON_DB_PATH", &database);
        std::env::set_var(crate::session_progress::ENV_SESSION_ID, "od6-parent");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let store = NotificationStore::open_at_url(&url).await.expect("notification store");
        let mut allowlist = AdmissionAllowlist::new();
        register_m3_producers(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);

        let settle = |child: &'static str| {
            let database = database.clone();
            async move {
                // The launch's handle on its row, which the deletion removed
                // (or which a launch that is not deleted never wrote here).
                let sessions =
                    crate::run_sessions::RunSessions::with_database_path(&database, child)
                        .await
                        .expect("the launch's session database");
                // The cancellation killed the agent, so the launch ended with
                // an error of its own.
                publish_terminal_state(
                    Some(&sessions),
                    child,
                    "session",
                    TerminalOutcome::Failed,
                    Duration::from_secs(9),
                    &[],
                    TerminalDetail {
                        report_store: None,
                        report_path: None,
                        failure: Some("the agent was terminated by signal 15"),
                        run_dir: None,
                        conclusion: None,
                        conclusion_truncated: false,
                        background_terminated: false,
                        recorded: RecordedEnd::Outcome,
                        crash: false,
                    },
                )
                .await;
            }
        };

        // THE PREMISE: a sub-session's settlement publishes to the parent.
        settle("od6-kept-child").await;
        let told = queue.read_from(org, "od6-parent", 0).await.expect("queue");
        assert!(
            told.iter()
                .any(|event| event.correlation_id.as_deref() == Some("od6-kept-child")),
            "the settlement publishes its session.finished: {told:#?}"
        );

        // THE CONCLUSION: once the deletion notice is there, the settlement
        // leaves it.
        let notice = operator_deletion_publisher(&store)
            .publish_finished(
                org,
                "od6-parent",
                &FinishedRun::session(
                    "od6-deleted-child",
                    "session",
                    TerminalOutcome::Cancelled,
                    Duration::from_secs(5),
                )
                .with_operator_deletion(Some("superseded by the other attempt")),
            )
            .await
            .expect("the deletion notice");
        settle("od6-deleted-child").await;
        let told = queue.read_from(org, "od6-parent", 0).await.expect("queue");
        let about: Vec<_> = told
            .iter()
            .filter(|event| event.correlation_id.as_deref() == Some("od6-deleted-child"))
            .collect();
        assert_eq!(about.len(), 1, "{told:#?}");
        assert_eq!(about[0].id, notice.id, "{told:#?}");
        assert_eq!(
            about[0].summary, notice.summary,
            "the reason is kept: {told:#?}"
        );
        let after = queue.read_from(org, "od6-parent", notice.id).await.expect("queue");
        assert!(
            after
                .iter()
                .all(|event| event.correlation_id.as_deref() != Some("od6-deleted-child")),
            "the parent is told nothing more about the deleted sub-session: {after:#?}"
        );
    }
}
