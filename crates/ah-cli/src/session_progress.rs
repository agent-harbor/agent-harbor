// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **producer side** of the agent notification channel inside the CLI
//! (`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this
//! agent spawned", milestone M3).
//!
//! A command that spawns work uses this module to reach the queue the parent
//! agent's `ah agent notifications` is reading. The publishing contracts themselves —
//! one event per unit of work, coalescing, retraction on finish, no worker prose
//! — live in `ah_notification_routing::agent_session_producers`; what lives here
//! is the wiring that the CLI process needs and the crate cannot know:
//!
//!   * **whose queue.** The recipient is a *session*, never the work the
//!     process spawns: the run id is the event's **subject**, carried in the
//!     summary and in `follow_up`. Three sources can name the recipient and
//!     [`resolve_recipient_session`] states the precedence between them, which
//!     is this module's one interesting decision — see its documentation, and
//!     `specs/Agent-Notification-Channel.md` § "Whose queue a producer
//!     publishes to".
//!   * **which database.** The same file the recipient's `ah agent notifications`
//!     opens. A producer writing anywhere else is a channel that is silently
//!     empty — and "anywhere else" is not hypothetical: `ah review` gives each
//!     reviewer a private `daemon.sqlite`, and a direct launcher scrubs
//!     `AH_HOME` and `AH_DAEMON_DB_PATH` outright before the agent runs. So the
//!     recipient and its database are resolved **as a pair**; see
//!     [`ENV_SUPERVISOR_DAEMON_DB_PATH`].
//!   * **the threshold**, resolved through the standard configuration chain.
//!
//! ## Publishing never fails the work — except where publishing *is* the work
//!
//! [`ProgressChannel::publish_finished`] and [`ProgressChannel::note_slow`] are
//! best-effort and log rather than propagating. A review that completed must not
//! be reported as failed because a notification could not be appended — the
//! notification exists to tell a parent what happened, and turning its absence
//! into a different outcome would be worse than the silence it was meant to
//! replace. The failures are logged at `warn` so they are diagnosable.
//!
//! [`ProgressChannel::publish_issue_confirmed`] and
//! [`ProgressChannel::withdraw_issue_confirmed`] propagate instead, because
//! they are reached from `ah agent issue`, whose *whole purpose* is to publish.
//! A command that was asked to notify a supervisor and did not has failed, and
//! saying so is the opposite of the absence this module exists to remove.
//!
//! ## No recipient, no lines
//!
//! [`ProgressChannel::attach`] answers `None` when neither source names a
//! session: nothing launched this process inside one and it registered none of
//! its own. There is then nobody to notify, and writing events into a queue
//! whose key nothing resolves would only grow the database. That case is a
//! `debug` line rather than an absence, because the absence is what made a
//! two-hour run's silence take a database query to explain
//! (issue `2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself`, fixed in `d5bb1517ba`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel, FinishedRun,
    LandedMilestone, NotificationEvent, NotificationStore, ParkedSafetyPrompt, QueueWrite,
    QueueWriteForwarder, QueueWriteReply, ResolvedSlowThreshold, Retraction, SLOW_THRESHOLD_ENV,
    SLOW_THRESHOLD_KEY, SLOW_THRESHOLD_PER_COMMAND_KEY, SlowThresholdInputs, VerifiedConfirmation,
    VerifiedWithdrawal, register_anti_halting_producer, register_command_returned_producer,
    register_issue_confirmed_producer, register_m3_producers, register_proxy_silence_producer,
    register_safety_prompt_producer, register_workflow_milestone_producer, resolve_slow_threshold,
};
use tracing::{debug, warn};

/// Environment variable carrying the session this process runs inside — the
/// **first choice of recipient** for every event published here. Exported by
/// the session bootstrap, and the same variable `ah agent notifications` resolves
/// from.
///
/// It is not the only source. A command that registers a session of its own
/// publishes to *that* session when this variable is unset; the precedence,
/// and why it is this way round, is [`resolve_recipient_session`].
pub const ENV_SESSION_ID: &str = "AH_SESSION_ID";

/// Environment variable naming the **notification recipient**: the
/// supervising session whose [`ENV_SESSION_ID`] a launcher had to displace, and
/// the first choice of recipient when it is set.
///
/// It is inherited down the launch tree unchanged unless a launch explicitly
/// re-targets it, and it is **not** the direct parent: that is
/// [`ENV_PARENT_SESSION_ID`]. A reviewer's parent is its review-run node, while
/// its notifications belong to the agent that ran `ah review`
/// (`specs/Agent-Notification-Channel.md` § "The parent and the notification
/// recipient are two variables").
///
/// `AH_SESSION_ID` answers *which session am I*: a recorded sub-session needs
/// its own recording id in it, and twelve launching commands plus
/// `ah-lib/loops/spawn-parentage.ts` read it that way. The recipient of a
/// notification is a different fact — *which session is waiting on me* — and
/// while every process a session bootstrap launches directly has them equal, a
/// launcher that gives its child a session of its own does not. One variable
/// cannot carry both, so this is the second one
/// (issue `2026-10-03-a-launched-sub-sessions-notifications-cannot-reach-its-supervisor`, fixed in `99ed7203c0`).
///
/// It is exported by the component that displaces the child's inheritance —
/// `agent_launchers::recording_infrastructure_env_vars_for_session` — through
/// [`supervisor_channel_env_for_children`], and **never** by a person.
pub const ENV_NOTIFY_SESSION_ID: &str = "AH_NOTIFY_SESSION_ID";

/// **Deprecated** alias of [`ENV_NOTIFY_SESSION_ID`].
///
/// It used to carry both the direct parent and the notification recipient.
/// It now means only the recipient: every exporter writes it beside
/// [`ENV_NOTIFY_SESSION_ID`] with the same value, for binaries that predate the
/// split, and readers consult it only when [`ENV_NOTIFY_SESSION_ID`] is absent
/// ([`notify_session_from_env`]). Nothing reads it as the parent.
pub const ENV_SUPERVISOR_SESSION_ID: &str = "AH_SUPERVISOR_SESSION_ID";

/// Environment variable naming a sub-session's **direct parent**: the session
/// a blocker message is addressed to and the first of its recorded
/// `parent_session_ids`. Exported per launch by `sub_session_reporting` through
/// the agent's command environment, never inherited as a recipient, and never
/// a source of [`resolve_recipient_session`].
pub const ENV_PARENT_SESSION_ID: &str = "AH_PARENT_SESSION_ID";

/// Environment variable naming the daemon database that holds
/// [`ENV_NOTIFY_SESSION_ID`]'s queue.
///
/// Naming the right session is not enough. `ah review` points a reviewer's
/// `AH_HOME` and `AH_DAEMON_DB_PATH` at the **run's own** `daemon.sqlite` so the
/// run's recording daemon is private, and a direct launcher's final agent
/// process has those variables scrubbed outright
/// (`agent::start::INTERNAL_ENV_VARS`) — so a child that resolves its database
/// the ordinary way opens a file the supervisor's `ah agent notifications` has never
/// heard of, and an event appended there is as silent as no event at all.
///
/// So the recipient and the database it lives in travel **as a pair**: both are
/// exported together or neither is, and this one is honoured only when
/// [`ENV_NOTIFY_SESSION_ID`] is the source that named the recipient.
/// Honouring it on its own would redirect a run's own events into somebody
/// else's ledger.
pub const ENV_SUPERVISOR_DAEMON_DB_PATH: &str = "AH_SUPERVISOR_DAEMON_DB_PATH";

/// Environment variable carrying the organization the session was bootstrapped
/// for. There is deliberately no flag: a caller's claim about its own tenancy
/// must not be part of a command line.
pub const ENV_TENANT_ID: &str = "AH_TENANT_ID";

/// The most often the slow detector looks, however long the threshold is.
const MAX_SLOW_POLL: Duration = Duration::from_secs(60);

/// The least often it looks, so a short threshold in a test is still observed
/// promptly.
const MIN_SLOW_POLL: Duration = Duration::from_millis(100);

/// A publisher bound to one recipient session and organization.
pub struct ProgressChannel {
    progress: AgentSessionProgress,
    org_id: String,
    recipient_session: String,
    /// The same database, opened as the workspace feed's store, so the
    /// channel's session kinds also reach the recipient's workspace log
    /// (EP17, `specs/Coordinator-Agent.md` § "What it is fed"). `None` when
    /// it could not be opened: the channel still works without the mirror.
    feed: Option<FeedHandle>,
    /// The daemon-side writer the channel hands its queue writes and its feed
    /// mirror to; `None` for a channel built over a queue directly
    /// ([`Self::with_queue`]).
    forwarder: Option<Arc<dyn QueueWriteForwarder>>,
    /// Whether a publish failure caused by the database lock has been said on
    /// the terminal already, so a run that keeps failing says it once.
    said_lock_failure: std::sync::atomic::AtomicBool,
}

/// The [`ah_notification_routing::RateLimitWaitGate`] over the daemon
/// database: a session is waiting when its durable event log (or that of a
/// session it spawned) ends in an active `SessionWaitingForRateLimitReset`.
struct DurableRateLimitWaitGate {
    database: FeedHandle,
}

/// The daemon database as the workspace feed's store, opened **on first use**
/// (RA-M1b): a channel whose writes the daemon performs holds no descriptor on
/// `daemon.sqlite`. It is needed only for a direct mirror (the daemon could
/// not perform it) and for the wait gate's read of a session's durable event
/// log, which runs where a notification is about to be published.
#[derive(Clone)]
enum FeedHandle {
    /// Already open (a channel built with [`ProgressChannel::with_feed`]).
    Ready(Arc<ah_local_db::Database>),
    /// Opened by the first caller that needs it.
    Lazy(Arc<LazyFeed>),
}

struct LazyFeed {
    path: PathBuf,
    /// `Some` once opened. A failed open is not cached: the next use tries
    /// again, as a channel that never had the file open would.
    opened: tokio::sync::Mutex<Option<Arc<ah_local_db::Database>>>,
}

impl FeedHandle {
    fn lazy(path: &Path) -> Self {
        Self::Lazy(Arc::new(LazyFeed {
            path: path.to_path_buf(),
            opened: tokio::sync::Mutex::new(None),
        }))
    }

    /// The database, opening it if this is the first use; `None` (and a
    /// `warn`) when it cannot be opened.
    async fn database(&self) -> Option<Arc<ah_local_db::Database>> {
        match self {
            Self::Ready(database) => Some(database.clone()),
            Self::Lazy(lazy) => {
                let mut opened = lazy.opened.lock().await;
                if let Some(database) = opened.as_ref() {
                    return Some(database.clone());
                }
                match ah_local_db::Database::open_sqlite_path_with_migration_lock_wait(
                    &lazy.path,
                    // RA-M7b: opened for a mirrored line or a wait-gate read,
                    // and let go when idle.
                    &ah_local_db::PoolConfig {
                        min_connections: 0,
                        idle_timeout: Some(5),
                        ..ah_local_db::PoolConfig::default()
                    },
                    ah_local_db::MigrationLockWait::AtMost(
                        crate::run_sessions::launch_database_lock_wait(),
                    ),
                )
                .await
                {
                    Ok(database) => {
                        let database = Arc::new(database);
                        *opened = Some(database.clone());
                        Some(database)
                    }
                    Err(error) => {
                        warn!(
                            component = "ah-cli",
                            operation = "session_progress",
                            database = %lazy.path.display(),
                            "could not open the workspace feed; session notifications are not \
                             mirrored into it: {error:#}"
                        );
                        None
                    }
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl ah_notification_routing::RateLimitWaitGate for DurableRateLimitWaitGate {
    async fn waiting_until(&self, org_id: &str, session_id: &str) -> Option<u64> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        // The database is opened here, on first use: a read of the session's
        // durable event log, which has no daemon route yet (RA-M7).
        let database = self.database.database().await?;
        match ah_local_db::active_rate_limit_wait_in_tree(
            &database,
            org_id,
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            session_id,
            now_ms,
        )
        .await
        {
            Ok(wait) => wait.map(|wait| wait.reset_at_ms),
            Err(error) => {
                debug!(
                    component = "ah-cli",
                    operation = "session_progress",
                    session_id,
                    "could not read the session's rate-limit wait-out state: {error}"
                );
                None
            }
        }
    }
}

/// The producers every process that publishes to the channel arms, and that
/// the daemon arms when it publishes for one.
///
/// Admission follows a detector (`specs/Agent-Notification-Channel.md` §
/// "Delivery policy"), and each kind below has its detector in this binary.
pub fn publisher_allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    register_m3_producers(&mut allowlist);
    // M6's kind has its own registrar because it has its own detector
    // (`verify_confirmation`). This process has that detector — the
    // `ah agent issue` commands are in the same binary — so it arms the
    // kind here. Omitting this line makes every `issue.confirmed` publish
    // fail closed at admission, which is the default-deny posture working
    // as intended and is why the end-to-end cell notices.
    register_issue_confirmed_producer(&mut allowlist);
    // M7: the milestone integrity gate (`ah review milestone`, `ah
    // milestone complete`) runs in this binary, and the Anti-Halting
    // Monitor (`ah-command-trace-server`), whose conclusions are class 1,
    // is linked into it; M10 instantiates the monitor in live command
    // execution and attaches `Self::anti_halting_channel` to it. Each kind
    // is armed by its own registrar, because admission follows a detector.
    register_workflow_milestone_producer(&mut allowlist);
    register_anti_halting_producer(&mut allowlist);
    // M-S3: the safety-prompt recognizer and the acceptance gate run in
    // this binary too (`ah agent record`'s question pipe), and a prompt the
    // gate refuses to answer is the third class-1 kind. Its own registrar
    // for the same reason as the others, and load-bearing for the same
    // reason: without this line every park fails closed at admission, so
    // the halt the notification exists to make visible would be silent.
    register_safety_prompt_producer(&mut allowlist);
    // HD-AREQ2: the LLM proxy's session-silence detector raises the
    // fourth class-1 kind, and the recorder in this binary delivers it
    // (`specs/Halt-Discovery.md` § "Session silence detection"). Its own
    // registrar, following its own detector, and load-bearing the same
    // way: without this line every silence incident fails closed at
    // admission and the halt stays invisible.
    register_proxy_silence_producer(&mut allowlist);
    // HD-AREQ6 (H7 D6): the recorder's overload-resume rule gives up on a
    // session after `max_attempts` wakes, and that halt is a class-1 line
    // (`specs/Halt-Discovery.md` → Stop). Its own registrar, following its
    // own detector; without it the line fails closed at admission.
    ah_notification_routing::register_overload_resume_producer(&mut allowlist);
    // AAH-AREQ5 (ICH1 D5): the recorder in this binary owns the session's
    // background manager, whose hand-over observer is the detector of a
    // command coming back from a person — class 3, `command.returned`.
    // Without this line every return fails closed at admission and the agent
    // waits on a person who is already done.
    register_command_returned_producer(&mut allowlist);
    allowlist
}

impl ProgressChannel {
    /// Publish into `queue` on behalf of `recipient_session` inside `org_id`.
    ///
    /// [`Self::attach`] is the production path; this exists so a test can drive
    /// the real detector loop and the real publisher against a database it
    /// controls, without setting process-wide environment variables that would
    /// leak into every other test sharing the binary.
    pub fn with_queue(
        queue: AgentEventQueue,
        org_id: impl Into<String>,
        recipient_session: impl Into<String>,
    ) -> Self {
        Self {
            progress: AgentSessionProgress::new(queue, observation_source()),
            org_id: org_id.into(),
            recipient_session: recipient_session.into(),
            feed: None,
            forwarder: None,
            said_lock_failure: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Mirror the session kinds this channel publishes into the workspace
    /// feed of `database` (normally the same file the queue lives in).
    #[must_use]
    pub fn with_feed(self, database: Arc<ah_local_db::Database>) -> Self {
        // RAR5: the same database holds the sessions' durable event logs, so
        // the channel's watchdogs pause while a subject session (or a worker
        // it spawned) waits out its account's rate/usage limit.
        self.with_feed_handle(FeedHandle::Ready(database))
    }

    /// [`Self::with_feed`] over the file at `database`, opened on first use.
    #[must_use]
    fn with_lazy_feed(self, database: &Path) -> Self {
        self.with_feed_handle(FeedHandle::lazy(database))
    }

    fn with_feed_handle(mut self, feed: FeedHandle) -> Self {
        self.progress =
            self.progress.with_rate_limit_wait_gate(Arc::new(DurableRateLimitWaitGate {
                database: feed.clone(),
            }));
        self.feed = Some(feed);
        self
    }

    /// Mirror one published `session.*` event into the recipient session's
    /// workspace log. Best-effort like the publication itself: the entry's
    /// identity is the dedup key, so a republished or coalesced entry is
    /// mirrored once, and a failure here never fails the work.
    async fn mirror(&self, event: &NotificationEvent) {
        let Some(feed) = self.feed.as_ref() else {
            return;
        };
        let ts = event.ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if let Some(forwarder) = self.forwarder.as_ref() {
            let write = QueueWrite::MirrorToFeed {
                org_id: self.org_id.clone(),
                recipient_session: self.recipient_session.clone(),
                event_id: event.id,
                kind: event.kind.as_str().to_string(),
                summary: event.summary.clone(),
                subject: event.correlation_id.clone(),
                observed_at: ts.clone(),
            };
            match forwarder.forward(write).await {
                Ok(QueueWriteReply::Mirrored) => return,
                Ok(QueueWriteReply::Refused { kind, message })
                    if !kind.falls_back_to_direct_write() =>
                {
                    warn!(
                        component = "ah-cli",
                        operation = "session_progress",
                        event_id = event.id,
                        "the daemon could not mirror {} into the workspace feed ({kind:?}): \
                         {message}",
                        event.kind.as_str()
                    );
                    return;
                }
                // Unavailable, or declined as version skew: mirror directly,
                // as a process with no daemon always has.
                Ok(_) | Err(_) => {}
            }
        }
        let Some(feed) = feed.database().await else {
            return;
        };
        let notification = ah_local_db::SessionNotification {
            org_id: &self.org_id,
            recipient_session: &self.recipient_session,
            event_id: event.id,
            kind: event.kind.as_str(),
            summary: &event.summary,
            subject: event.correlation_id.as_deref(),
            observed_at: &ts,
        };
        if let Err(error) =
            ah_local_db::workspace_feed::record_session_notification(feed.pool(), &notification)
                .await
        {
            warn!(
                component = "ah-cli",
                operation = "session_progress",
                event_id = event.id,
                "could not mirror {} into the workspace feed: {error:#}",
                event.kind.as_str()
            );
        }
    }

    /// Attach to the queue of the session this process publishes to, or `None`
    /// when neither source names one.
    ///
    /// `registered_session` is the session **this run registered for itself**,
    /// when it has one — `RunSessions::run_id`, threaded in from the
    /// caller because only the caller knows whether the registration happened.
    /// [`resolve_recipient_session`] decides between it and [`ENV_SESSION_ID`].
    ///
    /// The database is opened **read/write but never created**: a producer is
    /// not a schema owner, and conjuring an empty database would make a
    /// misconfigured path look like a quiet channel. Its absence is a `debug`
    /// line, not an error — running `ah review` outside a session is ordinary.
    pub async fn attach(registered_session: Option<&str>) -> Option<Self> {
        let supervisor = supervisor_channel_from_env();
        let recipient = recipient_or_log(
            registered_session,
            non_empty(std::env::var(ENV_SESSION_ID).ok()).as_deref(),
            supervisor.as_ref().map(|channel| channel.session_id.as_str()),
        )?;
        let org_id = non_empty(std::env::var(ENV_TENANT_ID).ok())
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        // The recipient and the database are chosen together, which is the
        // whole of the second half of the filed defect: a supervising session
        // named in a database this process cannot see is the same silence as no
        // recipient at all. The override applies **only** when the supervising
        // session is what named the recipient — a run publishing to its own
        // registration keeps its own ledger.
        let supervisor_database = match recipient.source {
            RecipientSource::SupervisingSession => {
                supervisor.as_ref().and_then(|channel| channel.database.clone())
            }
            RecipientSource::EnclosingSession | RecipientSource::OwnRegistration => None,
        };
        let database = match supervisor_database {
            Some(path) => path,
            None => match ah_local_db::Database::default_daemon_path() {
                Ok(path) => path,
                Err(error) => {
                    warn!(
                        component = "ah-cli",
                        operation = "session_progress",
                        "could not determine the daemon database path; publishing no \
                         notifications: {error:#}"
                    );
                    return None;
                }
            },
        };
        let channel = Self::open(&database, &org_id, &recipient.session_id).await?;
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            recipient_session = %recipient.session_id,
            recipient_source = recipient.source.as_str(),
            database = %database.display(),
            "publishing notifications to {}",
            recipient.source.describe_queue()
        );
        Some(channel)
    }

    /// Open the publisher for `recipient_session` inside `org_id` against the
    /// queue in `database`, with the admitted classes armed.
    ///
    /// Split out of [`Self::attach`] so the one place the allowlist is armed
    /// stays one place. [`Self::attach`] is the path for a process publishing
    /// **its own** events, where the recipient and the database are resolved
    /// from the environment; this is the path for a process publishing on
    /// behalf of **another** one it is hosting an endpoint for
    /// (`crate::supervisor_notify`), where both are already fixed by the scope
    /// the endpoint was bound with and resolving them again would be the bug.
    ///
    /// The database is opened read/write but **never created**: a producer is
    /// not a schema owner, and conjuring an empty database would make a
    /// misconfigured path look like a quiet channel.
    pub async fn open(database: &Path, org_id: &str, recipient_session: &str) -> Option<Self> {
        let forwarder: Arc<dyn QueueWriteForwarder> = Arc::new(
            crate::queue_forwarder::DaemonQueueForwarder::for_database(database),
        );
        Self::open_with_forwarder(database, org_id, recipient_session, forwarder).await
    }

    /// [`Self::open`] with the daemon's forwarder given, so a test can stand in
    /// for the daemon.
    ///
    /// **Nothing is opened here** (RA-M1b, `specs/Auto-Daemonization.md` §
    /// "Work that runs once per host"). The daemon owns the file and its
    /// schema and performs the channel's writes; a process whose writes the
    /// daemon performs holds no descriptor on `daemon.sqlite`. The store is
    /// created lazily and prepares the file itself the first time something
    /// uses it directly ([`NotificationStore::lazy_at_url`]): a write the
    /// daemon declined, or a read the queue makes through its own pool (the
    /// retraction lookup of `publish_finished`; reads have no daemon route
    /// until RA-M7). The workspace feed is opened on its first use
    /// ([`FeedHandle`]).
    pub(crate) async fn open_with_forwarder(
        database: &Path,
        org_id: &str,
        recipient_session: &str,
        daemon: Arc<dyn QueueWriteForwarder>,
    ) -> Option<Self> {
        if !database.exists() {
            debug!(
                component = "ah-cli",
                operation = "session_progress",
                database = %database.display(),
                recipient_session = %recipient_session,
                "no session database at the resolved path; publishing no notifications"
            );
            return None;
        }
        // Under `AH_DAEMON_DB_DIRECT_OPEN=refuse` the run publishes nothing:
        // the writes go through the daemon, but the retraction lookup, the
        // feed and a write the daemon declined would still open the file
        // directly (`crate::daemon::direct_db_open`).
        if crate::daemon::direct_db_open::skip_direct_daemon_db_open(
            "publishing this run's notifications (the queue and the workspace feed)",
        ) {
            return None;
        }
        let url = format!("sqlite:{}", database.display());
        let store = match NotificationStore::lazy_at_url(&url) {
            Ok(store) => store,
            Err(error) => {
                warn!(
                    component = "ah-cli",
                    operation = "session_progress",
                    database = %database.display(),
                    "could not describe the notification store; publishing no notifications: \
                     {error:#}"
                );
                return None;
            }
        };
        // Every publishing process arms the same producers, and the daemon arms
        // them again when it performs the write on a viewer's behalf
        // (`daemon::queue_writer`), so the list lives in one place.
        let allowlist = publisher_allowlist();
        // The daemon owns the file: this process asks it to perform the queue's
        // writes, and writes them itself only when it cannot be reached
        // (`specs/Agent-Notification-Channel.md` § "The daemon is the single
        // writer"). The store connects, and prepares the file, only when
        // something uses it directly (`NotificationStore::lazy_at_url`).
        let forwarder = daemon;
        let queue =
            AgentEventQueue::new(store.pool().clone(), allowlist).with_forwarder(forwarder.clone());
        let mut channel = Self::with_queue(queue, org_id, recipient_session);
        channel.forwarder = Some(forwarder);
        // The workspace feed lives in the same file; it is opened when first
        // needed, best-effort (`crate::run_sessions::LAUNCH_DATABASE_LOCK_WAIT`).
        Some(channel.with_lazy_feed(database))
    }

    /// A publish that failed, logged at `warn` as it always was, and — once per
    /// channel — said on the terminal when the cause is the daemon database's
    /// lock or the daemon not answering in time. Those are the failures that
    /// used to look like a hang: the run waited, then went on without the
    /// notification and said nothing.
    fn publish_failed(&self, what: &str, subject: &str, error: &dyn std::fmt::Display) {
        let text = error.to_string();
        warn!(
            component = "ah-cli",
            operation = "session_progress",
            subject = %subject,
            "could not publish {what}: {text}"
        );
        let waited_on_the_daemon = ah_local_db::is_lock_timeout_message(&text)
            || text.contains("the daemon did not perform the write within");
        if waited_on_the_daemon
            && !self.said_lock_failure.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "ah: the notification channel could not publish {what} for this run \
                     because the daemon database (daemon.sqlite) stayed locked by another \
                     process; the run goes on without it: {text}\n"
                ),
            );
        }
    }

    /// Publish the one `session.finished` for `run`, retracting any standing
    /// `session.slow` for the same subject.
    pub async fn publish_finished(&self, run: &FinishedRun) {
        match self.progress.publish_finished(&self.org_id, &self.recipient_session, run).await {
            Ok(event) => {
                debug!(
                    component = "ah-cli",
                    operation = "session_progress",
                    event_id = event.id,
                    subject = %run.subject_id,
                    "published session.finished"
                );
                self.mirror(&event).await;
            }
            Err(error) => self.publish_failed(
                "session.finished",
                &run.subject_id,
                &format_args!("{error:#}"),
            ),
        }
    }

    /// Publish or update the one `session.slow` for `subject_id`.
    pub async fn note_slow(
        &self,
        unit: &str,
        subject_id: &str,
        elapsed: Duration,
        threshold: Duration,
    ) {
        match self
            .progress
            .note_slow(
                &self.org_id,
                &self.recipient_session,
                unit,
                subject_id,
                elapsed,
                threshold,
            )
            .await
        {
            Ok(Some(event)) => self.mirror(&event).await,
            Ok(None) => {}
            Err(error) => {
                self.publish_failed("session.slow", subject_id, &format_args!("{error:#}"))
            }
        }
    }

    /// Publish the one `workflow.milestone_landed` for `landed`.
    ///
    /// Best-effort, like [`Self::publish_finished`]: the milestone closed
    /// whether or not the notification landed, and a gate that reported a
    /// closed milestone as failed because a line could not be appended would
    /// be lying about the plan. A failure is logged at `warn`.
    pub async fn publish_milestone_landed(
        &self,
        landed: &LandedMilestone<'_>,
    ) -> Option<NotificationEvent> {
        match self
            .progress
            .publish_milestone_landed(&self.org_id, &self.recipient_session, landed)
            .await
        {
            Ok(event) => {
                debug!(
                    component = "ah-cli",
                    operation = "session_progress",
                    event_id = event.id,
                    recipient_session = %self.recipient_session,
                    milestone = landed.milestone_id,
                    "published workflow.milestone_landed"
                );
                Some(event)
            }
            Err(error) => {
                warn!(
                    component = "ah-cli",
                    operation = "session_progress",
                    recipient_session = %self.recipient_session,
                    milestone = landed.milestone_id,
                    "could not publish workflow.milestone_landed: {error:#}"
                );
                None
            }
        }
    }

    /// Publish the one `safety.prompt.parked` for a destructive-removal
    /// confirmation the acceptance gate refused to answer in
    /// `subject_session` (`specs/Agent-Safety-Prompts.md` § "Auto-accepting
    /// safety prompts").
    ///
    /// Best-effort, like [`Self::publish_finished`] and
    /// [`Self::publish_milestone_landed`], and for a sharper reason: the caller
    /// is the recorder that owns the agent's terminal, the prompt is parked
    /// whether or not a line was appended, and a recorder that failed over a
    /// notification would turn a halt somebody can still answer into a dead
    /// session. A failure is logged at `warn`.
    ///
    /// `None` also covers a park that named no request — see
    /// [`AgentSessionProgress::publish_safety_prompt_parked`], which refuses it
    /// rather than correlating every prompt in the session onto one entry.
    ///
    /// [`AgentSessionProgress::publish_safety_prompt_parked`]: ah_notification_routing::AgentSessionProgress::publish_safety_prompt_parked
    pub async fn publish_safety_prompt_parked(
        &self,
        subject_session: &str,
        parked: &ParkedSafetyPrompt,
    ) -> Option<NotificationEvent> {
        match self
            .progress
            .publish_safety_prompt_parked(
                &self.org_id,
                &self.recipient_session,
                subject_session,
                parked,
            )
            .await
        {
            Ok(Some(event)) => {
                debug!(
                    component = "ah-cli",
                    operation = "session_progress",
                    event_id = event.id,
                    recipient_session = %self.recipient_session,
                    subject_session = %subject_session,
                    gate_refusal = parked.gate_refusal.as_str(),
                    "published safety.prompt.parked"
                );
                Some(event)
            }
            Ok(None) => {
                warn!(
                    component = "ah-cli",
                    operation = "session_progress",
                    subject_session = %subject_session,
                    "a parked safety prompt carried no request id and was not published"
                );
                None
            }
            Err(error) => {
                warn!(
                    component = "ah-cli",
                    operation = "session_progress",
                    recipient_session = %self.recipient_session,
                    subject_session = %subject_session,
                    gate_refusal = parked.gate_refusal.as_str(),
                    "could not publish safety.prompt.parked: {error:#}"
                );
                None
            }
        }
    }

    /// The class-1 consumer for commands running in `subject_session`,
    /// publishing into this channel's recipient queue.
    ///
    /// Install the Anti-Halting Monitor's `LadderEventForwarder` beside the
    /// monitor and hand its receiver to [`AntiHaltingChannel::run`]: every
    /// stall the monitor concludes then reaches this recipient as one
    /// `stall.concluded` line, and nothing the ladder does on the way does.
    /// For a command in the agent's **own** session, open the channel with
    /// [`Self::open`] for that session — [`Self::attach`] resolves the
    /// *supervising* session, which is the recipient for progress of spawned
    /// work, not for the agent's own commands.
    #[must_use]
    pub fn anti_halting_channel(&self, subject_session: &str) -> AntiHaltingChannel {
        AntiHaltingChannel::new(
            self.progress.clone(),
            self.org_id.clone(),
            self.recipient_session.clone(),
            subject_session,
        )
    }

    /// The Class 1 publisher for `subject_session`'s **parked safety
    /// prompts**, appending on the current runtime.
    ///
    /// The shape `anti_halting_channel` has, for the same reason: the party
    /// that owns the channel is this layer, and the party that needs a
    /// synchronous publisher is the recorder's question pipe, which runs in a
    /// settle loop and cannot await. Built here so the recorder never has to
    /// know which database or tenant the session's queue belongs to.
    ///
    /// Returns `None` when there is no runtime to append on, because a
    /// publisher that cannot spawn its append would silently drop every park.
    pub fn safety_prompt_notifier(
        &self,
        subject_session: &str,
    ) -> Option<ah_notification_routing::agent_session_safety_prompt::ProductionSafetyPromptNotifier>
    {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        Some(
            ah_notification_routing::agent_session_safety_prompt::ProductionSafetyPromptNotifier::new(
                self.progress.clone(),
                self.org_id.clone(),
                self.recipient_session.clone(),
                subject_session,
                handle,
            ),
        )
    }

    /// The Class 1 publisher a silent session's incidents are delivered
    /// through (HD-AREQ2, `specs/Halt-Discovery.md` § "Session silence
    /// detection").
    ///
    /// The shape `anti_halting_channel` has, and for the same reason: this
    /// layer knows the session's notification database and its tenant, and
    /// the recorder — which is the party that decides whether a silence is a
    /// halt — only needs something it can call.
    #[must_use]
    pub fn proxy_silence_notifier(
        &self,
        subject_session: &str,
    ) -> ah_notification_routing::ProductionProxySilenceNotifier {
        ah_notification_routing::ProductionProxySilenceNotifier::new(
            self.progress.clone(),
            self.org_id.clone(),
            self.recipient_session.clone(),
            subject_session,
        )
    }

    /// The session whose queue this channel publishes to.
    ///
    /// Exposed so a command whose *whole purpose* is to publish can name the
    /// recipient in its own output: `ah agent issue confirmed` has nothing else
    /// to report, and "published" without saying where would send a caller
    /// looking for the event in the wrong queue.
    #[must_use]
    pub fn recipient_session(&self) -> &str {
        &self.recipient_session
    }

    /// Publish the one `issue.confirmed` for a verified confirmation.
    ///
    /// **Not best-effort, unlike its neighbours.** `publish_finished` and
    /// `note_slow` swallow their errors because the work they report on
    /// succeeded or failed on its own and must not be re-judged by whether a
    /// notification landed. Here publishing *is* the work the caller asked for,
    /// so a failure is the command's failure and is returned.
    pub async fn publish_issue_confirmed(
        &self,
        confirmation: &VerifiedConfirmation,
    ) -> anyhow::Result<NotificationEvent> {
        let event = self
            .progress
            .publish_issue_confirmed(&self.org_id, &self.recipient_session, confirmation)
            .await?;
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            event_id = event.id,
            recipient_session = %self.recipient_session,
            "published issue.confirmed"
        );
        Ok(event)
    }

    /// Retract a standing `issue.confirmed` whose artifact is gone.
    ///
    /// `Ok(None)` when nothing was standing — see
    /// [`AgentSessionProgress::withdraw_issue_confirmed`].
    ///
    /// [`AgentSessionProgress::withdraw_issue_confirmed`]: ah_notification_routing::AgentSessionProgress::withdraw_issue_confirmed
    pub async fn withdraw_issue_confirmed(
        &self,
        withdrawal: &VerifiedWithdrawal,
    ) -> anyhow::Result<Option<Retraction>> {
        let retraction = self
            .progress
            .withdraw_issue_confirmed(&self.org_id, &self.recipient_session, withdrawal)
            .await?;
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            recipient_session = %self.recipient_session,
            retracted = retraction.is_some(),
            "withdrew issue.confirmed"
        );
        Ok(retraction)
    }
}

/// Which of the three sources named the recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientSource {
    /// [`ENV_SUPERVISOR_SESSION_ID`]: the enclosing session a launcher
    /// displaced, carried explicitly because the child's own
    /// [`ENV_SESSION_ID`] now names the child.
    SupervisingSession,
    /// [`ENV_SESSION_ID`]: the session this process was launched *inside*, set
    /// by whoever launched it.
    EnclosingSession,
    /// The session this run registered for itself.
    OwnRegistration,
}

impl RecipientSource {
    /// A stable token for the log line, so an operator can grep which source
    /// won without parsing prose.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SupervisingSession => "supervising_session",
            Self::EnclosingSession => "enclosing_session",
            Self::OwnRegistration => "own_registration",
        }
    }

    /// How the `debug` line names the queue this source resolved to.
    #[must_use]
    pub fn describe_queue(self) -> &'static str {
        match self {
            Self::SupervisingSession => "the supervising session's queue",
            Self::EnclosingSession => "the enclosing session's queue",
            Self::OwnRegistration => "this run's own session queue",
        }
    }
}

/// The supervising session a launcher displaced, and the database its monitor
/// reads — the pair carried by [`ENV_SUPERVISOR_SESSION_ID`] and
/// [`ENV_SUPERVISOR_DAEMON_DB_PATH`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorChannel {
    /// The session whose `ah agent notifications` is the reader.
    pub session_id: String,
    /// The daemon database holding that session's queue, when the exporter
    /// carried one. `None` falls back to this machine's own daemon database,
    /// which is the right answer whenever nothing redirected it.
    pub database: Option<PathBuf>,
}

/// Read the supervisor channel this process was launched with, if any.
///
/// A blank session id counts as absent, for the same reason a blank
/// [`ENV_SESSION_ID`] does: it would key a queue nothing can open.
#[must_use]
pub fn supervisor_channel_from_env() -> Option<SupervisorChannel> {
    let session_id = notify_session_from_env()?;
    Some(SupervisorChannel {
        session_id,
        database: non_empty(std::env::var(ENV_SUPERVISOR_DAEMON_DB_PATH).ok()).map(PathBuf::from),
    })
}

/// The notification recipient this process carries: [`ENV_NOTIFY_SESSION_ID`],
/// else its deprecated alias [`ENV_SUPERVISOR_SESSION_ID`]. Blank counts as
/// absent in both.
#[must_use]
pub fn notify_session_from_env() -> Option<String> {
    non_empty(std::env::var(ENV_NOTIFY_SESSION_ID).ok())
        .or_else(|| non_empty(std::env::var(ENV_SUPERVISOR_SESSION_ID).ok()))
}

/// The recipient variables for `session_id`: the name and its deprecated
/// alias, always together and always equal.
fn notify_session_env(session_id: &str) -> Vec<(String, String)> {
    vec![
        (ENV_NOTIFY_SESSION_ID.to_string(), session_id.to_string()),
        (
            ENV_SUPERVISOR_SESSION_ID.to_string(),
            session_id.to_string(),
        ),
    ]
}

/// The supervisor-channel variables to export into a child whose own
/// [`ENV_SESSION_ID`] or daemon database this process is about to replace.
///
/// Two production sites call this, each where a launch breaks the ordinary
/// channel, and nothing else should: the direct launcher's recorded re-exec
/// (`agent_launchers::recording_infrastructure_env_vars_for_session`, which
/// overwrites `AH_SESSION_ID` with a recording id of its own), and the
/// detached run's spawn (`detach::launch_detached_run`, whose child starts
/// from the daemon's sanitized environment, without `AH_SESSION_ID`). Either
/// break alone is enough to lose the supervisor, so each exports the pair.
/// (`ah review`'s reviewers are daemon sessions, launched through the same
/// launcher.)
///
/// ## An existing channel is forwarded, not re-derived — and why that way round
///
/// When this process already carries a supervisor channel, it is passed on
/// verbatim rather than replaced by the ambient `AH_SESSION_ID`. The reader this
/// variable exists for is an agent with an `ah agent notifications` attached to its
/// own queue, and the id a launcher puts in `AH_SESSION_ID` is a **recording
/// id**. Sub-session launches now record its parentage in a `sessions` row,
/// but that does not attach a monitor waiting on its children. Pointing
/// a grandchild at it would address the one reader that cannot be reached
/// instead of the one that can, so the channel names the outermost session that
/// is genuinely being supervised and every further launch forwards it.
///
/// The database is resolved **here**, in the process whose view of it is still
/// the supervisor's, because by the time the child runs it has been redirected
/// or scrubbed.
#[must_use]
pub fn supervisor_channel_env_for_children() -> Vec<(String, String)> {
    if let Some(channel) = supervisor_channel_from_env() {
        let mut env = notify_session_env(&channel.session_id);
        if let Some(database) = channel.database {
            env.push((
                ENV_SUPERVISOR_DAEMON_DB_PATH.to_string(),
                database.to_string_lossy().into_owned(),
            ));
        }
        return env;
    }
    let Some(session_id) = non_empty(std::env::var(ENV_SESSION_ID).ok()) else {
        // Nothing is supervising this process, so there is no channel to hand
        // on. A child launched from here resolves its recipient the ordinary
        // way, which since M5 is its own registration.
        return Vec::new();
    };
    let mut env = notify_session_env(&session_id);
    match ah_local_db::Database::default_daemon_path() {
        Ok(database) => env.push((
            ENV_SUPERVISOR_DAEMON_DB_PATH.to_string(),
            database.to_string_lossy().into_owned(),
        )),
        Err(error) => warn!(
            component = "ah-cli",
            operation = "session_progress",
            "could not resolve the supervising session's daemon database; a launched \
             sub-session will fall back to its own: {error:#}"
        ),
    }
    env
}

/// The queue every event is addressed to, and where its id came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    /// The session whose queue receives the events.
    pub session_id: String,
    /// Which source named it.
    pub source: RecipientSource,
}

/// Decide whose queue a producer in this process publishes to.
///
/// `registered_session` is the session this run registered for itself (`None`
/// for a command that registers none, or whose registration failed);
/// `enclosing_session` is [`ENV_SESSION_ID`] as read from the environment; and
/// `supervising_session` is [`notify_session_from_env`], the enclosing
/// session a launcher displaced. Blank or whitespace-only values in any source
/// are treated as absent, so an exported-but-empty variable cannot become a
/// recipient nothing resolves.
///
/// ## The precedence, and why it is this way round
///
/// **An enclosing session wins; the run's own registration is the fallback.**
/// M6 refines *which* variable names the enclosing session without touching
/// that order: an explicitly carried supervising session outranks
/// [`ENV_SESSION_ID`], because when the two differ it is because a launcher
/// overwrote `AH_SESSION_ID` with a recording id naming **this** process, and
/// publishing to that is a child reporting to itself. The run's own
/// registration remains last of the three.
///
/// Both of these have to stay true at once, and they are different facts:
///
///   * *an agent sets [`ENV_SESSION_ID`] for the processes it launches*, so a
///     child reports to the agent that is waiting on it. That reader cannot
///     poll — it has a turn to finish — and its `ah agent notifications` is attached
///     to **its own** session's queue. Nothing propagates an event up a
///     parentage chain, so addressing it anywhere else is silence as far as
///     that reader is concerned. Inverting the precedence would redirect every
///     detached child's `session.finished` away from the supervisor that
///     launched it, because a detached child *does* hold a registration of its
///     own (`detach::LaunchSettlement`).
///
///     Which variable carries that agent's id depends on what the launch did to
///     the environment: [`ENV_SESSION_ID`] for every process a session
///     bootstrap starts directly, and [`ENV_SUPERVISOR_SESSION_ID`] once a
///     launcher has given the child a recording id of its own. That is the
///     whole of
///     issue `2026-10-03-a-launched-sub-sessions-notifications-cannot-reach-its-supervisor`, fixed in `99ed7203c0`:
///     a reviewer's confirmation was keyed by the reviewer, in a database
///     nobody had open.
///   * *a run is its own session.* Since M8 of the notification campaign — and
///     for all twelve launching commands since M4 of this one — a run registers
///     a session row before it starts work. When nothing launched it inside a
///     session there is still a resolvable recipient, which is the run itself,
///     and the events wait in a queue `ah agent notifications --session <run-id>` can
///     open because the row exists.
///
/// The fallback is the whole of
/// issue `2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself`, fixed in `d5bb1517ba`: a
/// detached three-reviewer run crossed its one-hour soft threshold and
/// published no `session.slow` at all, because the environment was the only
/// source and the launching shell had named no session. The case that most
/// needs the channel — a detached run whose caller has exited — was the case
/// least likely to have an ambient [`ENV_SESSION_ID`].
#[must_use]
pub fn resolve_recipient_session(
    registered_session: Option<&str>,
    enclosing_session: Option<&str>,
    supervising_session: Option<&str>,
) -> Option<Recipient> {
    let named = |value: Option<&str>| {
        value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
    };
    if let Some(session_id) = named(supervising_session) {
        return Some(Recipient {
            session_id,
            source: RecipientSource::SupervisingSession,
        });
    }
    if let Some(session_id) = named(enclosing_session) {
        return Some(Recipient {
            session_id,
            source: RecipientSource::EnclosingSession,
        });
    }
    Some(Recipient {
        session_id: named(registered_session)?,
        source: RecipientSource::OwnRegistration,
    })
}

/// [`resolve_recipient_session`], with the unresolvable case logged rather than
/// left as an absence.
///
/// The absence is what cost a two-hour run its slow detector: the producer
/// never attached, there was no `recipient_session` line at debug level, and
/// establishing *why* took a query against the daemon database. One line names
/// both sources it looked at, so the next occurrence is a log line instead of
/// an investigation.
fn recipient_or_log(
    registered_session: Option<&str>,
    enclosing_session: Option<&str>,
    supervising_session: Option<&str>,
) -> Option<Recipient> {
    let resolved =
        resolve_recipient_session(registered_session, enclosing_session, supervising_session);
    if resolved.is_none() {
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            environment_variable = ENV_SESSION_ID,
            supervisor_variable = ENV_NOTIFY_SESSION_ID,
            "publishing no notifications: this command registered no session of its own, and \
             neither AH_NOTIFY_SESSION_ID (alias AH_SUPERVISOR_SESSION_ID) nor AH_SESSION_ID names an enclosing session, \
             so there is no queue to publish to"
        );
    }
    resolved
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

/// Where the event was observed. The host is the honest answer for a producer
/// running on the caller's machine.
fn observation_source() -> String {
    let host = hostname().unwrap_or_else(|| "localhost".to_string());
    format!("executor:{host}")
}

fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| non_empty(std::env::var("HOSTNAME").ok()))
}

/// Resolve `command`'s soft threshold through the standard configuration chain
/// (`specs/Configuration.md`).
///
/// `flag` is the CLI layer and is `Option<&str>` precisely because a clap
/// `default_value` would be indistinguishable from an explicit override and
/// would stomp on every file layer. The environment and the merged file layers
/// are read here; the merge itself is `config-core`'s, so this function does not
/// re-implement layering.
///
/// A malformed value is **not** silently replaced by the default: it is logged
/// with the layer that held it and the default is used, because refusing to run
/// `ah review` over a typo in a notification threshold would be a worse trade
/// than the signal firing at the wrong time. The loud line is what makes it
/// diagnosable, and `resolve_slow_threshold`'s own contract (an error, not a
/// fall-through) is what keeps a programmatic caller honest.
pub fn slow_threshold_for(command: &str, repo_root: Option<&Path>, flag: Option<&str>) -> Duration {
    let inputs = SlowThresholdInputs {
        flag: flag.map(str::to_string),
        environment: non_empty(std::env::var(SLOW_THRESHOLD_ENV).ok()),
        per_command: config_table(repo_root, SLOW_THRESHOLD_PER_COMMAND_KEY),
        global: config_string(repo_root, SLOW_THRESHOLD_KEY),
    };
    match resolve_slow_threshold(command, &inputs) {
        Ok(ResolvedSlowThreshold { threshold, source }) => {
            debug!(
                component = "ah-cli",
                operation = "session_progress",
                command,
                threshold_seconds = threshold.as_secs(),
                source = source.as_str(),
                "resolved the session.slow soft threshold"
            );
            threshold
        }
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "session_progress",
                command,
                "the configured session.slow threshold is unusable, falling back to the \
                 built-in default: {error}"
            );
            ah_notification_routing::DEFAULT_SLOW_THRESHOLD
        }
    }
}

/// Read one dotted key out of the merged configuration document.
fn config_value(repo_root: Option<&Path>, dotted_key: &str) -> Option<serde_json::Value> {
    let repo = repo_root.and_then(|path| path.to_str());
    let resolved = crate::config::load_config(repo, None, None).ok()?;
    let mut cursor = &resolved.resolved_json;
    for segment in dotted_key.split('.') {
        cursor = cursor.get(segment)?;
    }
    Some(cursor.clone())
}

/// Read one dotted key out of the merged configuration document as a string.
///
/// `pub(crate)` so the detach decision (`crate::review_detach`) reads its
/// `agents.detach` layer through the same merge rather than re-implementing the
/// configuration precedence chain a second time.
pub(crate) fn config_string(repo_root: Option<&Path>, dotted_key: &str) -> Option<String> {
    match config_value(repo_root, dotted_key)? {
        serde_json::Value::String(value) => Some(value),
        // A bare number in TOML is seconds, which `resolve_slow_threshold`
        // already accepts as a unitless value.
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn config_table(
    repo_root: Option<&Path>,
    dotted_key: &str,
) -> std::collections::BTreeMap<String, String> {
    let Some(serde_json::Value::Object(table)) = config_value(repo_root, dotted_key) else {
        return Default::default();
    };
    table
        .into_iter()
        .filter_map(|(command, value)| match value {
            serde_json::Value::String(value) => Some((command, value)),
            serde_json::Value::Number(value) => Some((command, value.to_string())),
            _ => None,
        })
        .collect()
}

/// How often the slow detector looks, for a given threshold.
///
/// A tenth of the threshold, clamped, so a fifteen-minute threshold is noticed
/// within a minute and a one-second threshold in a test is noticed promptly,
/// without either costing a busy loop. The value only affects *latency*: the
/// queue coalesces, so looking more often never costs more than one line.
#[must_use]
pub fn slow_poll_interval(threshold: Duration) -> Duration {
    (threshold / 10).clamp(MIN_SLOW_POLL, MAX_SLOW_POLL)
}

/// Run `work`, publishing (and refreshing) `session.slow` while it is still
/// running past `threshold`.
///
/// The detector is a **soft timeout, not a diagnosis**: it says "this has run
/// longer than expected, look at it" and does not try to decide why. That
/// modesty is what makes it general — a run blocked on an approval, wedged on a
/// network call, or waiting on a credential all present as taking too long.
///
/// `channel` being `None` (no enclosing session) collapses this to awaiting
/// `work`, with no timer and no lines.
pub async fn with_slow_detector<F, T>(
    channel: Option<&ProgressChannel>,
    unit: &str,
    subject_id: &str,
    threshold: Duration,
    work: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let Some(channel) = channel else {
        return work.await;
    };
    let started = Instant::now();
    let interval = slow_poll_interval(threshold);
    tokio::pin!(work);
    loop {
        tokio::select! {
            // Biased so a future that is already ready wins the race against a
            // zero-length sleep: without it a fast run could still publish a
            // slow event on a very short threshold.
            biased;
            outcome = &mut work => return outcome,
            () = tokio::time::sleep(interval) => {
                // Unconditional: `note_slow` itself decides whether the
                // threshold has been reached, and the queue coalesces, so a
                // standing condition costs one line however many times this
                // fires.
                channel.note_slow(unit, subject_id, started.elapsed(), threshold).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `AH_DAEMON_DB_DIRECT_OPEN=refuse`, while a daemon holds its
    /// instance lock, a run publishes no progress notifications instead of
    /// opening the daemon's database for the queue pool and the feed (which
    /// ends a recording of that daemon). The channel is optional for the run.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn under_refuse_a_running_daemons_database_opens_no_progress_channel() {
        let daemon = crate::daemon::direct_db_open::test_support::RefusingDaemon::start().await;
        let channel = ProgressChannel::open(
            daemon.database(),
            ah_local_db::DEFAULT_TENANT_ID,
            "recipient-session",
        )
        .await;
        daemon.assert_untouched("ProgressChannel::open");
        assert!(channel.is_none(), "the run publishes no notifications");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_poll_interval_is_a_tenth_of_the_threshold_within_bounds() {
        assert_eq!(
            slow_poll_interval(Duration::from_secs(15 * 60)),
            Duration::from_secs(60),
            "a tenth of fifteen minutes is ninety seconds, which the cap brings to sixty",
        );
        assert_eq!(
            slow_poll_interval(Duration::from_secs(300)),
            Duration::from_secs(30)
        );
        assert_eq!(
            slow_poll_interval(Duration::from_secs(24 * 3600)),
            MAX_SLOW_POLL,
            "a very long threshold must not make the detector stop looking",
        );
        assert_eq!(
            slow_poll_interval(Duration::from_millis(10)),
            MIN_SLOW_POLL,
            "a very short threshold must not make the detector a busy loop",
        );
    }

    /// With no enclosing session there is nobody to notify, so the detector is
    /// a pass-through and publishes nothing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn with_no_channel_the_detector_only_awaits_the_work() {
        let outcome =
            with_slow_detector(None, "review", "run_x", Duration::from_millis(1), async {
                41 + 1
            })
            .await;
        assert_eq!(outcome, 42);
    }

    /// Work that is already complete wins the race, so a fast run publishes
    /// nothing even when the threshold is zero-ish.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn completed_work_wins_the_race_against_the_timer() {
        let outcome =
            with_slow_detector(None, "review", "run_x", MIN_SLOW_POLL, async { "done" }).await;
        assert_eq!(outcome, "done");
    }

    /// The recipient resolver over **all three** sources.
    ///
    /// The defect this pins is one line long: the recipient used to come from
    /// the environment and nothing else, so a run that had registered a session
    /// of its own published nothing when no enclosing session was named — which
    /// is what silently disabled the slow detector for a detached run
    /// (issue `2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself`, fixed in `d5bb1517ba`).
    /// The fourth combination is the other half of the rule and the one a
    /// well-meaning fix gets backwards: with both sources present the enclosing
    /// session still wins, because it is the reader that cannot poll and
    /// nothing carries an event up a parentage chain.
    ///
    /// M6 adds the third source, and with it the only combination in which the
    /// *order* of the first two changes: `AH_SUPERVISOR_SESSION_ID` outranks
    /// `AH_SESSION_ID`. M5's four combinations are unchanged and are asserted
    /// here with that source absent, which is what every process a session
    /// bootstrap launches directly sees.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_recipient_resolver_prefers_an_enclosing_session_over_the_runs_own() {
        // 1. No source: nobody to tell.
        assert_eq!(
            resolve_recipient_session(None, None, None),
            None,
            "with no registration and no enclosing session there is no resolvable queue",
        );

        // 2. The registration alone — the case that published nothing at all.
        assert_eq!(
            resolve_recipient_session(Some("run-1"), None, None),
            Some(Recipient {
                session_id: "run-1".to_string(),
                source: RecipientSource::OwnRegistration,
            }),
            "a run that registered a session publishes to it when nothing encloses it",
        );

        // 3. The environment alone — a child of an agent that registers nothing.
        assert_eq!(
            resolve_recipient_session(None, Some("ses_parent"), None),
            Some(Recipient {
                session_id: "ses_parent".to_string(),
                source: RecipientSource::EnclosingSession,
            }),
        );

        // 4. Both: the enclosing session wins. Asserted as the id AND the
        //    source, because "run-1" could be right by accident while the
        //    reasoning behind it was not.
        let both = resolve_recipient_session(Some("run-1"), Some("ses_parent"), None)
            .expect("two named sources resolve to one of them");
        assert_eq!(
            both,
            Recipient {
                session_id: "ses_parent".to_string(),
                source: RecipientSource::EnclosingSession,
            },
            "an enclosing supervisor outranks the run's own registration; inverting this \
             makes every detached child report to itself",
        );

        // And a variable that is exported empty is not a recipient: it would
        // key a queue nothing resolves, which is the asymmetry
        // `issues/2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.org`
        // is about. Blank in either position falls through to the other source.
        assert_eq!(
            resolve_recipient_session(Some("run-1"), Some("   "), None),
            Some(Recipient {
                session_id: "run-1".to_string(),
                source: RecipientSource::OwnRegistration,
            }),
        );
        assert_eq!(resolve_recipient_session(Some("  "), Some(""), None), None);

        // 5. M6: the launched sub-session's shape. `AH_SESSION_ID` names the
        //    CHILD — a recording id the launcher generated — and the supervisor
        //    is carried separately, so the supervisor is the recipient. This is
        //    the combination the filed defect was: with the third source
        //    ignored, the id below would be `rec-uuid`, which is the child
        //    publishing to itself.
        let launched =
            resolve_recipient_session(Some("run-1"), Some("rec-uuid"), Some("ses_super"))
                .expect("three named sources resolve to one of them");
        assert_eq!(
            launched,
            Recipient {
                session_id: "ses_super".to_string(),
                source: RecipientSource::SupervisingSession,
            },
            "a launcher that overwrote AH_SESSION_ID with a recording id carried the \
             supervisor separately, and the supervisor is the reader",
        );

        // 6. And it is a *refinement* of the first source, not a fourth
        //    precedence rule: with no launcher in the way the two agree, and a
        //    blank supervisor falls through to AH_SESSION_ID rather than
        //    suppressing it.
        assert_eq!(
            resolve_recipient_session(Some("run-1"), Some("ses_parent"), Some("   ")),
            Some(Recipient {
                session_id: "ses_parent".to_string(),
                source: RecipientSource::EnclosingSession,
            }),
            "a blank supervisor variable must not cost a child the recipient it had",
        );
        assert_eq!(
            resolve_recipient_session(None, None, Some("ses_super")),
            Some(Recipient {
                session_id: "ses_super".to_string(),
                source: RecipientSource::SupervisingSession,
            }),
            "a recorded agent process has neither a registration nor an AH_SESSION_ID \
             naming anybody else, and the supervisor is the whole of its recipient",
        );
    }

    /// Captures whatever a subscriber writes, so a test can assert on log lines.
    #[derive(Clone, Default)]
    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl CapturedLog {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().expect("captured log").clone()).expect("utf-8 log")
        }
    }

    impl std::io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured log").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
        type Writer = Self;

        fn make_writer(&self) -> Self::Writer {
            self.clone()
        }
    }

    /// Resolve a recipient with everything logged to `captured`.
    fn resolve_capturing(
        registered: Option<&str>,
        enclosing: Option<&str>,
        captured: &CapturedLog,
    ) -> Option<Recipient> {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            recipient_or_log(registered, enclosing, None)
        })
    }

    /// A command with nothing to publish to says so, once, naming both sources.
    ///
    /// The regression is an *absence*: the producer never attached, no
    /// `recipient_session` was logged even at debug level, and the only way to
    /// establish why a run had published nothing was to query the daemon
    /// database. The premise is asserted first — a resolvable recipient emits
    /// no such line — so this cannot pass by logging the complaint always.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_unresolvable_recipient_is_logged_rather_than_silent() {
        // The premise: a resolvable recipient does not complain.
        let resolvable = CapturedLog::default();
        assert!(
            resolve_capturing(Some("run-1"), None, &resolvable).is_some(),
            "a registered run resolves a recipient",
        );
        let resolvable = resolvable.text();
        assert!(
            !resolvable.contains("publishing no notifications"),
            "a run with a recipient must not be told it has none: {resolvable}",
        );

        // The conclusion: no registration and no AH_SESSION_ID is one line.
        let unresolvable = CapturedLog::default();
        assert_eq!(
            resolve_capturing(None, None, &unresolvable),
            None,
            "neither source names a session",
        );
        let logged = unresolvable.text();
        let complaints: Vec<&str> = logged
            .lines()
            .filter(|line| line.contains("publishing no notifications"))
            .collect();
        assert_eq!(
            complaints.len(),
            1,
            "exactly one line, so the next occurrence is a log line and not an \
             investigation: {logged}",
        );
        let complaint = complaints[0];
        assert!(
            complaint.contains("DEBUG"),
            "at debug level, because running outside a session is ordinary: {complaint}",
        );
        assert!(
            complaint.contains(ENV_SESSION_ID),
            "it names the environment variable that was not set: {complaint}",
        );
        assert!(
            complaint.contains(ENV_SUPERVISOR_SESSION_ID),
            "and the supervisor variable, which is the source a launched sub-session's \
             recipient actually comes from: {complaint}",
        );
        assert!(
            complaint.contains("registered no session of its own"),
            "and the other source it looked at, so the reason is in the line rather than \
             inferred from its absence: {complaint}",
        );
    }

    /// Restore one variable on drop, so an environment-reading test does not
    /// leak into the rest of the binary.
    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            #[allow(unused_unsafe)]
            {
                std::env::set_var(key, value);
            }
            Self { key, old }
        }

        fn unset(key: &'static str) -> Self {
            let old = std::env::var(key).ok();
            #[allow(unused_unsafe)]
            {
                std::env::remove_var(key);
            }
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            #[allow(unused_unsafe)]
            {
                match &self.old {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    /// An unpaired `AH_SUPERVISOR_DAEMON_DB_PATH` is ignored: the database
    /// override travels with the recipient or not at all.
    ///
    /// [`ENV_SUPERVISOR_DAEMON_DB_PATH`]'s own documentation states the rule —
    /// "honoured only when [`ENV_SUPERVISOR_SESSION_ID`] is the source that
    /// named the recipient. Honouring it on its own would redirect a run's own
    /// events into somebody else's ledger" — and nothing pinned it. Measured
    /// with `attach` rewritten to read the variable directly, the whole of the
    /// two notification binaries plus the five unit cells stayed green, so the
    /// property was true and untested.
    ///
    /// Asserted through the `database = …` field on `attach`'s own debug line,
    /// because that is the one place the chosen file is observable from outside
    /// and it is the field a reader uses to diagnose a silent channel. The
    /// premise is asserted first: the same fixture with the pair complete
    /// *does* use the override, so this cannot pass by `attach` ignoring the
    /// variable in every case.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn an_unpaired_supervisor_database_is_not_honoured() {
        let _env = crate::test_env::EnvSnapshot::take();
        let own = tempfile::tempdir().expect("temp AH_HOME");
        let other = tempfile::tempdir().expect("temp foreign ledger");
        let own_database = own.path().join("daemon.sqlite");
        let other_database = other.path().join("daemon.sqlite");
        // Both files have to exist, or `attach` stops at the existence check
        // and the cell would pass for the wrong reason.
        for database in [&own_database, &other_database] {
            ah_local_db::Database::open(
                &format!("sqlite:{}", database.display()),
                &Default::default(),
            )
            .await
            .expect("migrate a fixture database");
        }

        let attach_capturing = |captured: &CapturedLog| {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(captured.clone())
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .finish();
            let guard = tracing::subscriber::set_default(subscriber);
            async move {
                let channel = ProgressChannel::attach(None).await;
                drop(guard);
                channel
            }
        };

        let _db = EnvGuard::unset("AH_DAEMON_DB_PATH");
        let _home = EnvGuard::set("AH_HOME", &own.path().to_string_lossy());
        let _session = EnvGuard::set(ENV_SESSION_ID, "ses_parent");

        // THE PREMISE: with the pair complete the override is what gets opened.
        {
            let _supervisor = EnvGuard::set(ENV_SUPERVISOR_SESSION_ID, "ses_super");
            let _supervisor_db = EnvGuard::set(
                ENV_SUPERVISOR_DAEMON_DB_PATH,
                &other_database.to_string_lossy(),
            );
            let captured = CapturedLog::default();
            let channel = attach_capturing(&captured).await;
            let logged = captured.text();
            assert!(
                channel.is_some(),
                "a complete pair resolves a channel: {logged}"
            );
            assert_eq!(
                channel.as_ref().map(ProgressChannel::recipient_session),
                Some("ses_super"),
                "and the supervisor is the recipient: {logged}",
            );
            assert!(
                logged.contains(&other_database.display().to_string()),
                "the supervisor's database is the one opened: {logged}",
            );
        }

        // THE CONCLUSION: the database alone names nobody, so it is not a
        // channel and this run keeps its own ledger.
        {
            let _supervisor = EnvGuard::unset(ENV_SUPERVISOR_SESSION_ID);
            let _supervisor_db = EnvGuard::set(
                ENV_SUPERVISOR_DAEMON_DB_PATH,
                &other_database.to_string_lossy(),
            );
            let captured = CapturedLog::default();
            let channel = attach_capturing(&captured).await;
            let logged = captured.text();
            assert_eq!(
                channel.as_ref().map(ProgressChannel::recipient_session),
                Some("ses_parent"),
                "with no supervising session the enclosing one is the recipient: {logged}",
            );
            assert!(
                logged.contains(&own_database.display().to_string()),
                "and this process's own database is what it publishes to: {logged}",
            );
            assert!(
                !logged.contains(&other_database.display().to_string()),
                "a database variable with no recipient beside it must not redirect a run's \
                 own events into somebody else's ledger: {logged}",
            );
        }
    }

    /// The exporter carries the recipient **and** its database, derives them
    /// from the ambient session the first time, and forwards them unchanged
    /// afterwards.
    ///
    /// Three properties, and each one is a way the fix can be half-applied:
    ///
    ///   1. the pair travels together. A supervisor id with no database is the
    ///      filed defect's second half left in place — the event is addressed
    ///      correctly into a file the reader never opens.
    ///   2. the database is resolved **in this process**, whose view of it is
    ///      still the supervisor's. A child cannot do it: `ah review` has
    ///      repointed `AH_DAEMON_DB_PATH` at the run's own `daemon.sqlite` and a
    ///      direct launcher's agent has had it scrubbed.
    ///   3. an existing channel is forwarded rather than re-derived from
    ///      `AH_SESSION_ID`, because by the second launch that variable holds a
    ///      recording id with no `sessions` row and no monitor.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn the_supervisor_channel_exporter_carries_the_pair_and_forwards_an_existing_one() {
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("temp AH_HOME");
        let _db = EnvGuard::unset("AH_DAEMON_DB_PATH");
        let _home = EnvGuard::set("AH_HOME", &home.path().to_string_lossy());

        // Nothing is supervising: no channel to hand on, so a child falls back
        // to the recipient resolution it always had.
        {
            let _session = EnvGuard::unset(ENV_SESSION_ID);
            let _supervisor = EnvGuard::unset(ENV_SUPERVISOR_SESSION_ID);
            assert!(
                supervisor_channel_env_for_children().is_empty(),
                "a launch from a plain shell must not invent a supervisor",
            );
        }

        // The first launch inside a session: the ambient session becomes the
        // supervisor, WITH the database this process would have published to.
        {
            let _session = EnvGuard::set(ENV_SESSION_ID, "ses_super");
            let _supervisor = EnvGuard::unset(ENV_SUPERVISOR_SESSION_ID);
            let _supervisor_db = EnvGuard::unset(ENV_SUPERVISOR_DAEMON_DB_PATH);
            let exported = supervisor_channel_env_for_children();
            assert_eq!(
                exported
                    .iter()
                    .find(|(key, _)| key == ENV_SUPERVISOR_SESSION_ID)
                    .map(|(_, value)| value.as_str()),
                Some("ses_super"),
                "the session the launcher is about to displace is carried: {exported:?}",
            );
            assert_eq!(
                exported
                    .iter()
                    .find(|(key, _)| key == ENV_SUPERVISOR_DAEMON_DB_PATH)
                    .map(|(_, value)| std::path::PathBuf::from(value)),
                Some(home.path().join("daemon.sqlite")),
                "and the database that holds its queue, resolved here rather than in a child \
                 whose AH_HOME has been replaced: {exported:?}",
            );
        }

        // A second launch, inside a recorded child: `AH_SESSION_ID` is now a
        // recording id, and the channel already names the reader. Forwarded
        // verbatim, including a database that is not this process's own.
        {
            let _session = EnvGuard::set(ENV_SESSION_ID, "0f3b1f4e-recording-id");
            let _supervisor = EnvGuard::set(ENV_SUPERVISOR_SESSION_ID, "ses_super");
            let _supervisor_db =
                EnvGuard::set(ENV_SUPERVISOR_DAEMON_DB_PATH, "/supervisor/daemon.sqlite");
            let exported = supervisor_channel_env_for_children();
            assert_eq!(
                exported,
                vec![
                    (ENV_NOTIFY_SESSION_ID.to_string(), "ses_super".to_string()),
                    (
                        ENV_SUPERVISOR_SESSION_ID.to_string(),
                        "ses_super".to_string()
                    ),
                    (
                        ENV_SUPERVISOR_DAEMON_DB_PATH.to_string(),
                        "/supervisor/daemon.sqlite".to_string()
                    ),
                ],
                "the outermost supervised session is the reader with a monitor; a recording \
                 id has no sessions row, so re-deriving here would address nobody",
            );
        }

        // And a blank supervisor is not a channel: it falls through to the
        // ambient session rather than being handed on as a queue key nothing
        // resolves.
        {
            let _session = EnvGuard::set(ENV_SESSION_ID, "ses_super");
            let _supervisor = EnvGuard::set(ENV_SUPERVISOR_SESSION_ID, "   ");
            let _supervisor_db = EnvGuard::unset(ENV_SUPERVISOR_DAEMON_DB_PATH);
            let exported = supervisor_channel_env_for_children();
            assert_eq!(
                exported
                    .iter()
                    .find(|(key, _)| key == ENV_SUPERVISOR_SESSION_ID)
                    .map(|(_, value)| value.as_str()),
                Some("ses_super"),
                "a blank variable must not shadow a real supervisor: {exported:?}",
            );
        }

        // The split (`AH_NOTIFY_SESSION_ID` / `AH_PARENT_SESSION_ID`): the new
        // name outranks its deprecated alias, both are exported equal, and the
        // direct parent is never mistaken for the recipient.
        {
            let _session = EnvGuard::set(ENV_SESSION_ID, "0f3b1f4e-recording-id");
            let _notify = EnvGuard::set(ENV_NOTIFY_SESSION_ID, "ses_super");
            let _supervisor = EnvGuard::set(ENV_SUPERVISOR_SESSION_ID, "m6-supervisor.security");
            let _parent = EnvGuard::set(ENV_PARENT_SESSION_ID, "m6-supervisor.security");
            let _supervisor_db = EnvGuard::unset(ENV_SUPERVISOR_DAEMON_DB_PATH);
            let exported = supervisor_channel_env_for_children();
            for key in [ENV_NOTIFY_SESSION_ID, ENV_SUPERVISOR_SESSION_ID] {
                assert_eq!(
                    exported.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str()),
                    Some("ses_super"),
                    "{key} carries the notification recipient: {exported:?}",
                );
            }
            assert!(
                !exported.iter().any(|(name, _)| name == ENV_PARENT_SESSION_ID),
                "the direct parent is not part of the notification channel: {exported:?}",
            );
        }
    }

    /// EP17: the channel's session kinds reach the recipient's workspace log
    /// through the real `open` path, once per queue entry, and a channel whose
    /// recipient records no workspace mirrors nothing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn published_session_kinds_reach_the_recipients_workspace_feed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let db =
            ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                .await
                .expect("daemon database");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        for (session, workspace) in [("parent", Some("ws_FEED")), ("loner", None)] {
            sqlx::query(
                "INSERT INTO sessions (id, status, started_at, org_id, workspace_uid) \
                 VALUES (?, 'running', '2026-10-14T00:00:00.000Z', ?, ?)",
            )
            .bind(session)
            .bind(org)
            .bind(workspace)
            .execute(db.pool())
            .await
            .expect("session row");
        }

        let channel = ProgressChannel::open(&path, org, "parent").await.expect("channel");
        let run = FinishedRun::session(
            "child",
            "review",
            ah_notification_routing::TerminalOutcome::Succeeded,
            Duration::from_secs(3),
        );
        channel.publish_finished(&run).await;
        channel.publish_finished(&run).await;
        let loner = ProgressChannel::open(&path, org, "loner").await.expect("channel");
        loner.publish_finished(&run).await;

        let feed = ah_local_db::WorkspaceFeedStore::new(db.pool());
        let events = feed.read_after(org, "ws_FEED", 0, 10).await.expect("read");
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            vec!["session.finished"],
            "{events:?}"
        );
        assert_eq!(events[0].class, ah_local_db::FeedClass::Session);
        assert!(
            events[0].payload.as_ref().is_some_and(|p| p["recipient_session"] == "parent"),
            "{events:?}"
        );
    }

    /// M-S3: a park published through the real [`ProgressChannel::open`] path
    /// is admitted, which is the half of this kind that lives here.
    ///
    /// The registrar call in `open` is load-bearing and invisible: the channel
    /// is default-deny, so a build that omitted
    /// `register_safety_prompt_producer` would refuse every park at admission
    /// and log a warning nobody reads — the halt the notification exists to
    /// make visible would be silent in production while the routing crate's
    /// own tests, which arm the kind themselves, stayed green.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag safety-prompts
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_open_admits_a_parked_safety_prompt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("daemon database");
        let channel = ProgressChannel::open(&path, ah_local_db::DEFAULT_TENANT_ID, "ses_parent")
            .await
            .expect("channel");

        let event = channel
            .publish_safety_prompt_parked(
                "ses_child",
                &ParkedSafetyPrompt {
                    request: "q-rm-7".to_string(),
                    tool: "rm".to_string(),
                    gate_refusal: ah_notification_routing::GateRefusal::NotVetoLive,
                    auto_deny_in_secs: Some(119),
                },
            )
            .await
            .expect("the kind is armed in production, so the park is published");
        assert_eq!(
            event.kind.as_str(),
            ah_notification_routing::SAFETY_PROMPT_PARKED
        );
        assert!(
            event.summary.contains("rm removal confirmation")
                && event.summary.contains("not veto-live"),
            "{}",
            event.summary
        );
    }
}

/// RA-M1b slice 1: a channel whose daemon answers holds no descriptor on the
/// daemon's database, and one whose daemon is gone writes the file itself,
/// after bringing it to the current schema.
///
/// @tag notifications
/// @tag integration
/// @spec specs/Auto-Daemonization.md
#[cfg(all(test, target_os = "linux"))]
mod lazy_open_tests {
    use super::*;
    use ah_notification_routing::{ForwardUnavailable, RefusalKind, TerminalOutcome};

    /// The descriptors this process holds on `database` or its `-wal` / `-shm`
    /// companions.
    fn descriptors_on(database: &Path) -> Vec<String> {
        let prefix = database.to_string_lossy().into_owned();
        std::fs::read_dir("/proc/self/fd")
            .expect("read /proc/self/fd")
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .map(|target| target.to_string_lossy().into_owned())
            .filter(|target| target.starts_with(&prefix))
            .collect()
    }

    /// A daemon that answers every write with a refusal that is not "write it
    /// yourself": the channel must go on without touching the file.
    #[derive(Debug)]
    struct AnsweringDaemon;

    #[async_trait::async_trait]
    impl QueueWriteForwarder for AnsweringDaemon {
        async fn forward(&self, _write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            Ok(QueueWriteReply::Refused {
                kind: RefusalKind::Failed,
                message: "the scripted daemon performs nothing".to_string(),
            })
        }
    }

    /// No daemon at all.
    #[derive(Debug)]
    struct AbsentDaemon;

    #[async_trait::async_trait]
    impl QueueWriteForwarder for AbsentDaemon {
        async fn forward(&self, _write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
            Err(ForwardUnavailable("no daemon is running".to_string()))
        }
    }

    fn finished() -> FinishedRun {
        FinishedRun::session(
            "ses_lazy",
            "claude",
            TerminalOutcome::Succeeded,
            Duration::from_secs(1),
        )
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn opening_a_channel_holds_no_descriptor_on_the_database_and_a_refused_publish_writes_nothing()
     {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        let fixture = ah_local_db::Database::open(
            &format!("sqlite:{}", database.display()),
            &Default::default(),
        )
        .await
        .expect("migrate a fixture database");
        fixture.pool().close().await;
        drop(fixture);
        assert!(
            descriptors_on(&database).is_empty(),
            "the fixture is closed"
        );

        let channel = ProgressChannel::open_with_forwarder(
            &database,
            "org-1",
            "ses_lazy",
            Arc::new(AnsweringDaemon),
        )
        .await
        .expect("a channel opens over an existing database");
        assert_eq!(
            descriptors_on(&database),
            Vec::<String>::new(),
            "opening the channel must not open the daemon's database"
        );

        // The daemon refuses the append, so this process must write nothing.
        channel.publish_finished(&finished()).await;
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}", database.display()))
            .await
            .expect("reopen the file");
        // The refused append returns before the retraction read, so the file
        // may still have no notification schema: then nothing was written.
        let has_table: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_session_events'",
        )
        .fetch_one(&pool)
        .await
        .expect("read the schema");
        if has_table == 1 {
            let events: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_session_events")
                .fetch_one(&pool)
                .await
                .expect("count the events");
            assert_eq!(
                events, 0,
                "this process wrote nothing while the daemon answered"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_channel_with_no_daemon_migrates_and_writes_the_file_itself() {
        let dir = tempfile::tempdir().expect("temp dir");
        let database = dir.path().join("daemon.sqlite");
        // An existing file with no schema: what the eager open used to migrate.
        std::fs::write(&database, b"").expect("create an empty database file");

        let channel = ProgressChannel::open_with_forwarder(
            &database,
            "org-1",
            "ses_lazy",
            Arc::new(AbsentDaemon),
        )
        .await
        .expect("a channel opens over an existing file");
        assert!(
            descriptors_on(&database).is_empty(),
            "nothing is opened before a write"
        );

        channel.publish_finished(&finished()).await;

        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}", database.display()))
            .await
            .expect("reopen the file");
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_session_events WHERE session_id = 'ses_lazy'",
        )
        .fetch_one(&pool)
        .await
        .expect("the fallback migrated the schema and wrote the event");
        assert_eq!(events, 1, "the session.finished event was written directly");
    }
}
