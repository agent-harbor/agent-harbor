// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The usage summary routes (`specs/REST-Service/API.md` § Session Usage
//! Summary and § The usage-summary stream; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`):
//!
//! - `GET /api/v1/sessions/{id}/usage-summary` answers the session's
//!   [`SessionUsageSummary`];
//!
//! **Records.** The summary folds the usage records the session's event
//! stream serves to the caller: the session's history (the store's events and
//! its `events.ahr`) and the remote proxy's records the hub holds for it
//! ([`crate::proxy_usage`]), each request id once.
//!
//! **Never part of the session event stream.** Nothing here writes: a summary
//! is derived when it is sent and is never published on the session's event
//! broadcaster (this module only *subscribes* to it, to learn when a record
//! was counted), never passed to the `AhrEventWriterRegistry`, never returned
//! by the event routes and never kept as a backlog. The stream is its own
//! response over its own subscription.
//!
//! **Authorization** is that of reading the session's usage records, as the
//! session event stream decides it: the session scope middleware admits the
//! caller to a session with a row under its ordinary rules (the remote proxy's
//! records are then pinned to the session's launcher on record), and, for a
//! session with no row, only the user its records are bound to. Every other
//! caller, another tenant's included, and a session that does not exist get
//! `404`; no credential is `401` (the authentication layer). A shared view
//! (`?view=shared`) gets `404`, as it does for the usage records on the event
//! stream.

use std::collections::HashMap;

use ah_local_db::TenantContext;
use ah_rest_api_contract::redaction::RedactionPolicy;
use ah_rest_api_contract::{SessionEvent, SessionUsageSummary};
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use tokio_stream::wrappers::BroadcastStream;

use crate::error::{ServerError, ServerResult};
use crate::handlers::session_llm_traffic::recording_tail;
use crate::handlers::sessions::{
    LoadedSessionEvents, load_session_events_with_ahr, request_extensions_admit_proxy_usage_only,
    require_tenant_session_row, session_launcher_in_org, usage_bound_to_caller,
    viewer_scope_redacts,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::usage_summary::{UsageSummaryState, now_ms};

/// How often the stream looks at the session's recording for records the
/// recorder wrote there. The recording is read only when its size changed.
const RECORDING_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// What the caller may read of the session's usage records.
pub(crate) struct UsageAccess {
    /// The session has a row on this hub (its history is readable).
    pub(crate) has_row: bool,
    /// The user the remote proxy's records are pinned to: `Some(user)` when
    /// they are served to this caller (`user` is `None` for the single-user
    /// owner), `None` when there are none to serve.
    pub(crate) pinned: Option<Option<String>>,
    /// A remote proxy of the organization bound the session's records to the
    /// pinned user, so a usage source is attached though no record arrived.
    pub(crate) announced: bool,
}

/// A watch card's access when the roster answers for it (HHP-M6, no read):
/// the session's row is held in the tenant's scope, and no remote proxy
/// holds or bound its usage, so [`authorize`]'s launcher pin would serve
/// the card nothing. `None`: ask [`authorize`]. A card that then needs the
/// folding stream (`crate::handlers::watch`) asks [`authorize`] for it.
pub(crate) fn card_access_held(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    query: &HashMap<String, String>,
    extensions: &axum::http::Extensions,
) -> Option<UsageAccess> {
    if !matches!(viewer_scope_redacts(query), RedactionPolicy::None) || query.contains_key("st") {
        return None;
    }
    if request_extensions_admit_proxy_usage_only(extensions)
        || state.proxy_usage.owner_of(tenant_ctx.org_id().as_str(), session_id).is_some()
    {
        return None;
    }
    crate::handlers::sessions::roster_holds_tenant_row(state, tenant_ctx, session_id).then_some(
        UsageAccess {
            has_row: true,
            pinned: None,
            announced: false,
        },
    )
}

/// The caller's access to `session_id`'s usage records, or `404`.
pub(crate) async fn authorize(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    query: &HashMap<String, String>,
    extensions: &axum::http::Extensions,
) -> ServerResult<UsageAccess> {
    // A shared view gets no usage record: they name the serving accounts.
    if !matches!(viewer_scope_redacts(query), RedactionPolicy::None) || query.contains_key("st") {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    let org = tenant_ctx.org_id();
    let binding = state.proxy_usage.owner_of(org.as_str(), session_id);
    let caller_user = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    // A session the hub holds no row for, admitted by the session scope
    // middleware only for the records its remote proxy bound to the caller.
    if request_extensions_admit_proxy_usage_only(extensions) {
        return Ok(UsageAccess {
            has_row: false,
            pinned: Some(caller_user),
            announced: true,
        });
    }
    match require_tenant_session_row(state, tenant_ctx, session_id).await {
        Ok(_) => {}
        Err(ServerError::SessionNotFound(missing)) => {
            return if usage_bound_to_caller(state, tenant_ctx, extensions, session_id) {
                Ok(UsageAccess {
                    has_row: false,
                    pinned: Some(caller_user),
                    announced: true,
                })
            } else {
                Err(ServerError::SessionNotFound(missing))
            };
        }
        Err(error) => return Err(error),
    }
    // A session with a row: the remote proxy's records are its launcher's
    // alone, whoever the binding was made for before the row existed. A
    // session the store reports but the database holds no launcher for (a
    // legacy recording) is pinned to its bound owner when that is the caller.
    let launcher = session_launcher_in_org(state, org.as_str(), session_id).await?;
    let pinned = match launcher {
        Some(launcher) => Some(launcher),
        None => binding
            .as_ref()
            .filter(|_| usage_bound_to_caller(state, tenant_ctx, extensions, session_id))
            .map(|owner| owner.user_id.clone()),
    };
    let announced = match (&pinned, &binding) {
        (Some(pinned), Some(owner)) => &owner.user_id == pinned,
        _ => false,
    };
    Ok(UsageAccess {
        has_row: true,
        pinned,
        announced,
    })
}

/// The state a summary starts from: the session's history and the proxy's
/// records the hub holds, folded once each.
pub(crate) fn start_state(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    access: &UsageAccess,
    history: &[SessionEvent],
) -> UsageSummaryState {
    let mut summary = UsageSummaryState::new();
    for event in history {
        summary.fold(event);
    }
    if let Some(pinned) = &access.pinned {
        if access.announced {
            summary.announce();
        }
        for event in
            state
                .proxy_usage
                .backlog(tenant_ctx.org_id().as_str(), session_id, pinned.as_deref())
        {
            summary.fold(&event);
        }
    }
    // A subscription request's real cost is its account's plan cost
    // (`specs/Credentials-Management.md` § Plan cost); the listing is the
    // kept one, so a summary never waits for it. Only a session with a
    // subscription request asks for it: the first ask computes the listing
    // on a task that reads every usage record of the organization, and a
    // session list attaches a summary to every item, so asking for sessions
    // with nothing to price would start that work on every list and keep
    // the store busy under the requests that follow.
    if summary.has_subscription_requests() {
        summary.set_plan_estimates(crate::handlers::account_limits::plan_estimates_now(
            state, tenant_ctx,
        ));
    }
    summary
}

pub(crate) fn price_table() -> ServerResult<&'static ah_llm_cost::PriceTable> {
    crate::budget::price_table().map_err(ServerError::Internal)
}

/// The compact cost of each item of a list page the caller may read
/// (`Session.cost`, `specs/REST-Service/API.md` § list sessions). An item the
/// caller may not read, or one with no usage source, keeps no cost, so a list
/// shows no chip for it. Each figure is the usage summary's own
/// ([`crate::usage_summary::list_cost`]).
///
/// On a server that keeps recording summaries, each figure is the session's
/// usage fold, kept as its recording is written, read for the whole page at
/// once (HHP-M2 L1, `crate::recording_summaries::list_costs`): no history is
/// read. A session whose usage fold is not there yet shows no cost until the
/// background fill makes it. A session a remote proxy holds usage records for
/// (in memory) is authorized and has them counted into its usage fold.
/// Elsewhere the figure is folded from the session's records for each item
/// of the page.
pub(crate) async fn attach_list_costs(
    state: &AppState,
    tenant_ctx: &TenantContext,
    extensions: &axum::http::Extensions,
    sessions: &mut [ah_rest_api_contract::Session],
) -> usize {
    let Ok(table) = price_table() else {
        return 0;
    };
    // The rows costed one by one (REST-Service/API.md HPA-AREQ4: counted on
    // the list's line).
    let mut one_by_one = 0;
    let no_query = HashMap::new();
    let ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
    if let Some(mut folded) = crate::recording_summaries::list_costs(state, &ids).await {
        let org = tenant_ctx.org_id();
        for session in sessions {
            let id = session.id.clone();
            if state.proxy_usage.owner_of(org.as_str(), &id).is_none() {
                session.cost = folded.remove(&id).flatten();
                continue;
            }
            one_by_one += 1;
            session.cost = None;
            let Ok(access) = authorize(state, tenant_ctx, &id, &no_query, extensions).await else {
                continue;
            };
            let mut usage = if access.has_row {
                crate::recording_summaries::usage_fold_of(state, &id).await
            } else {
                Default::default()
            };
            if let Some(pinned) = &access.pinned {
                for event in state.proxy_usage.backlog(org.as_str(), &id, pinned.as_deref()) {
                    usage.count(&event, table);
                }
            }
            session.cost = usage.list_cost(access.pinned.is_some() && access.announced);
        }
        return one_by_one;
    }
    for session in sessions {
        one_by_one += 1;
        session.cost = None;
        let id = session.id.clone();
        let Ok(access) = authorize(state, tenant_ctx, &id, &no_query, extensions).await else {
            continue;
        };
        let history = if access.has_row {
            load_session_events_with_ahr(state, &id, "usage_list_costs").await.events
        } else {
            Vec::new()
        };
        let folded = start_state(state, tenant_ctx, &id, &access, &history);
        session.cost = crate::usage_summary::list_cost(&folded.summary(&id, now_ms(), table));
    }
    one_by_one
}

/// `GET /api/v1/sessions/{id}/usage-summary`
///
/// The session's cost, spending rate and context occupancy, computed from its
/// usage records (see the module documentation).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/usage-summary",
    params(("id" = String, Path, description = "The session")),
    responses(
        (status = 200, description = "The session's usage summary", body = SessionUsageSummary),
        (status = 401, description = "No credential"),
        (status = 404, description = "No such session, or the caller may not read its usage records")
    ),
    tag = "usage-summary"
)]
pub async fn get_usage_summary(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    extensions: axum::http::Extensions,
) -> ServerResult<Json<SessionUsageSummary>> {
    let access = authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?;
    let history = if access.has_row {
        load_session_events_with_ahr(&state, &session_id, "usage_summary").await.events
    } else {
        Vec::new()
    };
    let folded = start_state(&state, &tenant_ctx, &session_id, &access, &history);
    Ok(Json(folded.summary(&session_id, now_ms(), price_table()?)))
}

/// The events a stream of `session_id` follows, as they happen, to learn when a
/// usage record was counted: the store's live events (`live`), the recording
/// the recorder writes while the session runs, and the remote proxy's records.
/// None of them is written to. `None` when there is nothing to follow.
pub(crate) fn follow_sources(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    access: &UsageAccess,
    loaded: &LoadedSessionEvents,
    live: Option<tokio::sync::broadcast::Receiver<SessionEvent>>,
) -> Option<BoxStream<'static, SessionEvent>> {
    let mut sources: Vec<BoxStream<'static, SessionEvent>> = Vec::new();
    if let Some(receiver) = live {
        sources.push(
            BroadcastStream::new(receiver)
                .filter_map(|item| async move { item.ok() })
                .boxed(),
        );
    }
    if access.has_row {
        let path = loaded.ahr_events_path.clone().or_else(|| {
            state
                .config
                .recordings_dir
                .as_deref()
                .map(|dir| crate::ahr_events::events_ahr_path(dir, session_id))
        });
        if let Some(path) = path {
            sources.push(recording_tail(path, loaded.ahr_event_count, RECORDING_POLL).boxed());
        }
    }
    if let Some(pinned) = access.pinned.clone() {
        // A session with no row is served only while its binding holds: when it
        // goes, the stream closes, and the client reconnects and is admitted
        // afresh, or refused.
        sources.push(state.proxy_usage.stream(
            tenant_ctx.org_id().as_str(),
            session_id,
            pinned,
            !access.has_row,
        ));
    }
    (!sources.is_empty()).then(|| stream::select_all(sources).boxed())
}
