// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/inbox`: the items waiting for the operator, in the next-item
//! selector's order (`specs/Inbox-Prioritization.md` § "Next-Item
//! Selector"). The order is computed here so that the WebUI, the TUI and the
//! CLI render one order instead of each computing its own; the collection
//! and the ranking live in [`crate::inbox`].

use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    FilterQuery, InboxClaim, InboxClaimRequest, InboxCursorMoveRequest, InboxCursorMoveResponse,
    InboxManagerStopped, InboxResponse,
};
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::inbox_cursors::Direction;
use crate::manager_consent::ManagerCaller;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The session list's scoping filters `GET /api/v1/inbox` accepts, and the
/// search (`specs/Inbox-Prioritization.md` § Searching the inbox).
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxQuery {
    /// Only sessions of this organization (as on `GET /api/v1/sessions`).
    pub org_id: Option<String>,
    /// Only sessions of this project.
    pub project_id: Option<String>,
    /// Only the items matching this search: tag names, session names,
    /// `tag:<name>`, `session:<name>` (WINBOX-REQ4).
    pub q: Option<String>,
    /// Adds the term `tag:<tag>` to the search.
    pub tag: Option<String>,
    /// Adds the term `session:<session>` to the search.
    pub session: Option<String>,
}

impl InboxQuery {
    /// The search the query asks for; empty when it asks for none.
    fn search(&self) -> ah_rest_api_contract::InboxSearch {
        ah_rest_api_contract::InboxSearch::from_params(
            self.q.as_deref(),
            self.tag.as_deref(),
            self.session.as_deref(),
        )
    }
}

/// `GET /api/v1/inbox`'s query: the scoping filters, and the cursor whose
/// position the answer carries.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxReadQuery {
    /// Only sessions of this organization (as on `GET /api/v1/sessions`).
    pub org_id: Option<String>,
    /// Only sessions of this project.
    pub project_id: Option<String>,
    /// Only the items matching this search (as [`InboxQuery::q`]).
    pub q: Option<String>,
    /// Adds the term `tag:<tag>` to the search.
    pub tag: Option<String>,
    /// Adds the term `session:<session>` to the search.
    pub session: Option<String>,
    /// A cursor of the caller (`default`, or `[a-z0-9-]{1,64}`): the answer
    /// carries where it is and where its next presses go, without moving it
    /// (`specs/REST-Service/API.md` § Inbox cursors).
    pub cursor: Option<String>,
    /// `true`: only the questions a running agent is blocked on now
    /// (`blockingLive`), in the same order and with the same positions
    /// (`specs/Inbox-Prioritization.md` § "Live blocking questions").
    #[serde(default)]
    pub live_blocking: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/api/v1/inbox",
    params(InboxReadQuery),
    responses(
        (status = 200, description = "Every waiting item, in order, with its explanation", body = InboxResponse),
        (status = 400, description = "The cursor name is not one"),
        (status = 404, description = "A cursor was named on a multi-tenant server, which keeps none"),
        (status = 500, description = "The sessions could not be read")
    ),
    tag = "sessions"
)]
pub async fn get_inbox(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Query(query): Query<InboxReadQuery>,
) -> ServerResult<Json<InboxResponse>> {
    let scope = InboxQuery {
        org_id: query.org_id,
        project_id: query.project_id,
        q: query.q,
        tag: query.tag,
        session: query.session,
    };
    // The name is checked before the read, so a bad one costs nothing.
    let key = query
        .cursor
        .as_deref()
        .map(|name| cursor_key(&state, &tenant_ctx, principal.as_deref(), name))
        .transpose()?;
    let mut inbox =
        read_caller_inbox(&state, &tenant_ctx, &team_ctx, principal.as_deref(), scope).await?;
    if let Some(key) = key {
        let walk = crate::inbox_cursors::read_cursor(&state.db, &key).await.map_err(|error| {
            ServerError::Internal(format!("the inbox cursor could not be read: {error:#}"))
        })?;
        inbox.cursor = Some(crate::inbox_cursors::position(
            &key.name,
            &walk,
            &item_ids(&inbox),
        ));
    }
    if query.live_blocking == Some(true) {
        inbox.items.retain(|item| item.blocking_live);
    }
    Ok(Json(inbox))
}

/// The caller's inbox, as `GET /api/v1/inbox` lists it: scoped like the
/// session list and narrowed by `scope`, with the caller's unreviewed notes
/// (`crate::inbox::NoteReader`), and with a fleet's items on a daemon that
/// has one. The cursor routes walk this same order.
pub(crate) async fn read_caller_inbox(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    principal: Option<&AuthenticatedTenantPrincipal>,
    scope: InboxQuery,
) -> ServerResult<InboxResponse> {
    // The same scoping as the session list: the tenant's sessions, the
    // caller's team, and in single-user mode the sessions recorded without
    // a tenant; `org_id` and `project_id` narrow it as they narrow the list.
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    // The filters name this server's organizations and projects, which a
    // connected server does not share: a filtered read is this server's own.
    let scoped = scope.org_id.is_some() || scope.project_id.is_some();
    // The search applies to the merged inbox, so a connected server's items
    // are searched by the tags and sessions they carry, and it removes items
    // without moving any (`position` stays the item's place in the whole
    // inbox).
    let search = scope.search();
    let filters = FilterQuery {
        org_id: scope.org_id,
        project_id: scope.project_id,
        ..FilterQuery::default()
    };
    let notes = crate::inbox::NoteReader {
        caller: crate::handlers::voice_notes::note_caller(state, principal),
    };
    let inbox = crate::inbox::caller_inbox_for(
        state,
        &filters,
        &org_id,
        team,
        allow_unscoped,
        Some(&notes),
    )
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))?;
    // A daemon with a fleet serves its servers' items too
    // (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
    // daemon"); a server without one serves its own unchanged.
    let mut inbox = if scoped {
        inbox
    } else {
        crate::inbox::with_fleet(state, inbox).await
    };
    search.retain(&mut inbox.items);
    Ok(inbox)
}

/// The selector's order: the inbox's item ids, first to last.
fn item_ids(inbox: &InboxResponse) -> Vec<String> {
    inbox.items.iter().map(|item| item.id.clone()).collect()
}

/// The caller's cursor `name`: `400` for a name that is not one, `404` on a
/// multi-tenant server, which keeps no cursors (the inbox's wait state they
/// walk is not served there). The owner is the caller's user, or `""` for a
/// single-user server's operator who names none, so that every device of one
/// user walks one inbox (operator, 2026-11-26).
fn cursor_key(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: Option<&AuthenticatedTenantPrincipal>,
    name: &str,
) -> ServerResult<ah_local_db::InboxCursorKey> {
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return Err(ServerError::NotFound(
            "inbox cursors are not kept on this server".into(),
        ));
    }
    if !ah_rest_api_contract::is_valid_inbox_cursor_name(name) {
        return Err(ServerError::BadRequest(format!(
            "{name:?} is not a cursor name: `default`, or 1 to 64 of a-z, 0-9 and -"
        )));
    }
    Ok(ah_local_db::InboxCursorKey {
        org_id: tenant_ctx.org_id().as_ref().to_string(),
        owner_user_id: crate::inbox_cursors::cursor_owner(principal),
        name: name.to_string(),
    })
}

#[utoipa::path(
    post,
    path = "/api/v1/inbox/cursors/{name}/next",
    params(("name" = String, Path, description = "The cursor: `default` (the caller's one walk), or a tool's own `[a-z0-9-]{1,64}`"), InboxQuery),
    request_body(content = Option<InboxCursorMoveRequest>, description = "Optional: the version the press was made against and the item the front-end switched to (proposed, § Fast Next and Prev)"),
    responses(
        (status = 200, description = "The item landed on (`null`: nowhere to move, the cursor is unchanged), with the cursor's version and the next presses' targets", body = InboxCursorMoveResponse),
        (status = 400, description = "The cursor name is not one, or the body is not a move request"),
        (status = 404, description = "A multi-tenant server, which keeps no cursors"),
        (status = 500, description = "The inbox or the cursor could not be read or written")
    ),
    tag = "sessions"
)]
/// Move the caller's cursor `name` to the next item of the inbox
/// (`specs/REST-Service/API.md` § Inbox cursors).
pub async fn post_inbox_cursor_next(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(scope): Query<InboxQuery>,
    body: Bytes,
) -> ServerResult<Json<InboxCursorMoveResponse>> {
    let caller = Caller {
        tenant_ctx,
        team_ctx,
        principal: principal.map(|Extension(p)| p),
    };
    move_inbox_cursor(&state, &caller, &name, scope, &body, Direction::Next).await
}

#[utoipa::path(
    post,
    path = "/api/v1/inbox/cursors/{name}/prev",
    params(("name" = String, Path, description = "The cursor: `default` (the caller's one walk), or a tool's own `[a-z0-9-]{1,64}`"), InboxQuery),
    request_body(content = Option<InboxCursorMoveRequest>, description = "Optional: the version the press was made against and the item the front-end switched to (proposed, § Fast Next and Prev)"),
    responses(
        (status = 200, description = "The item landed on (`null`: nowhere to move, the cursor is unchanged), with the cursor's version and the next presses' targets", body = InboxCursorMoveResponse),
        (status = 400, description = "The cursor name is not one, or the body is not a move request"),
        (status = 404, description = "A multi-tenant server, which keeps no cursors"),
        (status = 500, description = "The inbox or the cursor could not be read or written")
    ),
    tag = "sessions"
)]
/// Move the caller's cursor `name` back along its visited stack, or one
/// place back in the order once the stack is empty, wrapping from the first
/// item to the last (`specs/REST-Service/API.md` § Inbox cursors).
pub async fn post_inbox_cursor_prev(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(scope): Query<InboxQuery>,
    body: Bytes,
) -> ServerResult<Json<InboxCursorMoveResponse>> {
    let caller = Caller {
        tenant_ctx,
        team_ctx,
        principal: principal.map(|Extension(p)| p),
    };
    move_inbox_cursor(&state, &caller, &name, scope, &body, Direction::Prev).await
}

/// Who is moving a cursor.
struct Caller {
    tenant_ctx: TenantContext,
    team_ctx: ah_local_db::TeamContext,
    principal: Option<AuthenticatedTenantPrincipal>,
}

/// One press of `dir` on the caller's cursor `name`: read the inbox as
/// `GET /api/v1/inbox` does, move the cursor in the store, announce the move
/// on the caller's inbox streams, and answer where it landed.
async fn move_inbox_cursor(
    state: &AppState,
    caller: &Caller,
    name: &str,
    scope: InboxQuery,
    body: &[u8],
    dir: Direction,
) -> ServerResult<Json<InboxCursorMoveResponse>> {
    let key = cursor_key(state, &caller.tenant_ctx, caller.principal.as_ref(), name)?;
    // An empty body is a move by the server's rules alone; a body that is
    // not a move request is refused rather than ignored, so a client that
    // believes it sends `landedOn` learns that it does not.
    let request = if body.iter().all(u8::is_ascii_whitespace) {
        InboxCursorMoveRequest::default()
    } else {
        serde_json::from_slice::<InboxCursorMoveRequest>(body).map_err(|error| {
            ServerError::BadRequest(format!("not an inbox cursor move: {error}"))
        })?
    };
    let inbox = read_caller_inbox(
        state,
        &caller.tenant_ctx,
        &caller.team_ctx,
        caller.principal.as_ref(),
        scope,
    )
    .await?;
    let order = item_ids(&inbox);
    let outcome = crate::inbox_cursors::move_cursor(&state.db, &key, &order, dir, &request)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("the inbox cursor could not move: {error:#}"))
        })?;
    let position = crate::inbox_cursors::position(&key.name, &outcome.walk, &order);
    if outcome.moved {
        state.inbox.cursor_moves().publish(crate::inbox_cursors::CursorMove {
            org_id: key.org_id.clone(),
            owner_user_id: key.owner_user_id.clone(),
            position: position.clone(),
        });
    }
    let item = outcome
        .moved
        .then_some(position.item_id.as_ref())
        .flatten()
        .and_then(|id| inbox.items.into_iter().find(|item| &item.id == id));
    Ok(Json(InboxCursorMoveResponse {
        item,
        visited_depth: position.visited_depth,
        cursor_version: position.cursor_version,
        ahead: position.ahead,
    }))
}

/// `DELETE /api/v1/inbox/items/{itemId}/claim`'s query: who releases.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxClaimReleaseQuery {
    /// The claimant whose claim is released. Every caller names it except a
    /// Manager session releasing with its own token, whose claimant is its own
    /// session id: for that caller it may be left out, and naming any other
    /// claimant is refused `403`.
    #[serde(default)]
    pub claimant: Option<String>,
}

/// The claimant a claim or release is made under. For a Manager token
/// (`manager` names its session) it is that session, from the token's signed
/// claim: a named claimant that is absent, empty or that session is taken as
/// it, and any other (an `evaluation-scheduler:` key, another session) is
/// refused `403`, so a Manager session never claims, renews or releases as a
/// scheduler or another session. Every other caller must name one: `400`
/// without.
fn claimant_for(manager: Option<&str>, named: Option<&str>, what: &str) -> ServerResult<String> {
    let named = named.map(str::trim).filter(|named| !named.is_empty());
    match (manager, named) {
        (Some(manager), None) => Ok(manager.to_string()),
        (Some(manager), Some(named)) if named == manager => Ok(manager.to_string()),
        (Some(manager), Some(named)) => {
            tracing::warn!(
                target: "ah_audit",
                event = "manager_claim_refused",
                manager_session = %manager,
                claimant = %named,
                "refused a Manager's claim under another claimant"
            );
            Err(ServerError::Forbidden(format!(
                "a Manager token's {what} is made only under its own Manager session id \
                 ({manager}), not as {named}"
            )))
        }
        (None, Some(named)) => Ok(named.to_string()),
        (None, None) => Err(ServerError::BadRequest(format!(
            "a {what} names its claimant"
        ))),
    }
}

/// The Manager session a request's validated token names, if any.
fn manager_of(manager: Option<&Extension<ManagerCaller>>) -> Option<&str> {
    manager.and_then(|Extension(caller)| caller.0.as_deref())
}

/// For a Manager token's claim: where the waiting item `item_id` waits, as
/// [`waiting_item`] answers, once the item session's consent to the item's
/// act is enforced ([`crate::manager_consent::act_for_item`],
/// [`crate::manager_consent::enforce_manager_consent`], which also checks
/// that the token names a Manager session of the caller's tenant). The item's
/// kind is read from the caller's whole inbox, which is the one-item read's
/// own fallback ([`crate::inbox::item_waits`]), so the two agree on whether it
/// waits. `Ok(None)` when it does not wait (`404`). An `async_feedback` item
/// that names no session waits on its task, and its consent is its task
/// creator's default auto-answer set
/// ([`crate::manager_consent::enforce_default_set_consent`], q7).
async fn consented_item(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    manager: &ManagerCaller,
    item_id: &str,
) -> ServerResult<Option<WaitingAt>> {
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    let inbox = Box::pin(crate::inbox::inbox_for(
        state,
        &FilterQuery::default(),
        &org_id,
        team,
        allow_unscoped,
    ))
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))?;
    let Some(item) = inbox.items.into_iter().find(|item| item.id == item_id) else {
        return Ok(None);
    };
    let kind = crate::inbox::inbox_kind(item.kind);
    let Some(act) = crate::manager_consent::act_for_item(kind, item.question.is_some()) else {
        return Err(ServerError::Forbidden(format!(
            "inbox item {item_id} is a {} item, which is a person's to decide: no session's \
             consent lets a Manager claim it",
            kind.as_str()
        )));
    };
    // Every other kind a Manager may claim is raised by a session; an item
    // without one (an unreviewed note) was refused above as a person's.
    let Some(session_id) = item.session.map(|session| session.id) else {
        return match item.task_id {
            Some(task_id) if act == crate::manager_consent::ActKind::AnswerFeedback => {
                crate::manager_consent::enforce_default_set_consent(
                    state,
                    tenant_ctx,
                    Some(manager),
                    &task_id,
                )
                .await?;
                Ok(Some(WaitingAt::Task(task_id)))
            }
            _ => Ok(None),
        };
    };
    crate::manager_consent::enforce_manager_consent(
        state,
        tenant_ctx,
        Some(manager),
        &session_id,
        act,
    )
    .await?;
    Ok(Some(WaitingAt::Session(session_id)))
}

/// Where a waiting item waits: the session it is an item of, or, for a
/// feedback request that names no session (an `async_feedback` item
/// `feedback:<requestId>`, q6), its task. An item of a task is held on this
/// server, which holds the request: it is never relayed to an origin.
#[derive(Debug, PartialEq, Eq)]
enum WaitingAt {
    Session(String),
    Task(String),
}

impl WaitingAt {
    /// The session, for an item of one.
    fn session(&self) -> Option<&str> {
        match self {
            WaitingAt::Session(session_id) => Some(session_id),
            WaitingAt::Task(_) => None,
        }
    }
}

/// The task of `item_id` when it is a feedback request that names no session
/// (`feedback:<requestId>`) of `tenant_ctx`; `None` for any other id.
async fn sessionless_feedback_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    item_id: &str,
) -> ServerResult<Option<String>> {
    let Some(request_id) = item_id
        .strip_prefix(crate::inbox::FEEDBACK_ITEM_PREFIX)
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    let record = ah_local_db::FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx)
        .get(ah_local_db::FeedbackRequestId(request_id))
        .await
        .map_err(|error| {
            ServerError::Internal(format!("read feedback request {request_id}: {error}"))
        })?;
    Ok(record.filter(|record| record.session_id.is_none()).map(|record| record.task_id))
}

/// Where `item_id` waits ([`WaitingAt`]) when the item waits in this server's
/// inbox, as the caller's inbox lists it (the session list's scoping); `None`
/// when it does not. A claim is for a waiting item: an item that was
/// answered, or never existed, has nothing to decide. A feedback request that
/// names no session waits on its task only while its task creator's default
/// auto-answer set lets a Manager answer it; otherwise it is the operator's
/// alone, and its claim, release and stop answer `404`, as for an
/// `unreviewed_note` (`specs/REST-Service/API.md` § A Manager session's own
/// claim, q7).
async fn waiting_item(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    item_id: &str,
) -> ServerResult<Option<WaitingAt>> {
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    let waits = Box::pin(crate::inbox::item_waits(
        state,
        &FilterQuery::default(),
        &org_id,
        team,
        allow_unscoped,
        item_id,
    ))
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))?;
    if !waits {
        return Ok(None);
    }
    if let Some(task_id) = sessionless_feedback_task(state, tenant_ctx, item_id).await? {
        let covered =
            crate::manager_consent::task_creator_allows_feedback(state, tenant_ctx, &task_id)
                .await?;
        return Ok(covered.then_some(WaitingAt::Task(task_id)));
    }
    // An item id names its session (`<session>@<millis>`), so the one-item
    // read (HHP-M3) answers which session waits without listing the inbox.
    Ok(crate::inbox_claims::item_session(item_id)
        .map(|session| WaitingAt::Session(session.to_string())))
}

/// Whether `item_id` is an item of the inbox of the caller's organization,
/// whatever its team: what a feedback request's `reframes` must name
/// (`specs/REST-Service/API.md` § Feedback, `reframes`; FM-REQ55). The same
/// one-item read a claim makes ([`waiting_item`]), at the
/// organization's scope.
pub(crate) async fn item_in_organization(
    state: &AppState,
    tenant_ctx: &TenantContext,
    item_id: &str,
) -> ServerResult<bool> {
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    Box::pin(crate::inbox::item_waits(
        state,
        &FilterQuery::default(),
        &org_id,
        None,
        allow_unscoped,
        item_id,
    ))
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))
}

/// The contract form of a claim.
pub(crate) fn claim_body(claim: &crate::inbox_claims::InboxClaim) -> InboxClaim {
    InboxClaim {
        claimant: claim.claimant.clone(),
        expires_at: i64::try_from(claim.expires_at_ms)
            .ok()
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC),
    }
}

/// The server's time, in Unix milliseconds, on the clock the evaluation
/// scheduler runs by, so a claim lapses on the same time line the
/// scheduler plans on.
fn now_ms(state: &AppState) -> u64 {
    u64::try_from(state.cache_warmth.clock().now().timestamp_millis()).unwrap_or_default()
}

#[utoipa::path(
    post,
    path = "/api/v1/inbox/items/{itemId}/claim",
    params(("itemId" = String, Path, description = "The inbox item's id")),
    request_body = InboxClaimRequest,
    responses(
        (status = 200, description = "Claimed, or renewed by the same claimant", body = InboxClaim),
        (status = 400, description = "No claimant named, by a caller other than a Manager session (whose claimant is its own session id)"),
        (status = 403, description = "A Manager token named a claimant other than its own Manager session, or the item's session has not consented to the item's act"),
        (status = 404, description = "The item is not waiting"),
        (status = 409, description = "Another Manager holds the item", body = InboxClaim),
        (status = 503, description = "A direct session's origin is unreachable or did not answer (origin_unreachable, origin_no_answer): no claim was taken")
    ),
    tag = "sessions"
)]
/// Claim a waiting item for the Manager about to decide it
/// (`specs/REST-Service/API.md` § Claim an inbox item). The claim of a
/// direct session's item is taken at the session's origin, down its reverse
/// stream (`claimItem`), and the origin's answer is relayed unchanged: this
/// server keeps no claim of its own for it, so the origin's scheduler and
/// every other one see one claim.
///
/// A Manager session claims with its own token (`specs/REST-Service/API.md`
/// § Claim an inbox item, "A Manager session's own claim"): under its session
/// id ([`claimant_for`]), and only on an item whose session consented to the
/// item's act ([`consented_item`]). Its body may leave the claimant
/// out, or be absent.
pub async fn claim_inbox_item(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    manager: Option<Extension<ManagerCaller>>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    body: Bytes,
) -> Response {
    let request: InboxClaimRequest = if body.iter().all(u8::is_ascii_whitespace) {
        InboxClaimRequest { claimant: None }
    } else {
        match serde_json::from_slice(&body) {
            Ok(request) => request,
            Err(error) => {
                return ServerError::BadRequest(format!("an unreadable claim: {error}"))
                    .into_response();
            }
        }
    };
    let manager_session = manager_of(manager.as_ref());
    let claimant = match claimant_for(manager_session, request.claimant.as_deref(), "claim") {
        Ok(claimant) => claimant,
        Err(refusal) => return refusal.into_response(),
    };
    let claimant = claimant.as_str();
    // This server authorizes the caller itself (the item is in the inbox the
    // caller sees, and for a Manager the item's session consented) before it
    // relays.
    let waiting = match manager.as_ref() {
        Some(Extension(caller)) if caller.0.is_some() => {
            consented_item(&state, &tenant_ctx, &team_ctx, caller, &item_id).await
        }
        _ => waiting_item(&state, &tenant_ctx, &team_ctx, &item_id).await,
    };
    let session_id = match waiting {
        Ok(Some(WaitingAt::Session(session_id))) => session_id,
        // A request with no session is held here, where it was raised.
        Ok(Some(WaitingAt::Task(_))) => return claim_held_here(&state, &item_id, claimant),
        Ok(None) => return not_waiting(&item_id),
        Err(error) => return error.into_response(),
    };
    match crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await {
        Ok(Some(direct)) => relayed(
            state
                .daemon_channels
                .request_claim_item(
                    tenant_ctx.org_id().as_str(),
                    &direct.origin_device_id,
                    &session_id,
                    &item_id,
                    claimant,
                )
                .await,
        ),
        Ok(None) => claim_held_here(&state, &item_id, claimant),
        Err(error) => error.into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/api/v1/inbox/items/{itemId}/claim",
    params(("itemId" = String, Path, description = "The inbox item's id"), InboxClaimReleaseQuery),
    responses(
        (status = 204, description = "The caller holds no claim on the item now"),
        (status = 400, description = "No claimant named, by a caller other than a Manager session (whose claimant is its own session id)"),
        (status = 403, description = "A Manager token named a claimant other than its own Manager session"),
        (status = 503, description = "A direct session's origin is unreachable or did not answer (origin_unreachable, origin_no_answer): nothing was released")
    ),
    tag = "sessions"
)]
/// Release the caller's claim on an item. Idempotent: releasing a claim the
/// caller does not hold (it lapsed, was released, or is another Manager's)
/// changes nothing and still answers `204`. A direct session's item is
/// released at its origin (`releaseClaim`), as it was claimed there. A
/// Manager token releases only its own session's claim ([`claimant_for`]),
/// with no consent check; its query may leave the claimant out.
pub async fn release_inbox_item_claim(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    manager: Option<Extension<ManagerCaller>>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    Query(query): Query<InboxClaimReleaseQuery>,
) -> Response {
    let claimant = match claimant_for(
        manager_of(manager.as_ref()),
        query.claimant.as_deref(),
        "release",
    ) {
        Ok(claimant) => claimant,
        Err(refusal) => return refusal.into_response(),
    };
    // Only an item in the caller's inbox is released, as only such an item
    // is claimed: a caller outside its scope cannot free another
    // organization's item for a second Manager.
    let claimant = claimant.as_str();
    let session_id = match waiting_item(&state, &tenant_ctx, &team_ctx, &item_id).await {
        Ok(Some(WaitingAt::Session(session_id))) => session_id,
        Ok(Some(WaitingAt::Task(_))) => return release_held_here(&state, &item_id, claimant),
        Ok(None) => return StatusCode::NO_CONTENT.into_response(),
        Err(error) => return error.into_response(),
    };
    match crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await {
        Ok(Some(direct)) => relayed(
            state
                .daemon_channels
                .request_release_claim(
                    tenant_ctx.org_id().as_str(),
                    &direct.origin_device_id,
                    &session_id,
                    &item_id,
                    claimant,
                )
                .await,
        ),
        Ok(None) => release_held_here(&state, &item_id, claimant),
        Err(error) => error.into_response(),
    }
}

/// Claim, or renew, the item `item_id` of `session_id` for `claimant` on
/// this server, never relaying it: what a daemon answers the `claimItem`
/// request its reverse stream carries with (`specs/REST-Service/API.md`,
/// daemon-channel kinds `claimItem` and `releaseClaim`). The origin trusts
/// the stream and the relayed claimant, and answers as its own `POST
/// /api/v1/inbox/items/{itemId}/claim` answers a local caller: the same
/// lease, `200` with it, `409` with another claimant's, `404` for an item of
/// that session that is not waiting here. Not relaying is what keeps a
/// relayed claim from being relayed again, whatever this server's own
/// direct-session table holds.
pub async fn claim_inbox_item_here(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    session_id: &str,
    item_id: &str,
    claimant: &str,
) -> Response {
    let claimant = claimant.trim();
    if claimant.is_empty() {
        return ServerError::BadRequest("a claim names its claimant".into()).into_response();
    }
    match waiting_item(state, tenant_ctx, team_ctx, item_id).await {
        Ok(Some(waiting)) if waiting.session() == Some(session_id) => {
            claim_held_here(state, item_id, claimant)
        }
        Ok(_) => not_waiting(item_id),
        Err(error) => error.into_response(),
    }
}

/// Release `claimant`'s claim on the item `item_id` of `session_id` on this
/// server, never relaying it: the `releaseClaim` counterpart of
/// [`claim_inbox_item_here`], answered `204` as the release route answers
/// (another claimant's claim is left alone).
pub async fn release_inbox_item_claim_here(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    session_id: &str,
    item_id: &str,
    claimant: &str,
) -> Response {
    match waiting_item(state, tenant_ctx, team_ctx, item_id).await {
        Ok(Some(waiting)) if waiting.session() == Some(session_id) => {
            release_held_here(state, item_id, claimant.trim())
        }
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error.into_response(),
    }
}

/// Take, or renew, `claimant`'s claim on `item_id` in this server's own
/// claims: `200` with the claim, or `409` with the claim another holds. A
/// claim taken or renewed wakes this server's inbox stream (HHP-M3); a
/// claim relayed to an origin wakes nothing here, as the origin's own
/// stream covers it.
fn claim_held_here(state: &AppState, item_id: &str, claimant: &str) -> Response {
    match state.config.inbox_claims.claim(item_id, claimant, now_ms(state)) {
        Ok(claim) => {
            // The inbox stream's readers see the claim (HHP-M3).
            state.inbox.change_signal().notify_waiters();
            (StatusCode::OK, Json(claim_body(&claim))).into_response()
        }
        Err(held) => (StatusCode::CONFLICT, Json(claim_body(&held))).into_response(),
    }
}

/// Release `claimant`'s claim on `item_id` in this server's own claims,
/// answered `204` whether or not it held one; a claim released wakes this
/// server's inbox stream (HHP-M3).
fn release_held_here(state: &AppState, item_id: &str, claimant: &str) -> Response {
    if state.config.inbox_claims.release(item_id, claimant) {
        state.inbox.change_signal().notify_waiters();
    }
    StatusCode::NO_CONTENT.into_response()
}

/// The user answers `session_id` now: the user's send wins over a composing
/// Manager (`specs/Manager-Agent.md` § The evaluation scheduler, "The user's
/// send wins"; B35, decided 2026-11-26 by operator, relayed by fm-mgr). The
/// session's items are taken for the operator in this server's claims
/// ([`crate::inbox_claims::InboxClaims::operator_answers`]): every Manager's
/// claim on them ends, the evaluations of them running here are cancelled,
/// and the inbox stream's readers see the claim change.
pub(crate) fn the_user_answers(state: &AppState, session_id: &str) {
    let ended = state.config.inbox_claims.operator_answers(session_id, now_ms(state));
    if !ended.is_empty() {
        tracing::info!(
            session_id,
            claimants = ?ended.iter().map(|claim| claim.claimant.as_str()).collect::<Vec<_>>(),
            "the user's send ended the Manager's claim"
        );
    }
    state.inbox.change_signal().notify_waiters();
}

#[utoipa::path(
    post,
    path = "/api/v1/inbox/items/{itemId}/stop-manager",
    params(("itemId" = String, Path, description = "The inbox item's id")),
    responses(
        (status = 200, description = "The Manager's activity on the item is stopped; the item is the operator's until its wait ends", body = InboxManagerStopped),
        (status = 403, description = "An agent's credential (session capability token, SDK token) or a Manager's: only the user stops the Manager"),
        (status = 404, description = "The item is not waiting"),
        (status = 503, description = "The server that holds the item's claims (a direct session's origin, a fleet session's server) is unreachable or did not answer: nothing was stopped there")
    ),
    tag = "sessions"
)]
/// Stop the Manager's activity on a waiting item (`specs/REST-Service/API.md`
/// § Stop the Manager's activity on an item; B35): the Manager's claim on it
/// ends, its evaluation is cancelled, and no Manager claims the item again
/// until its wait ends. Answered where the item's claims are held: here, a
/// direct session's origin (down its reverse stream, `stopManager`), or, on
/// a daemon, the fleet server that owns the item; the evaluations of it
/// running here are cancelled too.
pub async fn stop_inbox_item_manager(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    manager: Option<Extension<crate::manager_consent::ManagerCaller>>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    // The stop is the user's: an agent's credential, and a Manager's own
    // token, are refused. A person's UI credential is the user's.
    if !crate::manager_consent::guarded::users(
        &headers,
        manager.as_ref().map(|Extension(caller)| caller),
    ) {
        return ServerError::Forbidden(
            "only the user stops a Manager's activity on an item; an agent's or a Manager's \
             credential cannot"
                .to_string(),
        )
        .into_response();
    }
    match waiting_item(&state, &tenant_ctx, &team_ctx, &item_id).await {
        // A request with no session is held here, where it was raised.
        Ok(Some(WaitingAt::Task(_))) => stop_held_here(&state, &item_id),
        Ok(Some(WaitingAt::Session(session_id))) => {
            match crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id)
                .await
            {
                Ok(Some(direct)) => {
                    let answer = state
                        .daemon_channels
                        .request_stop_manager(
                            tenant_ctx.org_id().as_str(),
                            &direct.origin_device_id,
                            &session_id,
                            &item_id,
                        )
                        .await;
                    // This server's own scheduler claims the item at the
                    // origin; its evaluation here ends too, once the origin
                    // ended the claim (so its release finds nothing to free).
                    state.config.inbox_claims.cancel_evaluations(&session_id);
                    relayed(answer)
                }
                Ok(None) => stop_held_here(&state, &item_id),
                Err(error) => error.into_response(),
            }
        }
        Ok(None) => stop_on_fleet(&state, &item_id).await,
        Err(error) => error.into_response(),
    }
}

/// [`stop_inbox_item_manager`] for an item this server does not list: on a
/// daemon, an item of a session one of its fleet servers holds, stopped on
/// that server, the evaluations of it running here cancelled; otherwise not
/// waiting.
async fn stop_on_fleet(state: &AppState, item_id: &str) -> Response {
    let Some(session_id) = crate::inbox_claims::item_session(item_id) else {
        return not_waiting(item_id);
    };
    let Some(upstream) = crate::handlers::fleet_sessions::upstream(state) else {
        return not_waiting(item_id);
    };
    let Some(entry) =
        crate::handlers::fleet_sessions::find_fleet_session(upstream.as_ref(), session_id)
    else {
        return not_waiting(item_id);
    };
    let stopped = upstream.stop_manager(&entry.server, item_id).await;
    // This server's scheduler may be evaluating the item, its claim on that
    // server: it ends once the server ended the claim.
    state.config.inbox_claims.cancel_evaluations(session_id);
    match stopped {
        Ok(stopped) => (StatusCode::OK, Json(stopped)).into_response(),
        Err(error) => ServerError::from(error).into_response(),
    }
}

/// Stop the Manager on the item `item_id` of `session_id` on this server,
/// never relaying it: what a daemon answers the `stopManager` request its
/// reverse stream carries with, as its own route answers a local caller
/// (`200`, or `404` for an item of that session that is not waiting here).
pub async fn stop_inbox_item_manager_here(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    session_id: &str,
    item_id: &str,
) -> Response {
    match waiting_item(state, tenant_ctx, team_ctx, item_id).await {
        Ok(Some(waiting)) if waiting.session() == Some(session_id) => {
            stop_held_here(state, item_id)
        }
        Ok(_) => not_waiting(item_id),
        Err(error) => error.into_response(),
    }
}

/// Stop the Manager on `item_id` in this server's own claims
/// ([`crate::inbox_claims::InboxClaims::stop_manager`]): `200` naming the
/// claim it ended, if any; the inbox stream's readers see the change.
fn stop_held_here(state: &AppState, item_id: &str) -> Response {
    let ended = state.config.inbox_claims.stop_manager(item_id, now_ms(state));
    state.inbox.change_signal().notify_waiters();
    (
        StatusCode::OK,
        Json(InboxManagerStopped {
            item_id: item_id.to_string(),
            ended: ended.as_ref().map(claim_body),
        }),
    )
        .into_response()
}

fn not_waiting(item_id: &str) -> Response {
    ServerError::NotFound(format!("inbox item {item_id} is not waiting")).into_response()
}

/// A claim or release relayed to a direct session's origin: its answer
/// unchanged, or `503` (`origin_unreachable`, `origin_no_answer`) when it
/// could not be reached, and then nothing was claimed or released.
fn relayed(
    answer: Result<ah_rest_api_contract::DaemonDiffAnswer, crate::daemon_channel::ChannelError>,
) -> Response {
    match answer {
        Ok(answer) if answer.status == StatusCode::NO_CONTENT.as_u16() => {
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(answer) => (
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(answer.body),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "code": crate::handlers::direct_sessions::origin_error_code(&error),
                "message": error.to_string(),
            })),
        )
            .into_response(),
    }
}

#[utoipa::path(
    put,
    path = "/api/v1/sessions/{id}/viewing",
    params(("id" = String, Path, description = "The session the operator is looking at")),
    responses(
        (status = 204, description = "The session's waiting item is held for 60 s more"),
        (status = 404, description = "No session the caller can see")
    ),
    tag = "sessions"
)]
/// The operator is looking at the session now (`specs/REST-Service/API.md` §
/// Viewing heartbeat): the evaluation scheduler holds the item the session
/// waits on until 60 s after the last heartbeat. It records nothing on the
/// session and is not an answer. Without a Manager there is nothing to hold,
/// and the heartbeat still answers `204`.
pub async fn put_session_viewing(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<StatusCode> {
    // The scoping every other per-session endpoint applies (`GET
    // /api/v1/sessions/{id}`): another tenant's session is not found.
    crate::handlers::sessions::require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    if let Some(setup) = state.config.manager_evaluation.get() {
        setup.holds.viewing(&session_id, now_ms(&state));
    }
    Ok(StatusCode::NO_CONTENT)
}
