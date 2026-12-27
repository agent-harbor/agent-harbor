// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rate/usage-limit wait-out parking and its scheduled wake-up (`RAR-AREQ8`,
//! milestone `RAR5`; `specs/Credentials-Management.md` § "Configurable 5-Hour
//! Session Limit Wait-Out Before Switching", `specs/Session-Lifecycle.md`
//! § Session Lifecycle Events).
//!
//! When the automated credential switcher waits a limit out on the session's
//! own account but the reset is further away than the agent's client HTTP
//! timeout allows a request to be held, the session is **parked**: it goes
//! `Dormant` with a wake-up scheduled at the limit's reset time
//! $t_{\text{reset}}$, and is resumed on the **same** `associated_account` when
//! that time arrives, so the account's warm prompt cache is kept.
//!
//! The schedule needs no table of its own. A parked session is exactly a
//! session that is
//!
//! 1. `Dormant` (one of [`DORMANT_SESSION_STATUSES`] — `paused` by the park,
//!    `stopped` if a daemon crash intervened), and
//! 2. whose durable event log ends in an **active** wait-out in
//!    [`RateLimitWaitMode::ParkDormant`] mode: a `SessionWaitingForRateLimitReset`
//!    not yet followed by `SessionRateLimitWaitCompleted`,
//!    `SessionAccountSwitched` or `SessionResumed`
//!    ([`AccountLineageReplay::active_wait`]).
//!
//! The wait event carries `reset_at_ms`, which is the wake-up time. The same
//! durable state drives the daemon's wake-up worker ([`due_rate_limit_wakeups`]),
//! the countdown the UIs render (`RAR6`) and the watchdogs that pause while a
//! session waits ([`active_rate_limit_wait`]), so they cannot disagree.

use ah_domain_types::{
    ActiveRateLimitWait, DurableAccountEventCodec, RateLimitWaitMode, RateLimitWaitOutcome,
    SessionAccountEvent,
};
use sqlx::Row;

use crate::crash_recovery::DORMANT_SESSION_STATUSES;
use crate::dialect::portable;
use crate::models::SessionStore;
use crate::session_events::{SessionEventError, SessionEventStore};

/// The statuses a session can be parked from: it has (or is acquiring) a live
/// agent process.
pub const PARKABLE_SESSION_STATUSES: &[&str] = &["running", "resuming", "provisioning"];

/// The `Dormant` status a park leaves the session in.
pub const RATE_LIMIT_PARKED_STATUS: &str = "paused";

/// Why a session could not be parked.
#[derive(Debug, thiserror::Error)]
pub enum RateLimitParkError {
    /// The event is not a `SessionWaitingForRateLimitReset` in
    /// [`RateLimitWaitMode::ParkDormant`] mode.
    #[error("a rate-limit park needs a SessionWaitingForRateLimitReset event in park_dormant mode")]
    NotAParkEvent,
    /// No session with that id exists in the tenant.
    #[error("cannot park unknown session {0}")]
    SessionNotFound(String),
    /// The session has ended (or is in a state a park cannot leave), so
    /// nothing could ever resume it.
    #[error("session {session_id} cannot be parked from status '{status}'")]
    NotParkable {
        /// The session.
        session_id: String,
        /// Its status.
        status: String,
    },
    /// A database error.
    #[error(transparent)]
    Db(#[from] crate::Error),
    /// A durable event-log error.
    #[error(transparent)]
    Events(#[from] SessionEventError),
}

/// Park `session_id` until its rate-limit reset: move it `Dormant`
/// ([`RATE_LIMIT_PARKED_STATUS`]) and append `wait` (a
/// `SessionWaitingForRateLimitReset` in park mode, whose `reset_at_ms` is the
/// scheduled wake-up) to its durable log.
///
/// Returns `true` when this call moved the session from a live status to
/// `Dormant`, `false` when it already was `Dormant` (the wait is recorded
/// either way, so the wake-up worker resumes it). The status change is undone
/// when the event cannot be recorded, so a session is never left `Dormant`
/// without a scheduled wake-up.
pub async fn park_session_for_rate_limit(
    store: &SessionStore,
    events: &SessionEventStore<'_>,
    codec: DurableAccountEventCodec,
    session_id: &str,
    wait: &SessionAccountEvent,
    at_ms: u64,
) -> Result<bool, RateLimitParkError> {
    if !matches!(
        wait,
        SessionAccountEvent::SessionWaitingForRateLimitReset {
            mode: RateLimitWaitMode::ParkDormant,
            ..
        }
    ) {
        return Err(RateLimitParkError::NotAParkEvent);
    }
    let record = store
        .get(session_id)
        .await?
        .ok_or_else(|| RateLimitParkError::SessionNotFound(session_id.to_string()))?;
    let previous = record.status;
    let transitioned = if PARKABLE_SESSION_STATUSES.contains(&previous.as_str()) {
        store
            .compare_and_set_status(
                session_id,
                PARKABLE_SESSION_STATUSES,
                RATE_LIMIT_PARKED_STATUS,
            )
            .await?
    } else if DORMANT_SESSION_STATUSES.contains(&previous.as_str()) {
        false
    } else {
        return Err(RateLimitParkError::NotParkable {
            session_id: session_id.to_string(),
            status: previous,
        });
    };
    if let Err(error) = events.append_account_event(codec, session_id, wait, at_ms).await {
        if transitioned {
            store
                .compare_and_set_status(session_id, &[RATE_LIMIT_PARKED_STATUS], &previous)
                .await?;
        }
        return Err(error.into());
    }
    Ok(transitioned)
}

/// The wait-out `session_id` is in, if any, from its durable event log.
pub async fn active_rate_limit_wait(
    events: &SessionEventStore<'_>,
    codec: DurableAccountEventCodec,
    session_id: &str,
) -> Result<Option<ActiveRateLimitWait>, SessionEventError> {
    Ok(events.replay_account_lineage(codec, session_id).await?.active_wait().cloned())
}

/// Record that a wait-out ended (`SessionRateLimitWaitCompleted`).
pub async fn complete_rate_limit_wait(
    events: &SessionEventStore<'_>,
    codec: DurableAccountEventCodec,
    session_id: &str,
    account: &str,
    outcome: RateLimitWaitOutcome,
    at_ms: u64,
) -> Result<i64, SessionEventError> {
    events
        .append_account_event(
            codec,
            session_id,
            &SessionAccountEvent::SessionRateLimitWaitCompleted {
                account: account.to_string(),
                outcome,
            },
            at_ms,
        )
        .await
}

/// A parked session and its scheduled wake-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedRateLimitWait {
    /// The session's organization.
    pub org_id: String,
    /// The session.
    pub session_id: String,
    /// Its status (one of [`DORMANT_SESSION_STATUSES`]).
    pub status: String,
    /// The wait: the preserved account and `reset_at_ms`, the wake-up time.
    pub wait: ActiveRateLimitWait,
}

/// The statement [`parked_rate_limit_waits`] runs to find its candidates, with
/// one `?` placeholder per [`DORMANT_SESSION_STATUSES`] entry: the dormant
/// sessions that ever recorded a `session_waiting_for_rate_limit_reset`. Only
/// those can be in a wait-out (a wait is replayed from the session's own log).
///
/// The daemon's wake-up worker runs this every few seconds, so it starts from
/// `idx_session_events_rate_limit_waits`, the partial index of the waits alone,
/// and reaches each waiting session's row by its key: a pass reads one index
/// entry per wait ever recorded, and while no session ever waited, only the
/// empty index. No other session, and no event of any session, is visited.
/// Public so a plan test can show it (the kind is spelled as the index
/// predicate spells it).
pub fn parked_candidates_sql() -> String {
    let placeholders = vec!["?"; DORMANT_SESSION_STATUSES.len()].join(", ");
    format!(
        "SELECT DISTINCT s.id AS id, CAST(s.org_id AS TEXT) AS org_id_text, s.status AS status \
           FROM session_events e \
           JOIN sessions s ON s.id = e.session_id \
          WHERE e.kind = 'session_waiting_for_rate_limit_reset' \
            AND s.status IN ({placeholders}) \
          ORDER BY s.id"
    )
}

/// Every parked session in the database, across organizations (the daemon's
/// wake-up worker serves them all, like the scheduled-tasks runner).
pub async fn parked_rate_limit_waits(
    database: &crate::Database,
    codec: DurableAccountEventCodec,
) -> Result<Vec<ParkedRateLimitWait>, SessionEventError> {
    let pool = database.pool();
    let sql = portable(pool, &parked_candidates_sql()).await?;
    let mut query = sqlx::query(&sql);
    for status in DORMANT_SESSION_STATUSES {
        query = query.bind(*status);
    }
    let rows = query.fetch_all(pool).await?;
    let mut parked = Vec::new();
    for row in rows {
        let session_id: String = row.try_get("id")?;
        let org_id: String = row.try_get("org_id_text")?;
        let status: String = row.try_get("status")?;
        let events = SessionEventStore::for_database(database, &org_id);
        let Some(wait) = active_rate_limit_wait(&events, codec, &session_id).await? else {
            continue;
        };
        if wait.mode != RateLimitWaitMode::ParkDormant {
            continue;
        }
        parked.push(ParkedRateLimitWait {
            org_id,
            session_id,
            status,
            wait,
        });
    }
    Ok(parked)
}

/// The parked sessions whose wake-up time has come (`reset_at_ms <= now_ms`).
pub async fn due_rate_limit_wakeups(
    database: &crate::Database,
    codec: DurableAccountEventCodec,
    now_ms: u64,
) -> Result<Vec<ParkedRateLimitWait>, SessionEventError> {
    Ok(parked_rate_limit_waits(database, codec)
        .await?
        .into_iter()
        .filter(|parked| parked.wait.reset_at_ms <= now_ms)
        .collect())
}

/// How long after its reset a wait-out still pauses the watchdogs: the held
/// request's replay or the wake-up worker's next pass end it within this
/// margin. A wait whose end was never recorded (a proxy that died during a
/// hold, a parked session that went live again without a resume) stops
/// pausing them once its reset is this far in the past.
pub const RATE_LIMIT_WAIT_WATCHDOG_GRACE_MS: u64 = 120_000;

/// The wait-out `session_id` — or a session it spawned (a fan-out run's
/// workers, `sessions.parent_session_ids`) — is in at `now_ms`, if any. A run
/// whose worker waits for its account's reset is waiting too, so the
/// watchdogs that time the run pause with it. A wait counts until
/// [`RATE_LIMIT_WAIT_WATCHDOG_GRACE_MS`] after its reset: a planned wait ends
/// at the reset, so a stale one never silences the watchdogs indefinitely.
pub async fn active_rate_limit_wait_in_tree(
    database: &crate::Database,
    org_id: &str,
    codec: DurableAccountEventCodec,
    session_id: &str,
    now_ms: u64,
) -> Result<Option<ActiveRateLimitWait>, SessionEventError> {
    let current = |wait: Option<ActiveRateLimitWait>| {
        wait.filter(|wait| {
            wait.reset_at_ms.saturating_add(RATE_LIMIT_WAIT_WATCHDOG_GRACE_MS) > now_ms
        })
    };
    let events = SessionEventStore::for_database(database, org_id);
    if let Some(wait) = current(active_rate_limit_wait(&events, codec, session_id).await?) {
        return Ok(Some(wait));
    }
    let pool = database.pool();
    let sql = portable(
        pool,
        "SELECT id FROM sessions WHERE CAST(org_id AS TEXT) = ? AND parent_session_ids LIKE ? \
         ORDER BY id",
    )
    .await?;
    // `parent_session_ids` is a JSON array of strings; a session id holds no
    // quote, so the quoted id matches exactly that element.
    let children = sqlx::query(&sql)
        .bind(org_id)
        .bind(format!("%\"{session_id}\"%"))
        .fetch_all(pool)
        .await?;
    for row in children {
        let child: String = row.try_get("id")?;
        if let Some(wait) = current(active_rate_limit_wait(&events, codec, &child).await?) {
            return Ok(Some(wait));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, SessionRecord, TenantContext};
    use ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC as CODEC;

    fn park_event(account: &str, reset_at_ms: u64) -> SessionAccountEvent {
        SessionAccountEvent::SessionWaitingForRateLimitReset {
            account: account.to_string(),
            provider: Some("anthropic".to_string()),
            limit_window: Some("5h".to_string()),
            reset_at_ms,
            wait_seconds: 600,
            mode: RateLimitWaitMode::ParkDormant,
        }
    }

    /// Parking moves a live session `Dormant` with its wake-up at the reset;
    /// the schedule is derived from that state alone, a wait in a spawned
    /// session counts for its spawner, and an ended session is not parked.
    #[tokio::test]
    async fn park_schedules_the_wake_up_and_ends_with_completion() {
        let database = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let store = SessionStore::for_database(&database, &tenant);
        let events = SessionEventStore::for_database(&database, tenant.org_id().as_str());
        store
            .insert(&SessionRecord::new(
                "run",
                "running",
                "2026-10-16T08:00:00Z",
            ))
            .await
            .unwrap();
        let mut worker = SessionRecord::new("worker", "running", "2026-10-16T08:00:00Z");
        worker.parent_session_ids = Some(r#"["run"]"#.to_string());
        store.insert(&worker).await.unwrap();
        store
            .insert(&SessionRecord::new(
                "done",
                "completed",
                "2026-10-16T08:00:00Z",
            ))
            .await
            .unwrap();

        // Not a park event.
        let hold = SessionAccountEvent::SessionWaitingForRateLimitReset {
            account: "a".to_string(),
            provider: None,
            limit_window: None,
            reset_at_ms: 1,
            wait_seconds: 1,
            mode: RateLimitWaitMode::HoldInFlight,
        };
        assert!(matches!(
            park_session_for_rate_limit(&store, &events, CODEC, "worker", &hold, 0).await,
            Err(RateLimitParkError::NotAParkEvent)
        ));
        // An ended session is never parked.
        assert!(matches!(
            park_session_for_rate_limit(&store, &events, CODEC, "done", &park_event("a", 9), 0)
                .await,
            Err(RateLimitParkError::NotParkable { .. })
        ));

        let reset = 1_760_000_600_000;
        assert!(
            park_session_for_rate_limit(
                &store,
                &events,
                CODEC,
                "worker",
                &park_event("a", reset),
                1
            )
            .await
            .unwrap()
        );
        assert_eq!(store.get("worker").await.unwrap().unwrap().status, "paused");
        // Parking an already Dormant session records the wait without a
        // transition.
        assert!(
            !park_session_for_rate_limit(
                &store,
                &events,
                CODEC,
                "worker",
                &park_event("a", reset),
                2
            )
            .await
            .unwrap()
        );

        assert!(due_rate_limit_wakeups(&database, CODEC, reset - 1).await.unwrap().is_empty());
        let due = due_rate_limit_wakeups(&database, CODEC, reset).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(
            (
                due[0].session_id.as_str(),
                due[0].status.as_str(),
                due[0].wait.reset_at_ms
            ),
            ("worker", "paused", reset)
        );
        // The spawning run waits with its worker; an unrelated session does not.
        let org = tenant.org_id().as_str();
        assert_eq!(
            active_rate_limit_wait_in_tree(&database, org, CODEC, "run", reset - 1)
                .await
                .unwrap()
                .map(|wait| wait.reset_at_ms),
            Some(reset)
        );
        assert!(
            active_rate_limit_wait_in_tree(&database, org, CODEC, "done", reset - 1)
                .await
                .unwrap()
                .is_none()
        );
        // A wait whose end was never recorded stops pausing the watchdogs
        // once its reset is past the grace margin.
        assert!(
            active_rate_limit_wait_in_tree(
                &database,
                org,
                CODEC,
                "run",
                reset + RATE_LIMIT_WAIT_WATCHDOG_GRACE_MS
            )
            .await
            .unwrap()
            .is_none()
        );

        complete_rate_limit_wait(
            &events,
            CODEC,
            "worker",
            "a",
            RateLimitWaitOutcome::ResumedSameAccount,
            reset,
        )
        .await
        .unwrap();
        assert!(active_rate_limit_wait(&events, CODEC, "worker").await.unwrap().is_none());
        assert!(parked_rate_limit_waits(&database, CODEC).await.unwrap().is_empty());
    }
}
