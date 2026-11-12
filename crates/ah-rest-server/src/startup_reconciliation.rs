// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Start-up reconciliation of the session rows a previous server left
//! `running` although their sessions had ended.
//!
//! A session's end reaches its durable event log before its row. The
//! recorder appends the terminal `status` event first, and the row is
//! written when the server has torn the session down, a second or so later.
//! Meanwhile the REST API already reports the end, because its read paths let
//! the latest status event decide while the row is not terminal
//! (`handlers::sessions::reconcile_session_with_event_summary`). A server that
//! stops inside that window leaves the row `running`.
//!
//! The daemon's start-up then marks every `running` row `interrupted`
//! ([`ah_local_db::SessionStore::mark_running_sessions_interrupted`]), which is
//! Dormant: resumable, and keeping the session's LLM credential
//! ([`crate::session_credentials`]). For a session whose event log says it
//! ended, that turns a finished session into a resumable one, changes the
//! status the API reported from `completed` to `interrupted`, and keeps a
//! credential nothing will ever use again.
//!
//! [`settle_running_sessions_whose_events_ended`] runs before that marking:
//! a `running` row whose latest status event is `completed`, `failed` or
//! `cancelled` takes that status, ended at that event's time. So does one
//! whose latest status event is a recorder's own `stopped` or `interrupted`
//! (NI-OD5): the recorder said why its execution ended, and the marking would
//! relabel a deliberate stop as a lost execution. This is the
//! rule the read paths and the orphan sweep already apply ("the latest status
//! event decides", `handlers::operations::sweep_orphaned_sessions`), so the
//! row now says what the API said before the restart. A row whose latest
//! status event is not terminal (a session interrupted while it ran) is left
//! to the marking, as before. So is one whose terminal status event is older
//! than the session's latest start or revival (a resume's `resuming` status,
//! its `session_resumed` event or its attempt marker): that status ended an
//! earlier execution, not the one the `running` row stands for.
//!
//! "Latest" is decided by each status event's own timestamp, not by the
//! order the events were appended, exactly as the API's read paths decide it
//! (`handlers::tasks::latest_session_status`; on equal timestamps the one
//! appended last wins, as `Iterator::max_by_key` keeps the last maximum).
//! A clock skew between the producers of those events therefore moves this
//! decision and the API's alike: the reconciliation persists the status the
//! API already reported for the session, and never decides one of its own.

use ah_local_db::{SessionEventStore, SessionStore, TenantContext};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use sqlx::AnyPool;

/// The status a session's latest status event ended its execution with (an
/// outcome, or the dormant `stopped` / `interrupted`), with that event's
/// time in milliseconds, or `None` when its latest status event is not
/// one of those, it has none, or the event is not newer than the session's
/// latest start or revival. Events are compared by their own timestamps,
/// as `handlers::tasks::latest_session_status` compares them, with the
/// append order (`seq`) breaking a tie.
///
/// A **start or revival** is any of: a status event whose status is not
/// terminal (`running`, `resuming`, `queued`, ...; already covered by "the
/// latest status event"), a `session_resumed` lifecycle event, or a
/// local-fork resume's attempt marker
/// ([`crate::session_delivery::RESUME_ATTEMPT_STARTED`] /
/// [`crate::session_delivery::RESUME_ATTEMPT_LAUNCHED`]). Every resume path
/// appends one of them before it sets the row `running` again. A terminal
/// status older than one belongs to an earlier execution, so it does not
/// settle the row: a daemon that stopped before the resumed execution
/// appended its own `running` would otherwise put the row back to that
/// execution's `stopped` (or `completed`, ...), ended before the resume.
fn ended_by_events(
    session_id: &str,
    rows: &[ah_local_db::SessionEvent],
) -> Option<(&'static str, u64)> {
    let mut latest: Option<(SessionStatus, (u64, i64))> = None;
    let mut latest_start: Option<(u64, i64)> = None;
    for row in rows {
        let Some(payload) = row.payload.as_deref() else {
            continue;
        };
        let is_resume_kind = matches!(row.kind.as_str(), "session_resumed" | "orchestration");
        if row.kind != "status" && !is_resume_kind {
            continue;
        }
        let event = match serde_json::from_str::<SessionEvent>(payload) {
            Ok(event) => event,
            Err(error) => {
                // An event that cannot be read decides nothing: the row is
                // left to the marking (Dormant), which loses no work.
                tracing::warn!(
                    session_id,
                    seq = row.seq,
                    kind = %row.kind,
                    %error,
                    "start-up reconciliation could not read a status or resume event; leaving the session to be marked interrupted"
                );
                return None;
            }
        };
        let at = (event.timestamp(), row.seq);
        let is_start = match &event {
            SessionEvent::Status(status) => {
                if latest.as_ref().is_none_or(|(_, seen)| at >= *seen) {
                    latest = Some((status.status.clone(), at));
                }
                false
            }
            SessionEvent::SessionResumed(_) => true,
            SessionEvent::Orchestration(marker) => matches!(
                std::str::from_utf8(&marker.kind),
                Ok(crate::session_delivery::RESUME_ATTEMPT_STARTED
                    | crate::session_delivery::RESUME_ATTEMPT_LAUNCHED)
            ),
            _ => false,
        };
        if is_start && latest_start.is_none_or(|seen| at > seen) {
            latest_start = Some(at);
        }
    }
    let (status, at) = latest?;
    if latest_start.is_some_and(|start| start > at) {
        return None;
    }
    let at = at.0;
    match status {
        SessionStatus::Completed => Some(("completed", at)),
        SessionStatus::Failed => Some(("failed", at)),
        SessionStatus::Cancelled => Some(("cancelled", at)),
        // A recorder's own dormant status (NI-OD5): it stopped its agent on
        // request, or lost its terminal or launcher. Settled as written, so a
        // deliberate stop is not relabelled `interrupted` by the marking.
        SessionStatus::Stopped => Some(("stopped", at)),
        SessionStatus::Interrupted => Some(("interrupted", at)),
        _ => None,
    }
}

/// Give each of `tenant`'s `running` rows whose durable event log says the
/// session's execution ended (its latest status event `completed`, `failed`,
/// `cancelled`, `stopped` or `interrupted`, newer than the session's latest
/// start or revival; see [`ended_by_events`]) that status, ended at that
/// event's time. Run once at
/// start-up, before the remaining `running` rows are marked `interrupted`.
/// Returns how many rows were settled.
pub async fn settle_running_sessions_whose_events_ended(
    pool: &AnyPool,
    tenant: &TenantContext,
) -> anyhow::Result<u64> {
    let sessions = SessionStore::new(pool, tenant);
    let running: Vec<String> = sessions
        .list_by_status("running")
        .await?
        .into_iter()
        .map(|row| row.id)
        .collect();
    if running.is_empty() {
        return Ok(0);
    }
    let events = SessionEventStore::new(pool).read_all_for_sessions(&running).await?;
    let mut settled = 0;
    for session_id in &running {
        let Some((status, at)) =
            events.get(session_id).and_then(|rows| ended_by_events(session_id, rows))
        else {
            continue;
        };
        let ended_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at as i64)
            .unwrap_or_else(chrono::Utc::now)
            .to_rfc3339();
        // `publish_terminal_status` leaves a row another owner already ended.
        if sessions.publish_terminal_status(session_id, status, &ended_at).await? {
            tracing::info!(
                session_id = %session_id,
                status,
                "a session its event log had ended was left running by the previous server; settled"
            );
            settled += 1;
        }
    }
    Ok(settled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::Database;

    fn status_payload(status: &str, at: u64) -> String {
        serde_json::json!({"type": "status", "status": status, "timestamp": at}).to_string()
    }

    /// A previous server stopped between a session's terminal status event
    /// and its row: the row is `running`, the log ends `completed`. Start-up
    /// settles it `completed` at the event's time, and the marking that
    /// follows leaves it; a session interrupted while it ran (log ends
    /// `running`) is still marked `interrupted` (Dormant). Against a real SQLite
    /// database (in memory) through the production stores.
    #[tokio::test]
    async fn a_running_row_whose_log_says_it_ended_is_settled_before_the_start_up_stop() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let sessions = SessionStore::new(db.pool(), &tenant);
        let ended_ms = 1_793_338_925_989_u64;
        for (id, last) in [
            ("ended-session", "completed"),
            ("failed-session", "failed"),
            ("interrupted-session", "running"),
        ] {
            let record = ah_local_db::SessionRecord::new(id, "running", "2026-10-30T11:00:00Z");
            sessions.insert(&record).await.unwrap();
            let store = SessionEventStore::new(db.pool());
            for (status, at) in [("running", ended_ms - 7_000), (last, ended_ms)] {
                store.append(id, "status", Some(&status_payload(status, at))).await.unwrap();
            }
        }

        let settled = settle_running_sessions_whose_events_ended(db.pool(), &tenant).await.unwrap();
        assert_eq!(settled, 2, "the two sessions whose logs ended are settled");
        sessions
            .mark_running_sessions_interrupted("2026-10-30T12:00:00Z")
            .await
            .unwrap();

        let ended = sessions.get("ended-session").await.unwrap().unwrap();
        assert_eq!(ended.status, "completed");
        let ended_at = chrono::DateTime::parse_from_rfc3339(ended.ended_at.as_deref().unwrap())
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            ended_at as u64, ended_ms,
            "ended at the status event's time"
        );
        assert_eq!(
            sessions.get("failed-session").await.unwrap().unwrap().status,
            "failed"
        );
        assert_eq!(
            sessions.get("interrupted-session").await.unwrap().unwrap().status,
            "interrupted",
            "a session interrupted while it ran is still Dormant"
        );
    }

    /// Insert a `running` row for `id` and append `statuses` (status,
    /// timestamp in ms) to its event log, in the order given.
    async fn running_session_with_log(db: &Database, id: &str, statuses: &[(&str, u64)]) {
        let tenant = TenantContext::default();
        let record = ah_local_db::SessionRecord::new(id, "running", "2026-10-30T11:00:00Z");
        SessionStore::new(db.pool(), &tenant).insert(&record).await.unwrap();
        let store = SessionEventStore::new(db.pool());
        for (status, at) in statuses {
            store.append(id, "status", Some(&status_payload(status, *at))).await.unwrap();
        }
    }

    /// A session that ended and then ran again (completed, then a later
    /// running: it was resumed) is not ended by its earlier terminal event.
    /// Its row stays `running` through the reconciliation, and the start-up
    /// stop makes it `interrupted` (Dormant), as for any session interrupted
    /// while it ran.
    #[tokio::test]
    async fn a_terminal_event_followed_by_a_later_running_one_does_not_end_the_session() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let t = 1_793_338_925_989_u64;
        running_session_with_log(
            &db,
            "resumed-session",
            &[
                ("running", t - 9_000),
                ("completed", t - 5_000),
                ("running", t),
            ],
        )
        .await;

        let settled = settle_running_sessions_whose_events_ended(db.pool(), &tenant).await.unwrap();
        assert_eq!(
            settled, 0,
            "a session whose latest status is running is not settled"
        );
        let sessions = SessionStore::new(db.pool(), &tenant);
        assert_eq!(
            sessions.get("resumed-session").await.unwrap().unwrap().status,
            "running",
            "the row stays running through the reconciliation"
        );
        sessions
            .mark_running_sessions_interrupted("2026-10-30T12:00:00Z")
            .await
            .unwrap();
        assert_eq!(
            sessions.get("resumed-session").await.unwrap().unwrap().status,
            "interrupted",
            "the start-up stop then makes it Dormant"
        );
    }

    /// Status events are ordered by their own timestamps, not by the order
    /// they were appended, as the API's read paths order them
    /// (`handlers::tasks::latest_session_status`). Two sessions, each with
    /// two status events appended in one order and timestamped in the other.
    #[tokio::test]
    async fn status_events_are_ordered_by_their_timestamps_not_by_append_order() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let t = 1_793_338_925_989_u64;
        // Appended completed then running, but the running is the older:
        // the session ended.
        running_session_with_log(
            &db,
            "ended-late-append",
            &[("completed", t), ("running", t - 4_000)],
        )
        .await;
        // Appended running then failed, but the failed is the older: the
        // session runs again.
        running_session_with_log(
            &db,
            "running-late-append",
            &[("running", t), ("failed", t - 4_000)],
        )
        .await;

        let settled = settle_running_sessions_whose_events_ended(db.pool(), &tenant).await.unwrap();
        assert_eq!(
            settled, 1,
            "only the session whose newest status is terminal is settled"
        );
        let sessions = SessionStore::new(db.pool(), &tenant);
        let ended = sessions.get("ended-late-append").await.unwrap().unwrap();
        assert_eq!(
            ended.status, "completed",
            "the newest status, appended first, decides"
        );
        let ended_at = chrono::DateTime::parse_from_rfc3339(ended.ended_at.as_deref().unwrap())
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            ended_at as u64, t,
            "ended at the newest status event's time"
        );
        assert_eq!(
            sessions.get("running-late-append").await.unwrap().unwrap().status,
            "running",
            "an older terminal event appended last does not end the session"
        );
    }

    /// NI-OD5 (S1): a recorder that stopped its agent on request appends
    /// `stopped`, and one that lost its terminal appends `interrupted`. A
    /// previous server that went down before writing the row leaves it
    /// `running`; start-up settles it with the log's own dormant status at
    /// that event's time, so a deliberate stop is not relabelled
    /// `interrupted` by the marking that follows. Real SQLite (in memory)
    /// through the production stores.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    async fn test_ni_od5_a_dormant_status_event_is_kept_not_relabelled_at_start_up() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let t = 1_793_338_925_989_u64;
        for (id, last) in [
            ("stopped-session", "stopped"),
            ("interrupted-session", "interrupted"),
        ] {
            running_session_with_log(&db, id, &[("running", t - 7_000), (last, t)]).await;
        }

        let settled = settle_running_sessions_whose_events_ended(db.pool(), &tenant).await.unwrap();
        let sessions = SessionStore::new(db.pool(), &tenant);
        sessions
            .mark_running_sessions_interrupted("2026-10-30T12:00:00Z")
            .await
            .unwrap();

        for (id, kept) in [
            ("stopped-session", "stopped"),
            ("interrupted-session", "interrupted"),
        ] {
            let row = sessions.get(id).await.unwrap().unwrap();
            let ended_at = chrono::DateTime::parse_from_rfc3339(row.ended_at.as_deref().unwrap())
                .unwrap()
                .timestamp_millis();
            assert_eq!(
                (row.status.as_str(), ended_at as u64),
                (kept, t),
                "{id} keeps its log's {kept}, ended at the event's time"
            );
        }
        assert_eq!(settled, 2, "both rows are settled from their logs");
    }

    /// NI-OD5 review: only a status event newer than the session's latest
    /// start or revival settles its row. A resume leaves a start in the log
    /// before the row is `running` again (a `resuming` status, the
    /// `session_resumed` lifecycle event, or a resume-attempt marker); if the
    /// daemon stops before the resumed execution appends its own `running`,
    /// the previous execution's `stopped` / `completed` / ... must not settle
    /// the resumed row with an end older than the resume. Each case is left
    /// to the marking (`interrupted`, Dormant), which loses no work. Real
    /// SQLite (in memory) through the production stores and the canonical
    /// durable event encoding.
    ///
    /// @tag session-lifecycle
    /// @spec specs/Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session
    #[tokio::test]
    async fn test_ni_od5_a_status_event_older_than_the_latest_resume_does_not_settle_the_row() {
        use ah_rest_api_contract::{SessionDeliverer, durable_session_event};
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let t = 1_793_338_925_989_u64;
        let starts: [(&str, SessionEvent); 3] = [
            (
                "session-resumed",
                SessionEvent::session_resumed(SessionDeliverer::Human, t + 1_000),
            ),
            (
                "resume-attempt-started",
                SessionEvent::orchestration(
                    crate::session_delivery::RESUME_ATTEMPT_STARTED.to_string(),
                    None,
                    Some("generation-1".to_string()),
                    None,
                    t + 1_000,
                ),
            ),
            (
                "resume-attempt-launched",
                SessionEvent::orchestration(
                    crate::session_delivery::RESUME_ATTEMPT_LAUNCHED.to_string(),
                    None,
                    Some("generation-1".to_string()),
                    None,
                    t + 1_000,
                ),
            ),
        ];
        let store = SessionEventStore::new(db.pool());
        let mut ids = Vec::new();
        for previous in ["stopped", "interrupted", "completed", "failed", "cancelled"] {
            for (start_name, start) in &starts {
                let id = format!("{previous}-then-{start_name}");
                running_session_with_log(&db, &id, &[("running", t - 7_000), (previous, t)]).await;
                let (kind, payload) = durable_session_event(start).unwrap();
                store.append(&id, &kind, Some(&payload)).await.unwrap();
                ids.push(id);
            }
        }
        // Control: a stop newer than the resume still settles the row.
        running_session_with_log(&db, "resumed-then-stopped", &[("running", t - 7_000)]).await;
        let (kind, payload) =
            durable_session_event(&SessionEvent::session_resumed(SessionDeliverer::Human, t))
                .unwrap();
        store.append("resumed-then-stopped", &kind, Some(&payload)).await.unwrap();
        store
            .append(
                "resumed-then-stopped",
                "status",
                Some(&status_payload("stopped", t + 1_000)),
            )
            .await
            .unwrap();

        let settled = settle_running_sessions_whose_events_ended(db.pool(), &tenant).await.unwrap();
        let sessions = SessionStore::new(db.pool(), &tenant);
        let mut wrongly_settled = Vec::new();
        for id in &ids {
            let row = sessions.get(id).await.unwrap().unwrap();
            if row.status != "running" {
                wrongly_settled.push(format!("{id} -> {} at {:?}", row.status, row.ended_at));
            }
        }
        assert!(
            wrongly_settled.is_empty(),
            "an earlier execution's status settled a resumed row: {wrongly_settled:#?}"
        );
        assert_eq!(
            sessions.get("resumed-then-stopped").await.unwrap().unwrap().status,
            "stopped",
            "a status newer than the resume settles the row"
        );
        assert_eq!(settled, 1);
    }
}
