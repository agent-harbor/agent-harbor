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
//!   * **whose queue.** The recipient is the session this process runs *inside*
//!     (`AH_SESSION_ID`), not the work it spawns. An `ah review` run is now a
//!     session of its own (`crate::review_session`), but it is not the session
//!     a monitor is attached to: keying the queue by the run's own id would put
//!     every event in a namespace nobody is reading. The run id is the event's
//!     *subject*, carried in the summary and in `follow_up`; the enclosing
//!     session is its recipient.
//!   * **which database.** The same file `ah agent monitor` opens — the unified
//!     daemon database. A producer writing anywhere else is a channel that is
//!     silently empty.
//!   * **the threshold**, resolved through the standard configuration chain.
//!
//! ## Publishing never fails the work
//!
//! Every method here is best-effort and logs rather than propagating. A review
//! that completed must not be reported as failed because a notification could
//! not be appended — the notification exists to tell a parent what happened, and
//! turning its absence into a different outcome would be worse than the silence
//! it was meant to replace. The failures are logged at `warn` so they are
//! diagnosable.
//!
//! ## No monitor, no lines
//!
//! [`ProgressChannel::attach`] answers `None` when this process is not running
//! inside an agent session. There is then no parent to notify, and writing
//! events into a queue nobody will ever read would only grow the database.

use std::path::Path;
use std::time::{Duration, Instant};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, FinishedRun, NotificationStore,
    ResolvedSlowThreshold, SLOW_THRESHOLD_ENV, SLOW_THRESHOLD_KEY, SLOW_THRESHOLD_PER_COMMAND_KEY,
    SlowThresholdInputs, register_m3_producers, resolve_slow_threshold,
};
use tracing::{debug, warn};

/// Environment variable carrying the session this process runs inside — the
/// **recipient** of every event published here. Exported by the session
/// bootstrap, and the same variable `ah agent monitor` resolves from.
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

    /// Attach to the queue of the session this process runs inside, or `None`
    /// when there is none.
    ///
    /// The database is opened **read/write but never created**: a producer is
    /// not a schema owner, and conjuring an empty database would make a
    /// misconfigured path look like a quiet channel. Its absence is a `debug`
    /// line, not an error — running `ah review` outside a session is ordinary.
    pub async fn attach() -> Option<Self> {
        let recipient_session = non_empty(std::env::var(ENV_SESSION_ID).ok())?;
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
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        debug!(
            component = "ah-cli",
            operation = "session_progress",
            recipient_session = %recipient_session,
            "publishing notifications to the enclosing session's queue"
        );
        Some(Self::with_queue(queue, org_id, recipient_session))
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
}
