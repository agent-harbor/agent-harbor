// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A review run **is a session**, and its reviewers are that session's children
//! (`milestones/2026-09-26-Agent-Notification-Channel.milestones.org` § M8).
//!
//! ## What this closes
//!
//! `ah review` used to identify a run by its run directory's name and register
//! no session at all. The measurable consequence: with a run id,
//! `ah session show|timeline|files|logs` all answered RFC 7807 404s, while
//! `ah session report` worked — because it is a flat file store keyed by the id
//! rather than a `sessions` lookup, and its argument documentation said in so
//! many words that a run id was a second id namespace. So the one id a
//! spawning command handed a supervising agent worked with exactly one of the
//! commands that take an id.
//!
//! That was tolerable while `ah review` ran in the foreground, because the
//! caller was holding the run. It stops being tolerable the moment the run is
//! detached: then its id is the *only* thing the caller has.
//!
//! ## Which database, and why that one
//!
//! The **caller's** unified daemon database
//! ([`ah_local_db::Database::default_daemon_path`]), which is:
//!
//!   * the database `ah session show` reaches, because the local daemon serves
//!     from it;
//!   * the database the agent notification channel publishes into
//!     ([`crate::session_progress::ProgressChannel`]);
//!   * the directory the run's stored report already lives beside
//!     ([`crate::session_report::reports_dir`]).
//!
//! Deliberately **not** the run's own recording-daemon database under
//! `<run-dir>/recording-daemon/`. That one is run-scoped and disappears with a
//! `cargo clean` of the repository's `target/`, and nothing the caller types
//! resolves against it. The reviewers' *agent recordings* stay there — that is
//! what it is for — and each child session row points at the reviewer's console
//! log and workspace so a reader can get from the run's session graph to the
//! recording.
//!
//! ## Two identities per reviewer, stated plainly
//!
//! A reviewer has a session inside the run's recording daemon (the agent
//! recording's own id) and a **child row here** whose id is derived from the run
//! id and the reviewer's role name. They are not the same id and this module
//! does not pretend otherwise: the child row is the *run's* record of one
//! worker, which is what the parent's terminal state is derived from, and it is
//! stable across a restart because it is derived rather than minted.
//!
//! ## Failure is never fatal to the review
//!
//! Every method here is best-effort and reports rather than propagating. A
//! review that completed must not be turned into a failure because a session
//! row could not be written. The failures are printed to **stderr** as well as
//! logged, because "the id you were handed is not resolvable" is something the
//! caller has to be told at the time, not something to discover later from a
//! 404.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::session_write::{
    LaunchWire, SessionOp, SessionWriteReply, SessionWriteRoute, Unavailable,
};
use ah_core::db::DatabaseManager;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateTaskParams, SessionRecord, SpawnParentage, TaskId, TaskLaunchParamsRecord, TaskStore,
    TenantContext,
};
use ah_notification_routing::{
    ChildSessionStatus, STATUS_FINISHED, STATUS_RECLAIMED, SessionLifecycle, TerminalOutcome,
    lifecycle_of_status,
};
use tracing::{debug, warn};

/// How long a writer on a hub whose state is in PostgreSQL retries a write no
/// daemon performs before it reports the write failed: the session write's own
/// deadline.
const HUB_WRITE_DEADLINE: Duration = crate::session_write::SESSION_WRITE_DEADLINE;
/// The first and the longest pause between those retries.
const HUB_RETRY_FIRST: Duration = Duration::from_secs(1);
const HUB_RETRY_MAX: Duration = Duration::from_secs(30);

/// Why a writer of the registry in `database` must not write the file when
/// no daemon performs its write, by this process's environment and the
/// queue-location marker beside it
/// ([`ah_notification_routing::queue_location::writer_hub_reason`];
/// `specs/Auto-Daemonization.md` § "Work that runs once per host"). `None`
/// when it may: a host whose registry is the file, or one that never ran a
/// daemon.
pub(crate) fn hub_reason(database: &Path) -> Option<String> {
    ah_notification_routing::queue_location::writer_hub_reason(database, |name| {
        std::env::var(name).ok()
    })
}

/// A registry handle on a hub ([`hub_reason`]): a write no daemon performs is
/// retried, with backoff from [`HUB_RETRY_FIRST`] to [`HUB_RETRY_MAX`], until
/// `deadline`, and then reported failed. It never opens `daemon.sqlite`.
#[derive(Debug, Clone)]
struct OnHub {
    why: String,
    deadline: Duration,
}

/// Whether this process has said why it waits for the daemon (once per
/// process, not once per write).
static HUB_WAIT_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl OnHub {
    /// `op` through the daemon, retried with backoff until `deadline_at`:
    /// the daemon's reply, or `Err` with why it was not performed.
    async fn retry_until(
        &self,
        route: &SessionWriteRoute,
        run_id: &str,
        reviewers: &[String],
        wait: Option<u64>,
        op: SessionOp,
        deadline_at: std::time::Instant,
    ) -> Result<SessionWriteReply, String> {
        let mut pause = HUB_RETRY_FIRST;
        loop {
            match route.call(run_id, reviewers, wait, op.clone()).await {
                Ok(SessionWriteReply::Unsupported { .. }) | Err(_) => {}
                Ok(reply) => return Ok(reply),
            }
            let left = deadline_at.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(format!(
                    "no daemon performed it within {:?}, and {}, so it is not written to \
                     daemon.sqlite",
                    self.deadline, self.why
                ));
            }
            tokio::time::sleep(pause.min(left)).await;
            pause = (pause * 2).min(HUB_RETRY_MAX);
        }
    }
}

/// A write a registry handle on a hub queued for the daemon ([`OnHub`]).
struct QueuedWrite {
    op: SessionOp,
    reviewers: Vec<String>,
    wait: Option<u64>,
    /// When it was queued: its own deadline counts from here.
    enqueued_at: std::time::Instant,
}

/// What [`RunSessions::routed_on_hub`] did with a request.
enum HubAnswer {
    /// The daemon answered.
    Reply(SessionWriteReply),
    /// The write was queued for the daemon.
    Queued,
    /// It was neither performed nor queued.
    NotAccepted(String),
}

impl HubAnswer {
    /// The reply a caller of [`RunSessions::routed`] reads: a queued write is
    /// done as far as the caller can tell; one not accepted has failed.
    fn into_reply(self) -> SessionWriteReply {
        match self {
            Self::Reply(reply) => reply,
            Self::Queued => SessionWriteReply::Done,
            Self::NotAccepted(message) => SessionWriteReply::Failed { message },
        }
    }
}

/// Whether `op` asks for an answer rather than recording something: a query
/// cannot wait in a queue, so on a hub with no daemon it fails at once.
fn is_query(op: &SessionOp) -> bool {
    matches!(
        op,
        SessionOp::Hello
            | SessionOp::RunStatus
            | SessionOp::RunPriority
            | SessionOp::SpawnedBy
            | SessionOp::RefuseAHeldName { .. }
    ) || matches!(op, SessionOp::Registry(registry) if registry.fails_fast())
}

/// What a session-registry operation sent through a hub handle
/// ([`RunSessions::registry`]) came to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RegistryAnswer {
    /// The daemon performed it; its answer.
    Value(serde_json::Value),
    /// No daemon answered, and the write is queued behind the handle's
    /// earlier writes.
    Queued,
    /// It was not performed: why.
    Failed(String),
    /// The session's governing data sources refused it (SDS7).
    PolicyRefused(ah_domain_types::DisjointDataSourcePolicy),
}

impl RegistryAnswer {
    /// The answer a daemon's (or the file's) reply to a registry operation
    /// gives.
    pub(crate) fn of_reply(reply: SessionWriteReply) -> Self {
        match reply {
            SessionWriteReply::Registry { value } => Self::Value(value),
            SessionWriteReply::DataSourcePolicyRefused { refusal } => Self::PolicyRefused(refusal),
            // A hub handle answers a write it queued as done.
            SessionWriteReply::Done => Self::Queued,
            SessionWriteReply::Failed { message } | SessionWriteReply::Unsupported { message } => {
                Self::Failed(message)
            }
            other => Self::Failed(format!("the daemon answered {other:?}")),
        }
    }

    /// Why it was not performed, as an error the launch can tell a policy
    /// refusal by (`ah_local_db::Error::DataSourcePolicy`); `None` when it
    /// was performed or queued.
    pub(crate) fn error(&self) -> Option<anyhow::Error> {
        match self {
            Self::Value(_) | Self::Queued => None,
            Self::Failed(why) => Some(anyhow::anyhow!(why.clone())),
            Self::PolicyRefused(refusal) => Some(anyhow::Error::new(
                ah_local_db::Error::DataSourcePolicy(refusal.clone()),
            )),
        }
    }
}

/// The status a run's session row carries while it is going.
const STATUS_RUNNING: &str = "running";

/// What a launch records about the workspace it prepared on its session row
/// (`specs/CLI/README.md` § "Session Workspace Recording"), written by
/// [`RunSessions::record_workspace`] into the row's `runtime_config`
/// `workspace` object, the shape the REST projection reads back as
/// `ah_rest_api_contract::WorkspaceInfo`.
///
/// It is also the `RecordWorkspace` wire operation's body
/// (`crate::session_write::SessionOp::RecordWorkspace`), so every field
/// added after the first release defaults when an older launcher omits it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRecord {
    /// The provider that made the workspace (`zfs`, `btrfs`, `agentharborfs`,
    /// `git`), or `in_place` for a genuinely in-place working copy. A record
    /// of what made it, never the session's opt-in to continuous snapshots
    /// (that is [`Self::continuous_snapshots`]).
    pub provider: String,
    /// Where the agent sees its workspace (`mountPath`), "where the agent's
    /// processes run" (`specs/CLI/README.md` § "Session Workspace
    /// Recording"). For a working copy bound over the source path in the
    /// agent's mount namespace (a direct launch's ZFS/Btrfs `cow-overlay`
    /// clone, and on Linux an AgentHarborFS branch made through the kernel
    /// transport: [`agentharborfs_branch_is_bound_over_source`]) that is the
    /// source path; for any other AgentHarborFS branch (interpose, or off
    /// Linux), the host-visible branch directory the agent works in.
    pub mount_path: PathBuf,
    /// The working copy's own path and dataset, for a working copy bound
    /// over `mount_path` (`boundClone`): what `ah session run` binds over it
    /// again (`crate::session_run`). The dataset is empty for an
    /// AgentHarborFS branch, whose cleanup token names none.
    pub bound_clone: Option<(PathBuf, String)>,
    /// The resolved working-copy mode (`WorkingCopyMode::as_str`), kept as
    /// `workingCopy`. Absent from a launcher that predates it.
    #[serde(default)]
    pub working_copy: Option<String>,
    /// An AgentHarborFS workspace's `ah branch` id, provider metadata kept as
    /// `branchId`. Absent for every other provider, and from a launcher that
    /// predates it.
    #[serde(default)]
    pub branch_id: Option<String>,
    /// An AgentHarborFS workspace's transport ([`agentharborfs_transport`]:
    /// `fuse`, `fskit`, `winfsp`, `interpose`), provider metadata kept as
    /// `transport` beside the branch id. Absent for every other provider, and
    /// from a launcher that predates it.
    #[serde(default)]
    pub transport: Option<String>,
    /// The launch's opt-in to continuous snapshots, the decision it exports
    /// to its agent as `AH_CONTINUOUS_SNAPSHOTS`, kept as
    /// `continuousSnapshots` (`specs/FS-Snapshots/FS-Snapshots-Overview.md`
    /// § "Continuous snapshots are opt-in"). The REST server's automatic
    /// per-event snapshots read it. `None` when the launch's value was
    /// decided by an orchestrator's `--continuous-snapshots` override, and
    /// from a launcher that predates it; a record without it is off. Written
    /// only where the row's record has none
    /// ([`RunSessions::record_workspace_direct`]).
    #[serde(default)]
    pub continuous_snapshots: Option<ah_rest_api_contract::ContinuousSnapshots>,
}

impl WorkspaceRecord {
    /// A record of `provider` at `mount_path` and nothing else; the launch
    /// fills in what it knows.
    pub fn new(provider: impl Into<String>, mount_path: impl Into<PathBuf>) -> Self {
        Self {
            provider: provider.into(),
            mount_path: mount_path.into(),
            bound_clone: None,
            working_copy: None,
            branch_id: None,
            transport: None,
            continuous_snapshots: None,
        }
    }
}

/// The name a launch asks its session to be given (`--name`, with
/// `--replace`; `specs/Session-Handles.md` SH-AREQ1, SH-AREQ5).
///
/// One value rather than a name and a flag, because `--replace` means nothing
/// without a name (clap refuses it alone) and carrying them apart along the
/// launch route would let a caller drop one of the two.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RequestedName {
    /// The name, already checked against the SH-AREQ2 grammar.
    pub name: ah_domain_types::session_handle::SessionName,
    /// Take the name over from the live session holding it.
    pub replace: bool,
}

/// One reviewer's child session id, derived from the run id and the role name.
///
/// Derived rather than minted so it survives a restart and so a reader can tell
/// at a glance which run a child belongs to. The separator is `.` because
/// [`crate::session_report::report_path`] already admits it in an id and a run
/// id is a UUID, which contains none — so the split point is unambiguous, while
/// `-` would be ambiguous against reviewer names that contain one
/// (`security-injection`).
#[must_use]
pub fn reviewer_child_session_id(run_id: &str, reviewer: &str) -> String {
    format!("{run_id}.{reviewer}")
}

/// Handle on the caller's session database, for one review run.
pub struct RunSessions {
    /// The pool this handle writes on when it writes the file itself. Empty
    /// while a daemon performs the writes (RA-M1b S2): the handle then holds no
    /// descriptor on `daemon.sqlite`. Opened, with few connections that close
    /// when idle, by the first write the daemon could not take
    /// ([`Self::routed`]).
    db: tokio::sync::OnceCell<DatabaseManager>,
    /// The daemon that performs this handle's writes, when one ran when the
    /// handle opened. `None`: this handle writes the file itself.
    route: Option<SessionWriteRoute>,
    /// The database file `db` is open on, so a later handle on the same run
    /// can be opened on the same file ([`Self::database_path`]).
    database_path: PathBuf,
    run_id: String,
    /// The reviewers registered as this run's children.
    ///
    /// Held because the parent's terminal state must not be written over a
    /// child still claiming to run (`specs/Task-Resource-Management.md` §6),
    /// and [`Self::finish_run`] is the one place that writes it. Knowing the
    /// child set there is what lets that one place enforce the ordering for
    /// **every** caller, instead of each failure path in `ah review`
    /// remembering to finish the children first — which is a list that grows
    /// with every `?` added between registration and the reviewer loop.
    reviewers: std::sync::Mutex<Vec<String>>,
    /// When a write through this handle last gave up on the database's write
    /// lock. Every later write that is not a run's end is skipped for
    /// [`WRITE_SUSPENSION`] after it ([`Self::writes_suspended`]): each would
    /// wait out the same bound on the same lock, and a launch that makes a
    /// dozen writes before its agent starts would spend a dozen bounds finding
    /// out what the first said. The suspension ends, so a lock that was only
    /// busy for a few seconds does not cost the run its owner pid, workspace
    /// record and status for the rest of its life.
    lock_timed_out_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// Launch baselines still being captured after the launch stopped waiting
    /// for them (`specs/CLI/session.md` § "Capture cost"), by session id. The
    /// session's end finishes its capture before it records the end.
    pending_baselines:
        std::sync::Mutex<HashMap<String, ah_rest_server::session_git::PendingBaseline>>,
    /// How long a launch registered through this handle waits for its Git
    /// baseline before its agent starts; `None` (the default) waits for all of
    /// it. Set only by a launch that also ends its session through this
    /// handle ([`Self::wait_for_launch_baselines_at_most`]).
    launch_baseline_wait: Option<Duration>,
    /// Set on a hub whose state is in PostgreSQL, or where the queue-location
    /// marker cannot be used: no daemon answering never sends this handle to
    /// `daemon.sqlite`. It retries the daemon instead ([`OnHub`]).
    on_hub: Option<OnHub>,
    /// On a hub with no daemon answering, this handle's writes in order: one
    /// background task performs them when the daemon answers, each within its
    /// own deadline, and clears this when it has emptied
    /// ([`Self::queue_on_hub`]).
    hub_queue:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<QueuedWrite>>>>,
    /// Write only through the daemon (`route`): a write no daemon performs is
    /// reported and left undone, never written to the file here
    /// ([`Self::through_daemon_only`]).
    daemon_only: bool,
}

/// What a run's session row records about the work the run is.
///
/// A struct rather than seven positional arguments because two of its fields
/// are free-text and three are `&str`: a caller must not be able to swap
/// `unit` and `role`, or `worker_noun` and `prompt`, by accident.
pub struct LaunchRunDescriptor<'a> {
    /// The kind of work, as the command is spelled: `review`, `implement`,
    /// `claude`. Read back by the report renderer and by `ah session show`.
    pub unit: &'a str,
    /// The session row's `role`.
    pub role: &'a str,
    /// What one unit of this run's fan-out is called, singular-ized by the
    /// report renderer. `reviewers` for a review; `workers` for a run with no
    /// fan-out of its own.
    pub worker_noun: &'a str,
    /// The prompt `ah session show` renders. A row with none shows up as
    /// "Unknown task".
    pub prompt: String,
    /// The workspace the run acts in.
    pub workspace_path: &'a Path,
    /// The snapshot provider that made `workspace_path`, when the run acts in
    /// a branch rather than in the checkout it was launched from. Recorded as
    /// the session's `workspace`, so `ah session show` reports the branch's
    /// provider and `ah session diff` reads the branch; `None` keeps the REST
    /// projection's default for a run in the checkout itself.
    pub workspace_provider: Option<&'a str>,
    /// The launch's opt-in to continuous snapshots, recorded beside
    /// `workspace_provider` as `continuousSnapshots` when the run acts in a
    /// branch (`specs/CLI/README.md` § "Session Workspace Recording"). `None`
    /// records no decision, which reads as off.
    pub continuous_snapshots: Option<ah_rest_api_contract::ContinuousSnapshots>,
    /// The agent the work will use, when the run knows one. `None` for a run
    /// whose agent is chosen per sub-session rather than once.
    pub agent: Option<AgentSoftware>,
    /// The run's workers, if it has any at registration time.
    pub workers: &'a [String],
    /// The priority the run's session starts at
    /// (`specs/Inbox-Prioritization.md`, Session Priority).
    pub priority: ah_domain_types::SessionPriority,
    /// The launch's `--description`, stored in the row's runtime
    /// configuration (`description`), where `ah session list` and `show` read
    /// it and the daemon finds it to register with its servers.
    pub description: Option<&'a str>,
    /// The launch's `--name` and `--replace`, stored in the row's runtime
    /// configuration (`ah_local_db::session_handles::RUNTIME_CONFIG_NAME_KEY`,
    /// `RUNTIME_CONFIG_REPLACE_KEY`), from which the store claims the
    /// session's handle in the same transaction as the row. `None` gives the
    /// session a generated name.
    pub name: Option<&'a RequestedName>,
    /// The session's consent to the Manager (`--auto-answer`,
    /// `--auto-answer-timing`), stored in the row's runtime configuration
    /// under the key a task's is (`manager_request`), where the server reads
    /// it back and the evaluation scheduler enforces it. `None` (no consent)
    /// stores nothing: the Manager drafts only.
    pub manager: Option<&'a ah_rest_api_contract::ManagerRequest>,
    /// The front-end the run was started from (`specs/Session-Lifecycle.md`
    /// FES-AREQ10): `cli` for a command typed in a terminal, unless
    /// `AH_ORIGIN_FRONT_END` names another
    /// ([`crate::origin_front_end::from_environment`]). Stored on the row and sent with
    /// the session's registrations, so every server reports it.
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
}

/// How long a launch waits for another process's migration of the daemon
/// database before going on without what it was opening (its session row,
/// its workspace-feed mirror). The wait is otherwise unbounded, and a holder
/// stuck behind a busy database kept fleet launches blank for minutes
/// (issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
///
/// Five seconds per open. Before its recorder starts, a launch makes three
/// bounded opens (the feed mirror twice, the session row once), and the
/// recorded `ah <agent> --no-record` two more before it starts the agent
/// (account affinity, the prompt snapshot); the limit check runs after the
/// agent exits. These wait only when the database has work to do under a
/// held lock: an open of a database already migrated by this build takes no
/// lock (`docs/Database-Migrations.md` § Concurrent SQLite opens). Every
/// `RunSessions::open` is bounded, `ah review`'s included: a first open whose
/// genesis migration outlasts it goes on without the row and says so.
/// How long writes that are not a run's end stay skipped after one gave up on
/// the database lock ([`RunSessions::writes_suspended`]).
const WRITE_SUSPENSION: std::time::Duration = std::time::Duration::from_secs(30);

/// How many times a run's terminal status write is tried while the lock is
/// held. It is the one write whose loss leaves the row `running` (and holding
/// its `--name`) until a daemon restart, so it gets [`LAUNCH_DATABASE_LOCK_WAIT`]
/// this many times over.
const TERMINAL_WRITE_ATTEMPTS: usize = 3;

/// How long the session's end Git capture runs before the operator is told
/// that the command is still recording it (SESSEND-AREQ1): a quick capture,
/// the common case, prints nothing.
const END_CAPTURE_NOTICE_AFTER: Duration = Duration::from_secs(2);

/// A duration for an operator message, in whole seconds (at least one).
fn seconds(duration: Duration) -> String {
    format!(
        "{} s",
        duration.as_secs().max(u64::from(!duration.is_zero()))
    )
}

/// The repositories `named` (the first few of `total`), for an operator
/// message: `a, b and 3 more`.
fn named_paths(named: &[std::path::PathBuf], total: usize) -> String {
    let mut text = named
        .iter()
        .map(|path| {
            if path.as_os_str().is_empty() {
                ".".to_owned()
            } else {
                path.display().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if total > named.len() {
        text.push_str(&format!(" and {} more", total - named.len()));
    }
    text
}

/// How long a launch waits for the local daemon to start or accept it before it
/// goes on without it. The underlying waits (spawn lock, readiness, connect
/// retries) add up to two minutes, which a daemon stuck on its own database lock
/// or migration spends in full while the user sees a blank terminal.
pub(crate) const LAUNCH_DAEMON_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Run `wait`, a launch's wait on the local daemon, for at most
/// [`LAUNCH_DAEMON_WAIT`]. On expiry the launch is told on the terminal and in
/// the log which wait it gave up on and the likeliest cause, and `None` comes
/// back so the launch goes on without the daemon.
pub(crate) async fn within_launch_daemon_wait<T>(
    what: &str,
    wait: impl std::future::Future<Output = T>,
) -> Option<T> {
    within_daemon_wait(LAUNCH_DAEMON_WAIT, what, wait).await
}

/// [`within_launch_daemon_wait`] with the bound given, so a test need not wait
/// out the launch's.
async fn within_daemon_wait<T>(
    bound: std::time::Duration,
    what: &str,
    wait: impl std::future::Future<Output = T>,
) -> Option<T> {
    match tokio::time::timeout(bound, wait).await {
        Ok(done) => Some(done),
        Err(_elapsed) => {
            let text = format!(
                "{what} did not finish within {}s; the daemon is probably busy on its own \
                 database (daemon.sqlite is write-locked) or migrating it. The launch goes on \
                 without it.",
                bound.as_secs()
            );
            warn!(
                component = "ah-cli",
                operation = "launch_daemon_wait",
                "{text}"
            );
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("ah: {text}\n"));
            None
        }
    }
}

pub(crate) const LAUNCH_DATABASE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// [`LAUNCH_DATABASE_LOCK_WAIT`], which `AH_LAUNCH_DB_WAIT_SECS` may raise.
///
/// The five seconds are a decision about a person at a terminal: a launch that
/// cannot reach the daemon database in that time goes on without it rather
/// than appear to hang. A test suite is not a person at a terminal. Running
/// ~22k tests in parallel, each creating and migrating *its own* database in
/// its own temp directory, makes a first open take longer than five seconds
/// for reasons that have nothing to do with the behaviour under test, and
/// fourteen `ah-cli` cases failed on exactly that on a loaded runner --
/// `Option::unwrap()` on the `None` an exhausted bound returns, not on
/// anything the test asserts.
///
/// So the bound stays a product decision and the harness raises its own copy
/// (`scripts/run-test-suite.sh`). The constant remains the default, which is
/// what `queue_forwarder::the_forwarding_deadline_is_the_launch_bound` pins to
/// `QUEUE_WRITE_DEADLINE`: the policy is pinned, the escape hatch is not part
/// of it.
pub(crate) fn launch_database_lock_wait() -> std::time::Duration {
    std::env::var("AH_LAUNCH_DB_WAIT_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or(LAUNCH_DATABASE_LOCK_WAIT)
}

/// How a run ended without reaching an outcome of its own: the two dormant
/// statuses of `specs/Session-Activity-States.md` § A stop or a lost
/// execution does not end a session (NI-OD5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DormantEnd {
    /// Somebody decided the run stops (a stop signal the launch received):
    /// `stopped`.
    Stopped,
    /// The run's execution was lost without anyone deciding it (the launch
    /// lost its terminal, or received a `SIGTERM`: a reboot or a logout):
    /// `interrupted`.
    Interrupted,
}

impl DormantEnd {
    /// The `sessions.status` this end writes.
    pub fn status(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
        }
    }
}

impl RunSessions {
    /// Open the caller's daemon database, creating and migrating it if needed.
    ///
    /// Unlike [`crate::session_progress::ProgressChannel::attach`], which
    /// declines to conjure a database because a producer is not a schema owner,
    /// this **does** create one: a session row is the run's identity rather
    /// than a notification, and a machine that has never started a daemon must
    /// still be able to hand back an id that resolves.
    pub async fn open(run_id: &str) -> Option<Self> {
        let path = match ah_local_db::Database::default_daemon_path() {
            Ok(path) => path,
            Err(error) => {
                Self::complain(format_args!(
                    "could not determine the Agent Harbor daemon database path, so this run \
                     registers no session and `ah session show {run_id}` will not resolve it: \
                     {error:#}"
                ));
                return None;
            }
        };
        // RA-M1b S2: while a daemon runs it owns the file, creates and migrates
        // it, and performs this run's writes. This handle then opens nothing.
        let route = SessionWriteRoute::for_database(&path);
        match route.probe(run_id).await {
            Ok(()) => return Some(Self::with_parts(None, &path, run_id, Some(route))),
            Err(Unavailable(reason)) => debug!(
                component = "ah-cli",
                operation = "run_sessions",
                "no daemon performs session writes ({reason}); writing the registry directly"
            ),
        }
        // FHA-M4: on a hub whose state is in PostgreSQL the file holds none of
        // the registry; this handle waits for the daemon instead.
        if let Some(why) = hub_reason(&path) {
            return Some(Self::with_parts(None, &path, run_id, Some(route)).on_hub(why));
        }
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                Self::complain(format_args!(
                    "could not create {} for the session database, so this run registers no \
                     session: {error:#}",
                    parent.display()
                ));
                return None;
            }
        }
        let url = format!("sqlite:{}", path.display());
        // Bounded: the run goes on without its row rather than wait on another
        // process's migration (`launch_database_lock_wait`).
        match open_direct_pool(&path).await {
            Ok(db) => Some(Self::with_parts(Some(db), &path, run_id, None)),
            Err(error) => {
                Self::complain(format_args!(
                    "could not open the session database at {url}, so this run registers no \
                     session and `ah session show {run_id}` will not resolve it: {error:#}"
                ));
                None
            }
        }
    }

    /// Open a specific database rather than the caller's default one.
    ///
    /// [`Self::open`] is the production path; this exists so a test can drive
    /// the real registration against a database it controls, without setting
    /// process-wide environment variables that would leak into every other test
    /// sharing the binary — the same seam, and the same reasoning, as
    /// [`crate::session_progress::ProgressChannel::with_queue`].
    pub async fn with_database_path(path: &Path, run_id: &str) -> Option<Self> {
        let url = format!("sqlite:{}", path.display());
        // Bounded like [`Self::open`]: this is also how a run's end settles an
        // unrecorded launch's row, which must not wait out the pool's 60 s.
        // RA-M1b S2: a daemon that owns this file performs the writes; a
        // daemon that owns another file (a test's) declines, and this handle
        // writes the file it was given.
        let route = SessionWriteRoute::for_database(path);
        if route.probe(run_id).await.is_ok() {
            return Some(Self::with_parts(None, path, run_id, Some(route)));
        }
        if let Some(why) = hub_reason(path) {
            return Some(Self::with_parts(None, path, run_id, Some(route)).on_hub(why));
        }
        match DatabaseManager::with_path_and_migration_lock_wait(
            &url,
            ah_local_db::MigrationLockWait::AtMost(launch_database_lock_wait()),
        )
        .await
        {
            Ok(db) => Some(Self::with_parts(Some(db), path, run_id, None)),
            Err(error) => {
                Self::complain(format_args!(
                    "could not open the session database at {url}: {error:#}"
                ));
                None
            }
        }
    }

    /// The parent session id, which is the run id.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The database file this handle writes.
    ///
    /// [`Self::open`] resolves it from the environment (`AH_DAEMON_DB_PATH`,
    /// `AH_HOME`), which a launch scrubs before it starts its agent
    /// (`crate::agent::start` `INTERNAL_ENV_VARS`); a handle reopened after
    /// that must use this path, or it opens another database.
    #[must_use]
    pub fn database_path(&self) -> &Path {
        &self.database_path
    }

    /// The database this handle writes, for a test that has to put a row in a
    /// state no registrar writes (an unreadable one).
    #[cfg(test)]
    pub(crate) fn database_for_tests(&self) -> &DatabaseManager {
        self.db()
    }

    /// Register the run as a session whose id is the run id: through the
    /// daemon while one runs, else directly ([`Self::register_run_direct`],
    /// which documents the registration).
    pub async fn register_run(
        &self,
        summary: &str,
        repo_root: &Path,
        agent: AgentSoftware,
        reviewers: &[String],
    ) {
        let op = SessionOp::RegisterRun {
            summary: summary.to_string(),
            repo_root: repo_root.to_path_buf(),
            agent,
            reviewers: reviewers.to_vec(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("register the run", reply),
            None => self.register_run_direct(summary, repo_root, agent, reviewers).await,
        }
    }

    /// Register the run as a session whose id is the run id.
    ///
    /// Called before any reviewer is launched — and, on the detached path,
    /// before the launching process returns — so the id printed in the spawn
    /// announcement resolves from the moment it is printed.
    pub(crate) async fn register_run_direct(
        &self,
        summary: &str,
        repo_root: &Path,
        agent: AgentSoftware,
        reviewers: &[String],
    ) {
        self.register_launch(&LaunchRunDescriptor {
            unit: "review",
            role: "review-run",
            worker_noun: "reviewers",
            prompt: review_task_prompt(summary, reviewers),
            workspace_path: repo_root,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: Some(agent),
            workers: reviewers,
            // `ah review` takes no `--priority`; its run starts at the default.
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: crate::origin_front_end::from_environment(),
            description: None,
            name: None,
            manager: None,
        })
        .await;
    }

    /// Register a run as a session whose id is the run id, for a run that is
    /// not a review.
    ///
    /// ## Why one method with a descriptor, rather than a second registrar
    ///
    /// M4's shared detach helper registers a session for **every** launching
    /// command, so that the coordinate it prints resolves in
    /// `ah session show|report|timeline` from the moment it is printed — "the
    /// run id *is* the session id for every detached launch". The alternative,
    /// a registrar of its own next to this one, is exactly the drift M1 removed
    /// and `specs/Auto-Daemonization.md` item 3 names: two implementations of
    /// one thing, diverging one commit at a time.
    ///
    /// So this is the one writer, and [`Self::register_run`] is `ah review`
    /// supplying what it knows — the same shape as
    /// [`Self::register_reviewers`] and [`Self::register_reviewer`], where one
    /// method writes a reviewer row and two callers supply what they know.
    pub async fn register_launch(&self, descriptor: &LaunchRunDescriptor<'_>) {
        if let Err(error) = self.try_register_launch(descriptor).await {
            Self::complain(format_args!("{error:#}"));
        }
    }

    /// [`Self::try_register_launch_direct`] through the daemon while one runs.
    pub async fn try_register_launch(
        &self,
        descriptor: &LaunchRunDescriptor<'_>,
    ) -> anyhow::Result<()> {
        let op = SessionOp::TryRegisterLaunch {
            descriptor: LaunchWire::from(descriptor),
        };
        if let (Some(on_hub), Some(route)) = (&self.on_hub, &self.route) {
            let reviewers = self.reviewers.lock().map(|known| (*known).clone()).unwrap_or_default();
            let wait = self
                .launch_baseline_wait
                .map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
            let answer = self.routed_on_hub(on_hub, route, reviewers, wait, op).await;
            if matches!(answer, HubAnswer::Queued) {
                // SH-AREQ5: the caller is told, on stderr, that its name is
                // not held yet (`specs/Session-Handles.md`).
                crate::detach::warn_if_name_unrecorded(
                    descriptor.name,
                    "no daemon answers on this hub yet, so the session's row, which holds the \
                     name, is recorded when it does",
                );
            }
            return Self::settle_result(answer.into_reply());
        }
        match self.routed(op).await {
            Some(reply) => Self::settle_result(reply),
            None => self.try_register_launch_direct(descriptor).await,
        }
    }

    /// [`Self::try_register_launch`] in the catalog workspace that enrolled
    /// the checkout `descriptor.workspace_path` is in: the session a connector
    /// launch with no session id asks the daemon to register
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", "The workspace whose policy the registered session reads").
    ///
    /// The session's capability policy is its catalog workspace's, or the
    /// tenant default when it has none (APR-AREQ11), so the registration
    /// records the workspace ([`Self::enrolling_workspace`]) on the session
    /// row and on its task row (`workspace_uid`), which is where the server
    /// reads a session's workspace from. A directory no workspace enrolled
    /// registers a session with none. A directory more than one workspace
    /// enrolled registers nothing and fails, naming them (agent-proposed
    /// 2026-12-04, `approval: pending`).
    ///
    /// Performed by the daemon on its own pool: the match reads this host's
    /// catalog, which is the daemon's database.
    pub async fn try_register_launch_in_catalog_workspace(
        &self,
        descriptor: &LaunchRunDescriptor<'_>,
    ) -> anyhow::Result<()> {
        // The tenant the row is registered in ([`Self::write_launch_rows`]),
        // whose catalog the checkout is matched against.
        let tenant = TenantContext::default();
        let workspace = self
            .enrolling_workspace(descriptor.workspace_path, tenant.org_id().as_str())
            .await?;
        self.try_register_launch(descriptor).await?;
        if let Some(uid) = workspace {
            self.record_workspace_uid(&uid).await?;
        }
        Ok(())
    }

    /// Record on this run's existing session row the catalog workspace that
    /// enrolled the checkout `dir` is in, as
    /// [`Self::try_register_launch_in_catalog_workspace`] records it on a row
    /// it registers: for a connector launch whose session its launcher
    /// registered (a recorded `ah <agent>` launch hands its `--no-record`
    /// child its session), so that session reads the same workspace's policy
    /// (`specs/Department-SaaS-Connectors.md` § "The workspace whose policy
    /// the registered session reads"). No match leaves the row as it is (the
    /// tenant default); more than one fails, naming them, and changes
    /// nothing. Performed by the daemon on its own pool.
    ///
    /// Only a row that runs for no catalog workspace yet takes one: a
    /// session's workspace decides the policy its connector calls read, so a
    /// request naming a session that already has one (its own, or its
    /// task's), or no session, is refused and changes nothing; a session is
    /// never re-pointed ([`Self::record_workspace_uid`]).
    pub async fn record_catalog_workspace(&self, dir: &Path) -> anyhow::Result<()> {
        let tenant = self.session_tenant(&self.run_id).await?;
        if let Some(uid) = self.enrolling_workspace(dir, tenant.org_id().as_str()).await? {
            self.record_workspace_uid(&uid).await?;
        }
        Ok(())
    }

    /// The daemon's database, which only the daemon's copy of a run has (it
    /// is built over the daemon's pool); refused, naming what was asked
    /// (`what`), on any other copy.
    fn daemon_database(&self, what: &str) -> anyhow::Result<&ah_local_db::Database> {
        match self.db.get() {
            Some(manager) => Ok(manager.database()),
            None => anyhow::bail!("only the daemon {what}, on the database it owns"),
        }
    }

    /// The one catalog workspace of organization `org` that enrolled the
    /// checkout `dir` is in, if any ([`enrolling_catalog_workspaces`]); an
    /// error naming them when more than one did. Only the daemon's copy of a
    /// run answers it.
    async fn enrolling_workspace(&self, dir: &Path, org: &str) -> anyhow::Result<Option<String>> {
        let database = self.daemon_database("matches a session to a catalog workspace")?;
        let mut enrolled = enrolling_catalog_workspaces(database, org, dir).await?;
        if enrolled.len() > 1 {
            anyhow::bail!(
                "{} is in a checkout that more than one catalog workspace enrolled ({}), and \
                 neither workspace's capability policy is more plainly this launch's; launch \
                 from a checkout only one of them enrolled, or with --session-id naming a \
                 session of the workspace you mean",
                dir.display(),
                enrolled.join(", ")
            );
        }
        Ok(enrolled.pop())
    }

    /// Record catalog workspace `uid` on this run's session row and its task
    /// row, in the session's tenant, where the server reads a session's
    /// workspace from — only while neither runs for a catalog workspace yet.
    ///
    /// One conditional `UPDATE` decides it, so two requests at once cannot
    /// both pass a check and then both write: the row takes the workspace
    /// only while its `workspace_uid` and its task's are empty, and a request
    /// that updates no row is refused, naming the session; it never moves the
    /// session to another workspace. The task row is filled in the same
    /// transaction, and only while it has none.
    async fn record_workspace_uid(&self, uid: &str) -> anyhow::Result<()> {
        let database = self.daemon_database("records a session's catalog workspace")?;
        let tenant = self.session_tenant(&self.run_id).await?;
        let mut tx = database.begin_tenant_tx(tenant.org_id().as_str()).await?;
        // The daemon's database is SQLite (`?` placeholders).
        let session = sqlx::query(
            "UPDATE sessions SET workspace_uid = ? WHERE id = ? AND workspace_uid IS NULL \
             AND NOT EXISTS (SELECT 1 FROM tasks t WHERE t.id = sessions.task_id \
             AND t.workspace_uid IS NOT NULL)",
        )
        .bind(uid)
        .bind(&self.run_id)
        .execute(tx.as_mut())
        .await?
        .rows_affected();
        if session != 1 {
            anyhow::bail!(
                "session {} already runs for a catalog workspace, or there is no such session; a \
                 session's workspace is recorded once and never re-pointed",
                self.run_id
            );
        }
        sqlx::query(
            "UPDATE tasks SET workspace_uid = ? WHERE workspace_uid IS NULL \
             AND id = (SELECT task_id FROM sessions WHERE id = ?)",
        )
        .bind(uid)
        .bind(&self.run_id)
        .execute(tx.as_mut())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// [`Self::register_launch`] for a launch that must not start when its
    /// session cannot have the name it asked for (`--name`;
    /// `specs/Session-Handles.md` SH-AREQ5).
    ///
    /// Best-effort like [`Self::register_launch`] in everything but that: a
    /// row that cannot be written is still reported and never fatal. A name
    /// held by a live session of the same scope, without `--replace`, fails
    /// with [`ah_local_db::Error::SessionNameHeld`] (whose message names the
    /// holder) and records nothing — checked first, before the task row is
    /// written, and again by the store in the row's own transaction, which is
    /// what decides a race between two launches asking for one name.
    pub(crate) async fn try_register_launch_direct(
        &self,
        descriptor: &LaunchRunDescriptor<'_>,
    ) -> anyhow::Result<()> {
        let runtime_config = run_runtime_config(descriptor);
        if let Some(requested) = descriptor.name {
            self.refuse_a_held_name(&runtime_config, requested).await?;
        }
        self.write_launch_rows(descriptor, &runtime_config).await
    }

    /// The rows of [`Self::try_register_launch`], past its check of the name:
    /// the `tasks` row, the session row with `runtime_config`, and the launch
    /// parameters. When the store refuses the session row's name (taken since
    /// the check), the task row this call created goes too, and the refusal
    /// is returned.
    async fn write_launch_rows(
        &self,
        descriptor: &LaunchRunDescriptor<'_>,
        runtime_config: &str,
    ) -> anyhow::Result<()> {
        let repo_root = descriptor.workspace_path;
        let reviewers = descriptor.workers;
        let agent = descriptor.agent;
        let prompt = descriptor.prompt.clone();
        // The `tasks` row first: `sessions.task_id` references it, and without
        // it `ah session show` renders the run's prompt as "Unknown task".
        let task_id = TaskId::from_string(self.run_id.clone());
        let tenant = TenantContext::default();
        let tasks = TaskStore::new(self.db().database().pool(), &tenant);
        // Asked for first, because a **detached** run registers twice: once in
        // the launcher, so the id it prints resolves before it returns, and
        // again in the child, which re-runs the same registration. `create` is
        // an insert, so the second call violates `tasks.id` — and treating that
        // as a failure made the child rewrite the session row with a NULL
        // `task_id`, dropping the link the launcher had just established.
        let already_recorded = matches!(tasks.get(&task_id).await, Ok(Some(_)));
        let task_id = if already_recorded {
            Some(self.run_id.clone())
        } else {
            match tasks
                .create(&CreateTaskParams {
                    id: Some(task_id.clone()),
                    prompt: prompt.clone(),
                    workspace_path: Some(repo_root.to_string_lossy().to_string()),
                    created_by_user_id: None,
                })
                .await
            {
                Ok(_) => {
                    // A run arrived on the CLI channel; without a recorded
                    // origin its reviewers could not raise feedback requests.
                    if let Err(error) = crate::task::record_cli_task_origin(&tasks, &task_id).await
                    {
                        self.write_failed(
                            "record the review run's origin channel",
                            &format_args!("{error:#}"),
                        );
                    }
                    Some(self.run_id.clone())
                }
                Err(error) => {
                    // Not fatal, and not silent: the session row is still worth
                    // writing without a task, because the id resolving matters
                    // more than the prompt being rendered.
                    self.write_failed(
                        "record the review run's task row",
                        &format_args!("{error:#}"),
                    );
                    None
                }
            }
        };

        let has_task = task_id.is_some();
        let record = SessionRecord {
            task_id,
            role: Some(descriptor.role.to_string()),
            status: STATUS_RUNNING.to_string(),
            workspace_path: Some(repo_root.to_string_lossy().to_string()),
            agent_config: agent.and_then(agent_config_json),
            runtime_config: Some(runtime_config.to_string()),
            priority: descriptor.priority,
            origin_front_end: descriptor.origin_front_end.clone(),
            ..blank_record(&self.run_id)
        };
        if let Err(error) = self.write_session_with(&record, "the run's parent session", true).await
        {
            // The name was taken between the check above and this write. The
            // store wrote no session row; the task row this registration
            // created for it goes too, so a refused launch leaves nothing.
            if !already_recorded && has_task {
                if let Err(cleanup) = tasks.delete(&TaskId::from_string(self.run_id.clone())).await
                {
                    Self::complain(format_args!(
                        "could not remove the task row of the refused launch {}: {cleanup:#}",
                        self.run_id
                    ));
                }
            }
            return Err(error);
        }

        // The REST session projection reads a session's prompt out of the
        // *legacy* task-launch-params table, not out of `tasks`
        // (`DatabaseSessionStore::load_persisted_session_from_db`), so a run
        // that writes only the `tasks` row shows up as "Unknown task" in
        // `ah session show`. `ah task` writes both; so does this.
        //
        // AFTER the session row, because `task_launch_params.session_id`
        // references it — writing this first is a foreign-key violation, and
        // the only symptom is the prompt silently staying "Unknown task".
        //
        // Written only on the FIRST registration, because its id is an
        // autoincrement rather than the run id: a detached run registers twice
        // (launcher, then child) and an unguarded insert would leave two rows
        // for one session.
        if has_task && !already_recorded && !self.writes_suspended("the launch parameters") {
            let vcs = launch_vcs(repo_root).await;
            let launch = TaskLaunchParamsRecord {
                id: 0,
                session_id: self.run_id.clone(),
                prompt: prompt.clone(),
                repo_url: vcs.repo_url,
                branch: vcs.branch,
                commit: vcs.commit,
                delivery: Some("local".to_string()),
                instances: Some(reviewers.len() as i64),
                labels: None,
                browser_automation: 0,
                browser_profile: None,
                chatgpt_username: None,
                codex_workspace: None,
            };
            if let Err(error) = self.db().create_task_record(&launch).await {
                self.write_failed(
                    "record the review run's launch parameters",
                    &format_args!("{error:#}"),
                );
            }
        }
        Ok(())
    }

    /// [`Self::register_reviewers_direct`] through the daemon while one runs.
    pub async fn register_reviewers(
        &self,
        reviewers: &[String],
        workspace: &Path,
        agent: AgentSoftware,
    ) {
        // The handle keeps the child set, and sends it with every request.
        self.remember_reviewers(reviewers);
        let op = SessionOp::RegisterReviewers {
            reviewers: reviewers.to_vec(),
            workspace: workspace.to_path_buf(),
            agent,
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("register the reviewers", reply),
            None => self.register_reviewers_direct(reviewers, workspace, agent).await,
        }
    }

    /// Register every reviewer of a run as a child of it.
    ///
    /// ## Why this exists separately from [`Self::register_reviewer`]
    ///
    /// Not as a convenience loop. It exists so that "a review run's reviewers
    /// are its children" is recorded at a point in `ah review` that **every**
    /// execution shape passes through, rather than inside one of them.
    ///
    /// It was inside one of them. `register_reviewer` had exactly one call
    /// site, in the prepared-workspaces path, which a run takes only when
    /// `concurrency > 1 || working_copy != InPlace`. So a review run
    /// with one reviewer in the caller's own checkout — which is
    /// `ah review`'s DEFAULT shape
    /// (`default_review_execution_runs_in_place_sequentially`) — registered the
    /// run's own session and *no children at all*. A `children` query over
    /// that state answers "no children" for a run that fanned out, confidently
    /// and wrongly, which is the single failure milestone M2's goal forbids.
    ///
    /// Called before the execution shape is branched on, so omitting a path is
    /// not something a future reviewer can do by adding one.
    ///
    /// ## The workspace it records, and why it is overwritten later
    ///
    /// `workspace` is the caller's checkout, which is where an in-place
    /// reviewer genuinely runs. The prepared-workspaces path calls
    /// [`Self::register_reviewer`] again, per plan, once the clones exist and
    /// before any reviewer is launched — the same upsert, with the real
    /// workspace and console log. One method writes a reviewer row; two
    /// callers supply what they know.
    pub(crate) async fn register_reviewers_direct(
        &self,
        reviewers: &[String],
        workspace: &Path,
        agent: AgentSoftware,
    ) {
        // Remembered before the rows are written, so that a registration which
        // partly failed still leaves [`Self::finish_run`] able to refuse to
        // mark the parent terminal over a child it did manage to write.
        if let Ok(mut known) = self.reviewers.lock() {
            for reviewer in reviewers {
                if !known.iter().any(|existing| existing == reviewer) {
                    known.push(reviewer.clone());
                }
            }
        }
        for reviewer in reviewers {
            self.register_reviewer(reviewer, workspace, None, agent).await;
        }
    }

    /// Know `reviewers` as this run's children without writing their rows.
    ///
    /// The process that settles a review run is not always the one that
    /// registered the children — a detached run's settling child, or a
    /// dispatcher that finishes a run another process began. Telling it the
    /// child set is what lets [`Self::finish_run`] keep enforcing the ordering
    /// — no parent terminal over a child still claiming to run — from
    /// whichever process writes the parent.
    pub fn remember_reviewers(&self, reviewers: &[String]) {
        if let Ok(mut known) = self.reviewers.lock() {
            for reviewer in reviewers {
                if !known.iter().any(|existing| existing == reviewer) {
                    known.push(reviewer.clone());
                }
            }
        }
    }

    /// [`Self::register_reviewer_direct`] through the daemon while one runs.
    pub async fn register_reviewer(
        &self,
        reviewer: &str,
        workspace: &Path,
        console_log: Option<&Path>,
        agent: AgentSoftware,
    ) {
        let op = SessionOp::RegisterReviewer {
            reviewer: reviewer.to_string(),
            workspace: workspace.to_path_buf(),
            console_log: console_log.map(Path::to_path_buf),
            agent,
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("register a reviewer", reply),
            None => self.register_reviewer_direct(reviewer, workspace, console_log, agent).await,
        }
    }

    /// Register one reviewer as a child of the run, with the parent recorded.
    pub(crate) async fn register_reviewer_direct(
        &self,
        reviewer: &str,
        workspace: &Path,
        console_log: Option<&Path>,
        agent: AgentSoftware,
    ) {
        let record = self.reviewer_session_record(reviewer, workspace, console_log, agent);
        self.upsert(&record, &format!("{reviewer}'s child session")).await;
    }

    /// The row [`Self::register_reviewer`] writes.
    ///
    /// Separated from the write so a unit test can assert what the registrar
    /// *records* without a database, which is the only layer at which "this
    /// goes through the shared parentage helper" can be asserted on the call
    /// rather than inferred from a column.
    fn reviewer_session_record(
        &self,
        reviewer: &str,
        workspace: &Path,
        console_log: Option<&Path>,
        agent: AgentSoftware,
    ) -> SessionRecord {
        let child_id = reviewer_child_session_id(&self.run_id, reviewer);
        let mut record = SessionRecord {
            // The run's task, so a child is reachable from the same task row.
            task_id: Some(self.run_id.clone()),
            role: Some(reviewer.to_string()),
            status: STATUS_RUNNING.to_string(),
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            log_path: console_log.map(|path| path.to_string_lossy().to_string()),
            agent_config: agent_config_json(agent),
            ..blank_record(&child_id)
        };
        // The DAG edge M8 asks for, written by the SHARED helper rather than by
        // this module. Not `forked_from_session_id`: a worker is a child in the
        // fan-out, not a timeline fork of its parent, and a fork pointer
        // without a snapshot reads back as no fork at all.
        //
        // This used to be `serde_json::json!([run_id]).to_string()` right here,
        // which is a second implementation of the ledger's encoding — the drift
        // `specs/Auto-Daemonization.md` §"Implementation gap" item 3 exists to
        // prevent, and the reason `ah review`'s children and an `ah-lib`
        // workflow's children could have ended up different shapes in one
        // ledger.
        self.reviewer_parentage().record_on(&mut record);
        record
    }

    /// Who spawned a reviewer: this run.
    ///
    /// One expression of the fact, so the registrar and the test that pins it
    /// cannot disagree about it.
    #[must_use]
    pub(crate) fn reviewer_parentage(&self) -> SpawnParentage {
        SpawnParentage::of_spawner(self.run_id.clone())
    }

    /// [`Self::set_reviewer_state_direct`] through the daemon while one runs.
    pub async fn set_reviewer_state(&self, reviewer: &str, state: ChildSessionStatus) {
        let op = SessionOp::SetReviewerState {
            reviewer: reviewer.to_string(),
            state: state.into(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("record a reviewer's state", reply),
            None => self.set_reviewer_state_direct(reviewer, state).await,
        }
    }

    /// Write one reviewer's child row from the state the fan-out derived for
    /// it ([`ChildSessionStatus`]).
    ///
    /// ## One child, one write, and the batch this replaces
    ///
    /// This used to be reachable only as [`Self::finish_reviewer`], called for
    /// every child in a single batch immediately before the parent published
    /// its one `session.finished`. The batch was not a shortcut: it was the
    /// only way to avoid saying something false, because the vocabulary had no
    /// value for "this reviewer's agent has exited and its clone is still on
    /// disk". `running` lied about the agent; `completed` lied about the
    /// clone. The batch postponed the choice to the one instant when
    /// `completed` happened to be true.
    ///
    /// The measured cost of that, from
    /// issue `2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live`, fixed in `d576f3b4e2`:
    /// thirty minutes into a live three-reviewer run, one reviewer had exited
    /// with status 0 and its row — and both its siblings' — still read
    /// `running`. A supervising agent polling the fan-out saw no progress at
    /// all until the whole run ended.
    ///
    /// Now each child moves on its own, as its own facts change, and the
    /// ordering is enforced where the parent's status is written
    /// ([`Self::finish_run`]) rather than by writing the children late.
    ///
    /// ## Which of these writes are guarded, and which are authoritative
    ///
    /// Only [`ChildSessionStatus::Finished`] reads the row before writing it,
    /// and it is the one that needs to: it is the weakest statement of the
    /// three, so replaying it over a verdict would lose a fact
    /// ([`Self::mark_work_ended`] drops it instead). `Running` is a no-op,
    /// because registration already wrote it.
    ///
    /// `Released` and `Reclaimed` write unconditionally, and that is deliberate
    /// rather than an oversight: both are reached only from a teardown that has
    /// just released this child's resources, and the teardown is the only thing
    /// that knows it did. A guard there would mean the row could not be
    /// corrected by the one caller entitled to correct it.
    pub(crate) async fn set_reviewer_state_direct(
        &self,
        reviewer: &str,
        state: ChildSessionStatus,
    ) {
        let child_id = reviewer_child_session_id(&self.run_id, reviewer);
        match state {
            // The row already says `running` from registration. Writing it
            // again would move `ended_at` around for no change in meaning.
            ChildSessionStatus::Running => {}
            ChildSessionStatus::Finished => self.mark_work_ended(&child_id).await,
            ChildSessionStatus::Released(outcome) => {
                self.set_status(&child_id, session_status_for(outcome), true).await;
            }
            ChildSessionStatus::Reclaimed => {
                self.set_status(&child_id, STATUS_RECLAIMED, true).await;
            }
        }
    }

    /// [`Self::finish_reviewer_direct`] through the daemon while one runs.
    pub async fn finish_reviewer(&self, reviewer: &str, outcome: TerminalOutcome) {
        let op = SessionOp::FinishReviewer {
            reviewer: reviewer.to_string(),
            outcome: outcome.into(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("finish a reviewer", reply),
            None => self.finish_reviewer_direct(reviewer, outcome).await,
        }
    }

    /// Mark one reviewer's child session terminal **with its outcome**, which
    /// also asserts that nothing of that child's is still held.
    ///
    /// Always called for every child **before** [`Self::finish_run`], which is
    /// the ordering `specs/Task-Resource-Management.md` §6 requires of a
    /// teardown ("destroy children before parents").
    ///
    /// On the fan-out path this is now reached *after* the reviewer workspaces
    /// have been released, which is what makes `completed` true about the
    /// clone as well as about the agent. Before that point the child has
    /// already said what it honestly can, through
    /// [`Self::reviewer_work_ended`].
    pub(crate) async fn finish_reviewer_direct(&self, reviewer: &str, outcome: TerminalOutcome) {
        self.set_reviewer_state(reviewer, ChildSessionStatus::Released(outcome)).await;
    }

    /// Record that one reviewer's **work** has ended while its resources are
    /// still held.
    ///
    /// Called the moment the reviewer's agent process exits, from whichever of
    /// the three reviewer runners drove it, without waiting for its siblings
    /// and without waiting for teardown. That immediacy is the deliverable:
    /// the child row is what a supervising agent polls, and the thirty-minute
    /// `running` the issue measured was a row waiting for a batch.
    ///
    /// ## Why this reads before it writes
    ///
    /// Only a child that is still non-terminal is moved. Two callers need
    /// that:
    ///
    ///   * the per-exit hook can fire for a reviewer the run has already
    ///     settled (a re-entered chunk, a restart);
    ///   * the backstop loop before the parent publishes calls this for
    ///     *every* child, including ones that already carry a verdict.
    ///
    /// Without the read, either would overwrite a real outcome with the
    /// weaker "the work ended" — losing a fact for no gain, and making the
    /// parent's roll-up derive from rows that no longer agree with the report.
    async fn mark_work_ended(&self, child_id: &str) {
        if let Some(status) = self.current_status(child_id).await {
            if lifecycle_of_status(&status) == SessionLifecycle::Ended {
                return;
            }
        }
        self.set_status(child_id, STATUS_FINISHED, true).await;
    }

    /// [`Self::reviewer_work_ended_direct`] through the daemon while one runs.
    pub async fn reviewer_work_ended(&self, reviewer: &str) {
        let op = SessionOp::ReviewerWorkEnded {
            reviewer: reviewer.to_string(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("record a reviewer's end of work", reply),
            None => self.reviewer_work_ended_direct(reviewer).await,
        }
    }

    /// [`Self::mark_work_ended`] for a reviewer named by its role.
    pub(crate) async fn reviewer_work_ended_direct(&self, reviewer: &str) {
        self.set_reviewer_state(reviewer, ChildSessionStatus::Finished).await;
    }

    /// Mark the run's parent session terminal.
    ///
    /// `children_released` is whether every child's resources were let go. When
    /// it is false the parent is left **non-terminal** — `stopping`, with no
    /// `ended_at` — rather than marked done, because a parent marked done over
    /// an unreleased child resource is exactly how that resource becomes an
    /// orphan nothing can reach: the parent row was the only thing naming it.
    pub async fn finish_run(&self, outcome: TerminalOutcome, children_released: bool) {
        self.finish_run_with_phases(outcome, children_released, &[]).await;
    }

    /// [`Self::finish_run_with_phases_direct`] through the daemon while one
    /// runs.
    pub async fn finish_run_with_phases(
        &self,
        outcome: TerminalOutcome,
        children_released: bool,
        pending_phases: &[&str],
    ) {
        let op = SessionOp::FinishRun {
            outcome: outcome.into(),
            children_released,
            pending_phases: pending_phases.iter().map(|phase| (*phase).to_string()).collect(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("record the run's end", reply),
            None => {
                self.finish_run_with_phases_direct(outcome, children_released, pending_phases)
                    .await;
            }
        }
    }

    /// [`Self::finish_run`] for a run that has **phases of its own**, which may
    /// not all have resolved.
    ///
    /// ## Why the ordering is enforced here and not asked of the caller
    ///
    /// For the reason the children ordering is. `specs/Task-Resource-Management.md`
    /// §6 forbids a terminal parent over a live child, and this is the one
    /// method that writes the parent's status, so it is where the refusal lives
    /// rather than in each of the growing list of callers above it
    /// ([`Self::settle_unfinished_reviewers`]). A run's own phases are the same
    /// shape of fact on a different axis: a review run has parts that outlive
    /// its reviewers — the collection, the coordinator merge and the
    /// `--loop smart` conflict resolution inside it, the completion policy, the
    /// archive, the teardown — and
    /// `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M7
    /// records a supervising agent reading its run as finished while a
    /// resolution was still going, so that "the report of 'finished' was wrong
    /// by the length of the resolution".
    ///
    /// A `pending_phases` that is not empty therefore leaves the parent
    /// **non-terminal**, exactly as an unreleased child resource does, and for
    /// the same reason: a parent marked done over work that has not happened is
    /// a claim nothing can retract, and the row is the only thing a reader
    /// following `session.finished` into the session graph has.
    ///
    /// `ah review`'s fan-out resolves every phase before it calls this, so in
    /// the ordinary run this argument is empty and the branch is a **guard**
    /// rather than a behaviour. That is deliberate: the guard is what makes
    /// "only when the whole run is finished" a property of the write rather
    /// than a property of where the call happens to sit, and the call site
    /// moves every time a phase is added.
    pub(crate) async fn finish_run_with_phases_direct(
        &self,
        outcome: TerminalOutcome,
        children_released: bool,
        pending_phases: &[&str],
    ) {
        if !pending_phases.is_empty() {
            // Said out loud, because a run that stops here has a caller waiting
            // on a terminal state that is not coming, and the phase names are
            // the whole diagnosis.
            Self::complain(format_args!(
                "the run's session stays non-terminal because {} of its own phase(s) have not \
                 resolved: {}",
                pending_phases.len(),
                pending_phases.join(", ")
            ));
            self.settle_unfinished_reviewers(false).await;
            self.set_status(&self.run_id.clone(), "stopping", false).await;
            return;
        }
        if children_released {
            // Children before parents, enforced HERE rather than asked of each
            // caller (`specs/Task-Resource-Management.md` §6).
            //
            // The reviewers are registered as soon as the run has an identity,
            // before the execution shape is branched on, so that no execution
            // path can omit them. That is the right place to register and it
            // puts a great deal of code between the registration and the
            // reviewer loop that finishes them: resolving the starting point,
            // validating the launch, capturing the daemon pid, building the
            // prompt package, preparing workspaces, and the detached
            // launcher's own `DiedImmediately` arm. Every one of those can
            // fail, and each failure used to arrive here with children still
            // reading `running` — whereupon this method marked the parent
            // terminal over them, which is precisely the state the ordering
            // forbids and that a reader following `session.finished` into the
            // session graph must never find.
            //
            // So the sweep is unconditional and the enforcement is structural:
            // one method writes the parent's terminal status, and it cannot do
            // so while a child of its own is non-terminal. A child that
            // already reached a real verdict keeps it — only a non-terminal
            // one is settled, as `cancelled`, which is true of a reviewer
            // whose run died before it could start.
            //
            // `children_released` is passed down because it decides what a
            // child whose WORK ended without a verdict should say: `reclaimed`
            // when its resources went with the run, `finished` when they did
            // not. Settling such a child as `cancelled` — which is what this
            // did while `cancelled` was the only terminal word available —
            // would claim a verdict nobody reached.
            self.settle_unfinished_reviewers(true).await;
            self.set_status(&self.run_id.clone(), session_status_for(outcome), true).await;
        } else {
            // The parent stays NON-terminal, so a child still reading
            // `running` violates nothing, and it is the signal the reconciler
            // needs to come back for the closure this parent still names.
            //
            // The sweep still runs, and it now has something true to say
            // that it did not have before. A child still reading `running`
            // here has in fact stopped — the run is over — while its
            // workspace demonstrably has not been released, which is
            // `finished` exactly. Before this status existed there was
            // nothing honest to write, so the child was left `running`
            // forever: the defect this milestone closes, in the one shape
            // where the parent is not even terminal to hint at it.
            //
            // Nothing is promoted to `reclaimed` on this branch, because
            // nothing was reclaimed.
            self.settle_unfinished_reviewers(false).await;
            self.set_status(&self.run_id.clone(), "stopping", false).await;
        }
    }

    /// Mark the run `stopped`: it was stopped from outside (a signal asked the
    /// process that owns it to terminate) before it could reach an outcome of
    /// its own — the status `ah session stop` writes for the same fact. Its
    /// children are settled first, as for [`Self::finish_run`] with released
    /// resources.
    pub async fn stop_run(&self) {
        self.end_run_dormant(DormantEnd::Stopped).await;
    }

    /// [`Self::end_run_dormant_direct`] through the daemon while one runs.
    pub async fn end_run_dormant(&self, end: DormantEnd) {
        match self.routed(SessionOp::EndRunDormant { end }).await {
            Some(reply) => Self::settle("record the run's dormant end", reply),
            None => self.end_run_dormant_direct(end).await,
        }
    }

    /// End the run without an outcome of its own, in the dormant status
    /// `end` names ([`DormantEnd`]). Its children are settled first, as for
    /// [`Self::finish_run`] with released resources.
    pub(crate) async fn end_run_dormant_direct(&self, end: DormantEnd) {
        self.settle_unfinished_reviewers(true).await;
        self.set_status(&self.run_id.clone(), end.status(), true).await;
    }

    /// Settle every registered reviewer whose row does not yet tell the truth.
    ///
    /// Reads each child's current status rather than tracking it in memory,
    /// because the run may have been registered by one process (the detached
    /// launcher) and finished by another (the detached child): the ledger is
    /// the only place that knows what has actually happened.
    ///
    /// ## What it writes, and why not one answer for everything
    ///
    /// `children_released` is [`Self::finish_run`]'s own argument, so this
    /// reasons about both axes rather than only about "is the row terminal":
    ///
    /// | row says          | resources released | becomes     |
    /// | ----------------- | ------------------ | ----------- |
    /// | live (`running`)  | yes                | `cancelled` |
    /// | live (`running`)  | no                 | `finished`  |
    /// | `finished`        | yes                | `reclaimed` |
    /// | `finished`        | no                 | unchanged   |
    /// | an outcome        | either             | unchanged   |
    ///
    /// Every row is a different fact and the old code had one word for all of
    /// them, because `cancelled` was the only terminal word that did not
    /// claim a result. Now:
    ///
    ///   * **live + released** is a reviewer the run never reached — the
    ///     starting point would not resolve, the daemon would not start. It
    ///     *was* cancelled, and that is a true verdict.
    ///   * **live + not released** is a reviewer whose run is over while its
    ///     workspace is still held. Nothing was cancelled and nothing was
    ///     reclaimed; the work ended. That is `finished`.
    ///   * **`finished` + released** is a reviewer that ran, exited, and never
    ///     produced a verdict, whose clone then went with the run. Settling it
    ///     as `cancelled` — which is what this function did when `cancelled`
    ///     was the only word available — would claim a verdict nobody reached,
    ///     over a row that was already telling the truth. `reclaimed` adds the
    ///     one new fact and claims nothing else.
    ///   * **an outcome** is a reviewer that reported. Overwriting it is the
    ///     worse defect `settling_the_children_does_not_overwrite_a_verdict_a_reviewer_reported`
    ///     exists to catch: the parent's roll-up would then derive from
    ///     outcomes that are all false.
    ///
    /// Terminality is decided by
    /// [`lifecycle_of_status`](ah_notification_routing::agent_session_records::lifecycle_of_status),
    /// NOT by `TerminalOutcome::from_status`. The latter is an *outcome*
    /// mapping and answers `None` for both resource-axis states, so using it
    /// here would have read a legitimately `finished` child as live and
    /// rewritten it. One vocabulary decides "has this ended", and it is the
    /// same one `ah agent notifications` exits on.
    ///
    /// Silent when a child row cannot be read: this is a best-effort registrar
    /// (see the module header), and a status that could not be fetched is not a
    /// reason to turn a finished review into a failure.
    async fn settle_unfinished_reviewers(&self, children_released: bool) {
        let reviewers = match self.reviewers.lock() {
            Ok(known) => known.clone(),
            Err(_) => return,
        };
        for reviewer in reviewers {
            let child_id = reviewer_child_session_id(&self.run_id, &reviewer);
            let Some(status) = self.current_status(&child_id).await else {
                continue;
            };
            let ended = lifecycle_of_status(&status) == SessionLifecycle::Ended;
            let settled = match (ended, status.trim().to_ascii_lowercase().as_str()) {
                (false, _) if children_released => {
                    Some(session_status_for(TerminalOutcome::Cancelled))
                }
                (false, _) => Some(STATUS_FINISHED),
                (true, STATUS_FINISHED) if children_released => Some(STATUS_RECLAIMED),
                (true, _) => None,
            };
            if let Some(settled) = settled {
                self.set_status(&child_id, settled, true).await;
            }
        }
    }

    /// [`Self::spawned_by_direct`] through the daemon while one runs.
    pub async fn spawned_by(&self) -> Vec<String> {
        match self.routed(SessionOp::SpawnedBy).await {
            Some(SessionWriteReply::Strings { values }) => values,
            Some(other) => {
                debug!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "spawned_by: {other:?}"
                );
                Vec::new()
            }
            None => self.spawned_by_direct().await,
        }
    }

    /// The sessions the run's row records as its spawners
    /// (`parent_session_ids`), empty when it records none or cannot be read.
    ///
    /// The fact `specs/Sub-Session-Reporting.md` § "Which launches are
    /// sub-session launches" makes a session a sub-session.
    pub(crate) async fn spawned_by_direct(&self) -> Vec<String> {
        let Ok(tenant) = self.session_tenant(&self.run_id.clone()).await else {
            return Vec::new();
        };
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        match sessions.get(&self.run_id).await {
            Ok(Some(record)) => {
                ah_local_db::SpawnParentage::decode(record.parent_session_ids.as_deref())
                    .ids()
                    .to_vec()
            }
            _ => Vec::new(),
        }
    }

    /// [`Self::run_status_direct`] through the daemon while one runs.
    pub async fn run_status(&self) -> Option<String> {
        match self.routed(SessionOp::RunStatus).await {
            Some(SessionWriteReply::Status { value }) => value,
            Some(other) => {
                debug!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "run_status: {other:?}"
                );
                None
            }
            None => self.run_status_direct().await,
        }
    }

    /// The run's own session `status`, or `None` when it cannot be read.
    pub(crate) async fn run_status_direct(&self) -> Option<String> {
        self.current_status(&self.run_id.clone()).await
    }

    /// [`Self::run_priority_direct`] through the daemon while one runs.
    pub async fn run_priority(&self) -> anyhow::Result<Option<ah_domain_types::SessionPriority>> {
        match self.routed(SessionOp::RunPriority).await {
            Some(SessionWriteReply::Priority { value, error: None }) => Ok(value),
            Some(SessionWriteReply::Priority {
                error: Some(message),
                ..
            })
            | Some(SessionWriteReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!(
                "the daemon answered run_priority with {other:?}"
            )),
            None => self.run_priority_direct().await,
        }
    }

    /// The level stored on the run's own session row: `Ok(None)` when the run
    /// has no row, an error when the row could not be read.
    ///
    /// The two are kept apart, unlike [`Self::current_status`], because a
    /// caller registers the row when it is absent, and that registration is a
    /// full upsert: reading a failed lookup as "absent" would overwrite a row
    /// that exists (`crate::session_priority::settle_unrecorded_launch_priority`).
    pub(crate) async fn run_priority_direct(
        &self,
    ) -> anyhow::Result<Option<ah_domain_types::SessionPriority>> {
        let tenant = self.session_tenant(&self.run_id).await?;
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        Ok(sessions.get(&self.run_id).await?.map(|record| record.priority))
    }

    async fn session_tenant(&self, session_id: &str) -> anyhow::Result<TenantContext> {
        Ok(
            match ah_local_db::SessionStore::tenant_id_for_session(
                self.db().database().pool(),
                session_id,
            )
            .await?
            {
                Some(id) => TenantContext::new(ah_local_db::TenantId::new(&id)?),
                None => TenantContext::default(),
            },
        )
    }

    /// One session's current `status` column, or `None` when it cannot be read.
    ///
    /// `None` covers both "no such row" and "the read failed", and the callers
    /// treat them the same: a registrar that cannot read the ledger must not
    /// guess, and must not fail the review for it.
    async fn current_status(&self, session_id: &str) -> Option<String> {
        let tenant = self.session_tenant(session_id).await.ok()?;
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        match sessions.get(session_id).await {
            Ok(Some(record)) => Some(record.status),
            _ => None,
        }
    }

    /// [`Self::record_owner_pid_direct`] through the daemon while one runs.
    pub async fn record_owner_pid(&self, pid: u32) {
        match self.routed(SessionOp::RecordOwnerPid { pid }).await {
            Some(reply) => Self::settle("record the owner pid", reply),
            None => self.record_owner_pid_direct(pid).await,
        }
    }

    /// Record the pid of the process that owns the run, so an operator reading
    /// the session row can find the detached process the run is living in.
    pub(crate) async fn record_owner_pid_direct(&self, pid: u32) {
        if self.writes_suspended("recording the detached run's owner pid") {
            return;
        }
        let tenant = TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        let Ok(Some(mut record)) = sessions.get(&self.run_id).await else {
            return;
        };
        record.pid_agent = Some(i64::from(pid));
        if let Err(error) = sessions.update(&record).await {
            self.write_failed(
                "record the detached run's owner pid",
                &format_args!("{error:#}"),
            );
        }
    }

    /// The runtime-configuration keys a session's sandbox spec is recorded
    /// under: the spec's canonical JSON object and its digest.
    pub const SANDBOX_SPEC_KEY: &'static str = "sandboxSpec";
    /// See [`Self::SANDBOX_SPEC_KEY`].
    pub const SANDBOX_SPEC_DIGEST_KEY: &'static str = "sandboxSpecDigest";

    /// Record the sandbox spec this run executes under, and its digest, on its
    /// session row (`specs/Sandboxing/Sandbox-Spec.md` § Crossing process
    /// boundaries: "the session record stores the spec and its digest"),
    /// through the daemon while one runs. Best-effort like the other records.
    pub async fn record_sandbox_spec(&self, spec: &ah_domain_types::sandbox::SandboxSpec) {
        let text = spec.canonical_json();
        let digest = spec.digest().as_str().to_string();
        let op = SessionOp::RecordSandboxSpec {
            spec: text.clone(),
            digest: digest.clone(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("record the sandbox spec", reply),
            None => self.record_sandbox_spec_text(&text, &digest).await,
        }
    }

    /// [`Self::record_sandbox_spec`] on this process's own database.
    pub(crate) async fn record_sandbox_spec_text(&self, spec: &str, digest: &str) {
        if self.writes_suspended("recording the sandbox spec") {
            return;
        }
        let Ok(spec) = serde_json::from_str::<serde_json::Value>(spec) else {
            Self::complain(format_args!("the sandbox spec to record is not JSON"));
            return;
        };
        let tenant = match self.session_tenant(&self.run_id).await {
            Ok(tenant) => tenant,
            Err(error) => {
                Self::complain(format_args!(
                    "could not resolve the session tenant to record its sandbox spec: {error:#}"
                ));
                return;
            }
        };
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        let Ok(Some(mut record)) = sessions.get(&self.run_id).await else {
            return;
        };
        // Merged into the existing runtime_config, preserving its other keys.
        let mut map: serde_json::Map<String, serde_json::Value> = record
            .runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        map.insert(Self::SANDBOX_SPEC_KEY.to_string(), spec);
        map.insert(
            Self::SANDBOX_SPEC_DIGEST_KEY.to_string(),
            serde_json::Value::String(digest.to_string()),
        );
        record.runtime_config = Some(serde_json::Value::Object(map).to_string());
        if let Err(error) = sessions.update(&record).await {
            self.write_failed("record the sandbox spec", &format_args!("{error:#}"));
        }
    }

    /// [`Self::record_seed_direct`] through the daemon while one runs: a
    /// handle whose daemon performs the writes has no pool of its own, so the
    /// direct write cannot run in it.
    pub async fn record_seed(
        &self,
        seed: &crate::session_seed::SeededFrom,
        affinity: Option<ah_domain_types::SessionAccountAffinity>,
    ) {
        let op = SessionOp::RecordSeed {
            seed: seed.clone(),
            affinity: affinity.clone(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("record the session the run was seeded from", reply),
            None => self.record_seed_direct(seed, affinity).await,
        }
    }

    /// Record that this run's session was seeded from another
    /// (`ah session new --seed-from`, `crate::session_seed`): its row names
    /// the parent as `forkedFrom` (`forked_from_session_id`), keeps the
    /// import record under `seededFrom` in `runtime_config` beside every key
    /// the launch already wrote, and, when `affinity` is given and the row is
    /// not yet bound to an account, starts from the parent's inherited
    /// account affinity, which the launch then re-binds within its own
    /// repository policy. Best-effort like the other row writes: a failure is
    /// reported, never fatal to the launch.
    pub(crate) async fn record_seed_direct(
        &self,
        seed: &crate::session_seed::SeededFrom,
        affinity: Option<ah_domain_types::SessionAccountAffinity>,
    ) {
        if self.writes_suspended("recording the session the run was seeded from") {
            return;
        }
        let tenant = TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        let mut record = match sessions.get(&self.run_id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                Self::complain(format_args!(
                    "the seeded session {} has no row to record its seed on",
                    self.run_id
                ));
                return;
            }
            Err(error) => {
                self.write_failed("read the seeded session's row", &format_args!("{error:#}"));
                return;
            }
        };
        record.forked_from_session_id = Some(seed.parent_session_id.clone());
        let mut runtime = record
            .runtime_config
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        if let (Some(map), Ok(value)) = (runtime.as_object_mut(), serde_json::to_value(seed)) {
            map.insert(
                crate::session_seed::SEEDED_FROM_RUNTIME_KEY.to_string(),
                value,
            );
        }
        record.runtime_config = Some(runtime.to_string());
        let unbound = record.associated_account.is_none();
        if let Err(error) = sessions.update(&record).await {
            self.write_failed(
                "record the session the run was seeded from",
                &format_args!("{error:#}"),
            );
            return;
        }
        if let Some(affinity) = affinity.filter(|_| unbound) {
            if let Err(error) = sessions.record_account_affinity(&self.run_id, &affinity).await {
                self.write_failed(
                    "record the account affinity the seeded session inherits",
                    &format_args!("{error:#}"),
                );
            }
        }
    }

    /// [`Self::record_workspace_direct`] through the daemon while one runs.
    pub async fn record_workspace(&self, record: &WorkspaceRecord) {
        let op = SessionOp::RecordWorkspace(record.clone());
        match self.routed(op).await {
            Some(reply) => Self::settle("record the workspace", reply),
            None => self.record_workspace_direct(record).await,
        }
    }

    /// Record the workspace this run's launch prepared ([`WorkspaceRecord`]:
    /// the resolved provider, where the agent sees the workspace, a bound
    /// clone's path and dataset, the working-copy mode, an AgentHarborFS
    /// branch's id and transport, and the launch's opt-in to continuous
    /// snapshots) onto this run's session row, at workspace-prep time.
    ///
    /// [`Self::register_launch`] writes the row BEFORE the workspace clone
    /// exists, and sets a provider only for a `--branch` launch. So an
    /// `auto`/isolated launch without `--branch` left the row with no provider,
    /// and the REST read path defaulted it to `in_place` — a safe isolated run
    /// (a ZFS clone of `/home` bound over the canonical path) was then
    /// indistinguishable from one editing the host checkout
    /// (`issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org`).
    /// The process that prepares the workspace is the first point the resolved
    /// provider and clone are known, so it merges them into the row's
    /// `runtime_config` `workspace` object here, preserving every other key the
    /// launch already wrote. `in_place` is recorded only for a genuinely
    /// in-place working copy; anything else records its real provider.
    ///
    /// The keys are those of `specs/CLI/README.md` § "Session Workspace
    /// Recording": `snapshotProvider`, `mountPath`, `boundClone`,
    /// `workingCopy`, `branchId`, `transport` and `continuousSnapshots`. The
    /// REST projection reads all but `workingCopy` and `branchId`.
    pub(crate) async fn record_workspace_direct(&self, record: &WorkspaceRecord) {
        if self.writes_suspended("recording the resolved workspace provider") {
            return;
        }
        let tenant = match self.session_tenant(&self.run_id).await {
            Ok(tenant) => tenant,
            Err(error) => {
                Self::complain(format_args!(
                    "could not resolve the session tenant to record its workspace provider: \
                     {error:#}"
                ));
                return;
            }
        };
        let sessions = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        let Ok(Some(mut row)) = sessions.get(&self.run_id).await else {
            return;
        };
        // Merge into the existing runtime_config, preserving its other keys
        // (`unit`, `worker_noun`, the worker list).
        let mut map: serde_json::Map<String, serde_json::Value> = row
            .runtime_config
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let mut workspace = workspace_record_json(record);
        // The opt-in already on the record stands: the REST server records it
        // for a session it creates (`on` when the request names a provider),
        // and the agent it launches is told `--continuous-snapshots off` only
        // to keep the agent's own hook quiet, because the server takes those
        // snapshots (`specs/FS-Snapshots/FS-Snapshots-Overview.md`
        // § "Continuous snapshots are opt-in"). A launcher writes its decision
        // only where the record has none.
        if let Some(existing) = map
            .get("workspace")
            .and_then(|workspace| workspace.get(CONTINUOUS_SNAPSHOTS_KEY))
            .filter(|value| value.as_str().is_some_and(|value| !value.trim().is_empty()))
            .cloned()
        {
            workspace.insert(CONTINUOUS_SNAPSHOTS_KEY.to_string(), existing);
        }
        map.insert(
            "workspace".to_string(),
            serde_json::Value::Object(workspace),
        );
        row.runtime_config = Some(serde_json::Value::Object(map).to_string());
        if let Err(error) = sessions.update(&row).await {
            self.write_failed(
                "record the resolved workspace provider",
                &format_args!("{error:#}"),
            );
        }
    }

    /// Wait at most `wait` for the Git baseline of the launch row this handle
    /// registers (not its reviewer rows); the rest is captured while the agent
    /// runs, and this handle's end of the session finishes it first (`specs/CLI/session.md` § "Launch
    /// wait"). Only for a launch that ends its session through this handle:
    /// one ended by another process would find its baseline still capturing.
    pub fn wait_for_launch_baselines_at_most(&mut self, wait: Duration) {
        self.launch_baseline_wait = Some(wait);
    }

    async fn upsert(&self, record: &SessionRecord, what: &str) {
        if let Err(error) = self.write_session(record, what).await {
            Self::complain(format_args!("{error:#}"));
        }
    }

    /// [`Self::upsert`], failing (with nothing written) only when the store
    /// refuses the row's handle: the name it asks for is held by a live
    /// session ([`ah_local_db::Error::SessionNameHeld`],
    /// `specs/Session-Handles.md` SH-AREQ5). Every other failure is reported
    /// and the registration goes on, as it always has.
    async fn write_session(&self, record: &SessionRecord, what: &str) -> anyhow::Result<()> {
        self.write_session_with(record, what, false).await
    }

    /// [`Self::write_session`]; `launch` is whether the row is the launch's
    /// own, the one row whose Git baseline wait
    /// [`Self::wait_for_launch_baselines_at_most`] bounds.
    async fn write_session_with(
        &self,
        record: &SessionRecord,
        what: &str,
        launch: bool,
    ) -> anyhow::Result<()> {
        if self.writes_suspended(what) {
            return Ok(());
        }
        if let Err(error) = self.db().create_session(record).await {
            match error {
                ah_core::Error::Database(held @ ah_local_db::Error::SessionNameHeld { .. }) => {
                    return Err(held.into());
                }
                error => {
                    self.note_write_error(&format!("{error:#}"));
                    Self::complain(format_args!(
                        "could not register {what} ({}): {error:#}",
                        record.id
                    ));
                    // The row is not there: the Git baseline recorded against
                    // it would only wait for the same lock.
                    if self.writes_suspended("the Git baseline of the unregistered session") {
                        return Ok(());
                    }
                }
            }
        }
        let tenant = match self.session_tenant(&record.id).await {
            Ok(tenant) => tenant,
            Err(error) => {
                Self::complain(format_args!("could not resolve capture tenant: {error:#}"));
                return Ok(());
            }
        };
        if let Some(workspace) = record.workspace_path.as_deref() {
            let store = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
            // The agent starts after this returns. A launch that ends its
            // session through this handle waits only up to the launch wait,
            // so a workspace of hundreds of repositories is captured while
            // its agent runs (#672); every other launch waits for all of it.
            let Some(wait) = self.launch_baseline_wait.filter(|_| launch) else {
                if let Err(error) = ah_rest_server::session_git::record_start(
                    &store,
                    Path::new(workspace),
                    &record.id,
                )
                .await
                {
                    Self::complain(format_args!(
                        "could not record the session's Git baseline: {error:#}"
                    ));
                }
                return Ok(());
            };
            match ah_rest_server::session_git::record_start_for_launch(
                store,
                Path::new(workspace),
                &record.id,
                wait,
            )
            .await
            {
                Ok(None) => {}
                Ok(Some(pending)) => {
                    self.pending_baselines
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(record.id.clone(), pending);
                }
                Err(error) => Self::complain(format_args!(
                    "could not record the session's Git baseline: {error:#}"
                )),
            }
        }
        Ok(())
    }

    /// Refuse a launch's `requested` name, before the launch does anything,
    /// when a live session other than `session_id` (the session whose row the
    /// launch will register) holds it without `--replace` (SH-AREQ5): the
    /// check [`Self::try_register_launch`] makes, made early, so a launch can
    /// refuse before it prepares anything the refusal would have to undo.
    ///
    /// A machine with no session database yet has no session holding any
    /// name, and none is created for the check. One that cannot be opened is
    /// reported and passes, as the registration's own check does.
    pub async fn refuse_a_held_launch_name(
        session_id: &str,
        requested: &RequestedName,
    ) -> anyhow::Result<()> {
        if requested.replace {
            return Ok(());
        }
        match ah_local_db::Database::default_daemon_path() {
            // FHA-M4: a hub keeps no file; its daemon answers the check.
            Ok(path) if path.exists() || hub_reason(&path).is_some() => {}
            _ => return Ok(()),
        }
        let Some(sessions) = Self::open(session_id).await else {
            return Ok(());
        };
        sessions.refuse_a_held_name_for_launch(requested).await
    }

    /// [`Self::refuse_a_held_launch_name`]'s check, through the daemon while
    /// one runs.
    pub(crate) async fn refuse_a_held_name_for_launch(
        &self,
        requested: &RequestedName,
    ) -> anyhow::Result<()> {
        let op = SessionOp::RefuseAHeldName {
            requested: requested.clone(),
        };
        match self.routed(op).await {
            // SH-AREQ5: only a held name refuses the launch. A check that
            // could not be made (a daemon that failed it, or none answering
            // on a hub) is reported and passes, as the direct check's does:
            // the registration and the store check again.
            Some(reply @ SessionWriteReply::NameHeld { .. }) => Self::settle_result(reply),
            Some(SessionWriteReply::Done) => Ok(()),
            Some(other) => {
                warn!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "could not check whether the session's name {} is held: {other:?}",
                    requested.name
                );
                Ok(())
            }
            None => {
                // The scope a launcher's row is claimed in, read from the same
                // keys `run_runtime_config` writes (a launcher's row names no
                // host of its own, so the scope is this host's).
                let mut runtime_config = serde_json::Map::new();
                insert_requested_name(&mut runtime_config, requested);
                self.refuse_a_held_name(
                    &serde_json::Value::Object(runtime_config).to_string(),
                    requested,
                )
                .await
            }
        }
    }

    /// Refuse `requested` when a live session of the scope this launch's
    /// `runtime_config` names already holds it and `--replace` was not given
    /// (`specs/Session-Handles.md` SH-AREQ5), with
    /// [`ah_local_db::Error::SessionNameHeld`], whose message names the
    /// holder and `--replace`.
    ///
    /// The scope is read the way the store reads it when the row is written
    /// ([`ah_local_db::session_handles::HandleRequest::from_runtime_config`]),
    /// so the check and the claim agree on which sessions compete for the
    /// name. A check that cannot be made is reported and passes: the store
    /// applies the same rule again in the row's transaction.
    async fn refuse_a_held_name(
        &self,
        runtime_config: &str,
        requested: &RequestedName,
    ) -> anyhow::Result<()> {
        if requested.replace {
            return Ok(());
        }
        // A launch whose row already exists has started: a detached child
        // re-running its launcher's registration, or a row this session wrote
        // before. Its name is decided by its binding history (the store keeps
        // a superseded session's later writes off the name), and refusing it
        // now would fail a launch that is already running.
        let tenant = TenantContext::default();
        if let Ok(Some(_)) = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant)
            .get(&self.run_id)
            .await
        {
            return Ok(());
        }
        let request =
            ah_local_db::session_handles::HandleRequest::from_runtime_config(Some(runtime_config));
        let holder = match self.db().database().pool().acquire().await {
            Ok(mut conn) => {
                ah_local_db::session_handles::SessionHandles::live_holder(
                    &mut conn,
                    tenant.org_id().as_str(),
                    &self.run_id,
                    &request,
                    &requested.name,
                )
                .await
            }
            Err(error) => Err(error.into()),
        };
        match holder {
            Ok(None) => Ok(()),
            Ok(Some(holder_session_id)) => Err(ah_local_db::Error::SessionNameHeld {
                name: requested.name.to_string(),
                holder_session_id,
            }
            .into()),
            Err(error) => {
                Self::complain(format_args!(
                    "could not check whether session name {} is held; the session database \
                     checks it again as the row is written: {error:#}",
                    requested.name
                ));
                Ok(())
            }
        }
    }

    /// Append the badge attribution events a session's Git finalization
    /// produced (`specs/Public-Telemetry-Badges.md`) to its durable event log,
    /// in the canonical durable form every other session event uses, where
    /// the analytics replay reads them.
    async fn record_badge_attribution(
        &self,
        tenant: &TenantContext,
        session_id: &str,
        events: Vec<ah_rest_api_contract::SessionEvent>,
    ) {
        let log = ah_local_db::SessionEventStore::for_database(
            self.db().database(),
            tenant.org_id().as_str(),
        );
        for event in events {
            let appended = match ah_rest_api_contract::durable_session_event(&event) {
                Ok((kind, payload)) => log
                    .append(session_id, &kind, Some(&payload))
                    .await
                    .map(|_| ())
                    .map_err(anyhow::Error::from),
                Err(error) => Err(error.into()),
            };
            if let Err(error) = appended {
                Self::complain(format_args!(
                    "could not record the session's Git attribution: {error:#}"
                ));
            }
        }
    }

    /// Record the session's Git end (`session_git::record_end`) and its badge
    /// attribution, after finishing a launch baseline this handle stopped
    /// waiting for: the end is diffed against that baseline.
    ///
    /// Both waits share one end bound (`specs/CLI/session.md` SESSEND-AREQ1,
    /// "Bounded exit"): when it runs out, the step still running is
    /// abandoned, what was captured is recorded, the operator is told on
    /// stderr, and the session's end goes on.
    async fn freeze_git_inspection(
        &self,
        tenant: &TenantContext,
        store: &ah_local_db::SessionStore,
        session_id: &str,
    ) {
        use ah_rest_server::session_git;
        let end = session_git::EndDeadline::from_env();
        let started = std::time::Instant::now();
        let pending = self
            .pending_baselines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        if let Some(pending) = pending {
            tracing::info!(
                session_id,
                bound_ms = end.bound().as_millis() as u64,
                "waiting for the session's Git launch baseline before recording its end"
            );
            // The agent has exited; say why the command has not returned yet.
            Self::tell_operator(format_args!(
                "ah: finishing this session's Git baseline before recording its changes \
                 (at most {}; AH_SESSION_END_GIT_TIMEOUT_MS sets the bound)",
                seconds(end.bound())
            ));
            if let Err(error) = pending.finish_by(end).await {
                if session_git::is_abandoned(&error) {
                    Self::tell_operator(format_args!(
                        "ah: stopped waiting for this session's Git baseline after {}; the \
                         session ends without a Git diff",
                        seconds(started.elapsed())
                    ));
                }
                Self::complain(format_args!(
                    "could not record the session's Git baseline: {error:#}"
                ));
            }
        }
        if let Ok(Some(record)) = store.get(session_id).await {
            if let Some(workspace) = record.workspace_path.as_deref() {
                let recording =
                    session_git::record_end_by(store, Path::new(workspace), session_id, end);
                tokio::pin!(recording);
                // A capture that ends quickly says nothing; one that does not
                // says why the command has not returned, and for how long.
                let recorded =
                    match tokio::time::timeout(END_CAPTURE_NOTICE_AFTER, &mut recording).await {
                        Ok(recorded) => recorded,
                        Err(_) => {
                            Self::tell_operator(format_args!(
                                "ah: recording this session's Git changes (at most {} more)",
                                seconds(end.remaining())
                            ));
                            recording.await
                        }
                    };
                match recorded {
                    Ok(recorded) => {
                        if recorded.abandoned > 0 {
                            Self::tell_operator(format_args!(
                                "ah: stopped recording this session's Git changes after {}; {} \
                                 repositories were not captured by then ({}); the others are \
                                 recorded",
                                seconds(started.elapsed()),
                                recorded.abandoned,
                                named_paths(&recorded.abandoned_paths, recorded.abandoned)
                            ));
                        }
                        if recorded.attribution_abandoned {
                            Self::tell_operator(format_args!(
                                "ah: stopped attributing this session's commits after {}; its Git \
                                 changes are recorded",
                                seconds(started.elapsed())
                            ));
                        }
                        self.record_badge_attribution(tenant, session_id, recorded.events).await;
                    }
                    Err(error) => {
                        if session_git::is_abandoned(&error) {
                            Self::tell_operator(format_args!(
                                "ah: stopped recording this session's Git changes after {}",
                                seconds(started.elapsed())
                            ));
                        }
                        Self::complain(format_args!(
                            "could not freeze the session's Git diff: {error:#}"
                        ));
                    }
                }
            }
        }
    }

    /// One line on stderr for the operator at the terminal the session ran
    /// in, while the command has not returned yet.
    fn tell_operator(message: std::fmt::Arguments<'_>) {
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{message}\n"));
    }

    /// [`Self::finish_launch_baseline_direct`] through the daemon while one
    /// runs.
    pub async fn finish_launch_baseline(&self, session_id: &str) {
        let op = SessionOp::FinishLaunchBaseline {
            session_id: session_id.to_string(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("finish the launch baseline", reply),
            None => self.finish_launch_baseline_direct(session_id).await,
        }
    }

    /// For a session whose terminal status someone else wrote (an operator's
    /// `ah session stop`), which this handle therefore leaves as it is: finish
    /// the launch baseline this handle is still capturing, if any, and record
    /// the end against it. The daemon's own attempt at the end found the
    /// baseline still capturing and recorded nothing.
    pub(crate) async fn finish_launch_baseline_direct(&self, session_id: &str) {
        let pending = self
            .pending_baselines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id);
        if !pending {
            return;
        }
        let tenant = match self.session_tenant(session_id).await {
            Ok(tenant) => tenant,
            Err(error) => {
                Self::complain(format_args!("could not resolve session tenant: {error:#}"));
                return;
            }
        };
        let store = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        self.freeze_git_inspection(&tenant, &store, session_id).await;
    }

    async fn set_status(&self, session_id: &str, status: &str, ended: bool) {
        if !ended && self.writes_suspended("a session status update") {
            return;
        }
        let tenant = match self.session_tenant(session_id).await {
            Ok(tenant) => tenant,
            Err(error) => {
                Self::complain(format_args!("could not resolve session tenant: {error:#}"));
                return;
            }
        };
        let store = ah_local_db::SessionStore::new(self.db().database().pool(), &tenant);
        if ended {
            self.freeze_git_inspection(&tenant, &store, session_id).await;
        }
        let ended_at = ended.then(|| chrono::Utc::now().to_rfc3339());
        let mut written = store.update_status(session_id, status, ended_at.as_deref()).await;
        // The terminal write is retried while the lock is the only thing wrong
        // with it ([`TERMINAL_WRITE_ATTEMPTS`]); any other write is skipped.
        for _ in 1..TERMINAL_WRITE_ATTEMPTS {
            let locked = matches!(&written, Err(error)
                if ah_local_db::is_lock_timeout_message(&format!("{error:#}")));
            if !ended || !locked {
                break;
            }
            written = store.update_status(session_id, status, ended_at.as_deref()).await;
        }
        if let Err(error) = written {
            self.write_failed(
                &format!("update the session's status to {status}"),
                &format_args!("{error:#}"),
            );
            return;
        }
        if ended {
            self.reconcile_parent_task(session_id).await;
        }
    }

    /// [`Self::reconcile_parent_task_direct`] through the daemon while one
    /// runs.
    pub async fn reconcile_parent_task(&self, session_id: &str) {
        let op = SessionOp::ReconcileParentTask {
            session_id: session_id.to_string(),
        };
        match self.routed(op).await {
            Some(reply) => Self::settle("settle the parent task", reply),
            None => self.reconcile_parent_task_direct(session_id).await,
        }
    }

    /// Reconcile even when an operator already wrote the terminal session
    /// status, so preserving that status does not leave its task pending.
    pub(crate) async fn reconcile_parent_task_direct(&self, session_id: &str) {
        if let Err(error) = ah_rest_server::executor::reconcile_parent_task_after_session_terminal(
            self.db().database(),
            session_id,
        )
        .await
        {
            Self::complain(format_args!(
                "could not settle task for session {session_id}: {error:#}"
            ));
        }
    }

    /// Say it on stderr as well as in the log.
    ///
    /// A run whose session could not be registered hands back an id that does
    /// not resolve, and a caller must learn that while it still has the command
    /// in front of it rather than from a 404 an hour later.
    ///
    /// Logged first, and written to stderr as well as it can be: stderr may be
    /// a terminal that is gone (a viewer's closed tmux pane, where every write
    /// fails with `EIO`), and a failed write must not panic, which would abort
    /// the run before it settles. `eprintln!` panics on a failed write.
    ///
    /// A message that carries SQLite's "database is locked" gets the cause
    /// named ([`lock_wait_cause`]), so a launch that skipped a write says why on
    /// the terminal and in the log rather than printing a bare SQLite code.
    fn complain(message: std::fmt::Arguments<'_>) {
        let text = message.to_string();
        let cause = lock_wait_cause(&text);
        let text = text + cause.as_deref().unwrap_or_default();
        warn!(component = "ah-cli", operation = "review_session", "{text}");
        let _ =
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("ah review: {text}\n"));
    }

    /// Remember that a write gave up on the database lock, so the writes after
    /// it are skipped ([`Self::writes_suspended`]).
    fn note_write_error(&self, text: &str) {
        if ah_local_db::is_lock_timeout_message(text) {
            if let Ok(mut at) = self.lock_timed_out_at.lock() {
                *at = Some(std::time::Instant::now());
            }
        }
    }

    /// Whether a write that is not the run's end should be skipped because an
    /// earlier one already waited out its bound on the database lock. A run's
    /// terminal writes ([`Self::set_status`] with `ended`, `finish_run`,
    /// `stop_run`) are never skipped: by then the lock is usually free, and the
    /// row left `running` is what the daemon's sweep has to clean up.
    fn writes_suspended(&self, what: &str) -> bool {
        let suspended = self
            .lock_timed_out_at
            .lock()
            .ok()
            .and_then(|at| *at)
            .is_some_and(|at| at.elapsed() < WRITE_SUSPENSION);
        if suspended {
            debug!(
                component = "ah-cli",
                operation = "review_session",
                run_id = %self.run_id,
                "skipping {what}: an earlier write gave up on the database lock"
            );
        }
        suspended
    }

    /// A launch write that failed and was skipped: logged, as before, and also
    /// said on the terminal when the cause is the daemon database's write lock,
    /// which is the one failure a user can act on (a long-running `ah` process
    /// holds it) and the one that used to look like a hang.
    fn write_failed(&self, what: &str, error: &dyn std::fmt::Display) {
        let text = error.to_string();
        self.note_write_error(&text);
        if lock_wait_cause(&text).is_some() {
            Self::complain(format_args!("could not {what}: {text}"));
            return;
        }
        warn!(
            component = "ah-cli",
            operation = "review_session",
            run_id = %self.run_id,
            "could not {what}: {text}"
        );
    }
}

/// The cause to append to a message about a skipped launch write when the write
/// failed on SQLite's lock: the daemon database's one writer was held by another
/// process for the whole bound the launch gave its handle
/// ([`LAUNCH_DATABASE_LOCK_WAIT`], applied to the handle's `busy_timeout` by the
/// bounded open). `None` for every other failure.
fn lock_wait_cause(message: &str) -> Option<String> {
    ah_local_db::is_lock_timeout_message(message).then(|| {
        format!(
            " (cause: the daemon database, daemon.sqlite, stayed write-locked by another \
             process for the launch's {}s bound; this write was skipped and the launch goes on. \
             Another long-running `ah` process or the daemon holds the lock)",
            launch_database_lock_wait().as_secs()
        )
    })
}

/// The `sessions` status string for a terminal outcome.
///
/// Mirrors `TerminalOutcome::from_status`, so a status this writes is one that
/// reads back as the same outcome. `stopped` rather than `cancelled` for a
/// cancelled run would lose nothing on the round trip, but `cancelled` is the
/// honest word and the REST contract has it.
#[must_use]
pub fn session_status_for(outcome: TerminalOutcome) -> &'static str {
    match outcome {
        TerminalOutcome::Succeeded => "completed",
        TerminalOutcome::Failed => "failed",
        TerminalOutcome::Cancelled => "cancelled",
        // The dormant ends, which `from_status` reads back as themselves
        // (decision 3).
        TerminalOutcome::Stopped => "stopped",
        TerminalOutcome::Interrupted => "interrupted",
    }
}

/// The run's `runtime_config` column: what kind of work it is, what its
/// workers are called, and which ones it registered with.
///
/// Built as a map rather than written with `json!` so the worker list's key is
/// the run's own `worker_noun` — `reviewers` for a review, which is byte for
/// byte what this column has always held, and `workers` for a run with no
/// fan-out of its own.
/// Extract the dataset/subvolume identifier of the clone a provider bound,
/// from its opaque cleanup token, for the session row's bound-clone record.
///
/// Pure (no provider, no filesystem), so it is unit-tested directly. Returns
/// `None` for an in-place token (`zfs:inplace:…`, `btrfs:inplace:…`) or any
/// token whose clone target cannot be parsed — the caller then records the run
/// with no bound clone. For ZFS it reuses the provider's own tested token
/// parser, whose first target is the clone dataset.
pub(crate) fn clone_dataset_from_cleanup_token(token: &str) -> Option<String> {
    if token.starts_with("zfs:") {
        return ah_fs_snapshots::zfs_cleanup_targets(token)
            .ok()
            .and_then(|targets| targets.into_iter().next())
            .filter(|dataset| !dataset.is_empty());
    }
    for prefix in ["btrfs:branch:", "btrfs:cow:", "btrfs:reuse:"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

/// The transport an AgentHarborFS branch was made through, the `transport` a
/// launch records in the workspace's provider metadata (`specs/CLI/README.md`
/// § "Session Workspace Recording"): `fuse` (FUSE-T on macOS included),
/// `fskit`, `winfsp` or `interpose`. Every AgentHarborFS workspace gets one,
/// so the REST server's per-event snapshots can always tell a direct launch's
/// branch apart (`ah_rest_server::auto_snapshot::session_snapshot_provider`).
///
/// The transport is chosen by `ah branch create`, which the launch runs; what
/// it hands back that says which one it took is the shape of the branch's
/// cleanup token (`ah_fs_snapshots`' `agentharborfs:interpose…` tokens for an
/// interpose branch, `agentharborfs:fuse:` for a branch of the daemon's
/// kernel-transport mount: FUSE, FUSE-T on macOS, WinFsp on Windows; an FSKit
/// session's token is an opaque id, which on macOS no other transport uses).
/// Where the token cannot say (none was handed back), the launch's own
/// selector decides (`selector`, its `--fs-snapshots` or the configured one:
/// `agentharborfs-fskit`, `agentharborfs-interpose`,
/// `agentharborfs-fuse`/`-winfsp`), and a bare `agentharborfs` the
/// platform's default (FSKit on macOS, WinFsp on Windows, FUSE elsewhere).
/// `os` is `std::env::consts::OS`, injected so every platform's rule is
/// unit-tested here.
///
/// Known limit, accepted for TUI Workspace Tools M2: on macOS every opaque
/// token reads as `fskit`, but an FSKit session is not the only one with an
/// opaque token. A branch made from a snapshot of an interpose session gets
/// one from `generate_unique_id` (`ah_fs_snapshots`'
/// `AgentHarborFsProvider::branch_from_snapshot`), so that branch is labelled
/// `fskit`. The fix is for `ah branch create` to report the transport it
/// used (issues/2026-12-01-ah-branch-create-does-not-report-the-agentharborfs-transport-it-used-so-a-branch-of-an-interpose-snapshot-reads-as-fskit.org).
pub(crate) fn agentharborfs_transport(
    selector: crate::tui::FsSnapshotsType,
    cleanup_token: &str,
    os: &str,
) -> &'static str {
    use crate::tui::FsSnapshotsType;
    let kernel = if os == "windows" { "winfsp" } else { "fuse" };
    let token = cleanup_token.trim();
    if token.starts_with("agentharborfs:interpose") {
        // `agentharborfs:interpose:` and Windows' `agentharborfs:interpose-direct:`.
        return "interpose";
    }
    if token.starts_with("agentharborfs:fuse:") {
        return kernel;
    }
    if os == "macos" && !token.is_empty() {
        return "fskit";
    }
    match selector {
        FsSnapshotsType::AgentHarborFsInterpose => "interpose",
        FsSnapshotsType::AgentHarborFsFskit => "fskit",
        FsSnapshotsType::AgentHarborFsFuse => kernel,
        _ => match os {
            "macos" => "fskit",
            _ => kernel,
        },
    }
}

/// Whether a launch binds an AgentHarborFS branch made through `transport`
/// ([`agentharborfs_transport`]) over the source path, as it binds a ZFS or
/// Btrfs clone, on `os` (`std::env::consts::OS`, injected so every
/// platform's rule is unit-tested here).
///
/// Only on Linux, and only a branch of the kernel transport's mount (`fuse`):
/// that branch is an ordinary directory at another path, which the
/// path-preserving view binds over the repository
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md`, "Adaptations vs the legacy
/// plan"; `specs/CLI/snapshot.md` § `ah branch exec`, "Working directory and
/// path preservation"). An interpose branch is already seen at the source
/// path by the processes bound to it, and off Linux there is no mount
/// namespace to bind in (FSKit, WinFsp, FUSE-T on macOS): the agent runs in
/// the branch directory.
pub(crate) fn agentharborfs_branch_is_bound_over_source(transport: &str, os: &str) -> bool {
    os == "linux" && transport == "fuse"
}

/// The workspace record's key for the session's opt-in to continuous snapshots.
const CONTINUOUS_SNAPSHOTS_KEY: &str = "continuousSnapshots";

/// The `workspace` object [`RunSessions::record_workspace_direct`] writes for
/// `record`, in the shape `parse_persisted_runtime_config` reads back as the
/// REST session's `WorkspaceInfo`.
fn workspace_record_json(record: &WorkspaceRecord) -> serde_json::Map<String, serde_json::Value> {
    let mut workspace = serde_json::Map::new();
    workspace.insert(
        "snapshotProvider".to_string(),
        serde_json::Value::String(record.provider.clone()),
    );
    workspace.insert(
        "mountPath".to_string(),
        serde_json::Value::String(record.mount_path.to_string_lossy().into_owned()),
    );
    if let Some((clone_path, dataset)) = &record.bound_clone {
        workspace.insert(
            "boundClone".to_string(),
            serde_json::json!({
                "clonePath": clone_path.to_string_lossy(),
                "dataset": dataset,
            }),
        );
    }
    let optional = [
        ("workingCopy", record.working_copy.as_deref()),
        ("branchId", record.branch_id.as_deref()),
        ("transport", record.transport.as_deref()),
        (
            CONTINUOUS_SNAPSHOTS_KEY,
            record
                .continuous_snapshots
                .map(ah_rest_api_contract::ContinuousSnapshots::as_str),
        ),
    ];
    for (key, value) in optional {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            workspace.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
    }
    workspace
}

/// Write a launch's `--name` and `--replace` into its row's runtime
/// configuration, where `ah_local_db::session_handles::HandleRequest::
/// from_runtime_config` reads them back when the row is inserted.
fn insert_requested_name(
    map: &mut serde_json::Map<String, serde_json::Value>,
    requested: &RequestedName,
) {
    map.insert(
        ah_local_db::session_handles::RUNTIME_CONFIG_NAME_KEY.to_string(),
        serde_json::Value::String(requested.name.to_string()),
    );
    if requested.replace {
        map.insert(
            ah_local_db::session_handles::RUNTIME_CONFIG_REPLACE_KEY.to_string(),
            serde_json::Value::Bool(true),
        );
    }
}

fn run_runtime_config(descriptor: &LaunchRunDescriptor<'_>) -> String {
    let mut map = serde_json::Map::new();
    map.insert(
        "unit".to_string(),
        serde_json::Value::String(descriptor.unit.to_string()),
    );
    map.insert(
        "worker_noun".to_string(),
        serde_json::Value::String(descriptor.worker_noun.to_string()),
    );
    map.insert(
        descriptor.worker_noun.to_string(),
        serde_json::Value::Array(
            descriptor
                .workers
                .iter()
                .map(|worker| serde_json::Value::String(worker.clone()))
                .collect(),
        ),
    );
    if let Some(description) = descriptor.description {
        map.insert(
            "description".to_string(),
            serde_json::Value::String(description.to_string()),
        );
    }
    if let Some(requested) = descriptor.name {
        insert_requested_name(&mut map, requested);
    }
    if let Some(manager) = descriptor.manager {
        // Under the key a task's Manager settings are persisted under, so the
        // server reads it back and the evaluation scheduler enforces it the
        // same way (`specs/Manager-Agent.md` FM-AREQ8).
        if let Ok(value) = serde_json::to_value(manager) {
            map.insert(
                ah_rest_server::models::PERSISTED_MANAGER_REQUEST_KEY.to_string(),
                value,
            );
        }
    }
    if let Some(provider) = descriptor.workspace_provider {
        // The shape `parse_persisted_runtime_config` reads back as the REST
        // session's `WorkspaceInfo` (`snapshotProvider`, `mountPath`), with
        // the launch's opt-in to continuous snapshots.
        let record = WorkspaceRecord {
            continuous_snapshots: descriptor.continuous_snapshots,
            ..WorkspaceRecord::new(provider, descriptor.workspace_path)
        };
        map.insert(
            "workspace".to_string(),
            serde_json::Value::Object(workspace_record_json(&record)),
        );
    }
    serde_json::Value::Object(map).to_string()
}

/// Capture launch-time VCS identity; later working-copy changes must not
/// rewrite the historical session's branch or commit.
async fn launch_vcs(workspace: &std::path::Path) -> ah_rest_api_contract::VcsInfo {
    async fn field(workspace: &std::path::Path, args: &[&str]) -> Option<String> {
        let mut command = tokio::process::Command::new("git");
        let output = command.arg("-C").arg(workspace).args(args).kill_on_drop(true).output();
        let output = tokio::time::timeout(std::time::Duration::from_secs(5), output)
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let value = String::from_utf8(output.stdout).ok()?.trim().to_string();
        (!value.is_empty()).then_some(value)
    }
    let (repo_url, branch, commit) = tokio::join!(
        field(workspace, &["remote", "get-url", "origin"]),
        field(workspace, &["symbolic-ref", "--short", "HEAD"]),
        field(workspace, &["rev-parse", "--verify", "HEAD"]),
    );
    ah_rest_api_contract::VcsInfo {
        repo_url: repo_url.and_then(|value| ah_rest_api_contract::redact_remote_url(&value)),
        branch,
        commit,
    }
}

/// The prompt the run's task row carries: substrate-authored, naming the scope
/// and the reviewers, never quoting the material under review.
fn review_task_prompt(summary: &str, reviewers: &[String]) -> String {
    let scope = summary.lines().next().unwrap_or(summary).trim();
    format!("ah review: {scope} ({} reviewers)", reviewers.len())
}

fn agent_config_json(agent: AgentSoftware) -> Option<String> {
    serde_json::to_string(&AgentChoice {
        agent: AgentSoftwareBuild {
            software: agent,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    })
    .ok()
}

/// Every field a review session does not use, so the two constructors above
/// state only what they mean.
pub(crate) fn blank_record(id: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: STATUS_RUNNING.to_string(),
        log_path: None,
        workspace_path: None,
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        // Detached BY CONSTRUCTION, said through the shared type rather than as
        // a bare `None`: a blank record is one nothing spawned, and the two
        // facts "no parent" and "nobody filled this in" must not be spelled the
        // same way.
        parent_session_ids: SpawnParentage::Detached.encode(),
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// How long a detached launcher waits before deciding its child is alive.
///
/// Small enough that "returns promptly" stays true, long enough that a child
/// which cannot even exec — a missing binary, a bad interpreter, an immediate
/// argument refusal — has already exited by the time the launcher looks. Beyond
/// this window the child owns its own terminal state and reports it through the
/// run's report and `session.finished`.
pub const DETACHED_CHILD_GRACE: Duration = Duration::from_millis(250);

/// The pool a handle writes on when no daemon performs its writes: at most two
/// connections (the held-name check holds one while it reads on another), none
/// kept while idle, so a wrapper that needed the file once does not hold it
/// for the rest of its life (RA-M1b S2).
async fn open_direct_pool(path: &Path) -> Result<DatabaseManager, String> {
    let url = format!("sqlite:{}", path.display());
    let config = ah_local_db::PoolConfig {
        min_connections: 0,
        max_connections: 2,
        idle_timeout: Some(5),
        ..ah_local_db::PoolConfig::default()
    };
    // Bounded: the run goes on without its row rather than wait on another
    // process's migration (`launch_database_lock_wait`).
    ah_local_db::Database::open_with_migration_lock_wait(
        &url,
        &config,
        ah_local_db::MigrationLockWait::AtMost(launch_database_lock_wait()),
    )
    .await
    .map(DatabaseManager::with_database)
    .map_err(|error| format!("{error:#}"))
}

/// The catalog workspaces (`ws_<ULID>`) that enrolled the checkout `dir` is
/// in, as this host's catalog (`database`, organization `org`) records them:
/// the identity of
/// every `.ah-workspace` marker at `dir` or above it
/// (`specs/Workspace-Repositories.md` § "Identity") whose enrollment is in
/// force here (enrolled or provisional), nearest first, each once.
///
/// The marker is how a checkout names the workspace that enrolled it; it is
/// what `ah task` and `ah exec` already send the local daemon as a launch's
/// workspace (`crate::workspace_enrollment::enrolled_workspace_id`). That
/// reads only the nearest marker. This reads every one above it too, because
/// a checkout that is a member of an enrolled multi-repository workspace and
/// is itself enrolled is a checkout two workspaces enrolled, and the caller
/// must see both. A marker that names no identity, or one this host has no
/// record of in force, enrolled nothing here.
pub async fn enrolling_catalog_workspaces(
    database: &ah_local_db::Database,
    org: &str,
    dir: &Path,
) -> anyhow::Result<Vec<String>> {
    use ah_core::workspace::{DetectionMethod, WorkspaceIdKind, detect_workspace};
    let mut enrolled: Vec<String> = Vec::new();
    let mut cursor = Some(dir.to_path_buf());
    while let Some(at) = cursor.take() {
        let Some(workspace) = detect_workspace(&at) else {
            break;
        };
        if workspace.detection_method != DetectionMethod::ExplicitMarker {
            break;
        }
        if workspace.id_kind == WorkspaceIdKind::Enrolled && !enrolled.contains(&workspace.id) {
            let mut tx = database.begin_tenant_tx(org).await?;
            let record =
                ah_local_db::WorkspaceCatalog::get(tx.as_mut(), org, &workspace.id).await?;
            tx.commit().await?;
            if record.is_some_and(|record| record.enrollment.state.is_active()) {
                enrolled.push(workspace.id.clone());
            }
        }
        // The next marker is above this workspace's root; `detect_workspace`
        // stops at the filesystem root, the home and the temporary directory.
        cursor = workspace.root.parent().map(Path::to_path_buf);
    }
    Ok(enrolled)
}

impl From<&LaunchRunDescriptor<'_>> for LaunchWire {
    fn from(descriptor: &LaunchRunDescriptor<'_>) -> Self {
        Self {
            unit: descriptor.unit.to_string(),
            role: descriptor.role.to_string(),
            worker_noun: descriptor.worker_noun.to_string(),
            prompt: descriptor.prompt.clone(),
            workspace_path: descriptor.workspace_path.to_path_buf(),
            workspace_provider: descriptor.workspace_provider.map(str::to_string),
            continuous_snapshots: descriptor.continuous_snapshots,
            agent: descriptor.agent,
            workers: descriptor.workers.to_vec(),
            priority: descriptor.priority,
            origin_front_end: descriptor.origin_front_end.clone(),
            description: descriptor.description.map(str::to_string),
            name: descriptor.name.cloned(),
            manager: descriptor.manager.cloned(),
        }
    }
}

impl RunSessions {
    /// A handle over `db` (or over nothing, while a daemon performs the
    /// writes: `route`).
    fn with_parts(
        db: Option<DatabaseManager>,
        path: &Path,
        run_id: &str,
        route: Option<SessionWriteRoute>,
    ) -> Self {
        Self {
            db: tokio::sync::OnceCell::new_with(db),
            route,
            database_path: path.to_path_buf(),
            run_id: run_id.to_string(),
            reviewers: std::sync::Mutex::new(Vec::new()),
            lock_timed_out_at: std::sync::Mutex::new(None),
            pending_baselines: std::sync::Mutex::default(),
            launch_baseline_wait: None,
            on_hub: None,
            hub_queue: std::sync::Arc::default(),
            daemon_only: false,
        }
    }

    /// A handle for one session's registry operations
    /// ([`crate::session_write::RegistryOp`]) where the file holds no registry:
    /// a hub whose state is in PostgreSQL, or where the queue-location marker
    /// cannot be used ([`hub_reason`]). Every operation goes to the daemon; one
    /// that fails fast fails at once when none answers, and a blind record
    /// queues ([`Self::queue_on_hub`]). `None` on a SQLite host, whose callers
    /// read and write the file as before (`specs/Auto-Daemonization.md` §
    /// "Work that runs once per host").
    pub(crate) fn registry_handle(database: &Path, session_id: &str) -> Option<Self> {
        Self::registry_handle_with(
            database,
            session_id,
            SessionWriteRoute::for_database(database),
        )
    }

    /// [`Self::registry_handle`] through `route`.
    pub(crate) fn registry_handle_with(
        database: &Path,
        session_id: &str,
        route: SessionWriteRoute,
    ) -> Option<Self> {
        let why = hub_reason(database)?;
        Some(Self::with_parts(None, database, session_id, Some(route)).on_hub(why))
    }

    /// Have the daemon perform a registry operation (a handle from
    /// [`Self::registry_handle`]).
    pub(crate) async fn registry(&self, op: crate::session_write::RegistryOp) -> RegistryAnswer {
        match self.routed(SessionOp::Registry(op)).await {
            Some(reply) => RegistryAnswer::of_reply(reply),
            None => RegistryAnswer::Failed("no daemon answered".to_string()),
        }
    }

    /// This handle on a hub: see [`OnHub`].
    fn on_hub(mut self, why: String) -> Self {
        self.on_hub = Some(OnHub {
            why,
            deadline: HUB_WRITE_DEADLINE,
        });
        self
    }

    /// How long this handle retries a write on a hub (tests: shorter).
    #[cfg(test)]
    pub(crate) fn with_hub_deadline(mut self, deadline: Duration) -> Self {
        if let Some(on_hub) = self.on_hub.as_mut() {
            on_hub.deadline = deadline;
        }
        self
    }

    /// A handle on run `run_id` that writes only through the daemon `route`
    /// names, for a session that must be one the daemon's server holds: the
    /// session a connector launch registered with the daemon
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", "How the launch asks, and how long the session lives"). A
    /// write no daemon performs is reported and left to the daemon, whose
    /// startup sweep settles a `running` row whose launcher is gone; this
    /// handle never opens the file.
    pub(crate) fn through_daemon_only(route: SessionWriteRoute, run_id: &str) -> Self {
        let path = route.database().to_path_buf();
        let mut sessions = Self::with_parts(None, &path, run_id, Some(route));
        sessions.daemon_only = true;
        sessions
    }

    /// The daemon's own copy of a run: `db` is the daemon's pool and nothing
    /// is routed (the daemon is the file's writer).
    pub(crate) fn from_manager(db: DatabaseManager, path: &Path, run_id: &str) -> Self {
        Self::with_parts(Some(db), path, run_id, None)
    }

    /// Whether a launch's Git baseline is still being captured for a session
    /// of this run, which the daemon must keep the run's state for.
    pub(crate) fn has_pending_baselines(&self) -> bool {
        !self
            .pending_baselines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// The pool this handle writes on. Present whenever a `_direct` method
    /// runs: [`Self::routed`] opens it before it says "do it yourself", and a
    /// handle built over a database has it from the start.
    fn db(&self) -> &DatabaseManager {
        self.db.get().expect("a direct write runs only after `routed` opened the pool")
    }

    /// [`Self::routed`] on a hub ([`OnHub`]): never the file, and never a wait
    /// on the caller's path. The daemon is asked once. When it does not
    /// perform the request, a query fails at once and a write joins this
    /// handle's queue ([`Self::queue_on_hub`]). While writes are queued, every
    /// later write queues behind them without asking the daemon first, so
    /// none overtakes another (an owner pid before the row that holds it).
    /// Once the queue has emptied, the handle asks the daemon directly again.
    async fn routed_on_hub(
        &self,
        on_hub: &OnHub,
        route: &SessionWriteRoute,
        reviewers: Vec<String>,
        wait: Option<u64>,
        op: SessionOp,
    ) -> HubAnswer {
        let queued = self.hub_queue.lock().map(|queue| queue.is_some()).unwrap_or(false);
        if !queued || is_query(&op) {
            match route.call(&self.run_id, &reviewers, wait, op.clone()).await {
                Ok(SessionWriteReply::Unsupported { .. }) | Err(_) => {}
                Ok(reply) => return HubAnswer::Reply(reply),
            }
        }
        if is_query(&op) {
            return HubAnswer::NotAccepted(format!("no daemon answers, and {}", on_hub.why));
        }
        match self.queue_on_hub(on_hub, route, reviewers, wait, op) {
            Ok(()) => HubAnswer::Queued,
            Err(message) => HubAnswer::NotAccepted(message),
        }
    }

    /// Queue `op` behind this handle's earlier writes on a hub with no daemon
    /// answering (`specs/Auto-Daemonization.md` § "Work that runs once per
    /// host"). The first write starts one background task that performs the
    /// writes in order when the daemon answers, each within its own deadline
    /// from when it was queued. A write past its deadline is dropped with a
    /// warning. When the queue has emptied, the task clears it, so the handle
    /// asks the daemon directly again, and the next write that the daemon does
    /// not take starts a new one. Writes still queued when this process exits
    /// first (a `--detach` launcher) are dropped with it, which the warning
    /// given when the first is queued says.
    ///
    /// # Errors
    ///
    /// The write was not accepted (the queue's lock is poisoned): it is
    /// answered as failed, never as done.
    fn queue_on_hub(
        &self,
        on_hub: &OnHub,
        route: &SessionWriteRoute,
        reviewers: Vec<String>,
        wait: Option<u64>,
        op: SessionOp,
    ) -> Result<(), String> {
        let mut queue = self
            .hub_queue
            .lock()
            .map_err(|_| "this handle's queue of registry writes is unusable".to_string())?;
        let sender = queue.get_or_insert_with(|| {
            if !HUB_WAIT_SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                warn!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "no daemon performs the session registry's writes, and {}; they are queued \
                     in order and performed when the daemon answers, each within {:?}, and \
                     dropped if this process exits first",
                    on_hub.why,
                    on_hub.deadline
                );
            }
            let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<QueuedWrite>();
            tokio::spawn(Self::perform_queue(
                receiver,
                std::sync::Arc::clone(&self.hub_queue),
                on_hub.clone(),
                route.clone(),
                self.run_id.clone(),
            ));
            sender
        });
        sender
            .send(QueuedWrite {
                op,
                reviewers,
                wait,
                enqueued_at: std::time::Instant::now(),
            })
            .map_err(|_| "this handle's queue of registry writes has ended".to_string())
    }

    /// The task behind [`Self::queue_on_hub`]: perform `receiver`'s writes in
    /// order, each until its own deadline, and clear `shared` once none is
    /// left, under the lock a sender holds while it sends, so no write is
    /// queued to a task that has ended.
    async fn perform_queue(
        mut receiver: tokio::sync::mpsc::UnboundedReceiver<QueuedWrite>,
        shared: std::sync::Arc<
            std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<QueuedWrite>>>,
        >,
        on_hub: OnHub,
        route: SessionWriteRoute,
        run_id: String,
    ) {
        loop {
            let write = match receiver.try_recv() {
                Ok(write) => write,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    let mut queue = shared.lock().unwrap_or_else(|poison| poison.into_inner());
                    match receiver.try_recv() {
                        Ok(write) => {
                            drop(queue);
                            write
                        }
                        Err(_) => {
                            *queue = None;
                            return;
                        }
                    }
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return,
            };
            let deadline_at = write.enqueued_at + on_hub.deadline;
            match on_hub
                .retry_until(
                    &route,
                    &run_id,
                    &write.reviewers,
                    write.wait,
                    write.op,
                    deadline_at,
                )
                .await
            {
                Ok(SessionWriteReply::Done) => {}
                Ok(SessionWriteReply::NameHeld {
                    name,
                    holder_session_id,
                }) => warn!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    session_id = %run_id,
                    "the session's name {name} is held by session {holder_session_id}, so the \
                     queued registration was refused and the session has no row"
                ),
                Ok(reply) => warn!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    session_id = %run_id,
                    "a queued session-registry write was not performed: {reply:?}"
                ),
                Err(why) => warn!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    session_id = %run_id,
                    "a queued session-registry write was dropped: {why}"
                ),
            }
        }
    }

    /// Try to have the daemon perform `op`. `Some(reply)`: the daemon did, or
    /// the file cannot be opened here either (a failure, which the caller
    /// reports as the direct path always did). `None`: no daemon performs it
    /// and the pool is open, so the caller writes the file itself.
    async fn routed(&self, op: SessionOp) -> Option<SessionWriteReply> {
        if let Some(route) = &self.route {
            let reviewers = self.reviewers.lock().map(|known| (*known).clone()).unwrap_or_default();
            let wait = self
                .launch_baseline_wait
                .map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
            if let Some(on_hub) = &self.on_hub {
                return Some(
                    self.routed_on_hub(on_hub, route, reviewers, wait, op).await.into_reply(),
                );
            }
            let first = route.call(&self.run_id, &reviewers, wait, op.clone()).await;
            match first {
                Ok(SessionWriteReply::Unsupported { message }) => debug!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "the daemon declined the registry write ({message}); writing it directly"
                ),
                Ok(reply) => return Some(reply),
                Err(Unavailable(reason)) if self.daemon_only => {
                    return Some(SessionWriteReply::Failed {
                        message: format!(
                            "no daemon answered ({reason}); the row of session {} is left to \
                             the daemon's startup sweep",
                            self.run_id
                        ),
                    });
                }
                Err(Unavailable(reason)) => debug!(
                    component = "ah-cli",
                    operation = "run_sessions",
                    "the daemon is unavailable for the registry write ({reason}); writing it \
                     directly"
                ),
            }
        }
        if self.daemon_only {
            return Some(SessionWriteReply::Failed {
                message: format!(
                    "the daemon declined the write; the row of session {} is left to the \
                     daemon's startup sweep",
                    self.run_id
                ),
            });
        }
        match self.db.get_or_try_init(|| open_direct_pool(&self.database_path)).await {
            Ok(_) => None,
            Err(message) => Some(SessionWriteReply::Failed {
                message: format!(
                    "could not open the session database at {}: {message}",
                    self.database_path.display()
                ),
            }),
        }
    }

    /// Report a reply to an operation that returns nothing, as the direct path
    /// reports its own failures.
    fn settle(what: &str, reply: SessionWriteReply) {
        match reply {
            SessionWriteReply::Done => {}
            SessionWriteReply::Failed { message } | SessionWriteReply::Unsupported { message } => {
                Self::complain(format_args!("could not {what}: {message}"));
            }
            SessionWriteReply::NameHeld {
                name,
                holder_session_id,
            } => Self::complain(format_args!(
                "could not {what}: session name {name} is held by {holder_session_id}"
            )),
            other => debug!(
                component = "ah-cli",
                operation = "run_sessions",
                "unexpected reply to {what}: {other:?}"
            ),
        }
    }

    /// A reply to an operation that returns a `Result`.
    fn settle_result(reply: SessionWriteReply) -> anyhow::Result<()> {
        match reply {
            SessionWriteReply::Done => Ok(()),
            SessionWriteReply::NameHeld {
                name,
                holder_session_id,
            } => Err(ah_local_db::Error::SessionNameHeld {
                name,
                holder_session_id,
            }
            .into()),
            SessionWriteReply::Failed { message } | SessionWriteReply::Unsupported { message } => {
                Err(anyhow::anyhow!(message))
            }
            other => Err(anyhow::anyhow!("the daemon answered with {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    /// The abandoned-repositories message names the first few and counts the
    /// rest; the workspace root's own repository reads as `.`.
    #[test]
    fn named_paths_names_the_first_repositories_and_counts_the_rest() {
        let named = [
            std::path::PathBuf::new(),
            std::path::PathBuf::from("ws/nixpkgs"),
        ];
        assert_eq!(named_paths(&named, 2), "., ws/nixpkgs");
        assert_eq!(named_paths(&named, 7), "., ws/nixpkgs and 5 more");
    }

    /// Set in the child [`a_complaint_to_a_hung_up_terminal_does_not_panic`]
    /// re-runs itself as, whose stderr is the hung-up terminal.
    #[cfg(unix)]
    const HUNG_UP_STDERR_CHILD: &str = "AH_TEST_COMPLAIN_TO_HUNG_UP_STDERR";

    /// A run settled after its terminal went away (the tmux pane was closed,
    /// so every write to it fails with `EIO`) complains without panicking:
    /// a panic aborts a release build, and the run is left unsettled with
    /// its message on the terminal that is gone. Seen on a pin-13 viewer
    /// whose pane was closed mid-run (nixos-ci-bare-004, 2026-11-07).
    ///
    /// The test re-runs itself in a child whose stderr is a terminal whose
    /// other end has been closed: the hang-up a closed pane leaves behind,
    /// with no tmux needed.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_complaint_to_a_hung_up_terminal_does_not_panic() {
        if std::env::var_os(HUNG_UP_STDERR_CHILD).is_some() {
            RunSessions::complain(format_args!("could not update the session's status"));
            return;
        }
        let pty = nix::pty::openpty(None, None).expect("a pseudo-terminal");
        // The terminal's other end closed: what tmux leaves when it closes a
        // pane.
        drop(pty.master);
        let mut probe = std::fs::File::from(pty.slave.try_clone().unwrap());
        assert_eq!(
            std::io::Write::write(&mut probe, b"x").unwrap_err().raw_os_error(),
            Some(libc::EIO),
            "a write to the hung-up terminal fails as a closed pane's does"
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "run_sessions::tests::a_complaint_to_a_hung_up_terminal_does_not_panic",
                "--test-threads=1",
                // Uncaptured, so the complaint is written to the child's stderr.
                "--nocapture",
            ])
            .env(HUNG_UP_STDERR_CHILD, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(pty.slave))
            .reliable_output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{}: {stdout}", child.status);
        assert!(
            stdout.contains("1 passed"),
            "the child ran the complaint: {stdout}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn selected_model_metadata_survives_database_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let log = std::env::temp_dir().join(format!(
            "selected-model-metadata-{}.log",
            uuid::Uuid::new_v4()
        ));
        let path = directory.path().join("daemon.sqlite");
        let run_id = "selected-model-metadata";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("model test", directory.path(), AgentSoftware::Acp, &[]).await;
        let tenant = TenantContext::default();
        ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant)
            .update_selected_model(run_id, "explicit-account-model")
            .await
            .unwrap();
        let db =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .unwrap();
        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::new(db.pool(), &tenant);
        let row = store.get(run_id).await.unwrap().unwrap();
        std::fs::write(&log, row.agent_config.as_deref().unwrap()).unwrap();
        let choice: AgentChoice =
            serde_json::from_str(row.agent_config.as_deref().unwrap()).unwrap();
        assert_eq!(choice.model, "explicit-account-model", "{}", log.display());
        assert_eq!(choice.agent.software, AgentSoftware::Acp);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_metadata_records_git_origin_branch_and_commit() {
        let log_path = std::env::temp_dir().join(format!(
            "launch_metadata_records_git_origin_branch_and_commit-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            "Running launch_metadata_records_git_origin_branch_and_commit\n",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        for args in [
            vec!["init", "--initial-branch=activity-test"],
            vec![
                "remote",
                "add",
                "origin",
                "https://user:secret-token@example.invalid/project.git",
            ],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        ] {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .reliable_output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let vcs = launch_vcs(repo).await;
        assert_eq!(
            vcs.repo_url.as_deref(),
            Some("https://example.invalid/project.git")
        );
        for (remote, expected) in [
            (
                "https://user:p%40ss@example.invalid/repo?token=secret#secret",
                Some("https://example.invalid/repo"),
            ),
            (
                "ssh://user:secret@example.invalid/repo",
                Some("ssh://example.invalid/repo"),
            ),
            (
                "git@example.invalid:repo.git",
                Some("git@example.invalid:repo.git"),
            ),
            ("https://user:secret@/repo", None),
        ] {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(["remote", "set-url", "origin", remote])
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(launch_vcs(repo).await.repo_url.as_deref(), expected);
            let legacy = ah_rest_api_contract::VcsInfo {
                repo_url: Some(remote.into()),
                branch: None,
                commit: None,
            };
            let json = serde_json::to_value(legacy).unwrap();
            assert_eq!(
                json["repo_url"].as_str(),
                expected,
                "legacy responses must also be sanitized"
            );
        }
        assert_eq!(vcs.branch.as_deref(), Some("activity-test"));
        assert_eq!(vcs.commit.as_ref().map(String::len), Some(40));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(launch_vcs(plain.path()).await.commit, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn clone_dataset_from_cleanup_token_parses_clones_and_skips_in_place() {
        // ZFS CoW v2 token: `zfs:cow-v2:<snaplen>:<snapshot><clone>`; the clone
        // dataset is the first cleanup target the provider's own parser yields.
        let snapshot = "zfs_root/root/home@ah_snapshot_branch-abc";
        let clone = "zfs_root/root/home-ah_branch_branch-abc";
        let token = format!("zfs:cow-v2:{}:{snapshot}{clone}", snapshot.len());
        assert_eq!(
            clone_dataset_from_cleanup_token(&token).as_deref(),
            Some(clone)
        );
        // `zfs:branch:` names the clone directly.
        assert_eq!(
            clone_dataset_from_cleanup_token("zfs:branch:pool/clone").as_deref(),
            Some("pool/clone")
        );
        // Btrfs subvolume tokens.
        assert_eq!(
            clone_dataset_from_cleanup_token("btrfs:branch:/snaps/b").as_deref(),
            Some("/snaps/b")
        );
        // In-place tokens carry no clone: the run is genuinely in-place.
        assert_eq!(
            clone_dataset_from_cleanup_token("zfs:inplace:/home/op/repo"),
            None
        );
        assert_eq!(
            clone_dataset_from_cleanup_token("btrfs:inplace:/home/op/repo"),
            None
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn record_workspace_merges_provider_without_dropping_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let run_id = "record-workspace-merge";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        // The launch registers the row (with `unit`/`worker_noun` keys) before
        // any workspace clone exists and with no provider.
        runs.register_run("merge test", dir.path(), AgentSoftware::Acp, &[]).await;
        // The preparing process records the resolved provider + bound clone.
        runs.record_workspace(&WorkspaceRecord {
            bound_clone: Some((
                "/home/op/agent-harbor".into(),
                "zfs_root/root/home-ah_branch_branch-x".to_string(),
            )),
            working_copy: Some("cow-overlay".to_string()),
            continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::Off),
            ..WorkspaceRecord::new("zfs", "/home/op/agent-harbor")
        })
        .await;
        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
        let row = store.get(run_id).await.unwrap().unwrap();
        let cfg: serde_json::Value =
            serde_json::from_str(row.runtime_config.as_deref().unwrap()).unwrap();
        // The launch's own runtime_config keys survive the merge.
        assert!(cfg.get("unit").is_some(), "unit key preserved: {cfg}");
        assert!(
            cfg.get("worker_noun").is_some(),
            "worker_noun key preserved: {cfg}"
        );
        // And the workspace is recorded in the shape the REST projection reads.
        let ws: ah_rest_api_contract::WorkspaceInfo =
            serde_json::from_value(cfg.get("workspace").unwrap().clone()).unwrap();
        assert_eq!(ws.snapshot_provider, "zfs");
        assert_eq!(ws.mount_path, "/home/op/agent-harbor");
        let bound = ws.bound_clone.expect("bound clone recorded");
        assert_eq!(bound.dataset, "zfs_root/root/home-ah_branch_branch-x");
        // The resolved working-copy mode is kept beside them, and the
        // launch's opt-in to continuous snapshots, which the REST projection
        // reads.
        assert_eq!(cfg["workspace"]["workingCopy"], "cow-overlay", "{cfg}");
        assert_eq!(cfg["workspace"]["continuousSnapshots"], "off", "{cfg}");
        assert_eq!(
            ws.continuous_snapshots,
            Some(ah_rest_api_contract::ContinuousSnapshots::Off)
        );
        assert!(cfg["workspace"].get("transport").is_none(), "{cfg}");
    }

    /// A direct AgentHarborFS launch records the host-visible branch
    /// directory its agent works in as the workspace path, the provider
    /// `agentharborfs`, no bound clone, and the branch's id and transport
    /// beside the working-copy mode and the opt-in.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn record_workspace_keeps_an_agentharborfs_branch_directory_and_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let run_id = "record-workspace-agentharborfs";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("afs test", dir.path(), AgentSoftware::Acp, &[]).await;
        let branch_dir = "/run/user/1000/agentharborfs-d2d91b8d/branches/3ca19cc1890942e8";
        runs.record_workspace(&WorkspaceRecord {
            working_copy: Some("cow-overlay".to_string()),
            branch_id: Some("br-1".to_string()),
            transport: Some("fuse".to_string()),
            continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::On),
            ..WorkspaceRecord::new("agentharborfs", branch_dir)
        })
        .await;
        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
        let row = store.get(run_id).await.unwrap().unwrap();
        let cfg: serde_json::Value =
            serde_json::from_str(row.runtime_config.as_deref().unwrap()).unwrap();
        let ws: ah_rest_api_contract::WorkspaceInfo =
            serde_json::from_value(cfg["workspace"].clone()).unwrap();
        assert_eq!(ws.snapshot_provider, "agentharborfs");
        assert_eq!(ws.mount_path, branch_dir);
        assert!(ws.bound_clone.is_none(), "{cfg}");
        assert_eq!(ws.transport.as_deref(), Some("fuse"), "{cfg}");
        assert!(ws.continuous_snapshots_on(), "{cfg}");
        assert_eq!(cfg["workspace"]["workingCopy"], "cow-overlay", "{cfg}");
        assert_eq!(cfg["workspace"]["branchId"], "br-1", "{cfg}");
        assert_eq!(cfg["workspace"]["transport"], "fuse", "{cfg}");
        assert_eq!(cfg["workspace"]["continuousSnapshots"], "on", "{cfg}");
    }

    /// A record with no opt-in decision writes no `continuousSnapshots` key,
    /// which every reader takes as off.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn record_workspace_without_a_decision_writes_no_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let run_id = "record-workspace-no-decision";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("no decision", dir.path(), AgentSoftware::Acp, &[]).await;
        runs.record_workspace(&WorkspaceRecord::new("in_place", "/w/repo")).await;
        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
        let row = store.get(run_id).await.unwrap().unwrap();
        let cfg: serde_json::Value =
            serde_json::from_str(row.runtime_config.as_deref().unwrap()).unwrap();
        assert!(
            cfg["workspace"].get("continuousSnapshots").is_none(),
            "{cfg}"
        );
        let ws: ah_rest_api_contract::WorkspaceInfo =
            serde_json::from_value(cfg["workspace"].clone()).unwrap();
        assert!(!ws.continuous_snapshots_on(), "{cfg}");
    }

    /// A `--branch` launch registers its row with the branch's provider and
    /// its opt-in to continuous snapshots, and the REST server takes no
    /// per-event snapshots of it, even recorded `on`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_branch_launch_registers_its_opt_in_beside_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        for (run_id, decision, expected) in [
            (
                "branch-launch-on",
                Some(ah_rest_api_contract::ContinuousSnapshots::On),
                Some("on"),
            ),
            (
                "branch-launch-off",
                Some(ah_rest_api_contract::ContinuousSnapshots::Off),
                Some("off"),
            ),
            ("branch-launch-none", None, None),
        ] {
            let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
            runs.register_launch(&LaunchRunDescriptor {
                unit: "claude",
                role: "launch",
                worker_noun: "workers",
                prompt: "p".to_string(),
                workspace_path: std::path::Path::new("/w/branch"),
                workspace_provider: Some("zfs"),
                continuous_snapshots: decision,
                agent: Some(AgentSoftware::Claude),
                workers: &[],
                priority: ah_domain_types::SessionPriority::default(),
                origin_front_end: Default::default(),
                description: None,
                name: None,
                manager: None,
            })
            .await;
            let tenant = TenantContext::default();
            let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
            let row = store.get(run_id).await.unwrap().unwrap();
            let cfg: serde_json::Value =
                serde_json::from_str(row.runtime_config.as_deref().unwrap()).unwrap();
            assert_eq!(cfg["workspace"]["snapshotProvider"], "zfs", "{cfg}");
            assert_eq!(
                cfg["workspace"]["continuousSnapshots"].as_str(),
                expected,
                "{run_id}: {cfg}"
            );
            // The REST server, reading the row as after a restart, takes no
            // per-event snapshots of a launch's session, even one recorded
            // `on`: the launch's own hook takes them.
            use ah_rest_server::models::SessionStore as _;
            let server = ah_rest_server::models::DatabaseSessionStore::new(std::sync::Arc::new(
                ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap(),
            ));
            let internal = server.get_session(run_id).await.unwrap().expect("the server reads it");
            assert_eq!(
                internal.session.workspace.continuous_snapshots_on(),
                expected == Some("on"),
                "{run_id}: vacuity, the server reads the recorded opt-in"
            );
            assert_eq!(
                ah_rest_server::auto_snapshot::session_snapshot_provider(
                    &internal.session,
                    internal.creator()
                ),
                None,
                "{run_id}: no server snapshots of a --branch launch's session"
            );
        }
    }

    /// The transport a launch records for its AgentHarborFS workspace: what
    /// `ah branch create` took, as its cleanup token says (interpose; the
    /// kernel transport's mount, which is FUSE, FUSE-T on macOS and WinFsp on
    /// Windows; an FSKit session's opaque id on macOS), else the launch's own
    /// selector, else the platform's default. Every case names one.
    #[test]
    fn an_agentharborfs_cleanup_token_names_the_transport_recorded() {
        use crate::tui::FsSnapshotsType::{
            AgentHarborFs, AgentHarborFsFskit, AgentHarborFsFuse, AgentHarborFsInterpose, Auto,
        };
        let fuse_token = "agentharborfs:fuse:53b996fc00000002:/run/user/1000/agentharborfs:dev";
        let fskit_token = "01HVZ6K9T1N8S6M3V3Q3F0X5B7";
        let cases = [
            // (selector, token, os, transport)
            (AgentHarborFs, fuse_token, "linux", "fuse"),
            (AgentHarborFs, fuse_token, "macos", "fuse"),
            (AgentHarborFs, fuse_token, "windows", "winfsp"),
            (AgentHarborFsFskit, fuse_token, "macos", "fuse"),
            (
                AgentHarborFs,
                "agentharborfs:interpose:agentharborfs-session:abc",
                "linux",
                "interpose",
            ),
            (
                AgentHarborFs,
                "agentharborfs:interpose:agentharborfs-session:abc",
                "macos",
                "interpose",
            ),
            (
                AgentHarborFs,
                "agentharborfs:interpose-direct:C:\\repo",
                "windows",
                "interpose",
            ),
            // FSKit: its session's token is an opaque id, which on macOS no
            // other transport uses.
            (AgentHarborFs, fskit_token, "macos", "fskit"),
            (AgentHarborFsFskit, fskit_token, "macos", "fskit"),
            (Auto, fskit_token, "macos", "fskit"),
            // No token handed back: the launch's selector, then the platform.
            (AgentHarborFsFskit, "", "macos", "fskit"),
            (AgentHarborFsInterpose, "", "linux", "interpose"),
            (AgentHarborFsFuse, "", "macos", "fuse"),
            (AgentHarborFsFuse, "", "windows", "winfsp"),
            (AgentHarborFs, "", "macos", "fskit"),
            (AgentHarborFs, "", "windows", "winfsp"),
            (AgentHarborFs, "", "linux", "fuse"),
            (Auto, "", "linux", "fuse"),
        ];
        for (selector, token, os, expected) in cases {
            assert_eq!(
                agentharborfs_transport(selector, token, os),
                expected,
                "{selector:?} {token:?} on {os}"
            );
        }
    }

    /// On Linux a kernel-transport (FUSE) AgentHarborFS branch is bound over
    /// the source path; an interpose branch, and every transport off Linux
    /// (FUSE-T on macOS included), runs in its branch directory.
    #[test]
    fn only_a_linux_kernel_transport_agentharborfs_branch_is_bound_over_the_source() {
        let cases = [
            // (transport, os, bound)
            ("fuse", "linux", true),
            ("interpose", "linux", false),
            ("fuse", "macos", false),
            ("fskit", "macos", false),
            ("interpose", "macos", false),
            ("winfsp", "windows", false),
            ("interpose", "windows", false),
        ];
        for (transport, os, bound) in cases {
            assert_eq!(
                agentharborfs_branch_is_bound_over_source(transport, os),
                bound,
                "{transport} on {os}"
            );
        }
        // What a Linux launch derives from its branch's cleanup token.
        use crate::tui::FsSnapshotsType::{AgentHarborFs, AgentHarborFsInterpose};
        let fuse_token = "agentharborfs:fuse:53b996fc00000002:/run/user/1000/agentharborfs:dev";
        let interpose_token = "agentharborfs:interpose:agentharborfs-session:abc";
        assert!(agentharborfs_branch_is_bound_over_source(
            agentharborfs_transport(AgentHarborFs, fuse_token, "linux"),
            "linux"
        ));
        assert!(!agentharborfs_branch_is_bound_over_source(
            agentharborfs_transport(AgentHarborFsInterpose, interpose_token, "linux"),
            "linux"
        ));
    }

    /// The opt-in already on a row's workspace record stands: a launcher's
    /// record keeps it (the REST server's `on` for a session it created,
    /// whose agent is launched `--continuous-snapshots off`), and writes its
    /// own decision only where the record has none.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn record_workspace_keeps_the_opt_in_already_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let run_id = "record-workspace-keeps-opt-in";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("keeps opt-in", dir.path(), AgentSoftware::Acp, &[]).await;
        let read = || async {
            let tenant = TenantContext::default();
            let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
            let row = store.get(run_id).await.unwrap().unwrap();
            serde_json::from_str::<serde_json::Value>(row.runtime_config.as_deref().unwrap())
                .unwrap()["workspace"]
                .clone()
        };
        // No record yet: the launcher's decision is written.
        runs.record_workspace(&WorkspaceRecord {
            continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::On),
            ..WorkspaceRecord::new("zfs", "/w/repo")
        })
        .await;
        assert_eq!(read().await["continuousSnapshots"], "on");
        // A later record with another decision, or none, keeps it.
        for later in [Some(ah_rest_api_contract::ContinuousSnapshots::Off), None] {
            runs.record_workspace(&WorkspaceRecord {
                continuous_snapshots: later,
                ..WorkspaceRecord::new("agentharborfs", "/w/branch")
            })
            .await;
            let workspace = read().await;
            assert_eq!(
                workspace["continuousSnapshots"], "on",
                "{later:?}: {workspace}"
            );
            assert_eq!(workspace["mountPath"], "/w/branch", "the rest is rewritten");
        }
    }

    /// A seeded parent's affinity: bound to `work`, with a repository in its
    /// history.
    fn seed_parent_affinity() -> ah_domain_types::SessionAccountAffinity {
        let mut parent = ah_domain_types::SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["work".to_string()]),
            history_exposed_repositories: vec!["repo-a".to_string()],
            ..Default::default()
        };
        parent.bind(
            "work",
            None,
            ah_domain_types::AccountLineageReason::Initial,
            1,
        );
        parent
    }

    fn seed_record(parent: &str) -> crate::session_seed::SeededFrom {
        crate::session_seed::SeededFrom {
            parent_session_id: parent.to_string(),
            mode: ah_domain_types::AhrImportMode::Native,
            source_agent: Some("claude-code".to_string()),
            target_agent: "codex".to_string(),
            covered_event_seq: 6,
            capability_revision: "rev-1".to_string(),
            artifact_digest: Some("sha256:00".to_string()),
            lossless: false,
            native_session_id: Some("0199f1c2-0000-7000-8000-000000000002".to_string()),
        }
    }

    /// `ah session new --seed-from` (`specs/Persistent-Agents.md` § Seeding a
    /// session, "Where it runs and what is recorded"): the seeded row names
    /// the parent as `forkedFrom`, keeps the import record under `seededFrom`
    /// beside the keys the launch wrote, and starts with the parent's history
    /// exposure and account, bound as `fork_inherited`. A row the launch has
    /// already bound keeps its own affinity.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn record_seed_names_the_parent_and_inherits_its_affinity_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let tenant = TenantContext::default();

        let run_id = "seeded-unbound";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("seed test", dir.path(), AgentSoftware::Codex, &[]).await;
        let affinity = crate::session_seed::seed_affinity(&seed_parent_affinity(), 42);
        runs.record_seed(&seed_record("parent-1"), Some(affinity)).await;
        let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
        let row = store.get(run_id).await.unwrap().unwrap();
        assert_eq!(row.forked_from_session_id.as_deref(), Some("parent-1"));
        let cfg: serde_json::Value =
            serde_json::from_str(row.runtime_config.as_deref().unwrap()).unwrap();
        assert!(
            cfg.get("unit").is_some(),
            "the launch's keys are kept: {cfg}"
        );
        let back: crate::session_seed::SeededFrom =
            serde_json::from_value(cfg["seededFrom"].clone()).unwrap();
        assert_eq!(back, seed_record("parent-1"));
        let inherited = store.account_affinity(run_id).await.unwrap().unwrap();
        assert_eq!(inherited.associated_account.as_deref(), Some("work"));
        assert_eq!(
            inherited.history_exposed_repositories,
            vec!["repo-a".to_string()]
        );
        assert_eq!(
            inherited.account_lineage.last().map(|entry| entry.reason),
            Some(ah_domain_types::AccountLineageReason::ForkInherited)
        );

        // Negative control: a row already bound to an account keeps it.
        let run_id = "seeded-bound";
        let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
        runs.register_run("seed test", dir.path(), AgentSoftware::Codex, &[]).await;
        let mut own = ah_domain_types::SessionAccountAffinity::default();
        own.bind(
            "personal",
            None,
            ah_domain_types::AccountLineageReason::Initial,
            2,
        );
        let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
        assert!(store.record_account_affinity(run_id, &own).await.unwrap());
        let affinity = crate::session_seed::seed_affinity(&seed_parent_affinity(), 42);
        runs.record_seed(&seed_record("parent-2"), Some(affinity)).await;
        let row = store.get(run_id).await.unwrap().unwrap();
        assert_eq!(row.forked_from_session_id.as_deref(), Some("parent-2"));
        let kept = store.account_affinity(run_id).await.unwrap().unwrap();
        assert_eq!(kept.associated_account.as_deref(), Some("personal"));
        assert!(kept.history_exposed_repositories.is_empty(), "{kept:?}");
    }

    /// FM2 Spec Changes record 23 (`specs/Credentials-Management.md`, "What
    /// the record holds, and how it grows"): a seeded session records the
    /// workspace facts of its own launch and inherits its parent's exposure
    /// set, not its parent's facts, whichever of the two writes reaches its
    /// row first (the seed's inherited affinity, or the launch's facts).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_seeded_session_records_its_own_workspace_facts_and_inherits_the_parents_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sqlite");
        let tenant = TenantContext::default();
        let mut parent = seed_parent_affinity();
        parent.workspace_facts = Some(ah_domain_types::WorkspaceFacts {
            repositories: vec!["repo-a".to_string(), "repo-parked".to_string()],
            view_is_subset: true,
        });
        let own = ah_domain_types::WorkspaceFacts {
            repositories: vec!["repo-b".to_string()],
            view_is_subset: false,
        };
        for (run_id, launch_first) in [("seed-then-launch", false), ("launch-then-seed", true)] {
            let runs = RunSessions::with_database_path(&path, run_id).await.unwrap();
            runs.register_run("seed test", dir.path(), AgentSoftware::Codex, &[]).await;
            let store = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant);
            if launch_first {
                assert!(store.record_workspace_facts(run_id, &own).await.unwrap());
            }
            let affinity = crate::session_seed::seed_affinity(&parent, 42);
            assert_eq!(
                affinity.workspace_facts, None,
                "{run_id}: the parent's are not inherited"
            );
            runs.record_seed(&seed_record("parent-facts"), Some(affinity)).await;
            if !launch_first {
                assert!(store.record_workspace_facts(run_id, &own).await.unwrap());
            }
            let row = store.account_affinity(run_id).await.unwrap().unwrap();
            assert_eq!(
                row.workspace_facts,
                Some(own.clone()),
                "{run_id}: its own launch's facts"
            );
            assert_eq!(
                row.history_exposed_repositories,
                vec!["repo-a".to_string()],
                "{run_id}: the parent's exposure set"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_child_id_names_its_run_and_its_role() {
        let id =
            reviewer_child_session_id("6f1e5b0e-0000-4000-8000-000000000001", "security-injection");
        assert_eq!(
            id,
            "6f1e5b0e-0000-4000-8000-000000000001.security-injection"
        );
        // The split point is unambiguous: a UUID run id has no dots, and the
        // reviewer name may have any number of dashes.
        let (run, reviewer) = id.split_once('.').expect("a child id is <run>.<reviewer>");
        assert_eq!(run, "6f1e5b0e-0000-4000-8000-000000000001");
        assert_eq!(reviewer, "security-injection");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_child_id_is_a_valid_report_id() {
        // The same character class `ah session report` admits, so a child id is
        // usable everywhere the parent id is.
        let dir = std::path::Path::new("/tmp/reports");
        let id = reviewer_child_session_id("6f1e5b0e-0000-4000-8000-000000000001", "idioms");
        assert!(crate::session_report::report_path(dir, &id).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_terminal_outcome_round_trips_through_the_status_column() {
        for outcome in [
            TerminalOutcome::Succeeded,
            TerminalOutcome::Failed,
            TerminalOutcome::Cancelled,
            TerminalOutcome::Stopped,
            TerminalOutcome::Interrupted,
        ] {
            let status = session_status_for(outcome);
            assert_eq!(
                TerminalOutcome::from_status(status),
                Some(outcome),
                "{status} must read back as {outcome}"
            );
        }
    }

    // Real SQLite and Git: terminal capture must use the persisted session tenant.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn terminal_capture_uses_session_tenant() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let log = directory.path().join("tenant-capture.log");
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace)
            .args(["init", "-q"])
            .reliable_output()
            .unwrap();
        std::fs::write(&log, format!("{output:?}")).unwrap();
        assert!(output.status.success(), "{}", log.display());
        let id = uuid::Uuid::new_v4().to_string();
        let runs = RunSessions::with_database_path(&directory.path().join("db.sqlite"), &id)
            .await
            .unwrap();
        runs.register_run("review", &workspace, AgentSoftware::Claude, &[]).await;
        let org = uuid::Uuid::new_v4().to_string();
        sqlx::query("UPDATE sessions SET org_id = ? WHERE id = ?")
            .bind(&org)
            .bind(&id)
            .execute(runs.db().database().pool())
            .await
            .unwrap();
        std::fs::write(workspace.join("added"), "tenant content\n").unwrap();
        runs.set_status(&id, "completed", true).await;
        let tenant = TenantContext::new(ah_local_db::TenantId::new(&org).unwrap());
        let record = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant)
            .get(&id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.status, "completed");
        use ah_local_db::session_git_state::Store;
        let saved = ah_local_db::SessionStore::new(runs.db().database().pool(), &tenant)
            .inspection_load(&id)
            .await
            .unwrap()
            .unwrap();
        let state: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(state["finalized"], true);
        assert!(state["repositories"][0]["end"].is_string());
    }

    /// #672 (`ah claude` took 26 minutes to start its agent), at the launch
    /// boundary `ah claude --working-copy in-place` goes through: in a
    /// workspace whose Git baseline takes longer than the launch wait,
    /// registering the launch returns with the baseline still being captured,
    /// instead of holding the agent back until every repository is captured.
    /// The session's end then finishes that baseline and records the agent's
    /// work against it, and the repositories captured while the agent could
    /// already run are recorded as captured after launch.
    ///
    /// Real SQLite, Git and logging; nothing is mocked. The workspace is many
    /// repositories with untracked files, like the campaign roots that took
    /// minutes (`~/ah` with 158 repositories, `~/m/dev` with 965): no host
    /// captures it within the 100 ms launch wait the test sets.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn in_place_launch_does_not_wait_for_a_long_git_baseline() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("launch-baseline-wait.log");
        let writer = std::sync::Mutex::new(std::fs::File::create(&log).unwrap());
        tracing_subscriber::fmt()
            .with_writer(writer)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .try_init()
            .unwrap();
        // Not a repository itself: a campaign root holding many checkouts.
        let workspace = directory.path().join("workspace");
        const REPOSITORIES: usize = 24;
        for index in 0..REPOSITORIES {
            let repo = workspace.join(format!("repo-{index:02}"));
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.email=test@example.org", "-c", "user.name=Test"])
                    .args(args)
                    .reliable_output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}: {output:?}");
            };
            git(&["init", "-q"]);
            std::fs::write(repo.join("tracked"), "tracked\n").unwrap();
            git(&["add", "tracked"]);
            git(&["commit", "-qm", "tracked"]);
            // Untracked, unignored files have no index entry to reuse, so the
            // baseline reads and hashes every one of them.
            for file in 0..1500 {
                std::fs::write(
                    repo.join(format!("untracked-{file}")),
                    format!("{index}-{file}\n"),
                )
                .unwrap();
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut runs = RunSessions::with_database_path(&directory.path().join("db.sqlite"), &id)
            .await
            .unwrap();
        // As the foreground `ah <agent>` launch does (it ends the session
        // through this same handle).
        runs.wait_for_launch_baselines_at_most(std::time::Duration::from_millis(100));
        let started = std::time::Instant::now();
        runs.register_launch(&LaunchRunDescriptor {
            unit: "claude",
            role: "agent",
            worker_noun: "workers",
            prompt: "in-place launch in a large workspace".to_string(),
            workspace_path: &workspace,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: Some(AgentSoftware::Claude),
            workers: &[],
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: None,
            manager: None,
        })
        .await;
        let registered_in = started.elapsed();
        use ah_local_db::session_git_state::Store;
        let store =
            ah_local_db::SessionStore::new(runs.db().database().pool(), &TenantContext::default());
        let marker = store.inspection_load(&id).await.unwrap().unwrap_or_default();
        assert!(
            marker.contains("\"pending_owner\""),
            "the launch waited {registered_in:?} for the whole Git baseline; log: {}",
            log.display()
        );
        assert!(
            registered_in < std::time::Duration::from_secs(10),
            "registering the launch took {registered_in:?}; log: {}",
            log.display()
        );
        // The agent's work, after it started.
        std::fs::write(workspace.join("repo-00/tracked"), "agent work\n").unwrap();
        runs.set_status(&id, "completed", true).await;
        let saved = store
            .inspection_load(&id)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("the end recorded no baseline; log: {}", log.display()));
        let state: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(state["finalized"], true, "log: {}", log.display());
        let repositories = state["repositories"].as_array().unwrap();
        assert_eq!(repositories.len(), REPOSITORIES, "log: {}", log.display());
        // Which repositories finish within the wait depends on the host; the
        // ones finished after it are marked.
        assert!(
            repositories.iter().any(|repository| repository["after_launch"] == true),
            "no repository captured after the launch stopped waiting is marked; log: {}",
            log.display()
        );
        assert!(
            repositories.iter().all(|repository| repository.get("pending_owner").is_none()),
            "log: {}",
            log.display()
        );
        assert!(
            state.get("pending_owner").is_none(),
            "log: {}",
            log.display()
        );
        let first = repositories.iter().find(|repository| repository["path"] == "repo-00").unwrap();
        let end = first["end"].as_str().unwrap();
        let shown = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace.join("repo-00"))
            .args(["show", &format!("{end}:tracked")])
            .reliable_output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&shown.stdout), "agent work\n");
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains(
                "the agent starts while the session's Git baseline is still being captured"
            ),
            "{}",
            log.display()
        );
    }

    /// #672, the operator's stop: `ah session stop` writes `stopped` while the
    /// launch's Git baseline is still being captured in the background, so the
    /// launch's settlement leaves the status as it is and does not reach
    /// `set_status`. It must still finish the baseline and record the end
    /// against it ([`RunSessions::finish_launch_baseline`]); otherwise the
    /// session's diff is lost and its process waits on an orphaned capture.
    ///
    /// Real SQLite, Git and logging; nothing is mocked.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_stopped_in_place_launch_still_records_its_end_against_its_baseline() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("workspace");
        for index in 0..12 {
            let repo = workspace.join(format!("repo-{index:02}"));
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.email=test@example.org", "-c", "user.name=Test"])
                    .args(args)
                    .reliable_output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}: {output:?}");
            };
            git(&["init", "-q"]);
            std::fs::write(repo.join("tracked"), "tracked\n").unwrap();
            git(&["add", "tracked"]);
            git(&["commit", "-qm", "tracked"]);
            for file in 0..1500 {
                std::fs::write(repo.join(format!("untracked-{file}")), format!("{file}\n"))
                    .unwrap();
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut runs = RunSessions::with_database_path(&directory.path().join("db.sqlite"), &id)
            .await
            .unwrap();
        runs.wait_for_launch_baselines_at_most(std::time::Duration::from_millis(50));
        runs.register_launch(&LaunchRunDescriptor {
            unit: "claude",
            role: "agent",
            worker_noun: "workers",
            prompt: "stopped in-place launch".to_string(),
            workspace_path: &workspace,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: Some(AgentSoftware::Claude),
            workers: &[],
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: None,
            manager: None,
        })
        .await;
        use ah_local_db::session_git_state::Store;
        let store =
            ah_local_db::SessionStore::new(runs.db().database().pool(), &TenantContext::default());
        let marker = store.inspection_load(&id).await.unwrap().unwrap_or_default();
        assert!(
            marker.contains("\"pending_owner\""),
            "the launch waited for its baseline"
        );
        std::fs::write(workspace.join("repo-00/tracked"), "agent work\n").unwrap();
        // The operator's stop, written by another process.
        store
            .update_status(&id, "stopped", Some(&chrono::Utc::now().to_rfc3339()))
            .await
            .unwrap();
        runs.finish_launch_baseline(&id).await;
        let saved = store.inspection_load(&id).await.unwrap().unwrap();
        let state: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(state["finalized"], true, "{saved}");
        assert!(state.get("pending_owner").is_none(), "{saved}");
        let first = state["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|repository| repository["path"] == "repo-00")
            .unwrap();
        let shown = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace.join("repo-00"))
            .args([
                "show",
                &format!("{}:tracked", first["end"].as_str().unwrap()),
            ])
            .reliable_output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&shown.stdout), "agent work\n");
        let status = store.get(&id).await.unwrap().unwrap().status;
        assert_eq!(status, "stopped", "the operator's status was overwritten");
    }

    /// Issue 2026-11-04 (an in-place launch's Git baseline re-hashes every
    /// file), at the launch boundary `ah claude --working-copy in-place`
    /// goes through: registering the launch logs that it captures the
    /// baseline and hashes only what differs from the index, and the end
    /// capture still records the agent's work.
    ///
    /// Real SQLite, Git and logging; nothing is mocked.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn in_place_launch_baseline_hashes_only_changed_files_and_logs_it() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("launch-baseline.log");
        let writer = std::sync::Mutex::new(std::fs::File::create(&log).unwrap());
        // Nextest runs each test in its own process, so this is the only
        // subscriber; the capture logs from the blocking pool, not this thread.
        tracing_subscriber::fmt()
            .with_writer(writer)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .try_init()
            .unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(["-c", "user.email=test@example.org", "-c", "user.name=Test"])
                .args(args)
                .reliable_output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
        };
        git(&["init", "-q"]);
        for index in 0..100 {
            std::fs::write(workspace.join(format!("tracked-{index}")), "tracked\n").unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-qm", "tracked"]);
        // Host fingerprints refuse files changed within the last second.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        std::fs::write(workspace.join("tracked-0"), "dirty at launch\n").unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let runs = RunSessions::with_database_path(&directory.path().join("db.sqlite"), &id)
            .await
            .unwrap();
        runs.register_launch(&LaunchRunDescriptor {
            unit: "claude",
            role: "agent",
            worker_noun: "workers",
            prompt: "in-place launch".to_string(),
            workspace_path: &workspace,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: Some(AgentSoftware::Claude),
            workers: &[],
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: None,
            manager: None,
        })
        .await;
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("capturing the session's Git baseline"),
            "{}",
            log.display()
        );
        let captured = logged
            .lines()
            .find(|line| line.contains("captured the session's Git baseline"))
            .unwrap_or_else(|| panic!("no capture summary in {}", log.display()));
        assert!(
            captured.contains("hashed_files=1 "),
            "the launch hashed more than the one dirty file: {captured}"
        );
        std::fs::write(workspace.join("tracked-1"), "agent work\n").unwrap();
        runs.set_status(&id, "completed", true).await;
        use ah_local_db::session_git_state::Store;
        let saved =
            ah_local_db::SessionStore::new(runs.db().database().pool(), &TenantContext::default())
                .inspection_load(&id)
                .await
                .unwrap()
                .unwrap();
        let state: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(state["finalized"], true);
        let end = state["repositories"][0]["end"].as_str().unwrap();
        let shown = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace)
            .args(["show", &format!("{end}:tracked-1")])
            .reliable_output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&shown.stdout), "agent work\n");
    }

    /// `RunSessions` registration calls the shared parentage helper
    /// rather than writing parent ids itself.
    ///
    /// ## Why this is asserted on the call and not only on the result
    ///
    /// A test that compared the column to the literal `["<run>"]` would pass
    /// for both implementations — the shared helper's and the hand-rolled
    /// `serde_json::json!([run_id]).to_string()` this module used to contain —
    /// and so would not notice the second one surviving. That is exactly the
    /// drift `specs/Auto-Daemonization.md` §"Implementation gap" item 3 exists
    /// to prevent: "*one* resolution helper … *shared by every launching
    /// command so their behaviour cannot drift apart*". Two implementations do
    /// not drift on the commit that adds the second one; they drift on the one
    /// after.
    ///
    /// So the expectation here is PRODUCED BY the shared helper rather than
    /// written out, and the module's own source is checked for a second
    /// encoding. The first assertion fails if the registrar writes something
    /// the helper would not; the second fails if it writes the same thing by
    /// its own means.
    ///
    /// The end-to-end half — that a review run's children and an `ah-lib`
    /// workflow's children really are one shape in the ledger — is
    /// `tests/e2e-tests/review-harness/tests/review_parentage_shape.rs`.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_review_registrar_delegates_to_the_shared_spawn_path() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000002";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let runs = RunSessions::with_database_path(&directory.path().join("daemon.sqlite"), run_id)
            .await
            .expect("open a review run's session database");

        // The registrar's own statement of who spawned a reviewer…
        assert_eq!(
            runs.reviewer_parentage(),
            SpawnParentage::of_spawner(run_id),
            "a reviewer is spawned by its run, and that is said through the shared type"
        );

        // …and the row it writes carries exactly what that type encodes. The
        // expected value is the HELPER's output, so an encoding change moves
        // both sides together and a divergence moves only one.
        let record = runs.reviewer_session_record(
            "security-injection",
            std::path::Path::new("/tmp/review-workspace"),
            Some(std::path::Path::new("/tmp/review-workspace/console.log")),
            AgentSoftware::Claude,
        );
        assert_eq!(
            record.parent_session_ids,
            SpawnParentage::of_spawner(run_id).encode(),
            "the reviewer row's parentage must be whatever the shared helper encodes"
        );
        assert_eq!(
            record.id,
            reviewer_child_session_id(run_id, "security-injection")
        );

        // No second implementation survives in this module. Every line of the
        // non-test half that touches the column must go through the shared
        // type; the spelling that was here — `serde_json::json!([run_id])` — and
        // any other hand-rolled encoding names the column without it.
        //
        // A source check rather than a behavioural one because the behaviour of
        // a second implementation is INDISTINGUISHABLE today: it writes the same
        // bytes. What a reviewer has to be stopped from doing is adding it back,
        // and that is a property of the text.
        const SOURCE: &str = include_str!("run_sessions.rs");
        let body = SOURCE.split("mod tests {").next().expect("the module has a non-test half");
        let offenders: Vec<&str> = body
            .lines()
            .filter(|line| line.contains("parent_session_ids"))
            .filter(|line| !line.contains("SpawnParentage"))
            // Prose that NAMES the column is not a second encoding of it, and
            // this check is about code: a doc comment reading
            // "(`parent_session_ids`), empty when it records none or cannot
            // be read." tripped it. Comments are where the column SHOULD be
            // named, so skip `//`, `///` and `//!` alike.
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            offenders.is_empty(),
            "this module encodes `parent_session_ids` without the shared helper: {offenders:?}. \
             Parentage belongs to ah_local_db::SpawnParentage so `ah review` and the ah-lib spawn \
             path cannot drift apart"
        );
    }

    /// A run that dies before its reviewers do cannot mark itself terminal
    /// over children still claiming to run.
    ///
    /// ## The ordering, and why it has to be enforced here
    ///
    /// `specs/Task-Resource-Management.md` §6 requires children to be settled
    /// before parents, and
    /// `crates/ah-notification-routing/src/fan_out_parent.rs` derives the
    /// parent's terminal state from its children for exactly that reason: "a
    /// reader that follows the event to the session graph never finds a
    /// finished parent over a child still claiming to run."
    ///
    /// Milestone M2 moved reviewer registration to the point where the run
    /// gets its identity — before the execution shape is branched on, before
    /// the detach decision, before any workspace exists — because that is the
    /// only point *every* execution path passes through. The consequence is
    /// that a great deal of fallible work now sits between registration and
    /// the loop that finishes the children: the starting point, the launch
    /// validation, the daemon pid, the prompt package, workspace preparation,
    /// and the detached launcher's `DiedImmediately` arm. Each of those
    /// reaches [`RunSessions::finish_run`] with children still
    /// `running`.
    ///
    /// So the invariant is not a property of the happy path and cannot be
    /// tested on it — `review_parentage_shape.rs` drives a run that *succeeds*
    /// and its child is terminal because the reviewer loop finished it. What
    /// is asserted here is the failure path with the same scaffolding: finish
    /// the run without finishing a single child, which is what every one of
    /// those failures does, and require that no child is left non-terminal.
    ///
    /// The second half is the opposite error: a sweep that clobbered a child
    /// which had already reported a verdict would turn a succeeded reviewer
    /// into a cancelled one, so the fan-out path's per-child outcomes must
    /// survive it.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_run_cannot_go_terminal_over_a_reviewer_still_claiming_to_run() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000003";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let runs = RunSessions::with_database_path(&directory.path().join("daemon.sqlite"), run_id)
            .await
            .expect("open a review run's session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run(
            "Codebase review over all tracked files",
            &workspace,
            AgentSoftware::Claude,
            &reviewers,
        )
        .await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;

        // Read back through a SECOND connection to the same file, so what is
        // asserted is what the ledger holds rather than anything this handle
        // remembers.
        let tenant = TenantContext::default();
        let database = ah_local_db::Database::open_sqlite_path(
            &directory.path().join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("reopen the ledger");
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let read_status = |id: String| {
            let store = &store;
            async move {
                store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"))
                    .status
            }
        };

        for reviewer in &reviewers {
            let status = read_status(reviewer_child_session_id(run_id, reviewer)).await;
            assert_eq!(
                TerminalOutcome::from_status(&status),
                None,
                "a freshly registered reviewer is non-terminal, or this test proves nothing"
            );
        }

        // What every failure between registration and the reviewer loop does:
        // finish the run, having finished no child.
        runs.finish_run(TerminalOutcome::Failed, true).await;

        let parent_status = read_status(run_id.to_string()).await;
        assert_eq!(
            TerminalOutcome::from_status(&parent_status),
            Some(TerminalOutcome::Failed),
            "the run itself must still reach its terminal state: {parent_status}"
        );
        for reviewer in &reviewers {
            let status = read_status(reviewer_child_session_id(run_id, reviewer)).await;
            assert_eq!(
                TerminalOutcome::from_status(&status),
                Some(TerminalOutcome::Cancelled),
                "{reviewer}'s child session is {status} under a parent that reached \
                 {parent_status}: a terminal parent over a live child is the ordering \
                 `specs/Task-Resource-Management.md` §6 forbids"
            );
        }
    }

    /// A run's task row records that it arrived on the CLI channel.
    ///
    /// The row is written straight into the local database, never through
    /// the REST `create_task` handler that records an origin for REST-created
    /// tasks. Without one, the server refuses every feedback request the
    /// run's agents raise, because a request is delivered on the channel its
    /// task arrived on and is never defaulted to another
    /// (`specs/Communication-Channels.md` § "Channel Symmetry"). Fails if a
    /// CLI-written task row has no recorded origin.
    ///
    /// @tag ah-cli
    /// @spec specs/Communication-Channels.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_cli_run_records_the_cli_as_its_task_origin() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000006";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let runs = RunSessions::with_database_path(&path, run_id)
            .await
            .expect("open a review run's session database");
        let reviewers = vec!["security".to_string()];
        runs.register_run(
            "Codebase review over all tracked files",
            &directory.path().join("checkout"),
            AgentSoftware::Claude,
            &reviewers,
        )
        .await;

        let tenant = TenantContext::default();
        let database =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the ledger");
        let origin = TaskStore::new(database.pool(), &tenant)
            .origin(&TaskId::from_string(run_id.to_string()))
            .await
            .expect("read the task origin");
        assert_eq!(origin, Some(serde_json::json!({ "channel": "cli" })));
    }

    /// The sweep settles only what is unsettled: a reviewer that already
    /// reported a verdict keeps it.
    ///
    /// Without this, enforcing the ordering would introduce a worse defect
    /// than the one it fixes — every reviewer of every fan-out would read
    /// `cancelled` in the ledger regardless of what it actually did, and the
    /// parent's own outcome would be derived from children whose recorded
    /// outcomes were all a lie.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn settling_the_children_does_not_overwrite_a_verdict_a_reviewer_reported() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000004";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let runs = RunSessions::with_database_path(&path, run_id)
            .await
            .expect("open a review run's session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run("review", &workspace, AgentSoftware::Claude, &reviewers).await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;

        // One reviewer finished for real, the way the reviewer loop and the
        // fan-out path both finish one.
        runs.finish_reviewer("security", TerminalOutcome::Succeeded).await;
        runs.finish_run(TerminalOutcome::Failed, true).await;

        let tenant = TenantContext::default();
        let database =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the ledger");
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let status_of = |id: String| {
            let store = &store;
            async move {
                store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"))
                    .status
            }
        };
        assert_eq!(
            TerminalOutcome::from_status(
                &status_of(reviewer_child_session_id(run_id, "security")).await
            ),
            Some(TerminalOutcome::Succeeded),
            "a reviewer that succeeded must not be rewritten as cancelled by the sweep"
        );
        assert_eq!(
            TerminalOutcome::from_status(
                &status_of(reviewer_child_session_id(run_id, "idioms")).await
            ),
            Some(TerminalOutcome::Cancelled),
            "the reviewer that never reported is the one the sweep settles"
        );
    }

    /// Each child moves on its own facts, and the row says the truth about
    /// both axes at every step.
    ///
    /// ## The batch this replaces
    ///
    /// `finish_reviewer` used to be reachable only as a batch: every child
    /// written in one loop immediately before the parent published. The
    /// measurement in
    /// issue `2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live`, fixed in `d576f3b4e2`
    /// is what that cost — thirty minutes into a live three-reviewer run, the
    /// `security-injection` reviewer had exited with status 0 and its row, and
    /// both its siblings', still read `running`:
    ///
    /// ```text
    /// 88759081-….security-auth|running
    /// 88759081-….security-injection|running      # process gone, .status written, exit 0
    /// 88759081-….security-secrets|running
    /// ```
    ///
    /// The batch was not a mistake. With one terminal vocabulary there was
    /// nothing honest to write at a reviewer's exit: `running` was false about
    /// the agent and `completed` false about the clone. So this case walks the
    /// sequence that is only expressible now, and the assertion that would
    /// have failed before is the FIRST one — that a sibling is still `running`
    /// while the reviewer that exited is not.
    ///
    /// ## What each step pins
    ///
    /// 1. One child's exit moves one row. A surviving batch fails here,
    ///    because it would move both.
    /// 2. The moved row is terminal by the vocabulary `ah agent notifications`
    ///    exits on, and carries no outcome. Both halves matter: terminal so a
    ///    reader leaves, outcome-free so nothing reads a verdict out of it.
    /// 3. Release adds the verdict, and does not touch the sibling.
    /// 4. The work-ended transition is monotonic — replaying it over a
    ///    verdict is a no-op, which is what lets the review run's backstop
    ///    (`ReviewRun::settle_from`) call it for every child unconditionally.
    ///
    /// @tag fanout
    /// @tag ah-cli
    /// @tag unit
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_finish_reviewer_transitions_each_child_independently() {
        let run_id = "6f1e5b0e-0000-4000-8000-000000000005";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let ledger = directory.path().join("daemon.sqlite");
        let runs = RunSessions::with_database_path(&ledger, run_id)
            .await
            .expect("open a review run's session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run(
            "Codebase review over all tracked files",
            &workspace,
            AgentSoftware::Claude,
            &reviewers,
        )
        .await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;

        // Read through a SECOND connection to the same file, so what is
        // asserted is what the ledger holds rather than what this handle
        // remembers.
        let tenant = TenantContext::default();
        let database =
            ah_local_db::Database::open_sqlite_path(&ledger, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the ledger");
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let status_of = |reviewer: &'static str| {
            let store = &store;
            let id = reviewer_child_session_id(run_id, reviewer);
            async move {
                store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"))
                    .status
            }
        };

        // Premise: both children start non-terminal, or nothing below means
        // anything.
        for reviewer in ["security", "idioms"] {
            assert_eq!(
                status_of(reviewer).await,
                STATUS_RUNNING,
                "{reviewer} must start out running"
            );
        }

        // (1) ONE reviewer's agent exits.
        runs.reviewer_work_ended("security").await;
        let security = status_of("security").await;
        let idioms = status_of("idioms").await;
        assert_eq!(
            security, STATUS_FINISHED,
            "the reviewer that exited must say so immediately, not at the end of \
             the run"
        );
        assert_eq!(
            idioms, STATUS_RUNNING,
            "`idioms` is {idioms} after `security` exited. A sibling's exit must \
             not move this row, and the row must not be held at `running` \
             waiting for a batch either — this is the exact state the issue \
             measured, in which a finished reviewer and two untouched siblings \
             all read `running`"
        );

        // (2) The moved row ends the stream, and claims no verdict.
        assert_eq!(
            lifecycle_of_status(&security),
            SessionLifecycle::Ended,
            "{security} must end the stream, or a monitor strands on a reviewer \
             that has already exited"
        );
        assert_eq!(
            TerminalOutcome::from_status(&security),
            None,
            "{security} must carry NO outcome: the work ended, and how it ended \
             is not yet known. A reader that got a verdict out of this row would \
             be reading one the substrate has not computed"
        );

        // (3) Teardown releases this child's workspace, so its row may finally
        // carry its verdict — and still only its own row.
        runs.finish_reviewer("security", TerminalOutcome::Succeeded).await;
        assert_eq!(
            TerminalOutcome::from_status(&status_of("security").await),
            Some(TerminalOutcome::Succeeded),
            "a released child's row carries its outcome"
        );
        assert_eq!(
            status_of("idioms").await,
            STATUS_RUNNING,
            "settling `security` must still not touch `idioms`"
        );

        // (4) Monotonic. The backstop loop before the parent publishes calls
        // this for every child, including ones that already reported, so a
        // write that demoted a verdict to `finished` would lose the verdict
        // for every reviewer on the fan-out path.
        runs.reviewer_work_ended("security").await;
        assert_eq!(
            TerminalOutcome::from_status(&status_of("security").await),
            Some(TerminalOutcome::Succeeded),
            "replaying the work-ended transition over a verdict must be a no-op"
        );

        // And the sweep's two resource-aware answers, which are the reason
        // `settle_unfinished_reviewers` takes `children_released` at all.
        //
        // Nothing of this run's was released: `idioms` is still `running`, its
        // work ended with the run, and its workspace is demonstrably still
        // held. `finished` is the only true thing to write. Settling it as
        // `cancelled` here — which is what this did while `cancelled` was the
        // only terminal word available — would claim a verdict nobody reached.
        runs.finish_run(TerminalOutcome::Failed, false).await;
        assert_eq!(
            status_of("idioms").await,
            STATUS_FINISHED,
            "a reviewer whose run ended while its resources are still held is \
             `finished`, not `cancelled` and not left `running`"
        );
        assert_eq!(
            status_of("security").await,
            session_status_for(TerminalOutcome::Succeeded),
            "and the sweep still does not touch a reviewer that reported"
        );

        // Then the resources do go. A child that ran, exited and never
        // produced a verdict has had its substrate reclaimed, and that is the
        // one new fact — `reclaimed` adds it and claims nothing else.
        runs.finish_run(TerminalOutcome::Failed, true).await;
        assert_eq!(
            status_of("idioms").await,
            STATUS_RECLAIMED,
            "a verdict-free child whose resources went with the run is \
             `reclaimed`"
        );
        assert_eq!(
            status_of("security").await,
            session_status_for(TerminalOutcome::Succeeded),
            "a reported verdict survives every sweep"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_task_prompt_states_the_scope_without_quoting_the_material() {
        let prompt = review_task_prompt(
            "Codebase review over all tracked files\nTracked files: 4212",
            &["security".to_string(), "idioms".to_string()],
        );
        assert_eq!(
            prompt,
            "ah review: Codebase review over all tracked files (2 reviewers)"
        );
    }

    /// `stop_run` marks the run `stopped` with an end time, and settles its
    /// children first as a run with released resources does: a reviewer still
    /// `running` becomes `cancelled`, one that reported keeps its verdict.
    ///
    /// Real SQLite, read back through a second connection.
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_stop_run_stops_the_run_after_its_children() {
        let run_id = "6f1e5b0e-0000-4000-8000-0000000000b1";
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let runs = RunSessions::with_database_path(&path, run_id)
            .await
            .expect("open the session database");
        let reviewers = vec!["security".to_string(), "idioms".to_string()];
        let workspace = directory.path().join("checkout");
        runs.register_run(
            "stopped from outside",
            &workspace,
            AgentSoftware::Claude,
            &reviewers,
        )
        .await;
        runs.register_reviewers(&reviewers, &workspace, AgentSoftware::Claude).await;
        runs.finish_reviewer("idioms", TerminalOutcome::Succeeded).await;

        let database =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the ledger");
        let tenant = TenantContext::default();
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let read = |id: String| {
            let store = &store;
            async move {
                let row = store
                    .get(&id)
                    .await
                    .expect("read a session row")
                    .unwrap_or_else(|| panic!("{id} must have been registered"));
                (row.status, row.ended_at)
            }
        };
        let (before, ended_before) = read(run_id.to_string()).await;
        assert_eq!(
            (before.as_str(), ended_before),
            ("running", None),
            "vacuity: the run is live before it is stopped"
        );
        let idioms = read(reviewer_child_session_id(run_id, "idioms")).await.0;

        runs.stop_run().await;

        let (status, ended_at) = read(run_id.to_string()).await;
        assert_eq!(status, "stopped");
        assert!(ended_at.is_some(), "a stopped run records when it ended");
        assert_eq!(
            read(reviewer_child_session_id(run_id, "security")).await.0,
            session_status_for(TerminalOutcome::Cancelled),
            "a reviewer the stopped run never let finish is cancelled"
        );
        assert_eq!(
            read(reviewer_child_session_id(run_id, "idioms")).await.0,
            idioms,
            "a reviewer that reported keeps its verdict"
        );
    }

    /// FHA-M4: a registry handle on a hub whose state is in PostgreSQL, with
    /// no daemon performing its writes, never waits on the caller's path: a
    /// write is queued and answered at once, a query fails at once, and once
    /// the queue's deadline passes its writes are dropped. No write or read
    /// makes `daemon.sqlite` (`specs/Auto-Daemonization.md` § "Work that runs
    /// once per host").
    #[tokio::test]
    async fn on_a_hub_with_no_daemon_writes_queue_queries_fail_fast_and_no_file_is_made() {
        let dir = tempfile::tempdir().expect("state directory");
        let path = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test")
            .expect("the hub's marker");
        let deadline = Duration::from_secs(2);
        let runs = RunSessions::with_database_path(&path, "run-hub")
            .await
            .expect("a handle, which opens nothing")
            .with_hub_deadline(deadline);
        let started = std::time::Instant::now();
        runs.record_owner_pid(std::process::id()).await;
        runs.record_owner_pid(std::process::id()).await;
        assert_eq!(
            runs.run_status().await,
            None,
            "no daemon answered the query"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the caller waited {:?}",
            started.elapsed()
        );
        // The queue gives up at its deadline and drops what it holds.
        tokio::time::sleep(deadline + Duration::from_secs(1)).await;
        assert!(!path.exists(), "a write on a hub made {}", path.display());
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("list").count(),
            1,
            "only the marker"
        );
    }

    /// A daemon for a registry handle on a hub, which a test brings up and
    /// down: while down it does not answer; while up it performs every
    /// request it is sent and records the operation's name.
    ///
    /// A stub rather than a real daemon: these tests must bring the daemon up
    /// and down at chosen moments relative to the queue's deadlines, which a
    /// real daemon start cannot be timed to. The wire path itself (the control
    /// socket and the daemon's writer) is covered by the real-socket tests
    /// (`daemon_single_writer.rs`, `daemon::session_writer`'s tests).
    #[derive(Clone, Default)]
    struct StubDaemon {
        up: std::sync::Arc<std::sync::atomic::AtomicBool>,
        performed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl StubDaemon {
        fn set_up(&self, up: bool) {
            self.up.store(up, std::sync::atomic::Ordering::SeqCst);
        }

        fn performed(&self) -> Vec<String> {
            self.performed.lock().expect("lock").clone()
        }

        /// A registry handle on a hub over `path` that this daemon answers,
        /// whose queued writes each wait at most `deadline`.
        fn handle(&self, path: &Path, deadline: Duration) -> RunSessions {
            let daemon = self.clone();
            let route = SessionWriteRoute::stubbed(
                path,
                crate::session_write::StubRoute(std::sync::Arc::new(move |op: &SessionOp| {
                    if !daemon.up.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(Unavailable("the stub daemon is down".to_string()));
                    }
                    let name = serde_json::to_value(op).expect("encode")["op"]
                        .as_str()
                        .unwrap_or("?")
                        .to_string();
                    daemon.performed.lock().expect("lock").push(name);
                    Ok(match op {
                        SessionOp::RunStatus => SessionWriteReply::Status {
                            value: Some("running".to_string()),
                        },
                        _ => SessionWriteReply::Done,
                    })
                })),
            );
            RunSessions::with_parts(None, path, "run-queue", Some(route))
                .on_hub("this is a test hub".to_string())
                .with_hub_deadline(deadline)
        }
    }

    /// Wait up to `bound` for `condition`.
    async fn eventually(bound: Duration, condition: impl Fn() -> bool) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < bound {
            if condition() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        condition()
    }

    /// FHA-M4 (ra-cli-start's re-review, scenario A): once a handle's queue
    /// has given up on a write (its deadline passed with no daemon), a
    /// daemon that comes up later performs the handle's next write. The
    /// handle asks it directly again rather than queueing to a task that has
    /// ended and reporting the write done.
    #[tokio::test]
    async fn a_write_after_the_queue_gave_up_reaches_a_daemon_that_came_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let daemon = StubDaemon::default();
        let deadline = Duration::from_secs(1);
        let runs = daemon.handle(&path, deadline);
        runs.record_owner_pid(1).await;
        tokio::time::sleep(deadline + Duration::from_millis(1500)).await;
        assert!(daemon.performed().is_empty(), "no daemon was up");

        daemon.set_up(true);
        runs.record_owner_pid(2).await;
        assert!(
            eventually(Duration::from_secs(3), || daemon.performed().len() == 1).await,
            "the write after the queue gave up was not performed: {:?}",
            daemon.performed()
        );
        assert_eq!(runs.run_status().await.as_deref(), Some("running"));
    }

    /// FHA-M4 (scenario B): a queue that drained hands the handle back to the
    /// daemon, and a write that a later daemon restart sends to a new queue
    /// gets its own deadline, long after the first queue's would have passed.
    #[tokio::test]
    async fn a_write_queued_long_after_the_queue_drained_gets_its_own_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let daemon = StubDaemon::default();
        let deadline = Duration::from_secs(2);
        let runs = daemon.handle(&path, deadline);
        runs.record_owner_pid(1).await;
        daemon.set_up(true);
        assert!(
            eventually(Duration::from_secs(3), || daemon.performed().len() == 1).await,
            "the first write drained"
        );
        // Past the first write's deadline, the daemon restarts.
        tokio::time::sleep(deadline + Duration::from_millis(500)).await;
        daemon.set_up(false);
        runs.record_owner_pid(2).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        daemon.set_up(true);
        assert!(
            eventually(Duration::from_secs(3), || daemon.performed().len() == 2).await,
            "the write queued during the restart was dropped: {:?}",
            daemon.performed()
        );
    }

    /// FHA-M4: each queued write has its own deadline. A write queued behind
    /// one the queue gives up on is still performed when the daemon comes up
    /// within its own deadline.
    #[tokio::test]
    async fn each_queued_write_has_its_own_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let daemon = StubDaemon::default();
        let deadline = Duration::from_secs(2);
        let runs = daemon.handle(&path, deadline);
        runs.record_owner_pid(1).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        runs.record_owner_pid(2).await;
        // The first write's deadline passes; the second's has 1.5 s left.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        daemon.set_up(true);
        assert!(
            eventually(Duration::from_secs(3), || daemon.performed().len() == 1).await,
            "the second write was dropped with the first: {:?}",
            daemon.performed()
        );
    }

    /// SH-AREQ5 on a hub: only a held name refuses a launch. A check that
    /// could not be made (here, no daemon answering) passes, as the direct
    /// check's does; a held one refuses.
    #[tokio::test]
    async fn a_name_check_that_could_not_be_made_does_not_refuse_the_launch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let daemon = StubDaemon::default();
        let runs = daemon.handle(&path, Duration::from_secs(1));
        let requested = requested_name("hub-name", false);
        runs.refuse_a_held_name_for_launch(&requested)
            .await
            .expect("a check that could not be made passes");

        let held = RunSessions::with_parts(
            None,
            &path,
            "run-held",
            Some(SessionWriteRoute::stubbed(
                &path,
                crate::session_write::StubRoute(std::sync::Arc::new(|_: &SessionOp| {
                    Ok(SessionWriteReply::NameHeld {
                        name: "hub-name".to_string(),
                        holder_session_id: "ses-holder".to_string(),
                    })
                })),
            )),
        )
        .on_hub("this is a test hub".to_string());
        assert!(held.refuse_a_held_name_for_launch(&requested).await.is_err());
    }

    /// FHA-M4: a launch on a hub with no daemon answering does not wait for
    /// its session row, nor for the owner pid it records next: both queue, in
    /// order, off the launch path, and the launch returns long before the
    /// queue's deadline, without making `daemon.sqlite`.
    #[tokio::test]
    async fn a_launch_on_a_hub_with_no_daemon_returns_before_the_retry_deadline() {
        let dir = tempfile::tempdir().expect("state directory");
        let path = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test")
            .expect("the hub's marker");
        let deadline = Duration::from_secs(30);
        let runs = RunSessions::with_database_path(&path, "run-hub-launch")
            .await
            .expect("a handle")
            .with_hub_deadline(deadline);
        let requested = requested_name("hub-launch", false);
        let started = std::time::Instant::now();
        runs.try_register_launch(&named_launch(dir.path(), &requested))
            .await
            .expect("the launch goes on");
        // What a launch writes next queues behind its registration
        // (`crate::detach`'s owner pid, `ah review`'s dispatch).
        runs.record_owner_pid(std::process::id()).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the launch waited {:?} for a daemon that is not there",
            started.elapsed()
        );
        assert!(!path.exists(), "the launch made {}", path.display());
    }

    /// FHA-M4: what a registry writer with no daemon makes of the marker: the
    /// file on a host with none (or with no state directory yet), and never the
    /// file on a hub or with a marker it cannot use.
    #[test]
    fn a_registry_writer_reads_the_hub_from_the_marker() {
        let dir = tempfile::tempdir().expect("state directory");
        let path = dir.path().join("daemon.sqlite");
        assert_eq!(hub_reason(&path), None, "no marker: the file");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test").expect("marker");
        assert!(hub_reason(&path).is_some_and(|why| why.contains("PostgreSQL")));
        std::fs::write(
            ah_notification_routing::queue_location::marker_path(&path),
            "garbage",
        )
        .expect("write");
        assert!(
            hub_reason(&path).is_some_and(|why| why.contains("cannot tell")),
            "a marker it cannot use fails closed"
        );
        // A host that never ran a daemon: its first writer makes the
        // directory and the file, as before.
        let fresh = dir.path().join("never-started").join("daemon.sqlite");
        assert_eq!(hub_reason(&fresh), None);
    }

    /// A launch descriptor for `requested` in `workspace`, as
    /// `crate::detach::register_launch_session` builds one.
    fn named_launch<'a>(
        workspace: &'a Path,
        requested: &'a RequestedName,
    ) -> LaunchRunDescriptor<'a> {
        LaunchRunDescriptor {
            unit: "claude",
            role: "launch",
            worker_noun: "workers",
            prompt: "say something".to_string(),
            workspace_path: workspace,
            workspace_provider: None,
            continuous_snapshots: None,
            agent: Some(AgentSoftware::Claude),
            workers: &[],
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: ah_domain_types::OriginFrontEnd::Cli,
            description: None,
            name: Some(requested),
            manager: None,
        }
    }

    fn requested_name(name: &str, replace: bool) -> RequestedName {
        RequestedName {
            name: ah_domain_types::session_handle::SessionName::parse(name).expect("a valid name"),
            replace,
        }
    }

    /// The ids of the `tasks` rows in the database at `path`.
    async fn task_ids(path: &Path) -> Vec<String> {
        let db = ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
            .await
            .expect("reopen the database");
        let mut conn = db.pool().acquire().await.expect("acquire a connection");
        sqlx::query("SELECT id FROM tasks ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("list tasks")
            .iter()
            .map(|row| sqlx::Row::try_get::<String, _>(row, "id").expect("id"))
            .collect()
    }

    /// SH-AREQ5, the race: a name taken by another live session after the
    /// launch's own check passed is refused by the store as the row is
    /// written, and the registration removes the task row it wrote for the
    /// refused session, so the refused launch leaves nothing behind.
    ///
    /// The race is made deterministic by binding the name first and then
    /// entering the registration past its check
    /// ([`RunSessions::write_launch_rows`]), which is exactly the state a
    /// second launch that lost the race reaches.
    ///
    /// Fails if the write is not refused with `SessionNameHeld` naming the
    /// holder, or if the refused session's task (or session) row survives.
    ///
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Session-Handles.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sh_areq5_a_name_taken_in_the_race_refuses_the_write_and_leaves_no_task_row() {
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let requested = requested_name("raced@agent-upgrades", false);
        let holder_id = "6f1e5b0e-0000-4000-8000-0000000000a1";
        let loser_id = "6f1e5b0e-0000-4000-8000-0000000000a2";

        let holder = RunSessions::with_database_path(&path, holder_id).await.expect("open");
        holder
            .try_register_launch(&named_launch(directory.path(), &requested))
            .await
            .expect("premise: the holder takes the free name");

        let loser = RunSessions::with_database_path(&path, loser_id).await.expect("open");
        let descriptor = named_launch(directory.path(), &requested);
        let error = loser
            .write_launch_rows(&descriptor, &run_runtime_config(&descriptor))
            .await
            .expect_err("a held name is refused as the row is written");
        match error.downcast_ref::<ah_local_db::Error>() {
            Some(ah_local_db::Error::SessionNameHeld {
                holder_session_id, ..
            }) => assert_eq!(holder_session_id, holder_id),
            _ => panic!("expected SessionNameHeld, got {error:#}"),
        }

        assert_eq!(
            task_ids(&path).await,
            vec![holder_id.to_string()],
            "the refused launch's task row was left behind"
        );
        let tenant = TenantContext::default();
        assert!(
            ah_local_db::SessionStore::new(loser.database_for_tests().database().pool(), &tenant)
                .get(loser_id)
                .await
                .expect("read the sessions table")
                .is_none(),
            "the refused launch's session row was written"
        );
    }

    /// SH-AREQ5 is a refusal of a launch that has not started: a launch whose
    /// row already exists registers again (a detached child re-runs its
    /// launcher's registration) without being refused, even after another
    /// session took its name over with `--replace`.
    ///
    /// Fails if the second registration of the superseded session is refused,
    /// or if it takes the name back from the session that replaced it.
    ///
    /// @tag ah-cli
    /// @tag unit
    /// @spec specs/Session-Handles.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sh_areq5_a_registered_launch_registers_again_after_its_name_moves() {
        let directory = tempfile::tempdir().expect("a temp dir for the session database");
        let path = directory.path().join("daemon.sqlite");
        let name = "moved@agent-upgrades";
        let first_id = "6f1e5b0e-0000-4000-8000-0000000000b1";
        let second_id = "6f1e5b0e-0000-4000-8000-0000000000b2";

        let first = RunSessions::with_database_path(&path, first_id).await.expect("open");
        let asked = requested_name(name, false);
        first
            .try_register_launch(&named_launch(directory.path(), &asked))
            .await
            .expect("premise: the first launch takes the free name");
        let second = RunSessions::with_database_path(&path, second_id).await.expect("open");
        let replacing = requested_name(name, true);
        second
            .try_register_launch(&named_launch(directory.path(), &replacing))
            .await
            .expect("premise: --replace takes the name over");

        first
            .try_register_launch(&named_launch(directory.path(), &asked))
            .await
            .expect("an already registered launch is not refused when it registers again");

        let mut conn = first.db().database().pool().acquire().await.expect("connection");
        let current = ah_local_db::session_handles::SessionHandles::current_for(
            &mut conn,
            TenantContext::default().org_id().as_str(),
            second_id,
        )
        .await
        .expect("read the replacement's binding");
        assert_eq!(
            current.map(|binding| binding.handle.name.to_string()),
            Some(name.to_string()),
            "the replacement keeps the name"
        );
    }
}

#[cfg(test)]
mod daemon_wait_tests {
    use std::time::{Duration, Instant};

    /// A daemon that never answers costs the launch its bound, not the two
    /// minutes of the waits underneath, and the launch is told (`None`).
    #[tokio::test]
    async fn a_daemon_wait_that_never_ends_is_given_up_on_at_its_bound() {
        let started = Instant::now();
        let outcome = super::within_daemon_wait(
            Duration::from_millis(100),
            "starting the test daemon",
            std::future::pending::<()>(),
        )
        .await;
        assert!(outcome.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_daemon_wait_that_ends_in_time_returns_its_result() {
        let outcome =
            super::within_daemon_wait(Duration::from_secs(30), "starting the test daemon", async {
                7
            })
            .await;
        assert_eq!(outcome, Some(7));
    }

    #[test]
    fn the_launch_waits_for_the_daemon_far_less_than_the_discovery_timeout() {
        assert!(super::LAUNCH_DAEMON_WAIT < Duration::from_secs(120));
    }
}

/// RA-M1b S2: a handle whose daemon is gone writes the registry itself.
///
/// @tag integration
/// @spec specs/Auto-Daemonization.md
#[cfg(test)]
mod routing_tests {
    use super::*;

    /// A session registers when the daemon is down: the handle was routed, the
    /// daemon is not there, so it opens a pool of its own at that moment and
    /// writes the row (which the daemon then finds when it starts).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_registers_when_the_daemon_is_down() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("daemon.sqlite");
        let route = SessionWriteRoute::new(&path, dir.path().join("no-such-daemon.pid"));
        let runs = RunSessions::with_parts(None, &path, "run-daemon-down", Some(route));
        assert!(
            runs.db.get().is_none(),
            "a routed handle holds no pool before it needs one"
        );

        runs.register_run("daemon down", dir.path(), AgentSoftware::Acp, &[]).await;

        assert!(
            runs.db.get().is_some(),
            "the fallback pool opens for the write"
        );
        let db =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("reopen the file");
        let tenant = TenantContext::default();
        let row = ah_local_db::SessionStore::new(db.pool(), &tenant)
            .get("run-daemon-down")
            .await
            .expect("read the row");
        assert!(
            row.is_some(),
            "the session was registered through the fallback pool"
        );
    }

    /// A handle over a file of its own writes it directly: a daemon that owns
    /// another file (a test's, a supervisor's) declines, and the pool opens at
    /// once.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_handle_over_its_own_database_writes_it_directly() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("daemon.sqlite");
        let runs = RunSessions::with_database_path(&path, "run-direct").await.expect("a handle");
        assert!(runs.db.get().is_some());
        runs.register_run("direct", dir.path(), AgentSoftware::Acp, &[]).await;
        assert_eq!(runs.run_status().await.as_deref(), Some("running"));
    }
}
