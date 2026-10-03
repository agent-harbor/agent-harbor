// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **producer side** of the agent notification channel inside the CLI
//! (`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this
//! agent spawned", milestone M3).
//!
//! A command that spawns work uses this module to reach the queue the parent
//! agent's `ah agent monitor` is reading. The publishing contracts themselves —
//! one event per unit of work, coalescing, retraction on finish, no worker prose
//! — live in `ah_notification_routing::agent_session_producers`; what lives here
//! is the wiring that the CLI process needs and the crate cannot know:
//!
//!   * **whose queue.** The recipient is a *session*, never the work the
//!     process spawns: the run id is the event's **subject**, carried in the
//!     summary and in `follow_up`. Two sessions can be the recipient and
//!     [`resolve_recipient_session`] states the precedence between them, which
//!     is this module's one interesting decision — see its documentation, and
//!     `specs/Agent-Notification-Channel.md` § "Whose queue a producer
//!     publishes to".
//!   * **which database.** The same file `ah agent monitor` opens — the unified
//!     daemon database. A producer writing anywhere else is a channel that is
//!     silently empty.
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
//! (`issues/2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself.md`).

use std::path::Path;
use std::time::{Duration, Instant};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, FinishedRun, NotificationEvent,
    NotificationStore, ResolvedSlowThreshold, Retraction, SLOW_THRESHOLD_ENV, SLOW_THRESHOLD_KEY,
    SLOW_THRESHOLD_PER_COMMAND_KEY, SlowThresholdInputs, VerifiedConfirmation, VerifiedWithdrawal,
    register_issue_confirmed_producer, register_m3_producers, resolve_slow_threshold,
};
use tracing::{debug, warn};

/// Environment variable carrying the session this process runs inside — the
/// **first choice of recipient** for every event published here. Exported by
/// the session bootstrap, and the same variable `ah agent monitor` resolves
/// from.
///
/// It is not the only source. A command that registers a session of its own
/// publishes to *that* session when this variable is unset; the precedence,
/// and why it is this way round, is [`resolve_recipient_session`].
pub const ENV_SESSION_ID: &str = "AH_SESSION_ID";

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
        }
    }

    /// Attach to the queue of the session this process publishes to, or `None`
    /// when neither source names one.
    ///
    /// `registered_session` is the session **this run registered for itself**,
    /// when it has one — `ReviewRunSessions::run_id`, threaded in from the
    /// caller because only the caller knows whether the registration happened.
    /// [`resolve_recipient_session`] decides between it and [`ENV_SESSION_ID`].
    ///
    /// The database is opened **read/write but never created**: a producer is
    /// not a schema owner, and conjuring an empty database would make a
    /// misconfigured path look like a quiet channel. Its absence is a `debug`
    /// line, not an error — running `ah review` outside a session is ordinary.
    pub async fn attach(registered_session: Option<&str>) -> Option<Self> {
        let recipient = recipient_or_log(
            registered_session,
            non_empty(std::env::var(ENV_SESSION_ID).ok()).as_deref(),
        )?;
        let org_id = non_empty(std::env::var(ENV_TENANT_ID).ok())
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        let database = match ah_local_db::Database::default_daemon_path() {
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
        };
        if !database.exists() {
            debug!(
                component = "ah-cli",
                operation = "session_progress",
                database = %database.display(),
                "no session database on this machine; publishing no notifications"
            );
            return None;
        }
        // The notification tables may not have been migrated in this file yet —
        // the rest-server owns that in a served deployment, and a purely local
        // run may never have started one. `open_at_url` migrates idempotently,
        // and the alternative (refusing) would mean the channel only ever works
        // on a machine that happens to have run a server.
        let store =
            match NotificationStore::open_at_url(&format!("sqlite:{}", database.display())).await {
                Ok(store) => store,
                Err(error) => {
                    warn!(
                        component = "ah-cli",
                        operation = "session_progress",
                        database = %database.display(),
                        "could not open the notification store; publishing no notifications: \
                         {error:#}"
                    );
                    return None;
                }
            };
        let mut allowlist = AdmissionAllowlist::new();
        register_m3_producers(&mut allowlist);
        // M6's kind has its own registrar because it has its own detector
        // (`verify_confirmation`). This process has that detector — the
        // `ah agent issue` commands are in the same binary — so it arms the
        // kind here. Omitting this line makes every `issue.confirmed` publish
        // fail closed at admission, which is the default-deny posture working
        // as intended and is why the end-to-end cell notices.
        register_issue_confirmed_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            recipient_session = %recipient.session_id,
            recipient_source = recipient.source.as_str(),
            "publishing notifications to {}",
            recipient.source.describe_queue()
        );
        Some(Self::with_queue(queue, org_id, recipient.session_id))
    }

    /// Publish the one `session.finished` for `run`, retracting any standing
    /// `session.slow` for the same subject.
    pub async fn publish_finished(&self, run: &FinishedRun) {
        match self.progress.publish_finished(&self.org_id, &self.recipient_session, run).await {
            Ok(event) => debug!(
                component = "ah-cli",
                operation = "session_progress",
                event_id = event.id,
                subject = %run.subject_id,
                "published session.finished"
            ),
            Err(error) => warn!(
                component = "ah-cli",
                operation = "session_progress",
                subject = %run.subject_id,
                "could not publish session.finished: {error:#}"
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
        if let Err(error) = self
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
            warn!(
                component = "ah-cli",
                operation = "session_progress",
                subject = %subject_id,
                "could not publish session.slow: {error:#}"
            );
        }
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

/// Which of the two sources named the recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientSource {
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
            Self::EnclosingSession => "enclosing_session",
            Self::OwnRegistration => "own_registration",
        }
    }

    /// How the `debug` line names the queue this source resolved to.
    #[must_use]
    pub fn describe_queue(self) -> &'static str {
        match self {
            Self::EnclosingSession => "the enclosing session's queue",
            Self::OwnRegistration => "this run's own session queue",
        }
    }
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
/// `enclosing_session` is [`ENV_SESSION_ID`] as read from the environment.
/// Blank or whitespace-only values in either source are treated as absent, so
/// an exported-but-empty variable cannot become a recipient nothing resolves.
///
/// ## The precedence, and why it is this way round
///
/// **An enclosing session wins; the run's own registration is the fallback.**
///
/// Both of these have to stay true at once, and they are different facts:
///
///   * *an agent sets [`ENV_SESSION_ID`] for the processes it launches*, so a
///     child reports to the agent that is waiting on it. That reader cannot
///     poll — it has a turn to finish — and its `ah agent monitor` is attached
///     to **its own** session's queue. Nothing propagates an event up a
///     parentage chain, so addressing it anywhere else is silence as far as
///     that reader is concerned. Inverting the precedence would redirect every
///     detached child's `session.finished` away from the supervisor that
///     launched it, because a detached child *does* hold a registration of its
///     own (`review_detach::DetachedChildSettlement`).
///   * *a run is its own session.* Since M8 of the notification campaign — and
///     for all twelve launching commands since M4 of this one — a run registers
///     a session row before it starts work. When nothing launched it inside a
///     session there is still a resolvable recipient, which is the run itself,
///     and the events wait in a queue `ah agent monitor --session <run-id>` can
///     open because the row exists.
///
/// The fallback is the whole of
/// `issues/2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself.md`: a
/// detached three-reviewer run crossed its one-hour soft threshold and
/// published no `session.slow` at all, because the environment was the only
/// source and the launching shell had named no session. The case that most
/// needs the channel — a detached run whose caller has exited — was the case
/// least likely to have an ambient [`ENV_SESSION_ID`].
#[must_use]
pub fn resolve_recipient_session(
    registered_session: Option<&str>,
    enclosing_session: Option<&str>,
) -> Option<Recipient> {
    let named = |value: Option<&str>| {
        value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
    };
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
) -> Option<Recipient> {
    let resolved = resolve_recipient_session(registered_session, enclosing_session);
    if resolved.is_none() {
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            environment_variable = ENV_SESSION_ID,
            "publishing no notifications: this command registered no session of its own and \
             AH_SESSION_ID names no enclosing session, so there is no queue to publish to"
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

    #[test]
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
    async fn completed_work_wins_the_race_against_the_timer() {
        let outcome =
            with_slow_detector(None, "review", "run_x", MIN_SLOW_POLL, async { "done" }).await;
        assert_eq!(outcome, "done");
    }

    /// The recipient resolver over **both** sources, in all four combinations.
    ///
    /// The defect this pins is one line long: the recipient used to come from
    /// the environment and nothing else, so a run that had registered a session
    /// of its own published nothing when no enclosing session was named — which
    /// is what silently disabled the slow detector for a detached run
    /// (`issues/2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself.md`).
    /// The fourth combination is the other half of the rule and the one a
    /// well-meaning fix gets backwards: with both sources present the enclosing
    /// session still wins, because it is the reader that cannot poll and
    /// nothing carries an event up a parentage chain.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    fn test_the_recipient_resolver_prefers_an_enclosing_session_over_the_runs_own() {
        // 1. Neither source: nobody to tell.
        assert_eq!(
            resolve_recipient_session(None, None),
            None,
            "with no registration and no enclosing session there is no resolvable queue",
        );

        // 2. The registration alone — the case that published nothing at all.
        assert_eq!(
            resolve_recipient_session(Some("run-1"), None),
            Some(Recipient {
                session_id: "run-1".to_string(),
                source: RecipientSource::OwnRegistration,
            }),
            "a run that registered a session publishes to it when nothing encloses it",
        );

        // 3. The environment alone — a child of an agent that registers nothing.
        assert_eq!(
            resolve_recipient_session(None, Some("ses_parent")),
            Some(Recipient {
                session_id: "ses_parent".to_string(),
                source: RecipientSource::EnclosingSession,
            }),
        );

        // 4. Both: the enclosing session wins. Asserted as the id AND the
        //    source, because "run-1" could be right by accident while the
        //    reasoning behind it was not.
        let both = resolve_recipient_session(Some("run-1"), Some("ses_parent"))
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
        // `issues/2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.md`
        // is about. Blank in either position falls through to the other source.
        assert_eq!(
            resolve_recipient_session(Some("run-1"), Some("   ")),
            Some(Recipient {
                session_id: "run-1".to_string(),
                source: RecipientSource::OwnRegistration,
            }),
        );
        assert_eq!(resolve_recipient_session(Some("  "), Some("")), None);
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
        tracing::subscriber::with_default(subscriber, || recipient_or_log(registered, enclosing))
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
            complaint.contains("registered no session of its own"),
            "and the other source it looked at, so the reason is in the line rather than \
             inferred from its absence: {complaint}",
        );
    }
}
