// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/sessions/{id}/watch?level=card|detail` (`specs/REST-Service/
//! API.md` § Session watch streams, approved 2026-11-17; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The frames are computed by [`crate::watch::WatchStreamer`]; this module
//! does what is HTTP: the level, the authorization (exactly that of the usage
//! summary, [`crate::handlers::usage_summary::authorize`]), the per-credential
//! and per-session limits, the viewer's Show real cost choice, and the SSE
//! response. Nothing is written: the events the stream follows are read only,
//! and no frame is published, recorded or kept.

use std::collections::HashMap;
use std::convert::Infallible;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{SessionEvent, WATCH_LEVEL_CARD, WATCH_LEVEL_DETAIL};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use sha2::{Digest, Sha256};

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{
    history_has_terminal_status, load_session_events_with_ahr, tenant_session_row_view,
};
use crate::handlers::usage_summary::{authorize, follow_sources, price_table, start_state};
use crate::handlers::user::read_preferences;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::usage_summary::UsageSummaryState;
use crate::watch::{
    CardChanges, CardFacts, CardReader, CardStreamer, FactsReader, LimitExceeded, RETRY_AFTER_SECS,
    WatchFrame, WatchPermit, WatchStreamer,
};

/// The Show real cost default when the viewer has not stored a choice
/// (`specs/REST-Service/API.md` § User Preferences: `show_real_cost` defaults
/// on).
const SHOW_REAL_COST_DEFAULT: bool = true;

/// The `429` answer of a stream refused by a limit: the problem document and a
/// `Retry-After`.
fn too_many_streams() -> Response {
    let body = serde_json::json!({
        "type": "https://docs.example.com/errors/too-many-requests",
        "title": "Too Many Requests",
        "status": StatusCode::TOO_MANY_REQUESTS.as_u16(),
        "detail": "too many open session watch streams",
    });
    (
        StatusCode::TOO_MANY_REQUESTS,
        [
            (header::RETRY_AFTER, RETRY_AFTER_SECS.to_string()),
            (header::CONTENT_TYPE, "application/problem+json".to_string()),
        ],
        Json(body),
    )
        .into_response()
}

/// The SSE event of `frame`, or `None` when its data cannot be encoded.
fn sse_event(frame: &WatchFrame) -> Option<Event> {
    // No `id`: a reconnect starts with a new snapshot, and `Last-Event-ID` is
    // ignored.
    Event::default().event(frame.event()).json_data(frame.data()).ok()
}

/// The viewer's Show real cost choice, from the stored preferences; the
/// default when none is stored or none can be read.
fn show_real_cost_of(
    state: &AppState,
    tenant_ctx: &TenantContext,
    extensions: &axum::http::Extensions,
) -> bool {
    extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| read_preferences(&state.config, tenant_ctx, principal).ok())
        .and_then(|preferences| preferences.show_real_cost)
        .unwrap_or(SHOW_REAL_COST_DEFAULT)
}

/// The digest a stream's limits count by: the `Authorization` header when there
/// is one (the credential itself), else the caller's organization and user. No
/// token is held in the limits, only this digest.
fn credential_digest(
    headers: &HeaderMap,
    tenant_ctx: &TenantContext,
    extensions: &axum::http::Extensions,
) -> [u8; 32] {
    let source = match headers.get(header::AUTHORIZATION) {
        Some(value) => value.as_bytes().to_vec(),
        None => {
            let user = extensions
                .get::<AuthenticatedTenantPrincipal>()
                .and_then(|principal| principal.user_id.clone())
                .unwrap_or_default();
            format!("{}\n{}", tenant_ctx.org_id().as_str(), user).into_bytes()
        }
    };
    Sha256::digest(&source).into()
}

/// The reader of a card's facts: the session's status and awaits-input state
/// as the store holds them when it is read (its row and its persisted wait
/// state), without its history: the streamer reads them every
/// `SUMMARY_INTERVAL` while it ticks. A session this hub holds no row for has
/// none, so its facts are never read.
fn facts_reader(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    has_row: bool,
) -> FactsReader {
    let state = state.clone();
    let tenant_ctx = tenant_ctx.clone();
    let session_id = session_id.to_string();
    Box::new(move || {
        let state = state.clone();
        let tenant_ctx = tenant_ctx.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            if !has_row {
                return None;
            }
            match tenant_session_row_view(&state, &tenant_ctx, &session_id).await {
                Ok(Some(session)) => Some(CardFacts {
                    awaits_input: session.activity.awaiting_input,
                    status: Some(session.status),
                }),
                Ok(None) | Err(_) => None,
            }
        })
    })
}

/// A `level=card` stream read from what the hub keeps current, with no
/// history read (HHP-M4 F8), or `None` when the session needs the folding
/// stream ([`WatchStreamer`]).
///
/// - An active session's topic gives the status (its roster projection,
///   with the live-recorder revival the session list applies, so the card
///   agrees with the sidebar), and its metadata watch says when to read
///   again: every publish and every roster feed moves it, including the
///   recording-summary maintainer's fold, which advances the session's usage
///   fold and its wait row.
/// - The cost is the usage fold the recording-summary maintainer keeps
///   (HHP-M2 L1, [`crate::recording_summaries::usage_fold_of`]; the list's
///   `cost` is the same figure), read again, never folded here.
/// - Awaits-input is the session's persisted wait row, read by id on open
///   and when a roster feed moved the topic (its generation), not on every
///   publish. TODO(HHP-M3 L9): read it from a wait-facts field of the topic
///   once the roster feeds the wait-state writes into it.
/// - An ended session whose topic still lingers is read once from it: its
///   figures are final. No topic is entered for a card: a session with none
///   (not entered yet after a restart, or ended and evicted) is read from its
///   row, wait row and usage fold instead ([`row_card`], HHP-M6), never from
///   its history.
///
/// A session whose usage a remote proxy holds, one with no row, and a hub
/// without the maintainer or the topics keep the folding stream.
async fn topic_card(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    access: &crate::handlers::usage_summary::UsageAccess,
    show_real_cost: bool,
) -> Option<CardStreamer> {
    if !access.has_row
        || state.proxy_usage.owner_of(tenant_ctx.org_id().as_str(), session_id).is_some()
    {
        return None;
    }
    state.ahr_event_writers.as_ref()?.recording_summaries()?;
    let topics = state.session_store.active_sessions()?;
    let Some(topic) = topics.get(session_id) else {
        return row_card(state, tenant_ctx, session_id, show_real_cost, topics).await;
    };
    if topic.meta().ended.is_some() {
        let card = read_topic_card(state, &topic, session_id, None).await;
        let reader: CardReader = Box::new(move |_| {
            let card = card.clone();
            Box::pin(async move { card })
        });
        return Some(CardStreamer::new(session_id, show_real_cost, reader, None));
    }
    let mut generation = topic.meta().roster.generation;
    let changes: CardChanges =
        tokio_stream::wrappers::WatchStream::from_changes(topic.watch_meta())
            .map(move |meta| {
                let fed = meta.roster.generation != generation;
                generation = meta.roster.generation;
                fed
            })
            .boxed();
    let awaits_input = std::sync::Arc::new(std::sync::Mutex::new(false));
    let state = state.clone();
    let session_id = session_id.to_string();
    let id = session_id.clone();
    let reader: CardReader = Box::new(move |wait| {
        let state = state.clone();
        let topic = std::sync::Arc::clone(&topic);
        let awaits_input = std::sync::Arc::clone(&awaits_input);
        let session_id = id.clone();
        Box::pin(async move {
            let known = (!wait).then(|| *awaits_input.lock().unwrap_or_else(|p| p.into_inner()));
            let card = read_topic_card(&state, &topic, &session_id, known).await;
            *awaits_input.lock().unwrap_or_else(|p| p.into_inner()) = card.awaits_input;
            card
        })
    });
    Some(CardStreamer::new(
        session_id,
        show_real_cost,
        reader,
        Some(changes),
    ))
}

/// A card for a session with no topic (HHP-M6): right after a restart,
/// before the roster's seed or the session's first event enters its topic,
/// or an ended session whose topic was evicted. It opens from what the store
/// keeps without the history: the session's row and wait row
/// ([`facts_reader`]) and its usage fold
/// ([`crate::recording_summaries::usage_fold_of`]), the card figures a
/// folding stream would compute, with no history read. An ended session's
/// card is final. An active one's is read again every
/// [`crate::usage_summary::SUMMARY_INTERVAL`] (row reads only) until its
/// topic exists, then follows the topic as [`topic_card`] does.
async fn row_card(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    show_real_cost: bool,
    topics: std::sync::Arc<crate::active_session::ActiveSessions>,
) -> Option<CardStreamer> {
    let facts = facts_reader(state, tenant_ctx, session_id, true)().await?;
    let cost = crate::recording_summaries::usage_fold_of(state, session_id)
        .await
        .list_cost(false);
    let ended = facts.status.as_ref().is_some_and(|status| status.is_terminal());
    if ended {
        let card = ah_rest_api_contract::SessionWatchCard {
            status: facts.status,
            awaits_input: facts.awaits_input,
            cost,
        };
        let reader: CardReader = Box::new(move |_| {
            let card = card.clone();
            Box::pin(async move { card })
        });
        return Some(CardStreamer::new(session_id, show_real_cost, reader, None));
    }
    // Woken every interval until the topic exists, then by its metadata.
    enum Wake {
        Polling,
        Topic(
            tokio_stream::wrappers::WatchStream<
                std::sync::Arc<crate::active_session::ActiveSessionMeta>,
            >,
            u64,
        ),
    }
    let wake_topics = std::sync::Arc::clone(&topics);
    let wake_id = session_id.to_string();
    let changes: CardChanges = stream::unfold(Wake::Polling, move |wake| {
        let topics = std::sync::Arc::clone(&wake_topics);
        let id = wake_id.clone();
        async move {
            match wake {
                Wake::Polling => {
                    tokio::time::sleep(crate::usage_summary::SUMMARY_INTERVAL).await;
                    let next = match topics.get(&id) {
                        Some(topic) => Wake::Topic(
                            tokio_stream::wrappers::WatchStream::from_changes(topic.watch_meta()),
                            topic.meta().roster.generation,
                        ),
                        None => Wake::Polling,
                    };
                    Some((true, next))
                }
                Wake::Topic(mut metas, generation) => {
                    let meta = metas.next().await?;
                    let fed = meta.roster.generation != generation;
                    let generation = meta.roster.generation;
                    Some((fed, Wake::Topic(metas, generation)))
                }
            }
        }
    })
    .boxed();
    let state = state.clone();
    let tenant_ctx = tenant_ctx.clone();
    let id = session_id.to_string();
    let first = std::sync::Mutex::new(Some(ah_rest_api_contract::SessionWatchCard {
        status: facts.status,
        awaits_input: facts.awaits_input,
        cost,
    }));
    let awaits_input = std::sync::Arc::new(std::sync::Mutex::new(false));
    let reader: CardReader = Box::new(move |wait| {
        let opened = first.lock().unwrap_or_else(|p| p.into_inner()).take();
        let state = state.clone();
        let tenant_ctx = tenant_ctx.clone();
        let topics = std::sync::Arc::clone(&topics);
        let awaits_input = std::sync::Arc::clone(&awaits_input);
        let session_id = id.clone();
        Box::pin(async move {
            let card = match opened {
                // The snapshot: what the card was opened with.
                Some(card) => card,
                None => match topics.get(&session_id) {
                    Some(topic) => {
                        let known = (!wait)
                            .then(|| *awaits_input.lock().unwrap_or_else(|p| p.into_inner()));
                        read_topic_card(&state, &topic, &session_id, known).await
                    }
                    None => {
                        let facts = facts_reader(&state, &tenant_ctx, &session_id, true)()
                            .await
                            .unwrap_or_default();
                        ah_rest_api_contract::SessionWatchCard {
                            status: facts.status,
                            awaits_input: facts.awaits_input,
                            cost: crate::recording_summaries::usage_fold_of(&state, &session_id)
                                .await
                                .list_cost(false),
                        }
                    }
                },
            };
            *awaits_input.lock().unwrap_or_else(|p| p.into_inner()) = card.awaits_input;
            card
        })
    });
    Some(CardStreamer::new(
        session_id,
        show_real_cost,
        reader,
        Some(changes),
    ))
}

/// The card of `topic`'s session now: its status from the topic (with the
/// list's live-recorder revival, over the recorder table walked last), its cost from the usage fold, and its
/// awaits-input from its wait row, or `awaits_input` when given (the last
/// one read).
async fn read_topic_card(
    state: &AppState,
    topic: &crate::active_session::ActiveSession,
    session_id: &str,
    awaits_input: Option<bool>,
) -> ah_rest_api_contract::SessionWatchCard {
    let meta = topic.meta();
    let mut session = ah_rest_api_contract::Session::clone(&meta.session);
    // The last table walked: a card never waits for a walk nor adds one, so
    // the session and history reads that need a current table don't wait
    // behind walks the cards would cause (HHP-M4 F8.1).
    let live = crate::handlers::sessions::last_recorder_processes().session_ids();
    crate::handlers::sessions::reconcile_with_live_recorder(
        &mut session,
        &live,
        meta.roster.recording.as_ref().map(|recording| &recording.summary),
    );
    let awaits_input = match awaits_input {
        Some(known) => known,
        None => {
            crate::wait_state::copy_rows_into(state, std::iter::once(&mut session)).await;
            session.activity.awaiting_input
        }
    };
    ah_rest_api_contract::SessionWatchCard {
        status: Some(session.status),
        awaits_input,
        cost: crate::recording_summaries::usage_fold_of(state, session_id)
            .await
            .list_cost(false),
    }
}

/// The SSE response of a watch stream's `frames`; `permit` is held as long
/// as the stream.
fn watch_response(
    state: &AppState,
    permit: WatchPermit,
    frames: BoxStream<'static, WatchFrame>,
) -> Response {
    let frames = frames.map(move |frame| {
        let _held = &permit;
        frame
    });
    let frames =
        frames.filter_map(|frame| async move { sse_event(&frame).map(Ok::<Event, Infallible>) });
    let frames: crate::handlers::sessions::SessionSseStream = Box::pin(frames);
    Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(state.config.watch_keep_alive()).text("keep-alive"))
        .into_response()
}

/// `GET /api/v1/sessions/{id}/watch?level=card|detail`
///
/// The session's card figures (`card`) or those plus its usage summary
/// (`detail`), as SSE: a `snapshot` first, then a `change` when a displayed
/// figure changes (see [`crate::watch`]).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/watch",
    params(
        ("id" = String, Path, description = "The session"),
        ("level" = String, Query, description = "`card` or `detail` (required)")
    ),
    responses(
        (status = 200, description = "Server-sent events: `snapshot`, then `change` frames; a `: keep-alive` comment while quiet. Frames carry no id and Last-Event-ID is ignored; they are never part of the session event stream and never persisted.", content(
            (String = "text/event-stream")
        )),
        (status = 400, description = "The level is missing or not card or detail"),
        (status = 401, description = "No credential"),
        (status = 404, description = "No such session, or the caller may not read its usage records"),
        (status = 429, description = "The credential or the session has too many open watch streams; Retry-After is set")
    ),
    tag = "usage-summary"
)]
pub async fn watch_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    extensions: axum::http::Extensions,
) -> ServerResult<Response> {
    let level = match query.get("level").map(String::as_str) {
        Some(WATCH_LEVEL_CARD) => WATCH_LEVEL_CARD,
        Some(WATCH_LEVEL_DETAIL) => WATCH_LEVEL_DETAIL,
        _ => {
            return Err(ServerError::BadRequest(
                "the level query parameter is required and must be card or detail".to_string(),
            ));
        }
    };
    let access = authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?;
    let credential = credential_digest(&headers, &tenant_ctx, &extensions);
    let permit: WatchPermit = match state.watch_limits.acquire(credential, &session_id) {
        Ok(permit) => permit,
        Err(LimitExceeded) => return Ok(too_many_streams()),
    };
    let table = price_table()?;

    if level == WATCH_LEVEL_CARD {
        let show_real_cost = show_real_cost_of(&state, &tenant_ctx, &extensions);
        if let Some(streamer) =
            topic_card(&state, &tenant_ctx, &session_id, &access, show_real_cost).await
        {
            let frames = stream::unfold(streamer, |mut streamer| async move {
                let frame = streamer.next_frame().await;
                Some((frame, streamer))
            })
            .boxed();
            return Ok(watch_response(&state, permit, frames));
        }
    }

    // Subscribe before reading the history, as the usage-summary stream does, so
    // nothing published in between is lost.
    let live = if access.has_row {
        state.session_store.subscribe_session_events(&session_id).await
    } else {
        None
    };
    let loaded = if access.has_row {
        load_session_events_with_ahr(&state, &session_id).await
    } else {
        Default::default()
    };
    let folded: UsageSummaryState =
        start_state(&state, &tenant_ctx, &session_id, &access, &loaded.events);
    let ended = history_has_terminal_status(&loaded.events);
    let sources: Option<BoxStream<'static, SessionEvent>> = if ended {
        None
    } else {
        follow_sources(&state, &tenant_ctx, &session_id, &access, &loaded, live)
    };
    let show_real_cost = show_real_cost_of(&state, &tenant_ctx, &extensions);
    let reader = facts_reader(&state, &tenant_ctx, &session_id, access.has_row);
    let streamer = WatchStreamer::new(
        session_id.clone(),
        level,
        show_real_cost,
        folded,
        reader,
        sources,
        table,
    );
    // The permit lives as long as the stream: dropping the response gives its
    // count back.
    let frames = stream::unfold((streamer, permit), |(mut streamer, permit)| async move {
        let frame = streamer.next_frame().await;
        Some((frame, (streamer, permit)))
    })
    .filter_map(|frame| async move { sse_event(&frame).map(Ok::<Event, Infallible>) });
    let frames: crate::handlers::sessions::SessionSseStream = Box::pin(frames);
    Ok(Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(state.config.watch_keep_alive()).text("keep-alive"))
        .into_response())
}

/// HHP-M2 F8 (`milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`).
#[cfg(test)]
mod facts_tests {
    use std::sync::Arc;

    /// HHP-M4 F8.1: a card read never walks the process table, even when the
    /// table is too old for a reader that needs a current one (none was
    /// walked yet here), so no session or history read waits behind a walk a
    /// card caused.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_card_read_walks_no_process_table() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let state = deps.into_state();
        let topics = crate::active_session::ActiveSessions::new(Default::default());
        let session_id = "hhp-m4-f81-card";
        let mut session = crate::active_session::tests::session(
            session_id,
            ah_rest_api_contract::SessionStatus::Running,
        );
        session.activity.awaiting_input = true;
        let topic = topics.get_or_enter(session_id, || {
            (crate::active_session::ActiveSessionMeta::new(session), 0)
        });
        let walks = || {
            crate::handlers::sessions::RECORDER_TABLE_WALKS
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let before = walks();
        for _ in 0..5 {
            let card = read_topic_card(&state, &topic, session_id, Some(true)).await;
            assert_eq!(
                card.status,
                Some(ah_rest_api_contract::SessionStatus::Running)
            );
            assert!(card.awaits_input, "the awaits-input the card was given");
        }
        // The session's recorder exits: its terminal publication reaches the
        // topic (as the store's write feeds the roster), and the card shows
        // the end without a walk.
        topic.set_session(crate::active_session::tests::session(
            session_id,
            ah_rest_api_contract::SessionStatus::Completed,
        ));
        let card = read_topic_card(&state, &topic, session_id, Some(false)).await;
        assert_eq!(
            card.status,
            Some(ah_rest_api_contract::SessionStatus::Completed),
            "the recorder's exit reaches the card through the topic"
        );
        assert_eq!(walks(), before, "a card read walks no process table");
        // Negative control: a reader that needs a current table walks it.
        drop(crate::handlers::sessions::recorder_processes().await);
        assert!(walks() > before, "the counter sees a walk");
    }

    use ah_rest_api_contract::{SessionAgentQuestionKind, SessionStatus};

    use super::*;
    use crate::handlers::sessions::history_loads_of;

    /// A card's facts are read every summary interval while its stream ticks.
    /// Ten reads follow the row's status and the persisted wait state, and
    /// read none of the session's history.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn watch_card_tick_loads_no_history() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        let tenant = TenantContext::default();
        let session_id = "hhp-m2-f8-watched-session";
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            session_id,
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("a session row");
        for at in 1..=3 {
            state
                .session_store
                .add_session_event(session_id, SessionEvent::status(SessionStatus::Running, at))
                .await
                .expect("an event");
        }

        let before = history_loads_of(session_id);
        let mut reader = facts_reader(&state, &tenant, session_id, true);
        for _ in 0..10 {
            let facts = reader().await.expect("the facts");
            assert_eq!(
                facts,
                CardFacts {
                    status: Some(SessionStatus::Running),
                    awaits_input: false,
                }
            );
        }

        // The session parks on a question (its wait-state row), then its row
        // ends: the facts follow both.
        let parked = crate::wait_state::advance(
            Some(crate::wait_state::WaitStateRow::empty(
                session_id,
                Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
                None,
                Some(SessionStatus::Running),
                ah_local_db::WaitStateOrigin::Live,
            )),
            session_id,
            crate::wait_state::Stream::Store,
            1,
            &SessionEvent::agent_question(
                "q-1",
                SessionAgentQuestionKind::FreeForm,
                "Which branch?",
                &[],
                4,
            ),
            None,
        )
        .expect("the question parks");
        let mut tx = state.db.pool().begin().await.expect("a transaction");
        ah_local_db::SessionWaitStateStore::upsert_in_tx(
            &mut tx,
            &parked.to_record().expect("a record"),
        )
        .await
        .expect("the wait-state row");
        tx.commit().await.expect("commit");
        let facts = reader().await.expect("the facts");
        assert!(facts.awaits_input, "the persisted wait state: {facts:?}");

        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
            .bind(session_id)
            .execute(state.db.pool())
            .await
            .expect("end the row");
        let facts = reader().await.expect("the facts");
        assert_eq!(
            facts.status,
            Some(SessionStatus::Completed),
            "the row's status"
        );

        assert_eq!(
            history_loads_of(session_id),
            before,
            "the card's facts read no history of the session"
        );
    }
}
