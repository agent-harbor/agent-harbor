// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/session-queue/{reader}`: a session's own queue, drained or
//! followed through the daemon by a reader inside the agent's sandbox
//! (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
//! item 9, option (b); `specs/Agent-Notification-Channel.md` § "The drain
//! endpoint").
//!
//! `ah agent notification-hook` and the session's own `ah agent notifications` run
//! inside the agent's sandbox, which never holds the daemon key: they must not
//! open `daemon.sqlite` there. When the launch bound no drain endpoint for
//! them, or it is gone, they speak the same drain protocol
//! (`ah_notification_routing::drain_endpoint`) to this route, on the daemon's
//! token-only session listener, with the session's capability token
//! (`crate::data_auth::is_session_queue_route`).
//!
//! The capability is the drain endpoint's, scoped by the token instead of by
//! a bind:
//!
//! - the **session** is the token's; a request cannot name another;
//! - the **organization** is the daemon's (a single-user daemon only), and
//!   the session is resolved within it;
//! - the **reader** is the path's, one of the two stateless readers
//!   (`native-hook`, `monitor`), or `tui-inject` for its wait alone (RA-M7a):
//!   the two-phase readers keep per-endpoint state, so their peeks and
//!   claims are served only by their launch's endpoint;
//! - the **request** is the endpoint's [`DrainRequest`], whose
//!   `deny_unknown_fields` refuses any key that would choose a session, an
//!   organization, a database, a reader or a limit.
//!
//! Requests and answers are the endpoint's, answered by the same code
//! (`ah_notification_routing::session_reader`). A request the reader does not
//! admit is answered `200` with [`DrainResponse::Refused`], as the endpoint
//! answers it; only authentication failures are HTTP errors.
//!
//! An ended session's token is admitted here (unlike on the data endpoints):
//! its own monitor must read the end of its stream, and a hook that runs at a
//! tool call racing the end drains nothing of anyone else's.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
};

use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::drain_endpoint::{DrainRequest, DrainResponse};
use ah_notification_routing::session_reader::{
    self, DaemonQueueReader, ReaderPhase, ScopedSessionQueue, StatelessReader,
};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, MonitorPresence, SessionQueueLookup,
};

/// The largest request body: the drain endpoint's own bound.
pub const MAX_REQUEST_BYTES: usize =
    ah_notification_routing::drain_endpoint::MAX_REQUEST_BYTES as usize;

/// The most events the hook's drain hands out per request, as its endpoint
/// does (`ah_agents::notification_capability::MAX_EVENTS_PER_DELIVERY`).
const HOOK_BATCH: usize = ah_agents::notification_capability::MAX_EVENTS_PER_DELIVERY;

/// The stateless reader `reader` is served as.
fn stateless(reader: DaemonQueueReader) -> StatelessReader<'static> {
    match reader {
        DaemonQueueReader::Hook => StatelessReader::Drain {
            name: ah_domain_types::notification_readers::HOOK_READER,
            floors: &ah_domain_types::notification_readers::HOOK_FLOORS,
            batch: HOOK_BATCH,
        },
        DaemonQueueReader::Monitor => StatelessReader::Monitor,
        // Waits only (RA-M7a, 3a): it peeks and claims on its launch's
        // endpoint.
        DaemonQueueReader::TuiInject => StatelessReader::Waiter {
            name: ah_domain_types::tui_inject::TUI_INJECT_READER,
        },
    }
}

/// The session the data-auth layer authenticated the token of.
fn session_of(principal: Option<axum::Extension<DataPrincipal>>) -> Result<String, ServerError> {
    match principal.map(|axum::Extension(principal)| principal) {
        Some(DataPrincipal::AgentSession { session_id, .. }) if !session_id.is_empty() => {
            Ok(session_id)
        }
        _ => Err(ServerError::DataAuthRequired(
            "this route needs the session's capability token".to_string(),
        )),
    }
}

/// `POST /api/v1/session-queue/{reader}`.
pub async fn answer(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Path(reader): Path<String>,
    body: Bytes,
) -> Result<Json<DrainResponse>, ServerError> {
    let session = session_of(principal)?;
    let reader = DaemonQueueReader::from_segment(&reader).ok_or_else(|| {
        ServerError::NotFound(format!(
            "the session queue serves the readers `native-hook`, `monitor` and `tui-inject` (its \
             wait only), not `{reader}`"
        ))
    })?;
    let refuse = |reason: String| {
        tracing::warn!(
            component = "ah-rest-server",
            operation = "session_queue",
            session_id = %session,
            reader = reader.segment(),
            "refused a session queue request: {reason}"
        );
        Json(DrainResponse::Refused { reason })
    };
    let request: DrainRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            return Ok(refuse(format!(
                "the session queue admits one drain request, in the shape the drain endpoint \
                 documents, and this was not one: {error}"
            )));
        }
    };
    let reader_kind = stateless(reader);
    let phase = match session_reader::phase_of(reader_kind, &request) {
        Ok(phase) => phase,
        Err(reason) => return Ok(refuse(reason)),
    };
    let store = state.notification_routes.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable("this daemon has no notification store".to_string())
    })?;
    // The queue's own database: the daemon's SQLite file, or the hub's
    // PostgreSQL in the single-owner PostgreSQL mode (FHA-M4).
    let pool = store.queue_pool();
    let org_id = tenant.org_id().as_str().to_string();
    let target =
        match ah_notification_routing::resolve_session_queue_in(pool.clone(), &org_id, &session)
            .await
        {
            Ok(SessionQueueLookup::Found { target, .. }) => target,
            Ok(SessionQueueLookup::NoSuchSession | SessionQueueLookup::NoDatabase) => {
                return Ok(refuse(format!(
                    "the token's session is not recorded in organization {org_id}"
                )));
            }
            Err(error) => return Ok(refuse(format!("the session queue cannot be read: {error}"))),
        };
    // The daemon owns the file: its readers write directly, never through a
    // forwarder to itself.
    let queue = AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new());
    let presence = MonitorPresence::new(pool);
    let answered = session_reader::answer(
        &ScopedSessionQueue {
            queue: &queue,
            presence: &presence,
            target: &target,
            // The daemon writes the session's queue (RA-M7a): a monitor's
            // wait is held on this process's change signals.
            waits: ah_notification_routing::session_reader::ChangeWaits::Signals(
                ah_notification_routing::queue_signal::QueueSignals::global(),
            ),
        },
        reader_kind,
        phase,
    )
    .await;
    match answered {
        Ok(response) => {
            if let (
                ReaderPhase::Drain,
                DrainResponse::Drained {
                    notices, remaining, ..
                },
            ) = (phase, &response)
            {
                if !notices.is_empty() {
                    tracing::debug!(
                        component = "ah-rest-server",
                        operation = "session_queue",
                        session_id = %target.session_id,
                        delivered = ?notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                        remaining,
                        "drained a notification batch for the session's hook"
                    );
                }
            }
            Ok(Json(response))
        }
        Err(reason) => Ok(refuse(reason)),
    }
}

/// The **queue foreign-write watch** (RA-M7a): wake the monitors waiting
/// on this route for queue writes the daemon did not make. One it declined
/// with "write it yourself" (`RefusalKind::falls_back_to_direct_write`) is
/// written straight to the file, and its writer's process cannot signal
/// this one.
///
/// [`ForeignQueueWrites::watch`](ah_notification_routing::queue_signal::ForeignQueueWrites::watch)
/// on the database the notification store keeps its queue in
/// ([`ah_notification_routing::NotificationStore::queue_pool`]), once a
/// second, for the process's lifetime: the daemon's SQLite file, or, on a hub
/// in the single-owner PostgreSQL mode, the hub's PostgreSQL, where the writes
/// it finds are another replica's (FHA-M4). It takes the queue's pool, not a
/// raw SQLite pool, so a hub on PostgreSQL watches the database its queue is
/// actually in.
///
/// This is not the account-limits `data_version` watcher
/// (`ah_local_db::account_limit_changes`, which runs only while something
/// subscribes, and which RA-M1b S4 removes). It has its own connection and
/// does not depend on that one. Remove it only once a declined write can no
/// longer fall back to a direct write while the daemon is up: until then a
/// waiting monitor learns of such a write only from this watch, or else
/// after its backstop (90 s).
pub fn spawn_foreign_queue_write_watch(
    pool: impl Into<ah_notification_routing::QueuePool>,
) -> tokio::task::JoinHandle<()> {
    use ah_notification_routing::queue_signal::{
        FOREIGN_WRITE_LOOK_INTERVAL, ForeignQueueWrites, QueueSignals,
    };
    tokio::spawn(ForeignQueueWrites::watch(
        pool.into(),
        QueueSignals::global(),
        FOREIGN_WRITE_LOOK_INTERVAL,
    ))
}
