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
            // HHP-M6: one read on the read pool (the row as it is now: no
            // memo, a stream reads again on each change); the store's row
            // view only when that read fails.
            match card_facts_of(&state, &tenant_ctx, &session_id, false).await {
                Some(facts) => facts.map(|(facts, _)| facts),
                None => match tenant_session_row_view(&state, &tenant_ctx, &session_id).await {
                    Ok(Some(session)) => Some(CardFacts {
                        awaits_input: session.activity.awaiting_input,
                        status: Some(session.status),
                    }),
                    Ok(None) | Err(_) => None,
                },
            }
        })
    })
}

/// A topic-less card's facts and cost from its card row
/// ([`crate::wait_state::card_row_of`], HHP-M6): one read on the read pool,
/// memoized for the request with `memo`. `Some(None)`: the tenant has no
/// row for the session; `None`: the read failed (the caller reads the
/// store instead).
async fn card_facts_of(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    memo: bool,
) -> Option<Option<(CardFacts, Option<ah_rest_api_contract::SessionListCost>)>> {
    let org = tenant_ctx.org_id().as_ref();
    let row = crate::wait_state::card_row_of(state, org, session_id, memo).await?;
    let Some(row) = row.filter(|row| {
        crate::models::org_matches_tenant(
            row.org_id.as_deref(),
            org,
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
    }) else {
        return Some(None);
    };
    let status = ah_rest_api_contract::SessionStatus::from_wire_str(&row.status);
    let awaits_input = match &status {
        Some(status) => {
            crate::wait_state::awaits_from(state, session_id, row.wait.as_ref(), status.clone())
        }
        None => row.wait.as_ref().is_some_and(|wait| wait.needs_input),
    };
    let cost = crate::recording_summaries::card_cost_of(
        state,
        session_id,
        Some(crate::recording_summaries::fold_list_cost(
            row.usage_fold.as_deref(),
        )),
    )
    .await;
    Some(Some((
        CardFacts {
            awaits_input,
            status,
        },
        cost,
    )))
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
/// card is final. An active one's is read again from its row on a poll that
/// backs off from 2 s to 30 s, and at once when its topic is entered, then
/// follows the topic as [`topic_card`] does ([`row_card_changes`]).
async fn row_card(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    show_real_cost: bool,
    topics: std::sync::Arc<crate::active_session::ActiveSessions>,
) -> Option<CardStreamer> {
    // HHP-M6: the first read shares the request's card row (the checks
    // before it read it already); the store only when that read fails.
    let (facts, cost) = match card_facts_of(state, tenant_ctx, session_id, true).await {
        Some(found) => found?,
        None => (
            facts_reader(state, tenant_ctx, session_id, true)().await?,
            crate::recording_summaries::card_cost_of(state, session_id, None).await,
        ),
    };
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
    let seen = std::sync::Arc::new(RowPollSeen::default());
    let changes = row_card_changes(
        std::sync::Arc::clone(&topics),
        session_id.to_string(),
        std::sync::Arc::clone(&seen),
    );
    let state = state.clone();
    let tenant_ctx = tenant_ctx.clone();
    let id = session_id.to_string();
    let first = std::sync::Mutex::new(Some(ah_rest_api_contract::SessionWatchCard {
        status: facts.status,
        awaits_input: facts.awaits_input,
        cost,
    }));
    let awaits_input = std::sync::Arc::new(std::sync::Mutex::new(false));
    let last_read = std::sync::Arc::new(std::sync::Mutex::new(None));
    let reader: CardReader = Box::new(move |wait| {
        let opened = first.lock().unwrap_or_else(|p| p.into_inner()).take();
        let seen = std::sync::Arc::clone(&seen);
        let last_read = std::sync::Arc::clone(&last_read);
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
                            cost: crate::recording_summaries::card_cost_of(
                                &state,
                                &session_id,
                                None,
                            )
                            .await,
                        }
                    }
                },
            };
            *awaits_input.lock().unwrap_or_else(|p| p.into_inner()) = card.awaits_input;
            seen.read(
                &card,
                &mut last_read.lock().unwrap_or_else(|p| p.into_inner()),
            );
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

/// The first wait of a topic-less card's row poll ([`row_card_changes`]),
/// and the one after a read that moved the card.
const ROW_POLL_FIRST: std::time::Duration = crate::usage_summary::SUMMARY_INTERVAL;
/// The longest wait of a topic-less card's row poll: each read that moved
/// nothing doubles the wait up to it.
const ROW_POLL_LONGEST: std::time::Duration = std::time::Duration::from_secs(30);

/// What a topic-less card's reads saw, for its wake ([`row_card_changes`]).
#[derive(Debug, Default)]
struct RowPollSeen {
    /// A read moved the card since the poll last looked.
    moved: std::sync::atomic::AtomicBool,
    /// A read saw a terminal status: the figures are final.
    ended: std::sync::atomic::AtomicBool,
}

impl RowPollSeen {
    /// Notes the card a read returned, against the one read before it.
    fn read(
        &self,
        card: &ah_rest_api_contract::SessionWatchCard,
        last: &mut Option<ah_rest_api_contract::SessionWatchCard>,
    ) {
        use std::sync::atomic::Ordering;
        if last.as_ref().is_some_and(|last| last != card) {
            self.moved.store(true, Ordering::Relaxed);
        }
        if card.status.as_ref().is_some_and(|status| status.is_terminal()) {
            self.ended.store(true, Ordering::Relaxed);
        }
        *last = Some(card.clone());
    }
}

/// When a topic-less card ([`row_card`]) reads again (HHP-M6):
/// - at once when its session's topic is entered: [`ActiveSessions`]' entry
///   signal wakes it, with one map lookup per topic entered (any session's),
///   and from then on on the topic's metadata, as [`topic_card`] follows it;
/// - until then, its row on a poll that backs off: [`ROW_POLL_FIRST`],
///   doubling after each read that moved nothing up to [`ROW_POLL_LONGEST`],
///   and back to the first after a read that moved the card. A session
///   whose topic is never entered (its recorder is gone, but its row says
///   active) costs one row read per 30 s, not per 2 s;
/// - never again once a read saw a terminal status: the stream ends.
///
/// [`ActiveSessions`]: crate::active_session::ActiveSessions
fn row_card_changes(
    topics: std::sync::Arc<crate::active_session::ActiveSessions>,
    session_id: String,
    seen: std::sync::Arc<RowPollSeen>,
) -> CardChanges {
    use std::sync::atomic::Ordering;
    enum Wake {
        Polling(tokio::sync::watch::Receiver<u64>, std::time::Duration),
        Topic(
            tokio_stream::wrappers::WatchStream<
                std::sync::Arc<crate::active_session::ActiveSessionMeta>,
            >,
            u64,
        ),
    }
    let follow = |topic: std::sync::Arc<crate::active_session::ActiveSession>| {
        Wake::Topic(
            tokio_stream::wrappers::WatchStream::from_changes(topic.watch_meta()),
            topic.meta().roster.generation,
        )
    };
    let start = Wake::Polling(topics.watch_entered(), ROW_POLL_FIRST);
    stream::unfold(start, move |wake| {
        let topics = std::sync::Arc::clone(&topics);
        let seen = std::sync::Arc::clone(&seen);
        let id = session_id.clone();
        async move {
            match wake {
                Wake::Polling(mut entered, wait) => {
                    if seen.ended.load(Ordering::Relaxed) {
                        return None;
                    }
                    if let Some(topic) = topics.get(&id) {
                        return Some((true, follow(topic)));
                    }
                    let wait = if seen.moved.swap(false, Ordering::Relaxed) {
                        ROW_POLL_FIRST
                    } else {
                        wait
                    };
                    let due = tokio::time::Instant::now() + wait;
                    let mut listening = true;
                    loop {
                        tokio::select! {
                            () = tokio::time::sleep_until(due) => break,
                            entry = entered.changed(), if listening => {
                                if entry.is_err() {
                                    listening = false;
                                } else if let Some(topic) = topics.get(&id) {
                                    return Some((true, follow(topic)));
                                }
                            }
                        }
                    }
                    if let Some(topic) = topics.get(&id) {
                        return Some((true, follow(topic)));
                    }
                    let next = (wait * 2).min(ROW_POLL_LONGEST);
                    Some((true, Wake::Polling(entered, next)))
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
    .boxed()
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
        None => crate::wait_state::awaits_input_of(state, session_id, session.status.clone()).await,
    };
    ah_rest_api_contract::SessionWatchCard {
        status: Some(session.status),
        awaits_input,
        cost: crate::recording_summaries::card_cost_of(
            state,
            session_id,
            meta.roster.recording.as_ref().map(|recording| recording.list_cost.clone()),
        )
        .await,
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
    // A card the roster answers for is authorized with no read; the folding
    // stream below asks the store for the rest of its access.
    let held_access = (level == WATCH_LEVEL_CARD)
        .then(|| {
            crate::handlers::usage_summary::card_access_held(
                &state,
                &tenant_ctx,
                &session_id,
                &query,
                &extensions,
            )
        })
        .flatten();
    let held = held_access.is_some();
    let access = match held_access {
        Some(access) => access,
        None => authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?,
    };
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

    // The folding stream needs the whole access (the launcher's pin).
    let access = if held {
        authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?
    } else {
        access
    };
    // Subscribe before reading the history, as the usage-summary stream does, so
    // nothing published in between is lost.
    let live = if access.has_row {
        state.session_store.subscribe_session_events(&session_id).await
    } else {
        None
    };
    let loaded = if access.has_row {
        load_session_events_with_ahr(&state, &session_id, "watch").await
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
    )
    .with_plan_source({
        let (state, tenant_ctx) = (state.clone(), tenant_ctx.clone());
        Box::new(move || crate::handlers::account_limits::plan_estimates_now(&state, &tenant_ctx))
    });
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

    /// HHP-M6: a topic-less card's row poll backs off from 2 s to 30 s, goes
    /// back to 2 s after a read that moved the card, is not woken by another
    /// session's topic, wakes at once when its own topic is entered and then
    /// follows the topic; once a read saw a terminal status, it ends.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn a_topic_less_cards_poll_backs_off_and_wakes_when_its_topic_is_entered() {
        use futures::StreamExt as _;
        use std::time::Duration;
        use tokio::time::Instant;
        let topics = Arc::new(crate::active_session::ActiveSessions::new(
            Default::default(),
        ));
        let seen = Arc::new(super::RowPollSeen::default());
        let mut changes = super::row_card_changes(
            Arc::clone(&topics),
            "hhp-m6-poll".to_string(),
            Arc::clone(&seen),
        );
        let card = |awaits_input| ah_rest_api_contract::SessionWatchCard {
            status: Some(ah_rest_api_contract::SessionStatus::Running),
            awaits_input,
            cost: None,
        };
        let mut last = None;
        seen.read(&card(false), &mut last);
        let mut waits = Vec::new();
        for _ in 0..6 {
            let at = Instant::now();
            assert_eq!(changes.next().await, Some(true));
            waits.push(at.elapsed().as_secs());
            seen.read(&card(false), &mut last);
        }
        assert_eq!(waits, [2, 4, 8, 16, 30, 30], "the poll backs off to 30 s");

        seen.read(&card(true), &mut last);
        let at = Instant::now();
        assert_eq!(changes.next().await, Some(true));
        assert_eq!(
            at.elapsed().as_secs(),
            2,
            "a read that moved the card resets the poll"
        );

        let session = |id| {
            crate::active_session::tests::session(id, ah_rest_api_contract::SessionStatus::Running)
        };
        let at = Instant::now();
        let next = changes.next();
        tokio::pin!(next);
        tokio::select! {
            _ = &mut next => panic!("woken before its wait"),
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        topics.get_or_enter("hhp-m6-other", || {
            (
                crate::active_session::ActiveSessionMeta::new(session("hhp-m6-other")),
                0,
            )
        });
        tokio::select! {
            _ = &mut next => panic!("woken by another session's topic"),
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let topic = topics.get_or_enter("hhp-m6-poll", || {
            (
                crate::active_session::ActiveSessionMeta::new(session("hhp-m6-poll")),
                0,
            )
        });
        assert_eq!(next.await, Some(true));
        assert_eq!(
            at.elapsed(),
            Duration::from_secs(1),
            "woken at once by its own topic"
        );

        topic.update_meta(|meta| meta.roster.generation += 1);
        assert_eq!(
            changes.next().await,
            Some(true),
            "then it follows the topic"
        );

        let ended = Arc::new(super::RowPollSeen::default());
        let mut changes = super::row_card_changes(
            Arc::clone(&topics),
            "hhp-m6-ended".to_string(),
            Arc::clone(&ended),
        );
        assert_eq!(changes.next().await, Some(true));
        let mut last = None;
        ended.read(
            &ah_rest_api_contract::SessionWatchCard {
                status: Some(ah_rest_api_contract::SessionStatus::Completed),
                ..card(false)
            },
            &mut last,
        );
        assert_eq!(changes.next().await, None, "a terminal read ends the poll");
    }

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
    /// HHP-M6, the restart batch: a stream open for a session the seeded
    /// roster holds takes no pooled connection for its row check or a card's
    /// access, so with every main connection held both answer at once.
    /// Negative control: a session the roster does not hold waits for the
    /// store.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_held_session_is_authorized_with_every_main_connection_held() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        let tenant = TenantContext::default();
        crate::roster::seed(&state).await;
        let topics = state.session_store.active_sessions().expect("topics");
        assert!(topics.roster.is_seeded(), "the roster is seeded");
        let held_id = "hhp-m6-held-session";
        let mut held_row = crate::active_session::tests::session(held_id, SessionStatus::Running);
        held_row.org_id = Some(ah_local_db::DEFAULT_TENANT_ID.to_string());
        crate::roster::session_written(
            &topics,
            &held_row,
            &Some(None),
            crate::roster::ManagerWrite::Unknown,
        );
        let other_id = "hhp-m6-store-only-session";
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            other_id,
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("a session row");

        let pool = state.db.pool().clone();
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a connection"));
        }
        let at_once = std::time::Duration::from_millis(50);
        tokio::time::timeout(
            at_once,
            crate::handlers::sessions::require_tenant_session_row(&state, &tenant, held_id),
        )
        .await
        .expect("answered with no connection")
        .expect("the held row");
        assert!(
            crate::handlers::usage_summary::card_access_held(
                &state,
                &tenant,
                held_id,
                &HashMap::new(),
                &axum::http::Extensions::new(),
            )
            .is_some_and(|access| access.has_row),
            "a card's access from the roster"
        );
        assert!(
            tokio::time::timeout(
                at_once,
                crate::handlers::sessions::require_tenant_session_row(&state, &tenant, other_id),
            )
            .await
            .is_err(),
            "a session the roster does not hold waits for the store"
        );
        drop(held);
        crate::handlers::sessions::require_tenant_session_row(&state, &tenant, other_id)
            .await
            .expect("the store has its row");
    }

    /// HHP-M6, the restart batch: a topic card's first read takes its wait
    /// state from the read pool, so with every main connection of a file
    /// database held (a restart's appends, folds and fills queue there) it
    /// answers at once. Revert check: the read through `copy_rows_into`
    /// (its status catch-up and its read on the main pool) waits them out.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_topic_cards_first_read_takes_no_main_connection() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        let url = format!("sqlite:{}", tmp.path().join("hub.sqlite").display());
        state.db = Arc::new(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("a file database"),
        );
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        let topics = crate::active_session::ActiveSessions::new(Default::default());
        let session_id = "hhp-m6-first-read";
        let topic = topics.get_or_enter(session_id, || {
            (
                crate::active_session::ActiveSessionMeta::new(
                    crate::active_session::tests::session(session_id, SessionStatus::Running),
                ),
                0,
            )
        });
        let pool = state.db.pool().clone();
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a connection"));
        }
        let card = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            read_topic_card(&state, &topic, session_id, None),
        )
        .await
        .expect("the first read takes no main connection");
        assert_eq!(card.status, Some(SessionStatus::Running));
        assert!(!card.awaits_input, "no wait row: not waiting");
        drop(held);
    }

    /// HHP-M6, the restart batch: a by-id session route's middleware reads
    /// (the session path reference, the team scope) come from the roster.
    /// With every main connection held, a short-id path passes the path
    /// middleware, and the scope allows an org-level session and a team's own
    /// session and refuses another team's, from memory, as the store would.
    /// Negative control: a session the roster does not hold waits for the
    /// store.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_held_sessions_route_passes_the_middleware_with_every_main_connection_held() {
        use tower::ServiceExt as _;
        const TEAM: &str = "22222222-2222-2222-2222-222222222222";
        const OTHER_TEAM: &str = "33333333-3333-3333-3333-333333333333";
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        crate::roster::seed(&state).await;
        let topics = state.session_store.active_sessions().expect("topics");
        let write = |id: &str, team: Option<&str>| {
            let mut row = crate::active_session::tests::session(id, SessionStatus::Running);
            row.org_id = Some(ah_local_db::DEFAULT_TENANT_ID.to_string());
            crate::roster::session_written(
                &topics,
                &row,
                &Some(team.map(str::to_string)),
                crate::roster::ManagerWrite::Unknown,
            );
        };
        write("hhp-m6-org-session", None);
        write("hhp-m6-team-session", Some(TEAM));
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            "hhp-m6-store-only",
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("a session row");

        let pool = state.db.pool().clone();
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a connection"));
        }
        let bound = std::time::Duration::from_millis(100);

        // The path reference: a short (non-UUID) id the roster holds.
        let app = axum::Router::new()
            .route(
                "/api/v1/sessions/:id/watch",
                axum::routing::get(|Path(id): Path<String>| async move { id }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::session_handles::resolve_session_path_reference,
            ));
        let response = tokio::time::timeout(
            bound,
            app.oneshot(
                axum::http::Request::get("/api/v1/sessions/hhp-m6-org-session/watch")
                    .body(axum::body::Body::empty())
                    .expect("a request"),
            ),
        )
        .await
        .expect("through the path middleware with no connection")
        .expect("a response");
        assert_eq!(response.status(), StatusCode::OK);

        // The team scope, from memory.
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: None,
        };
        let request_principal = crate::middleware::tenant::RequestPrincipal(None);
        let team = |id: Option<&str>| {
            ah_local_db::TeamContext::new(
                TenantContext::default(),
                id.map(|id| ah_local_db::TeamId::new(id).expect("a team id")),
            )
        };
        let may = |ctx: ah_local_db::TeamContext, id: &'static str| {
            let state = state.clone();
            let principal = principal.clone();
            let request_principal = request_principal.clone();
            async move {
                crate::handlers::sessions::caller_may_address_session(
                    &state,
                    &ctx,
                    &principal,
                    &request_principal,
                    id,
                )
                .await
            }
        };
        let answer = |ctx, id| {
            let call = may(ctx, id);
            async move {
                tokio::time::timeout(bound, call)
                    .await
                    .expect("answered with no connection")
                    .expect("an answer")
            }
        };
        assert!(
            answer(team(None), "hhp-m6-org-session").await,
            "an org-level session"
        );
        assert!(
            answer(team(Some(TEAM)), "hhp-m6-team-session").await,
            "its team's own"
        );
        assert!(
            !answer(team(Some(OTHER_TEAM)), "hhp-m6-team-session").await,
            "another team's session is refused from memory"
        );
        assert!(
            tokio::time::timeout(bound, may(team(None), "hhp-m6-store-only")).await.is_err(),
            "a session the roster does not hold waits for the store"
        );
        drop(held);
    }

    /// A hub state on a file database (its read pool apart from its main
    /// pool) holding an ENDED session the roster does not hold.
    async fn ended_session_state(
        dir: &std::path::Path,
        session_id: &str,
    ) -> crate::state::AppState {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        let url = format!("sqlite:{}", dir.join("hub.sqlite").display());
        state.db = Arc::new(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("a file database"),
        );
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            session_id,
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("a session row");
        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
            .bind(session_id)
            .execute(state.db.pool())
            .await
            .expect("ended");
        state
    }

    /// HHP-M6, /events in the restart batch: the launcher check of an
    /// event stream's open is answered from the session's topic once the
    /// startup facts read it, with every main and read connection held. A
    /// launcher is written once, so it never goes stale. Another
    /// organization's ask is not answered from it. Revert check: a session
    /// whose launcher was never read waits for the read pool.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_seeded_sessions_launcher_is_answered_from_its_topic() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let id = "hhp-m6-launcher";
        let unread = "hhp-m6-launcher-unread";
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let state = ended_session_state(tmp.path(), id).await;
        ah_local_db::test_insert_minimal_session_row(state.db.pool(), unread, org)
            .await
            .expect("a session row");
        {
            let mut conn = state.db.pool().acquire().await.expect("a connection");
            assert!(
                ah_local_db::DirectSessions::insert(
                    &mut conn,
                    org,
                    id,
                    "hhp-m6-device",
                    None,
                    Some("hhp-m6-launcher-user"),
                )
                .await
                .expect("registered"),
                "a direct session with its launcher"
            );
        }
        let topics = state.session_store.active_sessions().expect("topics");
        for session_id in [id, unread] {
            let mut row = crate::active_session::tests::session(session_id, SessionStatus::Running);
            row.org_id = Some(org.to_string());
            topics.get_or_enter(session_id, || {
                (crate::active_session::ActiveSessionMeta::new(row), 0)
            });
        }
        crate::wait_state::take_startup_facts(
            &state,
            &[id.to_string()],
            crate::wait_state::STARTUP_FACTS_WINDOW,
        )
        .await;

        let _main = hold_all(state.db.pool()).await;
        let _read = hold_all(state.db.read_pool()).await;
        let bound = std::time::Duration::from_millis(100);
        let launcher = tokio::time::timeout(
            bound,
            crate::handlers::sessions::session_launcher_in_org(&state, org, id),
        )
        .await
        .expect("answered from the topic, with every connection held")
        .expect("an answer");
        assert_eq!(launcher, Some(Some("hhp-m6-launcher-user".to_string())));
        assert!(
            tokio::time::timeout(
                bound,
                crate::handlers::sessions::session_launcher_in_org(&state, "hhp-m6-other-org", id),
            )
            .await
            .is_err(),
            "another organization's ask reads the store"
        );
        assert!(
            tokio::time::timeout(
                bound,
                crate::handlers::sessions::session_launcher_in_org(&state, org, unread),
            )
            .await
            .is_err(),
            "a launcher never read waits for the read pool"
        );
        crate::roster::session_removed(&topics, id);
        assert!(
            tokio::time::timeout(
                bound,
                crate::handlers::sessions::session_launcher_in_org(&state, org, id),
            )
            .await
            .is_err(),
            "a deleted session's launcher goes with its topic"
        );
    }

    async fn hold_all(pool: &sqlx::AnyPool) -> Vec<sqlx::pool::PoolConnection<sqlx::Any>> {
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a connection"));
        }
        held
    }

    /// HHP-M6 (b1): a card of a session the roster does not hold (an ended
    /// one) and the by-id route's checks before it read the session's card
    /// row on the READ pool: with every main connection held, the row check,
    /// the team scope, the path reference and the card's facts all answer at
    /// once. The revert check: with the read pool held too, the card waits,
    /// so it reads the read pool, not memory.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_topic_less_card_reads_only_the_read_pool() {
        use tower::ServiceExt as _;
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let id = "hhp-m6-ended-card";
        let state = ended_session_state(tmp.path(), id).await;
        let tenant = TenantContext::default();
        let bound = std::time::Duration::from_millis(100);
        let _main = hold_all(state.db.pool()).await;

        tokio::time::timeout(
            bound,
            crate::handlers::sessions::require_tenant_session_row(&state, &tenant, id),
        )
        .await
        .expect("the row check, off the main pool")
        .expect("its row");
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: None,
        };
        let allowed = tokio::time::timeout(
            bound,
            crate::handlers::sessions::caller_may_address_session(
                &state,
                &ah_local_db::TeamContext::new(TenantContext::default(), None),
                &principal,
                &crate::middleware::tenant::RequestPrincipal(None),
                id,
            ),
        )
        .await
        .expect("the scope, off the main pool")
        .expect("an answer");
        assert!(allowed, "an org-level session of the caller's organization");
        let app = axum::Router::new()
            .route(
                "/api/v1/sessions/:id/watch",
                axum::routing::get(|Path(id): Path<String>| async move { id }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::session_handles::resolve_session_path_reference,
            ));
        let response = tokio::time::timeout(
            bound,
            app.oneshot(
                axum::http::Request::get(format!("/api/v1/sessions/{id}/watch"))
                    .body(axum::body::Body::empty())
                    .expect("a request"),
            ),
        )
        .await
        .expect("the path reference, off the main pool")
        .expect("a response");
        assert_eq!(response.status(), StatusCode::OK);
        let (facts, _cost) = tokio::time::timeout(bound, card_facts_of(&state, &tenant, id, false))
            .await
            .expect("the card's facts, off the main pool")
            .expect("read")
            .expect("its row");
        assert_eq!(facts.status, Some(SessionStatus::Completed));
        assert!(!facts.awaits_input);

        let _read = hold_all(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(bound, card_facts_of(&state, &tenant, id, false))
                .await
                .is_err(),
            "a card read with the read pool held waits: it reads it"
        );
    }

    /// HHP-M6 (b1): within one request, the card row is read once: the
    /// second memoized read answers from the request's memo with the read
    /// pool held.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_requests_steps_share_one_card_row_read() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let id = "hhp-m6-memo-card";
        let state = ended_session_state(tmp.path(), id).await;
        let context = ah_hub_metrics::TaskContext::new("request_api", "GET /test");
        let org = ah_local_db::DEFAULT_TENANT_ID.to_string();
        let first = ah_hub_metrics::Instrumented::new(
            {
                let state = state.clone();
                let org = org.clone();
                async move { crate::wait_state::card_row_of(&state, &org, id, true).await }
            },
            Arc::clone(&context),
            "handler",
        )
        .await;
        assert!(matches!(first, Some(Some(_))), "the row");
        let _read = hold_all(state.db.read_pool()).await;
        let again = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            ah_hub_metrics::Instrumented::new(
                {
                    let state = state.clone();
                    let org = org.clone();
                    async move { crate::wait_state::card_row_of(&state, &org, id, true).await }
                },
                Arc::clone(&context),
                "handler",
            ),
        )
        .await
        .expect("from the request's memo, no read");
        assert!(matches!(again, Some(Some(_))), "the same row");
    }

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
