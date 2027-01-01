// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session management endpoints
//!
//! A **Session** is a single agent execution, optionally within a **Task**.
//! Sessions can be:
//! - Standalone: Created without a task_id for simple, one-off executions
//! - Task-bound: Created with a task_id for multi-session long-horizon tasks
//!
//! The POST /api/v1/sessions endpoint allows the loop driver to create sessions
//! for each phase of the loop (implementation, coordinator, reviewer, supervisor).

use crate::ServerResult;
use crate::agentharborfs_snapshots::{
    CreateAgentHarborFsBranch, CreateAgentHarborFsSnapshot,
    safe_agentharborfs_snapshot_relative_path,
};
use crate::ahr_events;
use crate::config::DeploymentMode;
use crate::conversation_export;
use crate::durable_session_inspection::{DurableSessionInspectionStore, LoadedSessionInspection};
use crate::error::ServerError;
use crate::handlers::agentharborfs::{
    require_agentharborfs_branch_access, require_agentharborfs_snapshot_access,
};
use crate::handlers::file_content::raw_file_response;
use crate::handlers::recorder_liveness::{
    Recorded, agent_record_cmdline_matches_session, agent_record_out_file_for_session,
    agent_record_session_id_arg,
};
use crate::handlers::tasks::validate_workspace_path;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::models::{InternalSession, PersistedAgentConfigState, sort_sessions_newest_first};
use crate::state::AppState;
use ah_core::AgentType as CoreAgentType;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, LogLevel};
use ah_fs_snapshots::{
    SnapshotPinReason, SnapshotReportability, SnapshotUsage, snapshot_pin_reason,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, FsOperation, FsSnapshotRecord,
    FsSnapshotStore, RecordingsIndexStore, TaskId, TaskLaunchParamsRecord, TaskStore,
    TenantContext, TenantId,
};
use ah_rest_api_contract::redaction::{RedactionPolicy, redact_value};
use ah_rest_api_contract::*;
use axum::{
    Extension, Json,
    body::Body,
    extract::{
        MatchedPath, Path, Query, RawPathParams, State,
        rejection::{MatchedPathRejection, RawPathParamsRejection},
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE},
    },
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use futures::{SinkExt, Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{self, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::time::UNIX_EPOCH;
use std::time::{Duration, SystemTime};
use std::{convert::Infallible, pin::Pin};
use tokio::sync::broadcast::error::RecvError;
use tokio_stream::wrappers::BroadcastStream;
use tracing::warn;

/// Maximum prompt size; mirrors ACP limits for parity with session/prompt.
const MAX_CONTEXT_CHARS: usize = 16_000;
const DEFAULT_SESSION_LIST_PAGE: u32 = 1;
const DEFAULT_SESSION_LIST_PER_PAGE: u32 = 50;
const MAX_SESSION_LIST_PER_PAGE: u32 = 1_000;
const LEGACY_RECORDING_SCAN_MULTIPLIER: usize = 4;
const LEGACY_RECORDING_SCAN_MIN: usize = 100;
const LEGACY_RECORDING_SCAN_MAX: usize = 1_000;
const ACTIVE_LEGACY_RECORDING_SCAN_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

const ORDINARY_SESSION_ROUTE: &str = "/api/v1/sessions/:id";

/// Whether Axum matched an ordinary owner/API session resource.
///
/// This deliberately classifies the router's canonical route pattern, not the
/// raw URI. Share-capability surfaces (`/shared/:session_id` and `/s/:id`) have
/// different matched patterns and continue to perform their own grant plus
/// live-membership authorization.
fn is_ordinary_session_route(matched_path: &str) -> bool {
    // The active sandbox-diff and stash editor routes accept either a task id
    // or a session id and perform their own tenant + AgentHarborFS authorization in
    // `resolve_editor_scope`. Treating their `:id` capture as unconditionally
    // session-owned would reject the supported task-id form before its handler.
    // Sandbox-retarget is a separate historical exclusion: its handler ignores
    // the id, state, and request and always returns 410 Gone without acting on
    // a resource. An ordinary-session lookup must not replace that retirement
    // response with resource-dependent behavior.
    // A direct session's registration (Self-Hosted-Fleet M20) addresses a
    // session this server does not hold yet: creating it is the route's job.
    // Its handler authorizes it itself — single-user servers only, and only
    // the session's recorded origin may register it again
    // (`handlers::direct_sessions`).
    // A launcher's registration of its session's connector record (M8 E2b)
    // is authorized by its registration token, which names the session and
    // its organization (`handlers::session_connector_records`).
    if matches!(
        matched_path,
        "/api/v1/sessions/:id/sandbox-retarget"
            | "/api/v1/sessions/:id/sandbox-diff"
            | "/api/v1/sessions/:id/stash"
            | "/api/v1/sessions/:id/direct"
            | "/api/v1/sessions/:id/connector-record"
    ) {
        return false;
    }

    let Some(tail) = matched_path.strip_prefix(ORDINARY_SESSION_ROUTE) else {
        return false;
    };
    tail.is_empty() || tail.starts_with('/')
}

/// Read the `id` capture that Axum already percent-decoded for `Path<String>`.
///
/// Security middleware must never parse `Request::uri().path()` independently:
/// Axum route matching retains encoded bytes while handler `Path` extraction
/// decodes one layer. Using [`RawPathParams`] here makes the authorization key
/// byte-for-byte identical to the value the downstream handler receives. The
/// extractor also owns invalid-UTF-8 rejection, avoiding a second decoder with
/// subtly different edge cases.
fn decoded_session_route_id<'a>(
    matched_path: &str,
    path_params: &'a RawPathParams,
) -> Result<Option<&'a str>, ServerError> {
    if !is_ordinary_session_route(matched_path) {
        return Ok(None);
    }

    let mut ids = path_params.iter().filter_map(|(key, value)| (key == "id").then_some(value));
    let Some(id) = ids.next() else {
        return Err(ServerError::Internal(
            "Matched session route is missing its decoded id capture".to_string(),
        ));
    };
    if id.is_empty() || ids.next().is_some() {
        return Err(ServerError::Internal(
            "Matched session route has an invalid decoded id capture".to_string(),
        ));
    }
    Ok(Some(id))
}

fn org_level_session_role_allowed(principal: &AuthenticatedTenantPrincipal) -> bool {
    match principal.role.as_deref() {
        // Organizations-and-Teams: an unassigned resource is the explicit
        // org-operator surface, not a fallback that any team member can read.
        Some("owner" | "operator") => true,
        Some(_) => false,
        // Single-user, API-key and SDK-token deployments have no commercial org
        // role. Preserve their pre-team org-level behavior.
        None => true,
    }
}

/// Resolve custom organization roles against the same merged org context used
/// by share and steering authorization.
///
/// Hosted installations can name their operator role `founder`, `maintainer`,
/// or another project-specific identifier. The compatibility principal stores
/// only that name, so hard-coding canonical role strings would deny an
/// authenticated wildcard or `task.steer` holder after they created an
/// org-level session. Canonical roles and non-JWT deployments retain their
/// existing fast path; custom JWT roles must be bound by the authoritative org
/// configuration and resolve to a role that may operate/mint shares.
async fn org_level_session_authorized(
    state: &AppState,
    principal: &AuthenticatedTenantPrincipal,
    request_principal: &RequestPrincipal,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<bool> {
    if org_level_session_role_allowed(principal) {
        return Ok(true);
    }
    let Some(claims) = request_principal.0.as_ref() else {
        return Ok(false);
    };

    let session = require_tenant_session(state, tenant_ctx, session_id).await?;
    let workspace_root = FsPath::new(session.session.workspace.mount_path.as_str());
    let project = claims.project_id.as_deref();
    let (role, authority) = state
        .grantee_resolver
        .resolve(Some(claims), tenant_ctx, project, Some(workspace_root))
        .await;

    Ok(role.can_mint_share() && authority.authenticated && authority.bound_identity)
}

/// Extract the one capability token accepted by a share-aware session route.
///
/// The selected-team middleware runs before handlers. A cross-tenant grantee
/// therefore cannot be authorized against the caller's [`TenantContext`]; the
/// token-bearing handlers intentionally resolve the owning tenant from the
/// grant instead. Keep that exception constrained to the exact read surfaces
/// that repeat the same token validation and redaction decision downstream.
fn session_share_capability_token(
    method: &Method,
    matched_path: &str,
    query: Option<&str>,
) -> Option<String> {
    let share_aware = matches!(
        (method, matched_path),
        (
            &Method::GET | &Method::HEAD,
            "/api/v1/sessions/:id/diff"
                | "/api/v1/sessions/:id/diff/*path"
                | "/api/v1/sessions/:id/files"
                | "/api/v1/sessions/:id/files/content/*path"
                | "/api/v1/sessions/:id/conversation"
                | "/api/v1/sessions/:id/recording/moments",
        ) | (
            &Method::POST,
            "/api/v1/sessions/:id/recording/seek" | "/api/v1/sessions/:id/suggestions"
        )
    );
    if !share_aware {
        return None;
    }

    let mut tokens = query
        .into_iter()
        .flat_map(|query| url::form_urlencoded::parse(query.as_bytes()))
        .filter_map(|(key, value)| (key == "st").then_some(value.into_owned()));
    let token = tokens.next()?;
    // Do not let the boundary and handler choose different values from an
    // ambiguous query. Falling through preserves the caller-owned check and
    // cannot widen access.
    if tokens.next().is_some() {
        return None;
    }
    Some(token)
}

/// Whether the authenticated caller may address `session_id`: the ownership
/// rule of every ordinary `/api/v1/sessions/{id}/...` route.
///
/// The session must belong to the caller's organization (`team_ctx`'s
/// tenant). A team-owned session additionally requires that team to be the
/// caller's selected team; an organization-level one requires organization
/// authority (`org_level_session_authorized`). `false` is the answer for a
/// session that does not exist, belongs to another organization or to a team
/// the caller has not selected; callers answer all three as "not found" so a
/// caller cannot tell them apart.
///
/// [`session_team_scope_middleware`] applies it at the HTTP boundary. The ACP
/// gateway applies the same rule to every method that names a session
/// (`acp::transport`), so the two surfaces cannot drift apart.
/// The first lookup's facts about `session_id` in `org` on one pooled
/// connection ([`ah_local_db::SessionWaitStateStore::session_presence`]),
/// the legacy traces included on a single-user server. Its card row is
/// remembered for the request under [`crate::wait_state::card_row_of`]'s key,
/// so the handler's own card read is answered from memory. `None` when the
/// read failed: the caller then asks the store, as before.
async fn session_presence_of(
    state: &AppState,
    org: &str,
    session_id: &str,
) -> Option<ah_local_db::SessionPresence> {
    let presence = ah_local_db::SessionWaitStateStore::session_presence(
        &state.db,
        org,
        session_id,
        allow_unscoped_sessions(state),
    )
    .await
    .map_err(|error| tracing::warn!(session_id, "reading a session's presence failed: {error:#}"))
    .ok()?;
    if let Some(context) = ah_hub_metrics::context::current() {
        let row: Option<std::sync::Arc<ah_local_db::SessionCardRow>> =
            presence.card.clone().map(std::sync::Arc::new);
        context.remember(
            &format!("card_row:{org}:{session_id}"),
            std::sync::Arc::new(row),
        );
    }
    Some(presence)
}

pub(crate) async fn caller_may_address_session(
    state: &AppState,
    team_ctx: &ah_local_db::TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    request_principal: &RequestPrincipal,
    session_id: &str,
) -> ServerResult<bool> {
    let tenant_ctx = team_ctx.tenant();
    // HHP-M6: the roster holds the session's row in the caller's
    // organization with its owning team: the scope with no read. A row it
    // does not hold, or an owner it does not know, asks the store. It waits
    // for the startup seed, bounded (`roster::await_seed`).
    if let Some(topics) = state.session_store.active_sessions() {
        crate::roster::await_seed(&topics).await;
    }
    let held = state.session_store.active_sessions().and_then(|topics| {
        crate::roster::session_for(&topics, session_id, tenant_ctx.org_id().as_str(), None)?;
        crate::roster::team_of(&topics, session_id)
    });
    // HF4: an id a request found to be no session of the organization moments
    // ago (`crate::unknown_sessions`) is answered from memory, before any
    // read: clients keep polling sessions that are gone, and each such
    // request otherwise waited for the pools to answer `404`. The roster,
    // asked first, holds every active session, so one created since is
    // found there.
    if held.is_none()
        && crate::unknown_sessions::recently_unknown(tenant_ctx.org_id().as_str(), session_id)
        && fleet_session_of(state, session_id).is_none()
    {
        return Ok(false);
    }
    let lookup_started = std::time::Instant::now();
    // HHP-M6: a row the roster does not hold, read once on the read pool
    // with its team (memoized for the request). M2f: that one read also
    // brings, for a session with no row on a single-user server, the traces
    // the legacy check below needs, so a first lookup of an unknown session
    // takes one pooled connection ([`ah_local_db::SessionWaitStateStore::session_presence`]).
    let mut presence: Option<ah_local_db::SessionPresence> = None;
    let held = match held {
        Some(team) => Some(team),
        None => {
            let org = tenant_ctx.org_id().as_ref();
            presence = session_presence_of(state, org, session_id).await;
            match presence.as_ref().and_then(|presence| presence.card.as_ref()) {
                Some(row) if row.org_id.as_deref() == Some(org) => Some(row.team_id.clone()),
                _ => None,
            }
        }
    };
    // No row at all: whether the store holds the session in memory before its
    // row, asked without a read. A row of no organization, an answer the
    // store cannot give, or a failed read keeps asking the store.
    let cached = match (&held, &presence) {
        (None, Some(presence)) if presence.card.is_none() => {
            state.session_store.cached_session_facts(session_id).await
        }
        _ => None,
    };
    let scope = match held {
        Some(team) => Some(team),
        None if cached.is_some_and(|facts| !facts.held) => None,
        None => state
            .session_store
            .session_team_scope_for_tenant(
                session_id,
                tenant_ctx.org_id().as_str(),
                allow_unscoped_sessions(state),
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    session_id,
                    error = %error,
                    "failed to resolve session team ownership"
                );
                ServerError::Internal("Session ownership authorization is unavailable".to_string())
            })?,
    };

    match scope {
        // A missing ordinary resource ends here. Allowing the handler to repeat
        // the lookup would create a TOCTOU window: a differently-owned session
        // could appear under the same id after this check and then be resolved by
        // the org-only handler lookup. Single-user legacy recordings are the one
        // explicit non-row representation and are verified before proceeding.
        None if allow_unscoped_sessions(state) => {
            let known = presence.zip(cached);
            if legacy_session_material_exists_given(state, tenant_ctx, session_id, known.as_ref())
                .await?
            {
                return Ok(true);
            }
            // Self-Hosted-Fleet M15: on the workstation's daemon, a session of
            // one of its connected servers, which the session handlers answer
            // through the daemon's fleet (`handlers::fleet_sessions`); every
            // other session route still finds no such session here.
            if fleet_session_of(state, session_id).is_some() {
                return Ok(true);
            }
            crate::unknown_sessions::remember(
                tenant_ctx.org_id().as_str(),
                session_id,
                lookup_started,
            );
            Ok(false)
        }
        None => {
            crate::unknown_sessions::remember(
                tenant_ctx.org_id().as_str(),
                session_id,
                lookup_started,
            );
            Ok(false)
        }
        Some(Some(owning_team)) => {
            Ok(team_ctx.team().is_some_and(|selected| selected.as_str() == owning_team))
        }
        Some(None) => {
            org_level_session_authorized(
                state,
                principal,
                request_principal,
                tenant_ctx,
                session_id,
            )
            .await
        }
    }
}

/// The candidates of an ambiguous session reference that the caller may
/// address ([`caller_may_address_session`]), in their order: what the
/// resolve route and an ambiguous `{id}` both decide on (Session-Handles.md
/// SH-AREQ7), so another team's session is neither listed nor counted.
async fn visible_candidates(
    state: &AppState,
    team_ctx: &ah_local_db::TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    request_principal: &RequestPrincipal,
    candidates: Vec<ah_rest_api_contract::SessionReferenceCandidate>,
) -> ServerResult<Vec<ah_rest_api_contract::SessionReferenceCandidate>> {
    let mut visible = Vec::new();
    for candidate in candidates {
        if caller_may_address_session(state, team_ctx, principal, request_principal, &candidate.id)
            .await?
        {
            visible.push(candidate);
        }
    }
    Ok(visible)
}

/// The route of the context breakdown, which the middleware likewise lets
/// through for a session with no hub row that a remote proxy bound to the
/// caller (LRC-AREQ4): the handler authorizes it itself.
const CONTEXT_BREAKDOWN_ROUTE: &str = "/sessions/:id/context-breakdown";

/// The routes [`session_team_scope_middleware`] admits a session without a row
/// on, for its remote proxy's usage records (LRC-AREQ1): the event stream, the
/// context breakdown, and the usage summary and its stream, which are computed
/// from those same records (`specs/REST-Service/API.md` § Session Usage
/// Summary). The operator's account switch is admitted the same way: the
/// remote proxy that holds the session's capture session performs it, and the
/// handler authorizes it itself ([`super::account_switch`]).
const PROXY_USAGE_ROUTES: [&str; 5] = [
    "/sessions/:id/events",
    CONTEXT_BREAKDOWN_ROUTE,
    "/sessions/:id/account-switch",
    "/sessions/:id/usage-summary",
    "/sessions/:id/watch",
];

/// Whether `matched_path` is one of [`PROXY_USAGE_ROUTES`]. A function of its
/// own so the iterator's temporaries stay out of the middleware's future,
/// whose frame sits on every request's stack (debug builds keep it close to a
/// test thread's stack size).
#[inline(never)]
fn is_proxy_usage_route(matched_path: &str) -> bool {
    PROXY_USAGE_ROUTES.iter().any(|route| matched_path.ends_with(route))
}

/// Marks a `GET /api/v1/sessions/{id}/events` request that
/// [`session_team_scope_middleware`] admitted only for the remote proxy's
/// usage records of a session the hub holds no row for (LRC-AREQ1).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProxyUsageOnlyStream;

pub(crate) fn request_extensions_admit_proxy_usage_only(
    extensions: &axum::http::Extensions,
) -> bool {
    extensions.get::<ProxyUsageOnlyStream>().is_some()
}

/// Whether the hub holds a session row for `session_id` in `tenant_ctx`'s
/// organization, whatever team owns it.
async fn session_row_exists(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<bool> {
    session_row_exists_in_org(state, tenant_ctx.org_id().as_str(), session_id).await
}

/// [`session_row_exists`] for organization `org_id`.
async fn session_row_exists_in_org(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> ServerResult<bool> {
    let scope = state
        .session_store
        .session_team_scope_for_tenant(session_id, org_id, allow_unscoped_sessions(state))
        .await
        .map_err(|error| {
            tracing::error!(session_id, error = %error, "failed to resolve session ownership");
            ServerError::Internal("Session ownership authorization is unavailable".to_string())
        })?;
    Ok(scope.is_some())
}

/// The launcher on record of the session `session_id` the hub holds a row
/// for in organization `org_id` (the user who created its task, or, for a
/// direct session, which has no task, the user its first registration was
/// authenticated as; `None` when none is recorded), or `None` when it holds
/// no row for it there (LRC-AREQ1: the remote proxy's usage records of a
/// session with a row are its launcher's alone). One statement: see
/// [`session_launchers_in_org`].
pub(crate) async fn session_launcher_in_org(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> ServerResult<Option<Option<String>>> {
    // Boxed: the event stream handler awaits this, and its future sits on
    // every stream request's stack, which a debug build's test thread
    // barely holds (see `is_proxy_usage_route`); the lookup's database
    // futures stay on the heap.
    Ok(
        Box::pin(session_launchers_in_org(state, org_id, &[session_id]))
            .await?
            .remove(session_id),
    )
}

/// [`session_launcher_in_org`] for many sessions at once: the launcher on
/// record of each of `session_ids` the hub holds a row for in organization
/// `org_id`, keyed by session id; a session with no row there is absent.
///
/// The database answers in one statement for up to
/// [`ah_local_db::SESSION_LAUNCHERS_CHUNK`] sessions, each table reached by
/// its key (`ah_local_db::session_launchers_on`), in the organization's
/// tenant read transaction on the database's read pool
/// (`Database::begin_tenant_read_tx`). The remote proxy's usage post asks
/// this for every session of its batch, and it must answer well within the
/// proxy's 10-second timeout while the hub is busy writing
/// (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`, "The hub
/// answers in time"): on the shared pool it queued behind writers that held
/// every connection while they waited for SQLite's write lock. The direct-session registrations are
/// joined only off a multi-tenant server: only a single-user server keeps
/// them, and a hosted deployment's serving role has no authority on that
/// table. A session the session store holds without a database row (its
/// cache-before-DB window) has a row with no launcher on record, as when its
/// row exists and records none; only the ids the statement did not find are
/// asked of the store, which answers those from memory.
pub(crate) async fn session_launchers_in_org(
    state: &AppState,
    org_id: &str,
    session_ids: &[&str],
) -> ServerResult<HashMap<String, Option<String>>> {
    let unavailable = |error: &dyn std::fmt::Display| {
        tracing::error!(org_id, error = %error, "failed to read the sessions' launchers");
        ServerError::Internal("Session launcher lookup is unavailable".to_string())
    };
    if session_ids.is_empty() {
        return Ok(HashMap::new());
    }
    // HHP-M6: a launcher read before is kept on the session's topic (it is
    // written once and never changes), so the restart's reconnect batch of
    // event streams reads none for the seeded sessions
    // ([`remember_launchers`]).
    let topics = state.session_store.active_sessions();
    let topic_of = |id: &str| topics.as_ref().and_then(|topics| topics.get(id));
    let mut launchers = HashMap::new();
    let mut unknown = Vec::with_capacity(session_ids.len());
    // HHP-M3: an ended session the hub holds no topic for keeps its
    // launcher with its cached card (`crate::ended_cards`), so its watch
    // card's checks read none either.
    let db_scope = Arc::as_ptr(&state.db) as usize;
    for id in session_ids.iter().copied() {
        let known = topic_of(id)
            .and_then(|topic| topic.launcher_in(org_id))
            .or_else(|| crate::ended_cards::launcher(db_scope, org_id, id));
        match known {
            Some(launcher) => {
                launchers.insert(id.to_string(), launcher);
            }
            None => unknown.push(id),
        }
    }
    if unknown.is_empty() {
        return Ok(launchers);
    }
    let direct_sessions = !matches!(state.config.deployment_mode, DeploymentMode::MultiTenant);
    let mut tx = state
        .db
        .begin_tenant_read_tx(org_id)
        .await
        .map_err(|error| unavailable(&error))?;
    let read = ah_local_db::session_launchers_on(tx.as_mut(), org_id, &unknown, direct_sessions)
        .await
        .map_err(|error| unavailable(&error))?;
    tx.commit().await.map_err(|error| unavailable(&error))?;
    // Only what a row records is kept: a session without one (the store's
    // cache-before-DB window) may still get its row, and its launcher.
    for (id, launcher) in &read {
        if let Some(topic) = topic_of(id) {
            topic.remember_launcher(org_id, launcher.clone());
        }
        crate::ended_cards::remember_launcher(db_scope, org_id, id, launcher.clone());
    }
    launchers.extend(read);
    let without_row: Vec<&str> =
        unknown.iter().copied().filter(|id| !launchers.contains_key(*id)).collect();
    if !without_row.is_empty() {
        let held = state
            .session_store
            .unpersisted_sessions_for_tenant(&without_row, org_id, allow_unscoped_sessions(state))
            .await
            .map_err(|error| {
                tracing::error!(org_id, error = %error, "failed to resolve session ownership");
                ServerError::Internal("Session ownership authorization is unavailable".to_string())
            })?;
        for session_id in held {
            launchers.insert(session_id, None);
        }
    }
    Ok(launchers)
}

/// HHP-M6: read the launchers of the seeded sessions `session_ids` once, in
/// one read per organization, and keep each on its topic, so the restart's
/// reconnect batch of event streams asks the pools for none
/// ([`session_launchers_in_org`]). A failed read only leaves them to be read
/// when a stream asks.
pub(crate) async fn remember_launchers(state: &AppState, session_ids: &[String]) {
    let Some(topics) = state.session_store.active_sessions() else {
        return;
    };
    let mut by_org: HashMap<String, Vec<&str>> = HashMap::new();
    for id in session_ids {
        if let Some(org_id) = topics.get(id).and_then(|topic| topic.meta().session.org_id.clone()) {
            by_org.entry(org_id).or_default().push(id.as_str());
        }
    }
    for (org_id, ids) in by_org {
        if let Err(error) = Box::pin(session_launchers_in_org(state, &org_id, &ids)).await {
            tracing::warn!(
                org_id,
                ?error,
                "reading the seeded sessions' launchers failed"
            );
        }
    }
}

/// Whether the caller (`extensions`' authenticated principal) is the user a
/// remote proxy of its organization bound `session_id`'s usage records to.
pub(crate) fn usage_bound_to_caller(
    state: &AppState,
    tenant_ctx: &TenantContext,
    extensions: &axum::http::Extensions,
    session_id: &str,
) -> bool {
    let user_id = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    state
        .proxy_usage
        .owner_of(tenant_ctx.org_id().as_str(), session_id)
        .is_some_and(|owner| owner.may_read(user_id.as_deref()))
}

/// Enforce the selected-team ownership contract before any session handler.
///
/// This lives at the HTTP boundary rather than in selected handlers so native
/// EventSource, terminal WebSocket upgrades, raw/download responses and future
/// `/sessions/:id/...` resources cannot accidentally bypass the same check.
pub(crate) async fn session_team_scope_middleware(
    State(state): State<std::sync::Arc<AppState>>,
    matched_path: Result<MatchedPath, MatchedPathRejection>,
    path_params: Result<RawPathParams, RawPathParamsRejection>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let matched_path = match matched_path {
        Ok(matched_path) => matched_path,
        Err(error) => {
            // A router fallback has no handler that can resolve a session id, so
            // it is safe to preserve Axum's canonical not-found response. If a
            // URI that looks like an ordinary session resource ever reaches a
            // real route without MatchedPath, fail closed instead of reviving
            // raw-path parsing as a fallback authorization mechanism.
            if req.uri().path().starts_with("/api/v1/sessions/") {
                tracing::error!(error = %error, "session route is missing Axum matched-path metadata");
                return ServerError::Internal(
                    "Session route authorization metadata is unavailable".to_string(),
                )
                .into_response();
            }
            return next.run(req).await;
        }
    };
    if !is_ordinary_session_route(matched_path.as_str()) {
        return next.run(req).await;
    }
    let path_params = match path_params {
        Ok(path_params) => path_params,
        // Match the downstream `Path` extractor's canonical 400 rejection for a
        // capture that cannot be decoded as UTF-8. No handler is allowed to see
        // a value the ownership gate could not decode.
        Err(error) => return error.into_response(),
    };
    let session_id = match decoded_session_route_id(matched_path.as_str(), &path_params) {
        Ok(Some(session_id)) => session_id.to_string(),
        Ok(None) => return next.run(req).await,
        Err(error) => return error.into_response(),
    };

    if let Some(token) =
        session_share_capability_token(req.method(), matched_path.as_str(), req.uri().query())
    {
        let grant_tenant =
            match crate::handlers::sharing::resolve_share_view_policy(&state, &session_id, &token)
                .await
            {
                Ok((grant_tenant, _policy)) => grant_tenant,
                Err(error) => return error.into_response(),
            };
        // Validate that the token's persisted owning tenant still owns the
        // addressed session before handing off. The handler repeats this check
        // while deriving its redaction policy, keeping the authorization valid
        // across any intervening state change.
        if let Err(error) = require_tenant_session_row(&state, &grant_tenant, &session_id).await {
            return error.into_response();
        }
        return next.run(req).await;
    }

    let Some(tenant_ctx) = req.extensions().get::<TenantContext>().cloned() else {
        return ServerError::Internal(
            "TenantContext is unavailable for session authorization".to_string(),
        )
        .into_response();
    };
    let Some(team_ctx) = req.extensions().get::<ah_local_db::TeamContext>().cloned() else {
        return ServerError::Internal(
            "TeamContext is unavailable for session authorization".to_string(),
        )
        .into_response();
    };
    if team_ctx.tenant() != &tenant_ctx {
        return ServerError::Internal(
            "TenantContext and TeamContext disagree during session authorization".to_string(),
        )
        .into_response();
    }
    let principal = req
        .extensions()
        .get::<AuthenticatedTenantPrincipal>()
        .cloned()
        .unwrap_or_default();
    let request_principal = req.extensions().get::<RequestPrincipal>().cloned().unwrap_or_default();
    // Session-Handles.md SH-AREQ7: the `{id}` was a reference naming more
    // than one session (`crate::session_handles::resolve_session_path_reference`
    // left it unresolved). Decided here, once the caller is authenticated,
    // among the candidates it may address, as the resolve route decides:
    // none is not found (under the reference as sent), one is that session,
    // several are `409` listing them.
    // Session-Handles.md SH-AREQ9: a `responsibility:<label>` `{id}` that
    // names no one session, answered only now that the caller is
    // authenticated.
    if let Some(refused) =
        req.extensions().get::<crate::session_handles::RefusedSessionPath>().cloned()
    {
        return crate::session_handles::responsibility_refusal_response(refused.0);
    }
    if let Some(ambiguous) =
        req.extensions().get::<crate::session_handles::AmbiguousSessionPath>().cloned()
    {
        let candidates = ambiguous.candidates.clone();
        let mut visible = match visible_candidates(
            &state,
            &team_ctx,
            &principal,
            &request_principal,
            candidates,
        )
        .await
        {
            Ok(visible) => visible,
            Err(error) => return error.into_response(),
        };
        return match visible.len() {
            0 => ServerError::SessionNotFound(ambiguous.reference).into_response(),
            1 => {
                let only = visible.remove(0).id;
                ambiguous.readdress(req, &only).await
            }
            _ => crate::session_handles::ambiguous_reference_response(visible),
        };
    }

    let authorized = match caller_may_address_session(
        &state,
        &team_ctx,
        &principal,
        &request_principal,
        &session_id,
    )
    .await
    {
        Ok(authorized) => authorized,
        Err(error) => return error.into_response(),
    };
    // LRC-AREQ1: the event stream of a session this hub holds NO row for,
    // which a remote proxy of the caller's organization bound to the caller
    // (the user who issued the device token its capture session runs on),
    // carries that proxy's usage records alone (`crate::proxy_usage`). Only
    // that route, and the handler is told it was admitted for them, so a row
    // appearing later is not served on it. A session with a row is never
    // admitted here: its ordinary team and ownership check above decides.
    let mut req = req;
    if !authorized && is_proxy_usage_route(matched_path.as_str()) {
        let bound_to_caller = state
            .proxy_usage
            .owner_of(tenant_ctx.org_id().as_str(), &session_id)
            .is_some_and(|owner| owner.may_read(principal.user_id.as_deref()));
        if bound_to_caller {
            match session_row_exists(&state, &tenant_ctx, &session_id).await {
                Ok(false) => {
                    req.extensions_mut().insert(ProxyUsageOnlyStream);
                    return next.run(req).await;
                }
                Ok(true) => {}
                Err(error) => return error.into_response(),
            }
        }
    }
    // NI-OD6: a recording upload of a session deleted here is answered
    // `410 Gone` (`session_deleted`), not the `404` an unknown session gets:
    // an origin daemon answers a `404` by registering the session again,
    // which is what would bring it back, and a `410` by stopping
    // (`crate::session_deletion::refuse_deleted`). Only for a session with no
    // row, which no team owns.
    if !authorized
        && (matched_path.as_str().ends_with("/recording/append")
            || matched_path.as_str().ends_with("/recording/finalize"))
    {
        if let Err(gone) = crate::session_deletion::refuse_deleted(&state, &session_id).await {
            return gone;
        }
    }
    // FES-AREQ9 (operator direction, 2026-11-27): on the workstation's daemon,
    // reading a session its fleet index does not list yet (the index lags its
    // servers) is let through to `get_session`, which asks each connected
    // server and still answers `404` when none holds it
    // (`fleet_sessions::unindexed_fleet_session`). Only that read: every other
    // route keeps refusing a session it cannot place.
    let authorized = authorized
        || (req.method() == axum::http::Method::GET
            && matched_path.as_str() == ORDINARY_SESSION_ROUTE
            && session_row_exists(&state, &tenant_ctx, &session_id).await.ok() == Some(false)
            && crate::handlers::fleet_sessions::upstream(&state).is_some());
    if !authorized {
        tracing::warn!(
            target: "ah_audit",
            event = "session_selected_team_mismatch",
            session_id,
            org_id = %tenant_ctx.org_id().as_str(),
            selected_team = team_ctx.team().map(|team| team.as_str()).unwrap_or("<org-level>"),
            "selected team does not own requested session"
        );
        // The context breakdown's `404` carries its code (API.md § Context
        // Breakdown): `session_not_found`, never told apart from a session the
        // caller may not read.
        if matched_path.as_str().ends_with(CONTEXT_BREAKDOWN_ROUTE) {
            return crate::handlers::context_breakdown::session_not_found().into_response();
        }
        // Fail as not-found so a caller cannot use team selection to enumerate
        // session ids belonging to another team in the same organization. A
        // handle or prefix the path resolver replaced by this id is named as
        // sent (SH-AREQ7): the id it resolved to is not the caller's to learn.
        let shown = req
            .extensions()
            .get::<crate::session_handles::SentSessionReference>()
            .map_or(session_id, |sent| sent.0.clone());
        return ServerError::SessionNotFound(shown).into_response();
    }

    next.run(req).await
}

fn snapshot_reference(snapshot: &SnapshotMetadata) -> SnapshotReference {
    SnapshotReference {
        kind: "snapshot".to_string(),
        id: snapshot.id.clone(),
        content_id: snapshot.content_id.clone(),
    }
}

/// Normalize a session's workspace record into the storage provider that
/// actually owns its timeline snapshots (Session-Analytics M2).
///
/// Session timeline snapshots are persisted through the AgentHarborFS
/// content-addressed store, so unknown / `in_place` / `none` providers
/// resolve to `agentharborfs`. Interpose is surfaced distinctly because its
/// snapshots are metadata-only and therefore not byte-reportable.
///
/// An AgentHarborFS workspace's record names the transport its branch was
/// made through in its provider metadata (`workspace.transport`;
/// `specs/CLI/README.md` § "Session Workspace Recording"), and that decides.
/// A record without it (one written before the key existed, or a REST
/// session whose `snapshotProvider` holds a working-copy mode such as
/// `overlay_interpose`) falls back to reading the provider string.
fn session_snapshot_provider_label(workspace: &WorkspaceInfo) -> String {
    if let Some(transport) = workspace
        .transport
        .as_deref()
        .map(str::trim)
        .filter(|transport| !transport.is_empty())
    {
        return if transport.eq_ignore_ascii_case("interpose") {
            "agentharborfs-interpose".to_string()
        } else {
            "agentharborfs".to_string()
        };
    }
    let provider = workspace.snapshot_provider.trim().to_ascii_lowercase();
    if provider.contains("interpose") {
        "agentharborfs-interpose".to_string()
    } else if provider.starts_with("zfs") {
        "zfs".to_string()
    } else if provider.starts_with("btrfs") {
        "btrfs".to_string()
    } else if provider.starts_with("git") {
        "git".to_string()
    } else {
        "agentharborfs".to_string()
    }
}

/// Classify a session timeline snapshot's disk figures for the reclamation
/// UI (Session-Analytics M2).
///
/// Timeline snapshots are content-addressed: the nominal (hashed) size is
/// known but not the exclusive/CoW-shared split, so recognized providers
/// report nominal-only. The interpose provider captures no content and is
/// therefore not reportable regardless of the nominal figure.
fn session_snapshot_reportability(provider: &str, nominal_bytes: u64) -> SnapshotReportability {
    let usage = SnapshotUsage {
        used_bytes: None,
        referenced_bytes: Some(nominal_bytes),
        captures_content: !provider.contains("interpose"),
        notes: None,
    };
    usage.reportability(Some(nominal_bytes))
}

/// Recompute the aggregated disk footprint for a set of timeline snapshots.
///
/// Reuses the trait-level accumulator so the REST tier and the provider
/// tier agree on the semantics of nominal vs reclaimable totals.
fn footprint_for_snapshots(snapshots: &[SessionFsSnapshot]) -> SessionSnapshotFootprint {
    let reports: Vec<SnapshotReportability> = snapshots
        .iter()
        .map(|snapshot| session_snapshot_reportability(&snapshot.provider, snapshot.nominal_bytes))
        .collect();
    let footprint = ah_fs_snapshots::SessionSnapshotFootprint::from_reportabilities(reports.iter());
    SessionSnapshotFootprint {
        snapshot_count: footprint.snapshot_count,
        total_nominal_bytes: footprint.total_nominal_bytes,
        total_reclaimable_bytes: footprint.total_reclaimable_bytes,
        reclaimable_reportable: footprint.reclaimable_reportable,
    }
}

/// Aggregate the snapshot disk footprint for a single session (Session-Analytics
/// M2 accounting), exposed so the M5 Analytics handler can total it across the
/// sessions in a project/global scope.
pub(crate) async fn session_snapshot_footprint(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<SessionSnapshotFootprint> {
    let data = build_timeline_data(state, tenant_ctx, session_id).await?;
    Ok(footprint_for_snapshots(&data.fs_snapshots))
}

fn child_workspace_path(parent_workspace: &str, child_session_id: &str) -> ServerResult<PathBuf> {
    let parent_workspace = PathBuf::from(parent_workspace);
    if !parent_workspace.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "parent session workspace '{}' is not absolute",
            parent_workspace.display()
        )));
    }

    let base = parent_workspace.parent().map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    Ok(base.join(".ah-session-branches").join(child_session_id))
}

struct MaterializedBranchSnapshotProvider {
    workspace_path: PathBuf,
}

impl FsSnapshotProvider for MaterializedBranchSnapshotProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }

    fn detect_capabilities(&self, _repo: &FsPath) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec!["materialized REST session branch workspace".to_string()],
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &FsPath,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        Ok(self.prepared_workspace(mode))
    }

    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        Ok(SnapshotRef {
            id: "materialized-rest-branch".to_string(),
            label: label.map(str::to_string),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        })
    }

    fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        Ok(self.workspace_path.clone())
    }

    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        Ok(self.prepared_workspace(mode))
    }

    fn list_snapshots(
        &self,
        _directory: &FsPath,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        Ok(Vec::new())
    }

    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        Ok(())
    }
}

impl MaterializedBranchSnapshotProvider {
    fn prepared_workspace(&self, mode: WorkingCopyMode) -> PreparedWorkspace {
        PreparedWorkspace {
            exec_path: self.workspace_path.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: format!("rest-branch:{}", self.workspace_path.display()),
        }
    }
}

/// The agent type a branched session's history is forked for: the canonical
/// agent type of `choice`'s software ([`CoreAgentType::from_software`]), when
/// the production forker has a session writer for it
/// (`ah_agents::register_production_session_writers`). Whether the child then
/// resumes or replays is the recovery capability registry's answer
/// (`ah_core::agent_restore_support`): `agy`, for one, has a writer for its
/// transcript and is restored by prompt replay.
pub(crate) fn native_fork_agent_type(choice: &AgentChoice) -> Option<CoreAgentType> {
    CoreAgentType::from_software(choice.agent.software)
        .filter(ah_agents::session_writer_registry::has_production_session_writer)
}

/// The native session the forker seeded for a branched session.
#[derive(Debug)]
pub(crate) struct SeededBranchSession {
    /// The written session file.
    pub(crate) session_file_path: PathBuf,
    /// How the child's agent context is restored.
    restore_method: ah_core::RestoreMethod,
    /// The warning a replay fallback raises.
    restore_warning: Option<String>,
    /// For a replay fallback, the prompt that replays the parent's user turns
    /// and then the injected message into the fresh child agent.
    replay_prompt: Option<String>,
    /// For a resume, the native session the child resumes, with the injected
    /// message as the turn it takes (`crate::branch_resume`).
    resume: Option<crate::branch_resume::BranchResume>,
}

/// Fork the parent's history into the child's workspace for the child's
/// agent (`specs/Agent-Time-Travel.md`, "Restarting the agent from a
/// SessionMoment").
///
/// An agent that resumes gets the history written as its native session and
/// is launched in resume mode over it, with the injected message as its
/// launch prompt (not a turn in the file, which it would not act on). An agent
/// that cannot resume, or one launched through an ACP adapter (whose launch
/// has no native resume arguments), is launched fresh with the parent's user
/// turns and then the injected message replayed as its prompt.
pub(crate) async fn seed_native_session_for_branch(
    parent: &InternalSession,
    child_agent: &AgentChoice,
    snapshot: &SnapshotMetadata,
    workspace_path: &FsPath,
    injected_message: &str,
) -> ServerResult<Option<SeededBranchSession>> {
    let Some(timeline) = parent.observed_timeline.as_ref() else {
        return Ok(None);
    };
    let Some(agent_type) = native_fork_agent_type(child_agent) else {
        return Ok(None);
    };

    let provider = Arc::new(MaterializedBranchSnapshotProvider {
        workspace_path: workspace_path.to_path_buf(),
    }) as Arc<dyn FsSnapshotProvider>;
    let forker = ah_agents::production_session_forker(provider);
    if !forker.has_writer(&agent_type) {
        return Ok(None);
    }

    let snapshot_ref = SnapshotRef {
        id: snapshot.id.clone(),
        label: snapshot.name.clone(),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };
    let forked = forker
        .fork_session(
            &snapshot_ref,
            timeline,
            timeline.len(),
            injected_message,
            agent_type,
        )
        .await
        .map_err(branch_seed_error)?;

    if forked.restore_method == ah_core::RestoreMethod::Resume
        && child_agent.acp_stdio_launch_command.is_some()
    {
        let warning = format!(
            "{} is launched through an ACP adapter, which cannot resume a restored native \
             session; falling back to prompt replay, which reconstructs the conversation context \
             only approximately",
            forked.launch_config.agent_type.display_name()
        );
        tracing::warn!("{warning}");
        let turns = ah_core::replay_turns(
            timeline,
            forked.fork_event_index,
            &[injected_message.to_string()],
        );
        return Ok(Some(SeededBranchSession {
            replay_prompt: Some(turns.join("\n\n")),
            session_file_path: forked.session_file_path,
            restore_method: ah_core::RestoreMethod::Replay,
            restore_warning: Some(warning),
            resume: None,
        }));
    }

    Ok(Some(SeededBranchSession {
        replay_prompt: forked.launch_config.replay_prompt(),
        resume: crate::branch_resume::BranchResume::from_launch_config(&forked.launch_config),
        session_file_path: forked.session_file_path,
        restore_method: forked.restore_method,
        restore_warning: forked.restore_warning,
    }))
}

/// The response for a branch whose native session could not be seeded.
///
/// A fork writer that has no agent version to stamp (the parent recorded
/// none, and the child's agent is not installed or does not report one:
/// `ah_core::Error::AgentVersionUnknown`) is a predictable condition of this
/// server, cleared by installing the agent, so it is a 503 that says so
/// rather than an opaque internal error. The REST executor's recordings carry
/// the version the launched agent reported, so a branch ends here only when
/// that was unknown (an agent launched through an ACP command, or one that
/// did not answer `--version`) and the child's agent is not installed.
fn branch_seed_error(err: ah_core::ForkError) -> ServerError {
    match err {
        ah_core::ForkError::SessionWriter(ah_core::Error::AgentVersionUnknown { message }) => {
            ServerError::ServiceUnavailable(format!(
                "cannot branch this session on this server: {message}. Install the agent on \
                 the server and retry."
            ))
        }
        err => ServerError::Internal(format!(
            "failed to seed native session files for branched session: {err}"
        )),
    }
}

/// What a branch has created for its child before the child's session row
/// exists, removed again when the branch is refused or fails before that row
/// is written.
///
/// Both are the child's alone: the workspace is the child's own
/// materialised copy (`child_workspace_path`, named by the child's fresh,
/// server-generated id) and the branch is the AgentHarborFS branch created
/// for the child. The snapshot the copy was materialised from belongs to the
/// parent's timeline and is never touched.
///
/// The rollback runs on drop unless [`Self::keep`] was called, so every way
/// out of the handler before the row is written is covered — an early return
/// and a request whose future is dropped (the client went away) alike.
struct BranchCreationRollback {
    snapshots: Arc<dyn crate::agentharborfs_snapshots::AgentHarborFsSnapshotManager>,
    workspace_path: PathBuf,
    branch_id: Option<String>,
    armed: bool,
}

impl BranchCreationRollback {
    fn new(
        snapshots: Arc<dyn crate::agentharborfs_snapshots::AgentHarborFsSnapshotManager>,
        workspace_path: PathBuf,
    ) -> Self {
        Self {
            snapshots,
            workspace_path,
            branch_id: None,
            armed: true,
        }
    }

    /// The child's session row exists: its workspace and branch are released
    /// with the session from here on, not rolled back.
    fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for BranchCreationRollback {
    /// Remove the child's branch record, then its workspace copy. A failure
    /// is logged, not returned: the caller is already reporting the error
    /// that made the branch fail.
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(branch_id) = self.branch_id.as_deref() {
            if let Err(err) = self.snapshots.delete_branch(branch_id) {
                tracing::warn!(
                    branch_id,
                    error = %err,
                    "failed to remove the AgentHarborFS branch of a refused session branch"
                );
            }
        }
        // `remove_dir_all` removes a symlink inside the copy, never what it
        // points at.
        match std::fs::remove_dir_all(&self.workspace_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                workspace = %self.workspace_path.display(),
                error = %err,
                "failed to remove the workspace copy of a refused session branch"
            ),
        }
    }
}

fn seek_workspace_path(
    session: &Session,
    snapshot_id: &str,
    state: &AppState,
) -> ServerResult<PathBuf> {
    let safe_snapshot_id = safe_agentharborfs_snapshot_relative_path(snapshot_id)?;
    if let Some(recordings_dir) = state.config.recordings_dir.as_ref() {
        return Ok(recordings_dir.join(&session.id).join("seek").join(safe_snapshot_id));
    }

    let workspace = PathBuf::from(&session.workspace.mount_path);
    if !workspace.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "session workspace '{}' is not absolute",
            workspace.display()
        )));
    }
    let base = workspace.parent().map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    Ok(base.join(".ah-session-seek").join(&session.id).join(safe_snapshot_id))
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineSnapshotMetadata {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    moment_id: Option<String>,
    #[serde(default)]
    event_index: Option<usize>,
    #[serde(default)]
    event_timestamp: Option<u64>,
    #[serde(default)]
    snapshot_id: Option<String>,
    #[serde(default)]
    content_id: Option<String>,
    #[serde(rename = "type", default)]
    type_: Option<String>,
    /// A hosted session's snapshot is taken on its executor and held there;
    /// this record is the server's registry entry for it
    /// ([`EXECUTOR_SNAPSHOT_PROVIDER`]). Absent for a snapshot of this
    /// server's own snapshot service, so a local record is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executor: Option<ExecutorHeldSnapshot>,
}

/// The `fs_snapshots.provider` of a snapshot held by a hosted session's
/// executor (`specs/Hosted-Tenant-Isolation.md` §"The server's own
/// filesystem"): the record is the registry entry, the content is on the
/// executor.
pub(crate) const EXECUTOR_SNAPSHOT_PROVIDER: &str = "agentharborfs-executor";

/// Where an executor-held snapshot is, and what its executor said about it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutorHeldSnapshot {
    executor_id: String,
    snapshot: SnapshotMetadata,
}

/// A hosted snapshot located through its registry entry: the workspace, on
/// its executor, of the session it was taken for.
pub(crate) struct LocatedExecutorSnapshot {
    pub(crate) workspace: crate::hosted_workspace::HostedWorkspace,
}

/// Find the executor-held snapshot `snapshot_id` of `tenant_ctx`'s
/// organization; `None` when it has no such registry entry (another
/// organization's snapshot included, which the signed read cannot see).
pub(crate) async fn locate_executor_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
) -> ServerResult<Option<LocatedExecutorSnapshot>> {
    let record = FsSnapshotStore::new(state.db.as_ref(), tenant_ctx)
        .find_by_ref(EXECUTOR_SNAPSHOT_PROVIDER, snapshot_id)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to look up a snapshot: {err}")))?;
    let Some(record) = record else {
        return Ok(None);
    };
    // The session is authorized like every session route: a team-owned
    // session needs the caller's team.
    let internal_session = require_tenant_session(state, tenant_ctx, &record.session_id).await?;
    let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
        state,
        tenant_ctx,
        &record.session_id,
        &internal_session.session.workspace.mount_path,
    )
    .await?;
    Ok(Some(LocatedExecutorSnapshot { workspace }))
}

/// The executor-held snapshot `snapshot_id` of `tenant_ctx`'s organization,
/// from its registry entry, with the session it was taken for; `None` when
/// the organization has no such entry. The session is authorized like every
/// session route, so a session the caller may not address is refused as it
/// would be there. Nothing is asked of the executor.
pub(crate) async fn executor_held_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
) -> ServerResult<Option<(String, SnapshotMetadata)>> {
    let record = FsSnapshotStore::new(state.db.as_ref(), tenant_ctx)
        .find_by_ref(EXECUTOR_SNAPSHOT_PROVIDER, snapshot_id)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to look up a snapshot: {err}")))?;
    let Some(record) = record else {
        return Ok(None);
    };
    require_tenant_session_row(state, tenant_ctx, &record.session_id).await?;
    Ok(parse_timeline_metadata(&record)
        .executor
        .map(|held| (record.session_id, held.snapshot)))
}

/// Every executor-held snapshot of `tenant_ctx`'s organization the caller may
/// address, from the registry (`GET /api/v1/snapshots` in a hosted
/// deployment), filtered by session and branch as the server's own are.
pub(crate) async fn list_executor_held_snapshots(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: Option<&str>,
    branch_id: Option<&str>,
) -> ServerResult<Vec<SnapshotMetadata>> {
    let records = FsSnapshotStore::new(state.db.as_ref(), tenant_ctx)
        .list_by_provider(EXECUTOR_SNAPSHOT_PROVIDER)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to list snapshots: {err}")))?;
    let mut addressable: HashMap<String, bool> = HashMap::new();
    let mut seen = HashSet::new();
    let mut snapshots = Vec::new();
    for record in records {
        if session_id.is_some_and(|session_id| session_id != record.session_id) {
            continue;
        }
        let Some(held) = parse_timeline_metadata(&record).executor else {
            continue;
        };
        if branch_id.is_some_and(|branch_id| held.snapshot.branch_id.as_deref() != Some(branch_id))
            || !seen.insert(held.snapshot.id.clone())
        {
            continue;
        }
        let may_address = match addressable.get(&record.session_id) {
            Some(may_address) => *may_address,
            None => {
                let may_address =
                    match require_tenant_session_row(state, tenant_ctx, &record.session_id).await {
                        Ok(_) => true,
                        Err(ServerError::SessionNotFound(_) | ServerError::NotFound(_)) => false,
                        Err(err) => return Err(err),
                    };
                addressable.insert(record.session_id.clone(), may_address);
                may_address
            }
        };
        if may_address {
            snapshots.push(held.snapshot);
        }
    }
    Ok(snapshots)
}

/// `GET /api/v1/snapshots/{id}/diff` of two executor-held snapshots, computed
/// by their executor; `None` when `snapshot_id` is not executor-held. Both must
/// be the same session's: that executor holds both.
pub(crate) async fn diff_executor_held_snapshots(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
    against: &str,
) -> ServerResult<Option<SnapshotDiffResponse>> {
    let Some((session_id, _)) = executor_held_snapshot(state, tenant_ctx, snapshot_id).await?
    else {
        return Ok(None);
    };
    match executor_held_snapshot(state, tenant_ctx, against).await? {
        Some((against_session, _)) if against_session == session_id => {}
        _ => {
            return Err(ServerError::BadRequest(format!(
                "snapshot '{against}' is not a snapshot of session '{session_id}', whose \
                 executor holds snapshot '{snapshot_id}': a hosted diff compares two snapshots \
                 of one session"
            )));
        }
    }
    let Some(located) = locate_executor_snapshot(state, tenant_ctx, snapshot_id).await? else {
        return Ok(None);
    };
    located
        .workspace
        .call_json(ah_executor_control_proto::WorkspaceOp::SnapshotDiff {
            snapshot_id: snapshot_id.to_string(),
            against: against.to_string(),
        })
        .await
        .map(Some)
}

/// Delete the executor-held snapshot `snapshot_id` on its executor, then its
/// registry entry; `None` when it is not executor-held. An executor that is
/// not connected is `503`, and the entry is kept.
pub(crate) async fn delete_executor_held_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
) -> ServerResult<Option<DeleteSnapshotResponse>> {
    let Some(located) = locate_executor_snapshot(state, tenant_ctx, snapshot_id).await? else {
        return Ok(None);
    };
    let deleted: DeleteSnapshotResponse = located
        .workspace
        .call_json(ah_executor_control_proto::WorkspaceOp::SnapshotDelete {
            snapshot_id: snapshot_id.to_string(),
        })
        .await?;
    FsSnapshotStore::new(state.db.as_ref(), tenant_ctx)
        .delete_by_ref(EXECUTOR_SNAPSHOT_PROVIDER, snapshot_id)
        .await
        .map_err(|err| {
            ServerError::Internal(format!(
                "snapshot '{snapshot_id}' was deleted on its executor but its registry entry \
                 could not be removed: {err}"
            ))
        })?;
    Ok(Some(deleted))
}

/// Take a timeline snapshot of `internal_session`'s workspace: on this
/// server's snapshot service, or, in a hosted deployment, on the session's
/// executor (whose id is returned with it).
async fn take_session_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    internal_session: &InternalSession,
    branch_id: Option<String>,
    name: String,
) -> ServerResult<(SnapshotMetadata, Option<String>)> {
    let session = &internal_session.session;
    if crate::hosted_workspace::served_by_executors(state) {
        let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
            state,
            tenant_ctx,
            &session.id,
            &session.workspace.mount_path,
        )
        .await?;
        let snapshot: SnapshotMetadata = workspace
            .call_json(ah_executor_control_proto::WorkspaceOp::SnapshotCreate { name: Some(name) })
            .await?;
        return Ok((snapshot, Some(workspace.executor_id().to_string())));
    }
    let snapshot = state.agentharborfs_snapshots.create_snapshot(CreateAgentHarborFsSnapshot {
        workspace_path: session.workspace.mount_path.clone(),
        session_id: Some(session.id.clone()),
        branch_id,
        name: Some(name),
        org_id: Some(tenant_id_string(tenant_ctx)),
    })?;
    Ok((snapshot, None))
}

/// `POST /api/v1/snapshots` in its `sessionId` form, for a hosted session:
/// snapshot the session's workspace on its executor and record the registry
/// entry, as a session's `fs-snapshots` route does.
pub(crate) async fn create_hosted_session_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    name: Option<String>,
) -> ServerResult<SnapshotMetadata> {
    let internal_session = require_tenant_session(state, tenant_ctx, session_id).await?;
    let label = name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("Snapshot {}", Utc::now().format("%H:%M:%S")));
    let (snapshot, executor_id) =
        take_session_snapshot(state, tenant_ctx, &internal_session, None, label.clone()).await?;
    let (event_index, event_timestamp) = event_anchor_for_session(state, session_id).await;
    persist_timeline_snapshot_record(
        state,
        tenant_ctx,
        session_id,
        &snapshot,
        TimelineSnapshotMetadata {
            kind: Some("snapshot".to_string()),
            label: Some(label),
            description: None,
            moment_id: snapshot.name.clone(),
            event_index,
            event_timestamp,
            snapshot_id: Some(snapshot.id.clone()),
            content_id: Some(snapshot.content_id.clone()),
            type_: Some("snapshot".to_string()),
            executor: None,
        },
        executor_id.as_deref(),
    )
    .await?;
    Ok(snapshot)
}

/// The snapshots an executor holds for a hosted session, from their registry
/// entries.
fn executor_snapshots_from_records(records: &[FsSnapshotRecord]) -> Vec<SnapshotMetadata> {
    records
        .iter()
        .filter(|record| record.provider == EXECUTOR_SNAPSHOT_PROVIDER)
        .filter_map(|record| parse_timeline_metadata(record).executor)
        .map(|held| held.snapshot)
        .collect()
}

#[derive(Debug, Clone)]
struct TimelineData {
    session: Session,
    events: Vec<SessionEvent>,
    snapshots: Vec<SnapshotMetadata>,
    fs_snapshots: Vec<SessionFsSnapshot>,
    moments: Vec<SessionMoment>,
    base_time: DateTime<Utc>,
    duration_sec: f64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LoadedSessionEvents {
    pub(crate) events: Vec<SessionEvent>,
    /// How many of `events` the session store holds (SQL and cache); the
    /// rest are its recording's own (uploads the store does not number).
    pub(crate) store_event_count: usize,
    pub(crate) ahr_event_count: usize,
    pub(crate) ahr_events_path: Option<PathBuf>,
}

fn parse_timeline_metadata(record: &FsSnapshotRecord) -> TimelineSnapshotMetadata {
    record
        .metadata
        .as_deref()
        .and_then(|metadata| serde_json::from_str(metadata).ok())
        .unwrap_or_default()
}

fn timeline_metadata_keyed_by_ref(
    records: &[FsSnapshotRecord],
) -> HashMap<String, TimelineSnapshotMetadata> {
    let mut metadata = HashMap::new();
    for record in records {
        let parsed = parse_timeline_metadata(record);
        if let Some(ref_id) = record.ref_.as_deref() {
            metadata.insert(ref_id.to_string(), parsed.clone());
        }
        if let Some(snapshot_id) = parsed.snapshot_id.as_deref() {
            metadata.insert(snapshot_id.to_string(), parsed.clone());
        }
        if let Some(content_id) = parsed.content_id.as_deref() {
            metadata.insert(content_id.to_string(), parsed);
        }
    }
    metadata
}

fn relative_seconds(base_time: DateTime<Utc>, time: DateTime<Utc>) -> f64 {
    let millis = (time - base_time).num_milliseconds().max(0);
    millis as f64 / 1000.0
}

fn choose_base_time(
    session: &InternalSession,
    events: &[SessionEvent],
    snapshots: &[SnapshotMetadata],
) -> DateTime<Utc> {
    let mut candidates = vec![session.created_at()];
    if let Some(started_at) = session.session.started_at {
        candidates.push(started_at);
    }
    if let Some(first_event_time) = events.iter().filter_map(session_event_datetime).min() {
        candidates.push(first_event_time);
    }
    if let Some(first_snapshot_time) = snapshots.iter().map(|snapshot| snapshot.created_at).min() {
        candidates.push(first_snapshot_time);
    }
    candidates.into_iter().min().unwrap_or_else(Utc::now)
}

fn event_kind(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Status(_) => "status",
        SessionEvent::Log(_) => "log",
        SessionEvent::Error(_) => "error",
        SessionEvent::Thought(_) => "thought",
        SessionEvent::ToolUse(_) => "tool_use",
        SessionEvent::ToolResult(_) => "tool_result",
        SessionEvent::FileEdit(_) => "file_edit",
        SessionEvent::FileRead(_) => "file_read",
        SessionEvent::Diff(_) => "diff",
        SessionEvent::UserInput(_) => "user_input",
        SessionEvent::Plan(_) => "plan",
        SessionEvent::TurnComplete(_) => "turn_complete",
        SessionEvent::Workspace(_) => "workspace",
        SessionEvent::SubAgent(_) => "sub_agent",
        SessionEvent::Delegation(_) => "delegation",
        SessionEvent::Orchestration(_) => "orchestration",
        SessionEvent::LlmRequest(_) => "llm_request",
        SessionEvent::ContextFiles(_) => "context_files",
        SessionEvent::FleetFence(_) => "fleet_fence",
        SessionEvent::FleetHost(_) => "fleet_host",
        SessionEvent::SessionStarted(_) => "session_started",
        SessionEvent::SessionAwaitingInput(_) => "session_awaiting_input",
        SessionEvent::SessionResumed(_) => "session_resumed",
        SessionEvent::SessionEnded(_) => "session_ended",
        SessionEvent::ProxyCredentialRotated(_) => "proxy_credential_rotated",
        SessionEvent::ProxyRateLimitAbsorbed(_) => "proxy_rate_limit_absorbed",
        SessionEvent::SpendWarning(_) => "spend_warning",
        SessionEvent::BudgetCircuitBreakerTripped(_) => "budget_circuit_breaker_tripped",
        SessionEvent::BudgetOverrideApproved(_) => "budget_override_approved",
        SessionEvent::BudgetConstraintExpired(_) => "budget_constraint_expired",
        SessionEvent::DispatcherRestarted(_) => "dispatcher_restarted",
        SessionEvent::AntiHaltingResumeConfirmed(_) => "anti_halting_resume_confirmed",
        SessionEvent::SessionLeadershipMigrated(_) => "session_leadership_migrated",
        SessionEvent::AgentQuestion(_) => "agent_question",
        SessionEvent::Participant(_) => "participant",
        SessionEvent::ContextInjection(_) => "context_injection",
        SessionEvent::LoginRequired(_) => "login_required",
        SessionEvent::ApprovalRequired(_) => "approval_required",
        SessionEvent::LinkSpans(_) => "link_spans",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "session_waiting_for_rate_limit_reset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "session_rate_limit_wait_completed",
        SessionEvent::SessionAccountSwitched(_) => "session_account_switched",
        SessionEvent::PriorityChanged(_) => "priority_changed",
        SessionEvent::LlmTraffic(_) => "llm_traffic",
        SessionEvent::LlmTrafficCapReached(_) => "llm_traffic_cap_reached",
        SessionEvent::ProxySilence(_) => "proxy_silence",
        SessionEvent::InvestigationVerdict(_) => "investigation_verdict",
        SessionEvent::SessionActivityObservation(_) => "session_activity_observation",
        SessionEvent::SessionAwaitingInputKind(_) => "session_awaiting_input_kind",
        SessionEvent::ProxyRateLimitAbsorbedReason(_) => "proxy_rate_limit_absorbed_reason",
        SessionEvent::SessionResumedKind(_) => "session_resumed_kind",
        SessionEvent::SessionGitCommitAttributed(_) => "session_git_commit_attributed",
        SessionEvent::SessionPullRequestAttributed(_) => "session_pull_request_attributed",
        SessionEvent::SessionRepoInventorySample(_) => "session_repo_inventory_sample",
        SessionEvent::SessionDeepResearchCompleted(_) => "session_deep_research_completed",
        SessionEvent::SessionGitCommitPatchId(_) => "session_git_commit_patch_id",
        SessionEvent::SessionGitCommitMessageDigest(_) => "session_git_commit_message_digest",
        SessionEvent::SessionPullRequestMergeObserved(_) => "session_pull_request_merge_observed",
        SessionEvent::SessionPullRequestBaseBranch(_) => "session_pull_request_base_branch",
        SessionEvent::AgentCacheReport(_) => "agent_cache_report",
        SessionEvent::LlmUsage(_) => "llm_usage",
        SessionEvent::AgentSessionReport(_) => "agent_session_report",
        SessionEvent::LlmUsageTiming(_) => "llm_usage_timing",
        SessionEvent::PreventedHalts(_) => "prevented_halts",
        SessionEvent::RunnerReport(_) => "runner_report",
        SessionEvent::ProxyOverloadHold(_) => "proxy_overload_hold",
        SessionEvent::OverloadResume(_) => "overload_resume",
        SessionEvent::SessionAccountHandoff(_) => "session_account_handoff",
        SessionEvent::CommandHandedToPerson(_) => "command_handed_to_person",
        SessionEvent::CommandReturned(_) => "command_returned",
        SessionEvent::SessionSupervision(_) => "session_supervision",
        SessionEvent::AntiHalting(_) => "anti_halting",
    }
}

fn event_label(event: &SessionEvent) -> String {
    match event {
        SessionEvent::Status(event) => format!("Status: {}", event.status),
        SessionEvent::Log(event) => {
            let message = String::from_utf8_lossy(&event.message);
            let trimmed = message.trim();
            if trimmed.is_empty() {
                "Log entry".to_string()
            } else {
                trimmed.chars().take(80).collect()
            }
        }
        SessionEvent::Error(event) => {
            let message = String::from_utf8_lossy(&event.message);
            format!(
                "Error: {}",
                message.trim().chars().take(80).collect::<String>()
            )
        }
        SessionEvent::Thought(_) => "Agent reasoning".to_string(),
        SessionEvent::ToolUse(event) => {
            let tool = String::from_utf8_lossy(&event.tool_name);
            format!("Tool started: {tool}")
        }
        SessionEvent::ToolResult(event) => {
            let tool = String::from_utf8_lossy(&event.tool_name);
            format!("Tool finished: {tool}")
        }
        SessionEvent::FileEdit(event) => {
            let path = String::from_utf8_lossy(&event.file_path);
            format!("Edited {path}")
        }
        SessionEvent::FileRead(event) => {
            let path = String::from_utf8_lossy(&event.file_path);
            format!("Read {path}")
        }
        SessionEvent::Diff(_) => "Filesystem diff captured".to_string(),
        SessionEvent::UserInput(event) => {
            let input = String::from_utf8_lossy(&event.content);
            format!(
                "User input: {}",
                input.trim().chars().take(64).collect::<String>()
            )
        }
        SessionEvent::Plan(_) => "Plan updated".to_string(),
        SessionEvent::TurnComplete(event) => {
            let reason = String::from_utf8_lossy(&event.stop_reason);
            format!("Turn complete: {reason}")
        }
        SessionEvent::Workspace(event) => format!("Workspace {:?}", event.status),
        SessionEvent::SubAgent(event) => {
            let sub_agent = String::from_utf8_lossy(&event.sub_agent_id);
            format!("Sub-agent {sub_agent}")
        }
        SessionEvent::Delegation(event) => {
            let kind = String::from_utf8_lossy(&event.kind);
            format!("Delegation {kind}")
        }
        SessionEvent::Orchestration(event) => {
            let kind = String::from_utf8_lossy(&event.kind);
            format!("Orchestration {kind}")
        }
        SessionEvent::LlmRequest(event) => {
            let model = String::from_utf8_lossy(&event.model);
            format!("LLM request {model}")
        }
        SessionEvent::ContextFiles(event) => {
            let kind = String::from_utf8_lossy(&event.kind);
            format!("Context files {kind}")
        }
        SessionEvent::FleetFence(event) => {
            let kind = String::from_utf8_lossy(&event.kind);
            format!("Fleet fence {kind}")
        }
        SessionEvent::FleetHost(event) => {
            let kind = String::from_utf8_lossy(&event.kind);
            let host = String::from_utf8_lossy(&event.host);
            format!("Fleet host {host} {kind}")
        }
        SessionEvent::SessionStarted(_) => "Session started".to_string(),
        SessionEvent::SessionAwaitingInput(event) => {
            let request = String::from_utf8_lossy(&event.request);
            format!("Session awaiting input: {request}")
        }
        SessionEvent::SessionResumed(event) => {
            format!("Session resumed by {:?}", event.deliverer)
        }
        SessionEvent::SessionEnded(event) => {
            format!("Session ended: {:?}", event.outcome)
        }
        SessionEvent::ProxyCredentialRotated(event) => {
            let account = String::from_utf8_lossy(&event.account_rotated_to);
            format!("Proxy rotated credentials to {account}")
        }
        SessionEvent::ProxyRateLimitAbsorbed(event) => {
            format!("Proxy absorbed rate limit ({} attempts)", event.attempts)
        }
        SessionEvent::SpendWarning(event) => format!(
            "Spend warning: {} {} at {}% of limit {}",
            String::from_utf8_lossy(&event.scope),
            String::from_utf8_lossy(&event.window),
            event.soft_warn_percent,
            event.limit
        ),
        SessionEvent::BudgetCircuitBreakerTripped(event) => format!(
            "Paused by budget: {} {} limit {} reached (spent {})",
            String::from_utf8_lossy(&event.scope),
            String::from_utf8_lossy(&event.window),
            event.limit,
            event.spent
        ),
        SessionEvent::BudgetOverrideApproved(event) => format!(
            "Budget approved: {} {} +{} (new limit {})",
            String::from_utf8_lossy(&event.scope),
            String::from_utf8_lossy(&event.window),
            event.delta,
            event.new_limit
        ),
        SessionEvent::BudgetConstraintExpired(event) => format!(
            "Budget hold cleared: {} {} {} no longer blocks",
            String::from_utf8_lossy(&event.scope),
            String::from_utf8_lossy(&event.window),
            String::from_utf8_lossy(&event.unit)
        ),
        SessionEvent::DispatcherRestarted(event) => {
            format!("Dispatcher restarted (seq {})", event.restart_seq)
        }
        SessionEvent::AntiHaltingResumeConfirmed(event) => {
            let stall = String::from_utf8_lossy(&event.stall_type);
            format!("Anti-halting resume confirmed ({stall})")
        }
        SessionEvent::SessionLeadershipMigrated(event) => {
            let source = String::from_utf8_lossy(&event.source_executor);
            let target = String::from_utf8_lossy(&event.target_executor);
            let target_os = String::from_utf8_lossy(&event.target_os);
            format!("Session leadership migrated: {source} -> {target} ({target_os})")
        }
        SessionEvent::AgentQuestion(event) => {
            let prompt = String::from_utf8_lossy(&event.prompt);
            format!(
                "Agent question: {}",
                prompt.trim().chars().take(80).collect::<String>()
            )
        }
        SessionEvent::Participant(event) => {
            format!(
                "Participant {} ({:?}): {:?}",
                String::from_utf8_lossy(&event.display_name),
                event.kind,
                event.transition
            )
        }
        SessionEvent::ContextInjection(event) => {
            format!("Context injection ({:?})", event.tag)
        }
        SessionEvent::LoginRequired(event) => {
            let provider = String::from_utf8_lossy(&event.provider);
            format!("Login required: sign in to {}", provider.trim())
        }
        SessionEvent::ApprovalRequired(event) => {
            let summary = String::from_utf8_lossy(&event.summary);
            format!("Approval required: {}", summary.trim())
        }
        SessionEvent::LinkSpans(event) => {
            format!("Link spans: {} span(s)", event.spans.len())
        }
        SessionEvent::SessionWaitingForRateLimitReset(event) => {
            let account = String::from_utf8_lossy(&event.account);
            format!(
                "Waiting out a rate limit on {account} ({} s)",
                event.wait_seconds
            )
        }
        SessionEvent::SessionRateLimitWaitCompleted(event) => {
            let account = String::from_utf8_lossy(&event.account);
            let outcome = String::from_utf8_lossy(&event.outcome);
            format!("Rate-limit wait on {account} completed ({outcome})")
        }
        SessionEvent::SessionAccountSwitched(event) => {
            let to = String::from_utf8_lossy(&event.to_account);
            let reason = String::from_utf8_lossy(&event.reason);
            format!("Account switched to {to} ({reason})")
        }
        SessionEvent::PriorityChanged(event) => {
            format!("Priority changed: {} -> {}", event.from, event.to)
        }
        SessionEvent::LlmTraffic(event) => format!(
            "LLM traffic: {} {} chunk {}/{}",
            String::from_utf8_lossy(&event.exchange_id),
            String::from_utf8_lossy(&event.part),
            event.chunk_index + 1,
            event.chunk_count
        ),
        SessionEvent::LlmTrafficCapReached(event) => format!(
            "LLM traffic capture stopped at its cap ({} of {} bytes)",
            event.captured_bytes, event.max_bytes
        ),
        SessionEvent::ProxySilence(event) => format!(
            "Session silence {}: {} after {} ms",
            String::from_utf8_lossy(&event.state),
            String::from_utf8_lossy(&event.class),
            event.silent_ms
        ),
        SessionEvent::SessionActivityObservation(event) => format!(
            "{}: {}",
            String::from_utf8_lossy(&event.name),
            String::from_utf8_lossy(&event.payload)
        ),
        SessionEvent::SessionAwaitingInputKind(event) => {
            format!("Session awaiting input kind: {:?}", event.kind)
        }
        SessionEvent::ProxyRateLimitAbsorbedReason(event) => {
            format!("Proxy absorbed rate limit (reason: {:?})", event.reason)
        }
        SessionEvent::SessionResumedKind(event) => {
            format!("Session resumed after wait kind: {:?}", event.kind)
        }
        // Badge attribution labels carry counts only: never a repository
        // name, a commit message or a fingerprint.
        SessionEvent::SessionGitCommitAttributed(event) => format!(
            "Commit attributed: +{} / -{} lines",
            event.lines_added, event.lines_removed
        ),
        SessionEvent::SessionGitCommitPatchId(event) => format!(
            "Commit patch id: {}",
            String::from_utf8_lossy(&event.commit_sha)
        ),
        SessionEvent::SessionGitCommitMessageDigest(event) => format!(
            "Commit message digest: {}",
            String::from_utf8_lossy(&event.commit_sha)
        ),
        SessionEvent::AgentCacheReport(event) => match (event.warm, event.expires_at) {
            (true, Some(expires_at)) => format!("Agent cache report: warm until {expires_at}"),
            _ => "Agent cache report: cold".to_string(),
        },
        SessionEvent::AgentSessionReport(event) => format!(
            "Agent session report: {} {}",
            String::from_utf8_lossy(&event.agent),
            String::from_utf8_lossy(&event.native_session_id)
        ),
        SessionEvent::LlmUsageTiming(event) => format!(
            "Usage timing: {}",
            String::from_utf8_lossy(&event.request_id)
        ),
        // The derived prevented-halts level the hub publishes (PHM-AREQ1).
        SessionEvent::PreventedHalts(event) => {
            format!("Prevented halts: {}", event.count)
        }
        // A runner's report to its daemon (Agent Session Supervision §3.3) is
        // never served; its content (PIDs, a cgroup path) is not shown.
        SessionEvent::RunnerReport(_) => "Runner report".to_string(),
        SessionEvent::ProxyOverloadHold(event) => format!(
            "Provider overload {}{}: {} hand-offs, held {} ms",
            String::from_utf8_lossy(&event.phase),
            if event.outcome.is_empty() {
                String::new()
            } else {
                format!(" ({})", String::from_utf8_lossy(&event.outcome))
            },
            event.handoffs,
            event.held_ms
        ),
        SessionEvent::OverloadResume(event) => format!(
            "Overload resume {}: {}",
            String::from_utf8_lossy(&event.state),
            String::from_utf8_lossy(&event.reason)
        ),
        SessionEvent::AntiHalting(event) => format!("Anti-halting: {}", event.display_summary()),
        SessionEvent::SessionSupervision(event) => {
            format!("Supervision: {}", String::from_utf8_lossy(&event.phase))
        }
        SessionEvent::SessionAccountHandoff(_) => "Account handoff".to_string(),
        SessionEvent::CommandHandedToPerson(event) => format!(
            "Command {} handed to a person: {}",
            String::from_utf8_lossy(&event.command.id),
            String::from_utf8_lossy(&event.command.reason)
        ),
        SessionEvent::CommandReturned(event) => format!(
            "Command {} returned: {}",
            String::from_utf8_lossy(&event.command_id),
            match event.outcome {
                ah_rest_api_contract::CommandReturnOutcome::Exited => "exited",
                ah_rest_api_contract::CommandReturnOutcome::HandedBack => "handed back",
                ah_rest_api_contract::CommandReturnOutcome::Killed => "killed",
            }
        ),
        SessionEvent::LlmUsage(event) => format!(
            "LLM usage: {} {} ({})",
            String::from_utf8_lossy(&event.model),
            String::from_utf8_lossy(&event.role),
            event.request_id_str()
        ),
        SessionEvent::SessionPullRequestAttributed(event) => format!(
            "Pull request attributed: {} #{} {}",
            event.forge_kind.as_str(),
            event.pr_number,
            event.state.as_str()
        ),
        SessionEvent::SessionPullRequestMergeObserved(event) => format!(
            "Pull request merge observed: {} #{} ({})",
            event.forge_kind.as_str(),
            event.pr_number,
            event.evidence.as_str()
        ),
        // The branch name is private badge data (like the fingerprints the
        // other badge labels leave out), so the label does not show it.
        SessionEvent::SessionPullRequestBaseBranch(event) => format!(
            "Pull request base branch recorded: {} #{}",
            event.forge_kind.as_str(),
            event.pr_number
        ),
        SessionEvent::SessionRepoInventorySample(event) => format!(
            "Repository inventory: {} code lines, {} doc lines, {}",
            event.tracked_code_loc,
            event.tracked_doc_loc,
            event.test_count_label()
        ),
        SessionEvent::SessionDeepResearchCompleted(event) => {
            format!("Deep research brief completed: {}", event.provider.as_str())
        }
        SessionEvent::InvestigationVerdict(event) => format!(
            "Silence investigation: {}{}",
            String::from_utf8_lossy(&event.verdict),
            match String::from_utf8_lossy(&event.mechanism) {
                mechanism if mechanism.is_empty() => String::new(),
                mechanism => format!(":{mechanism}"),
            }
        ),
    }
}

fn event_timeline_description(event: &SessionEvent) -> Option<String> {
    match event {
        SessionEvent::Log(event) => {
            let message = String::from_utf8_lossy(&event.message);
            let trimmed = message.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn slugify_label(label: &str) -> String {
    let mut slug = String::new();
    let mut previous_dash = false;
    for ch in label.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            previous_dash = false;
        } else if !previous_dash && !slug.is_empty() {
            slug.push('-');
            previous_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "moment".to_string()
    } else {
        slug.chars().take(48).collect()
    }
}

fn slugify_summary(label: &str, max_length: usize) -> String {
    let mut slug = String::new();
    let mut previous_dash = false;
    for ch in label.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            previous_dash = false;
        } else if !previous_dash && !slug.is_empty() {
            slug.push('-');
            previous_dash = true;
        }

        if slug.chars().count() >= max_length {
            break;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "session-summary".to_string()
    } else {
        slug
    }
}

fn recording_download_filename(session_id: &str) -> String {
    let safe_session_id = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("session-{safe_session_id}-recording.json")
}

fn tenant_id_string(tenant_ctx: &TenantContext) -> String {
    tenant_ctx.org_id().as_ref().to_string()
}

pub(crate) fn allow_unscoped_sessions(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

fn default_session_agent() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

fn validate_create_session_acp_launch_command(
    request: &CreateSessionRequest,
    deployment_mode: DeploymentMode,
) -> ServerResult<()> {
    let Some(agent) = request.agent.as_ref() else {
        return Ok(());
    };

    if agent.acp_stdio_launch_command.is_some()
        && matches!(deployment_mode, DeploymentMode::MultiTenant)
    {
        tracing::warn!("Rejected tenant-supplied ACP stdio launch command in multi-tenant mode");
        return Err(ServerError::BadRequest(
            "Tenant-supplied ACP stdio launch commands are not allowed in multi-tenant mode"
                .to_string(),
        ));
    }

    if agent.agent.software == AgentSoftware::Acp && agent.acp_stdio_launch_command.is_none() {
        return Err(ServerError::BadRequest(
            "Direct REST sessions using the Acp agent require acp_stdio_launch_command".to_string(),
        ));
    }

    Ok(())
}

#[derive(serde::Deserialize)]
struct LegacySessionMetadataPayload {
    agent: Option<AgentChoice>,
    #[serde(default, alias = "prompt")]
    task_prompt: Option<String>,
    /// The launcher's `--cwd`. Bug C in the 2026-05-30 platform security
    /// campaign findings: pre-fix this was missing so the REST session view
    /// fell back to the `/tmp/workspace` placeholder for every legacy /
    /// event-only session.
    #[serde(default)]
    workspace_path: Option<String>,
    /// Optional workspace provider emitted by foreground launchers. This lets
    /// legacy/event-only sessions report VM/devcontainer/worktree execution
    /// accurately instead of falling back to `in_place`.
    #[serde(default)]
    workspace_provider: Option<String>,
}

/// What a session's events say of it: the fold the session view and list
/// project. A recording's is kept in its recording summary
/// ([`crate::recording_summaries`]), which the list and the inbox read.
#[derive(Debug, Clone, Default)]
pub(crate) struct LegacySessionEventSummary {
    pub(crate) event_count: usize,
    pub(crate) started_at: Option<DateTime<Utc>>,
    pub(crate) latest_event_at: Option<DateTime<Utc>>,
    /// See `latest_activity_at`.
    pub(crate) latest_record_at: Option<DateTime<Utc>>,
    pub(crate) status: Option<SessionStatus>,
    pub(crate) status_at: Option<DateTime<Utc>>,
    pub(crate) agent: Option<AgentChoice>,
    pub(crate) task_prompt: Option<String>,
    pub(crate) workspace_path: Option<String>,
    pub(crate) workspace_provider: Option<String>,
    pub(crate) activity: ah_rest_api_contract::types::SessionActivity,
    pub(crate) first_prompt_title: Option<String>,
    pub(crate) selected_model: Option<String>,
    /// The inbox's fold over the same events, from which `activity`'s
    /// `awaiting_input` and `state` are projected, so the session view and
    /// the inbox read one rule (`crate::inbox::WaitFold`).
    pub(crate) wait: crate::inbox::WaitFold,
    /// Whether the agent's exit is recorded since the session's latest start
    /// ([`starts_an_execution`]): the daemon's `[exit] status=N` /
    /// `[pty:exit] code=N` log of the exit its recorder reported (never a
    /// tool's output, [`is_command_output`]), or a published `ended` state
    /// (the recorder's `AgentExited`). See
    /// [`Self::recorder_ended_its_execution`].
    pub(crate) agent_exit_recorded: bool,
    /// Whether the latest status is a `failed` reported since the session's
    /// latest start ([`starts_an_execution`]): a failure of the current
    /// execution, which that execution's recorder's later `interrupted` does
    /// not relabel (`specs/Session-Activity-States.md` § How an execution
    /// ends, decision 2).
    pub(crate) failed_in_latest_execution: bool,
}

/// The log lines the daemon's aggregator records for an agent's exit its
/// recorder reported (`TaskManagerMessage::ExitStatus`, `PtyExit`). The same
/// prefixes `ah_server::session_adoption` reads for the same fact. Only a log
/// that is not a tool's output ([`is_command_output`]) is one: a tool that
/// prints `[exit] status=` at the start of a chunk records no exit.
const LEGACY_EXIT_LOG_PREFIXES: &[&[u8]] = &[b"[exit] status=", b"[pty:exit] code="];

/// Whether `log` is a chunk of a tool's output, which the daemon logs at
/// error level for stderr and info level for stdout, always naming the tool
/// execution it belongs to (`ah_server::recorder`'s and the executor's
/// `CommandChunk` / `CommandOutput` logs). The session's own logs (an exit,
/// an error it reported) name none.
fn is_command_output(log: &ah_rest_api_contract::types::SessionLogEvent) -> bool {
    log.tool_execution_id.is_some()
}

/// Whether `event` starts an execution of the session, or shows that it
/// runs again: a `queued`, `provisioning`, `resuming`, `running` or `paused`
/// status (a turn that recovered, or a new execution), a `session_resumed`
/// event, or local resume's attempt markers — the starts every resume path
/// records before the session runs again (as the daemon's start-up
/// reconciliation reads them, `crate::startup_reconciliation`).
///
/// The one definition of "the latest execution" the session view uses: what
/// belongs to an execution (its `failure_reason`, its recorded exit, its
/// observed `failed`, the stored report it finished) is read only since the
/// latest such event ([`LegacySessionEventSummary::observe`],
/// [`latest_execution_start`]). `stopping` and `pausing` are not starts: they
/// precede the end of the execution they belong to.
fn starts_an_execution(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::Status(status) => matches!(
            status.status,
            SessionStatus::Queued
                | SessionStatus::Provisioning
                | SessionStatus::Resuming
                | SessionStatus::Running
                | SessionStatus::Paused
        ),
        SessionEvent::SessionResumed(_) => true,
        SessionEvent::Orchestration(marker) => matches!(
            std::str::from_utf8(&marker.kind),
            Ok(crate::session_delivery::RESUME_ATTEMPT_STARTED
                | crate::session_delivery::RESUME_ATTEMPT_LAUNCHED)
        ),
        _ => false,
    }
}

impl LegacySessionEventSummary {
    /// Whether the recording's latest status is an `interrupted` that ended
    /// an execution whose agent's exit is recorded
    /// ([`Self::agent_exit_recorded`]): the recorder reported its own agent's
    /// end (a crash's non-zero exit, a signal death, a `SIGTERM` or `SIGHUP`
    /// it received), so no agent of that execution runs any more, whether or
    /// not the recorder's process is still tearing down. A daemon's markers
    /// (the startup mark, the recorder-disconnect marker) are written for a
    /// recording whose recorder went away before it reported an end, so they
    /// do not follow a recorded exit unless that exit was recorded first.
    pub(crate) fn recorder_ended_its_execution(&self) -> bool {
        self.status == Some(SessionStatus::Interrupted) && self.agent_exit_recorded
    }

    pub(crate) fn observe(&mut self, event: &SessionEvent) {
        self.observe_event(event);
        // After the event's status is taken: the status decides whether a
        // wait outlives it.
        self.wait.project(&mut self.activity, self.status.as_ref());
    }

    fn observe_event(&mut self, event: &SessionEvent) {
        self.event_count += 1;
        if self.first_prompt_title.is_none() {
            let prompt = match event {
                SessionEvent::UserInput(input) => {
                    Some(String::from_utf8_lossy(&input.content).into_owned())
                }
                // The REST prompt endpoint persists accepted input as an info log.
                SessionEvent::Log(log) if log.level == SessionLogLevel::Info => {
                    String::from_utf8_lossy(&log.message).strip_prefix("user: ").map(str::to_owned)
                }
                _ => None,
            };
            self.first_prompt_title =
                prompt.as_deref().and_then(ah_domain_types::agent::session_prompt_title);
        }
        self.activity.recent_events.push(public_session_event_json(event));
        if self.activity.recent_events.len() > 3 {
            self.activity.recent_events.remove(0);
        }
        // The wait and the state: the inbox's fold decides both (its module
        // docs state the park and release rules).
        // What opened the wait (`awaiting_input_source`) is the fold's too,
        // set by `observe`'s projection.
        self.wait.apply(event);
        match event {
            SessionEvent::SessionActivityObservation(observation)
                if observation.name.as_slice() == ah_agent_activity::STATE_EVENT.as_bytes()
                    && crate::inbox::PublishedState::parse(&observation.payload).is_none() =>
            {
                // A payload that does not parse changes nothing.
                tracing::warn!("ignoring a session.activity.state payload that does not parse");
            }
            SessionEvent::SessionActivityObservation(observation)
                if observation.name.as_slice()
                    == ah_agent_activity::CHECKPOINT_EVENT.as_bytes() =>
            {
                // A payload that does not parse changes nothing: the last
                // report stands, and none at all means the checkpoint is unknown.
                if let Some(report) =
                    ah_agent_activity::CheckpointReport::from_payload(&observation.payload)
                {
                    self.activity.checkpoint_blockers = Some(report.blockers.clone());
                    self.activity.checkpoint_since = report.holds_since;
                    self.activity.checkpoint_reported_at = Some(observation.timestamp);
                }
            }
            SessionEvent::Error(error) => {
                self.activity
                    .failure_reason
                    .get_or_insert_with(|| String::from_utf8_lossy(&error.message).into_owned());
            }
            // An error-level log is a failure the session reported (a model
            // that rejected a turn, the bridge's `session_error`); a tool's
            // stderr, which the daemon also logs at error level, is not
            // (`specs/REST-Service/API.md`, `failure_reason`).
            SessionEvent::Log(log)
                if log.level == SessionLogLevel::Error && !is_command_output(log) =>
            {
                self.activity
                    .failure_reason
                    .get_or_insert_with(|| String::from_utf8_lossy(&log.message).into_owned());
            }
            _ => {}
        }
        // Everything that belongs to one execution is reset where the next
        // one starts, by the one rule [`starts_an_execution`], so a previous
        // execution's reason, recorded exit or `failed` never leaks into it:
        // a recovered turn or a resumed session must not supply the cause of
        // a later failure, nor an exit, nor a failure that keeps its loss
        // from showing.
        if starts_an_execution(event) {
            self.activity.failure_reason = None;
            self.agent_exit_recorded = false;
            self.failed_in_latest_execution = false;
        }
        // The agent's exit since the latest start: what tells a recorder's
        // own `interrupted` from a stale one a live recorder still overrides
        // (`reconcile_session_with_live_recorder_flag`).
        match event {
            SessionEvent::Log(log)
                if !is_command_output(log)
                    && LEGACY_EXIT_LOG_PREFIXES
                        .iter()
                        .any(|prefix| log.message.starts_with(prefix)) =>
            {
                self.agent_exit_recorded = true;
            }
            SessionEvent::SessionActivityObservation(observation)
                if crate::inbox::PublishedState::of_observation(
                    &observation.name,
                    &observation.payload,
                )
                .is_some_and(|published| {
                    published.state == ah_agent_activity::SessionState::Ended
                }) =>
            {
                self.agent_exit_recorded = true;
            }
            _ => {}
        }
        if let Some(ts) = session_event_datetime(event) {
            self.started_at = Some(self.started_at.map_or(ts, |current| current.min(ts)));
            self.latest_event_at = Some(self.latest_event_at.map_or(ts, |current| current.max(ts)));
        }

        match event {
            SessionEvent::Status(status) => {
                let Some(timestamp) = session_event_datetime(event) else {
                    return;
                };
                let candidate_key = (timestamp, legacy_status_tie_rank(&status.status));
                let current_key =
                    self.status_at.zip(self.status.as_ref().map(legacy_status_tie_rank));
                // A `failed` the same execution reported (an ACP agent's model
                // error, forwarded by its bridge) is not relabelled by the
                // `interrupted` its recorder then reads from the non-zero exit
                // that failure produced: an observed failure stays `failed`
                // (`specs/Session-Activity-States.md` § How an execution
                // ends, decision 2). A start in between (`running`, a
                // `session_resumed`, a resume attempt: [`starts_an_execution`])
                // ends that execution, so a later execution's loss still
                // decides.
                let observed_failure_kept = self.status == Some(SessionStatus::Failed)
                    && self.failed_in_latest_execution
                    && status.status == SessionStatus::Interrupted;
                if current_key.is_none_or(|current| candidate_key > current)
                    && !observed_failure_kept
                {
                    self.status = Some(status.status.clone());
                    self.status_at = Some(timestamp);
                    self.failed_in_latest_execution = status.status == SessionStatus::Failed;
                }
            }
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"model_selected" =>
            {
                if let Some(payload) = orchestration.payload.as_deref() {
                    if let Ok(payload) = serde_json::from_slice::<serde_json::Value>(payload) {
                        if let Some(model) =
                            payload["model"].as_str().filter(|model| !model.trim().is_empty())
                        {
                            self.selected_model = Some(model.to_owned());
                        }
                    }
                }
            }
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice()
                    == crate::resume_machinery::CONTEXT_RECONSTRUCTION_EVENT_KIND.as_bytes() =>
            {
                // How a restore or branch reconstructed the agent's context
                // (`specs/Agent-Time-Travel.md`): the latest record wins.
                if let Some(payload) = orchestration.payload.as_deref() {
                    if let Ok(payload) = serde_json::from_slice::<serde_json::Value>(payload) {
                        if let Some(method) =
                            payload["method"].as_str().filter(|method| !method.trim().is_empty())
                        {
                            self.activity.context_reconstruction = Some(method.to_owned());
                            self.activity.context_reconstruction_warning =
                                payload["warning"].as_str().map(str::to_owned);
                        }
                    }
                }
            }
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"session_metadata" =>
            {
                if let Some(payload) = orchestration.payload.as_deref() {
                    if let Ok(metadata) =
                        serde_json::from_slice::<LegacySessionMetadataPayload>(payload)
                    {
                        if let Some(agent) = metadata.agent {
                            self.agent = Some(agent);
                        }
                        if let Some(task_prompt) =
                            non_blank_legacy_metadata_value(metadata.task_prompt)
                        {
                            self.task_prompt = Some(task_prompt);
                        }
                        if let Some(workspace_path) = metadata.workspace_path {
                            self.workspace_path = Some(workspace_path);
                        }
                        if let Some(workspace_provider) =
                            non_blank_legacy_metadata_value(metadata.workspace_provider)
                        {
                            self.workspace_provider = Some(workspace_provider);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Resolve equal-timestamp status races independently of source/iteration
/// order. The rank follows the **lifecycle** order, making the later state win
/// over an earlier one emitted at the same instant.
///
/// ## Lifecycle order, not enum order
///
/// These used to coincide. They no longer do: `Finished` and `Reclaimed` were
/// appended to `SessionStatus` last, so that the SSZ tag numbering of the
/// existing variants did not move, but on the lifecycle `Finished` is reached
/// *before* an outcome, not after. `fan_out_parent::Child::session_status` is
/// the derivation that says so — a child goes `Running` → `Finished` (the work
/// ended, its resources are still held) → `Released(outcome)` once teardown
/// lets the workspace go. So `Finished` ranks BELOW the outcomes: a
/// same-instant pair of `finished` and `completed` must settle on `completed`,
/// which is the later of the two, exactly as a `stopping`/`stopped` pair
/// settles on `stopped`.
///
/// `Interrupted` ranks just below `Stopped`: a deliberate stop recorded at
/// the same instant as a lost execution is the more specific word about it.
///
/// `Reclaimed` ranks above the outcomes. It is the other way a released
/// session can end and is mutually exclusive with them, so it never really
/// ties with one; ranking it last keeps the resource axis from being rewound
/// if it ever does.
fn legacy_status_tie_rank(status: &SessionStatus) -> u8 {
    match status {
        SessionStatus::Queued => 0,
        SessionStatus::Provisioning => 1,
        SessionStatus::Running => 2,
        SessionStatus::Pausing => 3,
        // A budget pause is a pause: the two never tie in practice.
        SessionStatus::Paused | SessionStatus::PausedByBudget => 4,
        SessionStatus::Resuming => 5,
        SessionStatus::Stopping => 6,
        SessionStatus::Interrupted => 7,
        SessionStatus::Stopped => 8,
        SessionStatus::Finished => 9,
        SessionStatus::Completed => 10,
        SessionStatus::Failed => 11,
        SessionStatus::Cancelled => 12,
        SessionStatus::Reclaimed => 13,
    }
}

fn non_blank_legacy_metadata_value(value: Option<String>) -> Option<String> {
    let value = value?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The daemon's query of the safe checkpoint (Live-Upgrades.md § Safe
/// checkpoint): `Some(true)` once the runner's published condition has held for
/// the quiet period at `now_ms`, `Some(false)` while a blocker stands or the
/// period has not passed, and `None` when the runner published no report (an
/// older runner), which an upgrade must read as "not reached".
pub fn session_checkpoint_reached(
    activity: &ah_rest_api_contract::SessionActivity,
    now_ms: u64,
) -> Option<bool> {
    let blockers = activity.checkpoint_blockers.clone()?;
    Some(
        ah_agent_activity::CheckpointReport::from_parts(blockers, activity.checkpoint_since)
            .at(activity.checkpoint_reported_at?)
            .reached(now_ms),
    )
}

fn legacy_session_summary_from_events<'a>(
    events: impl IntoIterator<Item = &'a SessionEvent>,
) -> LegacySessionEventSummary {
    let mut summary = LegacySessionEventSummary::default();
    for event in events {
        summary.observe(event);
    }
    summary
}

pub(crate) async fn require_tenant_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<InternalSession> {
    if let Some(session) = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await?
    {
        let events = load_session_events(state, session_id, "tenant_session_check").await;
        let agent_config_authority =
            persisted_agent_config_authority(state, tenant_ctx, session_id).await?;
        return Ok(reconcile_internal_session_with_events(
            session,
            events,
            agent_config_authority,
        ));
    }

    if legacy_session_material_exists(state, tenant_ctx, session_id).await? {
        // Bug A in the 2026-05-30 platform security campaign findings:
        // pre-fix this called `legacy_internal_session(...)` which
        // delegated to `legacy_internal_session_from_events(.., &[])`.
        // With no events the helper defaults to status=Completed and
        // started_at=ended_at=now, so `ah session show <id>` reported
        // a session as completed-at-this-instant while `ah session list`
        // (which loads the events) still showed it Running. Load the
        // events and reuse the same constructor so both endpoints agree.
        let events = load_session_events(state, session_id, "tenant_session_legacy").await;

        // Adaptive-Execution-Loops in-place regression: when the session is
        // reconstructed from events (e.g. a *different* `ah` process auto-
        // starts its own server to run `ah session files/diff` and does not
        // have the live in-memory session), the `session_metadata` event
        // emitted by some launchers does not carry `workspace_path`, so the
        // reconstruction fell back to the `/tmp/workspace` placeholder and
        // `ah session files/diff` returned HTTP 404
        // ("workspace '/tmp/workspace' is not a git worktree"). The DB
        // SessionRecord persists the real `workspace_path` from task/session
        // creation (the loop driver sends `workspace_path: <repo>` for the
        // in-place case), so consult it as the authoritative fallback before
        // the placeholder.
        let db_workspace_path = {
            use ah_local_db::models::SessionStore as DbSessionStore;
            DbSessionStore::for_database(state.db.as_ref(), tenant_ctx)
                .get(session_id)
                .await
                .ok()
                .flatten()
                .and_then(|record| record.workspace_path)
                .filter(|path| !path.trim().is_empty())
        };

        return Ok(legacy_internal_session_from_events_with_workspace(
            tenant_ctx,
            session_id,
            &events,
            db_workspace_path,
        ));
    }

    Err(ServerError::SessionNotFound(session_id.to_string()))
}

/// Self-Hosted-Fleet M15: the daemon's fleet and its session `session_id`,
/// when this server does not hold the session itself but one of its connected
/// servers does (see [`crate::handlers::fleet_sessions`]). Callers ask only
/// after the local lookup answered "not found".
fn fleet_session_of(
    state: &AppState,
    session_id: &str,
) -> Option<(
    Arc<dyn crate::fleet_upstream::FleetUpstream>,
    crate::fleet_upstream::FleetSession,
)> {
    let upstream = crate::handlers::fleet_sessions::upstream(state)?;
    let entry = crate::handlers::fleet_sessions::find_fleet_session(upstream.as_ref(), session_id)?;
    Some((upstream, entry))
}

/// Resolve an executor route after the caller has already established that
/// `tenant_ctx` owns `session_id` through [`require_tenant_session`].
///
/// Older in-memory routers do not carry route-level tenant metadata. Their
/// route is still safe to use here because the session row is the authority.
/// A router that does carry ownership metadata never gets the legacy fallback,
/// so a conflicting or foreign binding remains fail-closed.
pub(crate) async fn route_verified_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<crate::executor_routing::ExecutorRoute> {
    let router = state.executor_session_router.as_ref()?;
    if let Some(route) = router.route_session_for_tenant(tenant_ctx, session_id).await {
        return Some(route);
    }
    if router.route_tenant_id(session_id).await.is_some() {
        return None;
    }
    router.route_session(session_id).await
}

/// The enrolled executor `session_id` runs on, as `tenant` may see it: the
/// executor the request router routes the session to (a session registered
/// by its executor, a VM launch), else the executor its placement assigned it
/// to (`hosted_executor_assignments`: hosted placement, and placement on a
/// single-user hub's enrolled executors, Self-Hosted-Fleet M4), read in the
/// tenant's scope. `None` for a server-resident or not yet placed session.
///
/// What `GET /api/v1/sessions/{id}/info` reports as `executorId` and the
/// session lifecycle feed as `executor` (Self-Hosted-Fleet M13), so the two
/// always agree.
pub(crate) async fn session_executor_id(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<String> {
    if let Some(crate::executor_routing::ExecutorRoute::Executor { executor_id, .. }) =
        route_verified_session(state, tenant_ctx, session_id).await
    {
        return Some(executor_id);
    }
    placed_executor_id(state, tenant_ctx, session_id).await
}

/// The executor placement assigned `session_id` to
/// (`hosted_executor_assignments`), read in `tenant_ctx`'s scope; `None` for
/// a session that was never placed or whose assignment cannot be read.
///
/// A placed session is not in the request router (its executor never
/// registered it there), so every route that has to reach the executor a
/// session runs on — the `/info` and lifecycle-feed origin
/// ([`session_executor_id`]) and the terminal attach (`open_remote_attach`,
/// Self-Hosted-Fleet M14) — falls back to this one read.
async fn placed_executor_id(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<String> {
    match ah_local_db::HostedExecutorAssignmentStore::for_database(&state.db, tenant_ctx)
        .get(session_id)
        .await
    {
        Ok(assignment) => assignment.map(|assignment| assignment.executor_id),
        Err(error) => {
            tracing::debug!(session_id, %error, "could not read the session's executor assignment");
            None
        }
    }
}

async fn require_tenant_parent_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_ids: &[String],
    continues_from: Option<&str>,
) -> ServerResult<()> {
    let mut unique_parent_ids = HashSet::new();
    for parent_session_id in parent_session_ids {
        if parent_session_id.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "parent session id cannot be empty".to_string(),
            ));
        }
        unique_parent_ids.insert(parent_session_id.as_str());
    }
    if let Some(parent_session_id) = continues_from {
        if parent_session_id.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "continuesFrom cannot be empty".to_string(),
            ));
        }
        unique_parent_ids.insert(parent_session_id);
    }

    for parent_session_id in unique_parent_ids {
        require_tenant_session_row(state, tenant_ctx, parent_session_id).await?;
    }

    Ok(())
}

pub(crate) async fn legacy_session_material_exists(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<bool> {
    legacy_session_material_exists_given(state, tenant_ctx, session_id, None).await
}

/// [`legacy_session_material_exists`], with the database's and the store's
/// facts about the id already read (`known`: one connection's
/// [`ah_local_db::SessionPresence`] and the store's in-memory
/// [`crate::models::CachedSessionFacts`]), so the check reads no database
/// again; `None` reads them as before.
async fn legacy_session_material_exists_given(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    known: Option<&(
        ah_local_db::SessionPresence,
        crate::models::CachedSessionFacts,
    )>,
) -> ServerResult<bool> {
    if !allow_unscoped_sessions(state) {
        return Ok(false);
    }

    // A deleted session leaves its recording (and whatever else it wrote)
    // behind; none of it is a session again (NI-OD6,
    // `crate::session_deletion`). Only reached when the store holds no row
    // for the id.
    // A deleted session is not found again by what it left behind.
    if crate::session_deletion::deleted_on(state, session_id) {
        return Ok(false);
    }

    match known {
        Some((presence, facts)) => {
            if presence.has_stored_events || facts.has_events {
                return Ok(true);
            }
        }
        None => {
            if let Ok(events) = state.session_store.get_session_events(session_id).await {
                if !events.is_empty() {
                    return Ok(true);
                }
            }
        }
    }

    if let Some(recordings_dir) = state.config.recordings_dir.as_ref() {
        let events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
        if ahr_events::reconstruct_session_events(&events_path)
            .is_ok_and(|events| !events.is_empty())
        {
            return Ok(true);
        }

        let indexed = match known {
            Some((presence, _)) => {
                ahr_events::is_safe_session_id_component(session_id)
                    && presence.recording_events_path.as_deref()
                        == Some(
                            &*ahr_events::events_ahr_path(recordings_dir, session_id)
                                .to_string_lossy(),
                        )
            }
            None => recordings_index_material_exists(state, recordings_dir, session_id).await?,
        };
        if indexed {
            return Ok(true);
        }
    }

    let snapshots = state.agentharborfs_snapshots.list_snapshots_for_tenant(
        &ListSnapshotsQuery {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
            branch_id: None,
        },
        &tenant_id_string(tenant_ctx),
        true,
    )?;
    Ok(!snapshots.snapshots.is_empty())
}

async fn recordings_index_material_exists(
    state: &AppState,
    recordings_dir: &FsPath,
    session_id: &str,
) -> ServerResult<bool> {
    if !ahr_events::is_safe_session_id_component(session_id) {
        return Ok(false);
    }

    let Some(row) =
        RecordingsIndexStore::new(state.db.pool())
            .get(session_id)
            .await
            .map_err(|err| {
                ServerError::Internal(format!("failed to look up recordings_index row: {err}"))
            })?
    else {
        return Ok(false);
    };

    let expected_events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
    Ok(row.events_ahr_path == expected_events_path.to_string_lossy())
}

#[allow(dead_code)]
fn legacy_internal_session_from_events(
    tenant_ctx: &TenantContext,
    session_id: &str,
    events: &[SessionEvent],
) -> InternalSession {
    legacy_internal_session_from_events_with_workspace(tenant_ctx, session_id, events, None)
}

/// Like [`legacy_internal_session_from_events`], but accepts an authoritative
/// `workspace_path` fallback (typically the persisted DB `SessionRecord`'s
/// path) used when the reconstructed events do not carry a `workspace_path` in
/// their `session_metadata`. Without this, in-place sessions inspected from a
/// fresh server (no live in-memory session) fell back to `/tmp/workspace` and
/// `ah session files/diff` failed with a 404.
fn legacy_internal_session_from_events_with_workspace(
    tenant_ctx: &TenantContext,
    session_id: &str,
    events: &[SessionEvent],
    workspace_path_fallback: Option<String>,
) -> InternalSession {
    let mut summary = legacy_session_summary_from_events(events);
    if summary.workspace_path.is_none() {
        summary.workspace_path = workspace_path_fallback;
    }
    let mut internal = legacy_internal_session_from_summary(tenant_ctx, session_id, summary);
    internal.events = events.to_vec();
    internal
}

fn reconcile_internal_session_with_events(
    internal: InternalSession,
    events: Vec<SessionEvent>,
    agent_config_authority: AgentConfigAuthority,
) -> InternalSession {
    if events.is_empty() {
        return reconcile_internal_session_with_summary(internal, None, agent_config_authority);
    }
    let summary = legacy_session_summary_from_events(&events);
    let mut internal =
        reconcile_internal_session_with_summary(internal, Some(&summary), agent_config_authority);
    internal.events = events;
    internal
}

/// Reconcile a stored session with what its history says, given as the
/// history's summary: from its events ([`reconcile_internal_session_with_events`])
/// or from its recording's folded summary
/// ([`require_tenant_session_without_history`]); `None` when it has none.
fn reconcile_internal_session_with_summary(
    mut internal: InternalSession,
    summary: Option<&LegacySessionEventSummary>,
    agent_config_authority: AgentConfigAuthority,
) -> InternalSession {
    let Some(summary) = summary else {
        reconcile_session_with_live_recorder_process(&mut internal.session, false);
        return internal;
    };
    reconcile_session_with_event_summary(&mut internal.session, summary, agent_config_authority);
    reconcile_session_with_live_recorder_process(
        &mut internal.session,
        summary.recorder_ended_its_execution(),
    );
    if let Some(started_at) = internal.session.started_at {
        internal.session.created_at = internal.session.created_at.min(started_at);
    }
    if let Some(at) = summary.latest_activity_at() {
        internal.touch_at_least(at);
    }
    internal
}

/// [`require_tenant_session`] for a view that shows the session but not its
/// history ([`SessionDetail::Registration`]): the stored session reconciled
/// with its recording's folded summary (`recording_summaries`), as the
/// session list reconciles its rows, never with its decoded history.
///
/// A registration view is what a daemon sends a server for every session it
/// owes it, on every upload pass and after every reconnect. Reading the
/// whole history there decoded a 6 GB recording into memory on each
/// reconnect, until the memory guard stopped the daemon (gpu-server-002 and
/// arch, 2026-12-09; `specs/Auto-Daemonization.md` § AHR streaming upstream).
/// A session whose recording has no summary yet is shown as stored. A session
/// with no stored row (a recording-only or legacy session) is looked up as
/// [`require_tenant_session`] does.
async fn require_tenant_session_without_history(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<InternalSession> {
    let Some(session) = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await?
    else {
        return require_tenant_session(state, tenant_ctx, session_id).await;
    };
    let summary = crate::recording_summaries::listed_summaries(state, &[session_id.to_string()])
        .await
        .remove(session_id);
    let agent_config_authority =
        persisted_agent_config_authority(state, tenant_ctx, session_id).await?;
    Ok(reconcile_internal_session_with_summary(
        session,
        summary.as_ref(),
        agent_config_authority,
    ))
}

/// Whether `prompt` is a placeholder rather than the task's words: empty, the
/// "Unknown task" a session without a task row reads back, or a launcher's
/// `<agent> session`. Shared with the inbox's item titles.
pub(crate) fn placeholder_session_prompt(prompt: &str) -> bool {
    prompt.trim().is_empty()
        || prompt == "Unknown task"
        || [
            "claude",
            "codex",
            "gemini",
            "grok",
            "opencode",
            "copilot",
            "acp",
            "goose",
            "cursor",
            "cursor-cli",
            "amp",
            "qwen",
            "agy",
        ]
        .iter()
        .any(|agent| {
            prompt == format!("ah {agent}: {agent} session") || prompt == format!("{agent} session")
        })
}

/// The session view's activity for a session in `status`, its wait and state
/// projected from `wait`, the inbox's fold over the session's events: a
/// terminal session is `ended`, unless it stopped on an open question, which
/// keeps it waiting until it is answered or dismissed
/// (`specs/Session-Activity-States.md` § A question outlives its agent).
/// Its `failure_reason` is kept only for a status that carries one
/// ([`status_carries_failure_reason`]).
fn session_activity_for_status(
    activity: &ah_rest_api_contract::types::SessionActivity,
    wait: &crate::inbox::WaitFold,
    status: &SessionStatus,
) -> ah_rest_api_contract::types::SessionActivity {
    let mut activity = activity.clone();
    wait.project(&mut activity, Some(status));
    if !status_carries_failure_reason(status) {
        activity.failure_reason = None;
    }
    activity
}

/// Whether a session in `status` shows a `failure_reason`: a `failed` one,
/// and an `interrupted` one, because an agent that exits with a non-zero code
/// no signal or stop explains crashed and ends its execution `interrupted`,
/// and its session still says why (`agent exited with status N`;
/// `specs/Session-Activity-States.md` § How an execution ends, decision 2,
/// and `specs/REST-Service/API.md`, `failure_reason`).
fn status_carries_failure_reason(status: &SessionStatus) -> bool {
    matches!(status, SessionStatus::Failed | SessionStatus::Interrupted)
}

/// Whether the recording's latest status, `summary`, is the `interrupted` a
/// recorder reports after an end the row already holds, which it must not
/// relabel: an operator's stop (`persisted` `stopped` or `cancelled`), or a
/// failure the launch observed itself (`persisted` `failed`).
///
/// A daemon that stops or cancels a session whose launch it signals writes
/// the row before the recorder exits: `stopping`, then `stopped` or
/// `cancelled`. The recorder reads the stop's `SIGTERM` as a lost execution,
/// because it cannot tell it from a reboot's, so its `interrupted` lands in
/// the recording after the row's end. The row's stop is the operator's
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 1).
///
/// A launch that fails before or instead of its agent's run (an unknown
/// `--branch`, an agent that could not be executed) settles its row `failed`
/// and exits non-zero; a recorder wrapping that launch reads the non-zero
/// exit as a crash and reports `interrupted` after the row's end. The
/// failure was observed, so it stays `failed` (§ How an execution ends,
/// decision 2).
///
/// A resumed session's row reads `running` again, so a later loss of a
/// resumed execution is not hidden by this. A row left stale across a resume
/// (still `stopped` or `failed` while the resumed execution runs) would hide
/// that execution's later loss, because the row alone does not say which
/// execution wrote it; the recording's own rule
/// ([`LegacySessionEventSummary::failed_in_latest_execution`]) does not cover
/// this case, since a launch's observed failure is written to the row, not
/// to the recording.
fn summary_interrupted_relabels_a_settled_end(
    persisted: &SessionStatus,
    summary: Option<&SessionStatus>,
) -> bool {
    matches!(
        persisted,
        SessionStatus::Stopped | SessionStatus::Cancelled | SessionStatus::Failed
    ) && summary == Some(&SessionStatus::Interrupted)
}

fn reconcile_session_with_event_summary(
    session: &mut Session,
    summary: &LegacySessionEventSummary,
    agent_config_authority: AgentConfigAuthority,
) {
    let recorders = recorder_processes_without_waiting();
    reconcile_session_with_event_summary_and_recorders(
        session,
        summary,
        agent_config_authority,
        |session_id| recorders.has_live(session_id),
    );
}

/// [`reconcile_session_with_event_summary`], asking `live_recorder` whether a
/// session's recorder is running: a list passes its one process-table
/// snapshot instead of reading the table per session.
fn reconcile_session_with_event_summary_and_recorders(
    session: &mut Session,
    summary: &LegacySessionEventSummary,
    agent_config_authority: AgentConfigAuthority,
    live_recorder: impl Fn(&str) -> bool,
) {
    if summary.event_count == 0 {
        return;
    }

    // A prompt the session's machine withholds stays withheld: neither the
    // first input nor the recorded task prompt fills it in.
    let prompt_withheld = session.withholds(ah_rest_api_contract::SESSION_WITHHELD_PROMPT);
    if placeholder_session_prompt(&session.task.prompt) && !prompt_withheld {
        if let Some(title) = &summary.first_prompt_title {
            session.task.prompt = title.clone();
        }
    }
    if let Some(at) = summary.latest_activity_at() {
        session.updated_at = session.updated_at.max(at);
    }
    if let Some(started_at) = summary.started_at {
        session.started_at =
            Some(session.started_at.map_or(started_at, |current| current.min(started_at)));
    }
    let persisted_status_was_terminal = session_status_is_terminal(&session.status);
    let summary_status_is_newer_than_persisted_terminal = persisted_status_was_terminal
        && summary
            .status_at
            .is_some_and(|status_at| session.ended_at.is_none_or(|ended_at| status_at > ended_at))
        && !summary_interrupted_relabels_a_settled_end(&session.status, summary.status.as_ref());
    let mut adopted_summary_status = false;
    if !persisted_status_was_terminal || summary_status_is_newer_than_persisted_terminal {
        if let Some(status) = summary.status.clone() {
            session.status = status;
            adopted_summary_status = true;
        }
    }
    if session_status_is_terminal(&session.status) {
        session.ended_at = if adopted_summary_status {
            summary.status_at.or(summary.latest_event_at).or(session.started_at)
        } else {
            session.ended_at.or(summary.latest_event_at).or(session.started_at)
        };
    } else {
        session.ended_at = None;
    }

    let live = session_status_is_terminal(&session.status) && live_recorder(&session.id);
    reconcile_session_with_live_recorder_flag(
        session,
        live,
        summary.recorder_ended_its_execution(),
    );
    session.activity =
        session_activity_for_status(&summary.activity, &summary.wait, &session.status);

    // Recorder `session_metadata` identifies the process that actually ran,
    // but it may intentionally omit launch-only fields such as an ACP stdio
    // command and may describe the generic ACP wrapper rather than the
    // requested model. Therefore a valid persisted launch configuration is
    // authoritative even when every value equals `default_session_agent()`.
    // Only rows proven to lack a valid persisted config recover from metadata.
    if let (AgentConfigAuthority::RecordingFallback, Some(agent)) =
        (agent_config_authority, summary.agent.clone())
    {
        session.agent = agent;
    } else if let Some(recorded) = summary.agent.as_ref() {
        fill_unreported_agent_details(&mut session.agent, recorded);
    }
    // Acknowledged runtime selection supersedes the launch placeholder, even
    // when replaying durable events without the original daemon database.
    if let Some(model) = &summary.selected_model {
        session.agent.model = model.clone();
    }
    if session.task.prompt.trim().is_empty() && !prompt_withheld {
        if let Some(task_prompt) = summary.task_prompt.clone() {
            session.task.prompt = task_prompt;
        }
    }
    if let Some(workspace_path) = summary.workspace_path.clone() {
        if !session.withholds(ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE)
            && (session.workspace.mount_path.trim().is_empty()
                || session.workspace.mount_path == "/tmp/workspace")
        {
            session.workspace.mount_path = workspace_path;
        }
    }
    if let Some(workspace_provider) = summary.workspace_provider.clone() {
        if session.workspace.snapshot_provider.trim().is_empty()
            || session.workspace.snapshot_provider == "in_place"
        {
            session.workspace.snapshot_provider = workspace_provider;
        }
    }
}

/// Fill a persisted agent's version and model from the recording's
/// `session_metadata` agent when the persisted one holds only a launch-time
/// stand-in (`latest`, `default`, `unknown`, or nothing:
/// [`ah_rest_api_contract::reported_agent_detail`]) and the recording names a
/// real value — the version the launcher detected, the `--model` it was given.
/// The persisted launch configuration stays authoritative for everything it
/// knows; this only replaces what it never knew. Same agent software only.
fn fill_unreported_agent_details(persisted: &mut AgentChoice, recorded: &AgentChoice) {
    use ah_rest_api_contract::reported_agent_detail;
    if persisted.agent.software != recorded.agent.software {
        return;
    }
    if reported_agent_detail(&persisted.agent.version).is_none() {
        if let Some(version) = reported_agent_detail(&recorded.agent.version) {
            persisted.agent.version = version.to_string();
        }
    }
    if reported_agent_detail(&persisted.model).is_none() {
        if let Some(model) = reported_agent_detail(&recorded.model) {
            persisted.model = model.to_string();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgentConfigAuthority {
    Persisted,
    RecordingFallback,
}

/// Determine whether recorder metadata may supply the projected agent.
///
/// `Session` deliberately exposes a concrete `AgentChoice`, so database rows
/// whose nullable `agent_config` predates agent persistence are rehydrated as
/// the same value as an explicitly persisted default choice. Consult the raw
/// row instead of inferring provenance from that value. A cache-only session
/// has no row yet but was created from the current request path, so its in-memory
/// choice remains authoritative. A malformed non-null value is persisted
/// corruption, not proof that metadata may replace it, and fails closed without
/// logging the configuration contents.
async fn persisted_agent_config_authority(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<AgentConfigAuthority> {
    use ah_local_db::models::SessionStore as DbSessionStore;

    let record = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx)
        .get(session_id)
        .await
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to resolve persisted agent configuration for session {session_id}: {err}"
            ))
        })?;
    let Some(record) = record else {
        return Ok(AgentConfigAuthority::Persisted);
    };
    Ok(agent_config_authority_from_persisted_value(
        record.agent_config.as_deref(),
        session_id,
    ))
}

fn agent_config_authority_from_persisted_value(
    agent_config: Option<&str>,
    session_id: &str,
) -> AgentConfigAuthority {
    let state = PersistedAgentConfigState::from_raw(agent_config);
    state.report_if_invalid(session_id);
    agent_config_authority_from_state(state)
}

fn agent_config_authority_from_state(state: PersistedAgentConfigState) -> AgentConfigAuthority {
    match state {
        PersistedAgentConfigState::Missing | PersistedAgentConfigState::LegacyTaskLaunch => {
            AgentConfigAuthority::RecordingFallback
        }
        PersistedAgentConfigState::Valid | PersistedAgentConfigState::Invalid => {
            AgentConfigAuthority::Persisted
        }
    }
}

fn session_status_is_terminal(status: &SessionStatus) -> bool {
    status.is_terminal()
}

fn reconcile_session_with_live_recorder_process(session: &mut Session, execution_ended: bool) {
    let live_recorder = session_status_is_terminal(&session.status)
        && recorder_processes_without_waiting().has_live(&session.id);
    reconcile_session_with_live_recorder_flag(session, live_recorder, execution_ended);
}

/// A session whose `ah agent record --session-id <id>` process still runs
/// (`live_recorder`) reads `running` even when its row or recording says it
/// ended: a row can be stale while its recorder records on (a loop's
/// iteration settled the row, a daemon marked it before its recorder
/// reconnected), and the recorder is the evidence that the session's work
/// goes on.
///
/// Two ends are not overridden, because the recorder is no evidence against
/// them. A `failed` session: a surviving recorder is not evidence that a
/// rejected provider turn recovered, and only an explicit running or resumed
/// event supersedes it. An `interrupted` one whose recorder reported its own
/// agent's end (`execution_ended`,
/// [`LegacySessionEventSummary::recorder_ended_its_execution`]): the agent
/// crashed or was lost, and the recorder still alive is only tearing down,
/// so reading `running` would hide the crash and its resumable turn end
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 2).
/// An `interrupted` without that evidence (a daemon's mark) is still
/// overridden, as before.
fn reconcile_session_with_live_recorder_flag(
    session: &mut Session,
    live_recorder: bool,
    execution_ended: bool,
) {
    if !live_recorder
        || !session_status_is_terminal(&session.status)
        || session.status == SessionStatus::Failed
        || (session.status == SessionStatus::Interrupted && execution_ended)
    {
        return;
    }

    session.status = SessionStatus::Running;
    session.ended_at = None;
}

#[cfg(test)]
thread_local! {
    /// How many times this thread read the process table for recorders (tests
    /// assert a request reads it once, not once per session).
    static PROCESS_TABLE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One read of the process table: counted for tests, and timed into
/// `ah_hub_process_walks_total` and `ah_hub_process_walk_duration_seconds`
/// (HHP audit X2).
fn process_table_read<T>(walk: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    PROCESS_TABLE_READS.with(|reads| reads.set(reads.get() + 1));
    let started = std::time::Instant::now();
    let result = walk();
    let metrics = ah_hub_metrics::hub();
    metrics.process_walks_total.with(&[]).inc();
    metrics
        .process_walk_duration_seconds
        .with(&[])
        .observe_duration(started.elapsed());
    result
}

/// How long one walk of the process table answers which recorders run
/// (HHP-M2 X2, `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`).
const RECORDER_TABLE_MAX_AGE: Duration = Duration::from_secs(2);

/// The `ah agent record` processes running on this host (process id and
/// argv), from one walk of the process table shared by every reader for up to
/// [`RECORDER_TABLE_MAX_AGE`] ([`recorder_processes`]).
///
/// Before, every reader walked the table itself: each list row, history load,
/// session read and log read, on the async worker that served it. On Linux a
/// walk reads `/proc/<pid>/comm` of every process (production read 347,000 of
/// them a second, on one worker); on macOS it runs `ps` (about 40 ms each).
#[derive(Debug, Default)]
pub(crate) struct RecorderProcesses {
    taken_at: Option<std::time::Instant>,
    recorders: Vec<(u32, Vec<String>)>,
    /// The recorders the daemon attested (an `ah <agent>` launch's names no
    /// session in its command line).
    recorded: Recorded,
}

impl RecorderProcesses {
    fn is_fresh(&self) -> bool {
        self.taken_at
            .is_some_and(|taken_at| taken_at.elapsed() < RECORDER_TABLE_MAX_AGE)
    }

    /// Whether a recorder of `session_id` runs.
    fn has_live(&self, session_id: &str) -> bool {
        self.pid_of(session_id).is_some()
    }

    /// The process id of `session_id`'s recorder (0 where the table holds
    /// no process ids: `ps` lists commands alone).
    fn pid_of(&self, session_id: &str) -> Option<u32> {
        if !recorder_lookup_id_is_valid(session_id) {
            return None;
        }
        self.recorders
            .iter()
            .find_map(|(pid, cmdline)| {
                agent_record_cmdline_matches_session(cmdline, session_id).then_some(*pid)
            })
            .or_else(|| self.recorded.pid_of(session_id))
    }

    /// The recording `session_id`'s recorder writes (its `--out-file`).
    fn out_file(&self, session_id: &str) -> Option<PathBuf> {
        if !recorder_lookup_id_is_valid(session_id) {
            return None;
        }
        self.recorders
            .iter()
            .find_map(|(_, cmdline)| agent_record_out_file_for_session(cmdline, session_id))
    }

    /// The sessions whose recorders run.
    pub(crate) fn session_ids(&self) -> HashSet<String> {
        self.recorders
            .iter()
            .filter_map(|(_, cmdline)| agent_record_session_id_arg(cmdline))
            .chain(self.recorded.session_ids())
            .collect()
    }
}

fn recorder_lookup_id_is_valid(session_id: &str) -> bool {
    !session_id.trim().is_empty() && !session_id.as_bytes().contains(&0)
}

static RECORDER_TABLE: std::sync::LazyLock<std::sync::RwLock<Arc<RecorderProcesses>>> =
    std::sync::LazyLock::new(Default::default);

/// Held while the table is walked: the readers that find it stale meanwhile
/// wait for that one walk instead of starting their own.
static RECORDER_TABLE_REFRESH: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(Default::default);

/// A background refresh is queued ([`recorder_processes_without_waiting`]).
static RECORDER_TABLE_REFRESH_QUEUED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The recorders of the table walked last, however old, without asking for
/// a walk: for a reader that may be a moment late, such as a watch card
/// (HHP-M4 F8.1), so it never waits for a walk nor adds one. The readers
/// that need a current table ([`recorder_processes`]) keep it walked.
pub(crate) fn last_recorder_processes() -> Arc<RecorderProcesses> {
    latest_recorder_processes()
}

fn latest_recorder_processes() -> Arc<RecorderProcesses> {
    Arc::clone(&RECORDER_TABLE.read().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// The recorders running now, from a table at most
/// [`RECORDER_TABLE_MAX_AGE`] old. A stale table is walked again on the
/// blocking pool, once for all the readers that ask meanwhile; no reader
/// walks the process table on an async worker.
pub(crate) async fn recorder_processes() -> Arc<RecorderProcesses> {
    let latest = latest_recorder_processes();
    if latest.is_fresh() {
        return latest;
    }
    let _walking = RECORDER_TABLE_REFRESH.lock().await;
    let latest = latest_recorder_processes();
    if latest.is_fresh() {
        return latest;
    }
    let recorders =
        match tokio::task::spawn_blocking(walk_recorder_processes_on_blocking_pool).await {
            Ok(recorders) => recorders,
            Err(error) => {
                warn!(%error, "walking the process table for recorders did not finish");
                latest.recorders.clone()
            }
        };
    let table = Arc::new(RecorderProcesses {
        taken_at: Some(std::time::Instant::now()),
        recorders,
        recorded: Recorded::walk().await,
    });
    *RECORDER_TABLE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(&table);
    table
}

/// The latest table without waiting, for a synchronous reader. A stale one
/// is refreshed in the background, for the next reader. The asynchronous
/// readers that precede a synchronous one (the history loads before a
/// session is reconciled with its recorder) keep it fresh.
fn recorder_processes_without_waiting() -> Arc<RecorderProcesses> {
    let latest = latest_recorder_processes();
    if latest.is_fresh() {
        return latest;
    }
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        if !RECORDER_TABLE_REFRESH_QUEUED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            struct Unqueue;
            impl Drop for Unqueue {
                fn drop(&mut self) {
                    RECORDER_TABLE_REFRESH_QUEUED.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let unqueue = Unqueue;
            runtime.spawn(async move {
                let _unqueue = unqueue;
                recorder_processes().await;
            });
        }
    }
    latest
}

#[cfg(test)]
thread_local! {
    /// This thread walks the table for [`recorder_processes`], on the
    /// blocking pool.
    static WALKING_ON_BLOCKING_POOL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Walks of the process table for recorders (tests only): all of them, and
/// those made anywhere but the blocking pool.
#[cfg(test)]
pub(crate) static RECORDER_TABLE_WALKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static RECORDER_TABLE_WALKS_OFF_BLOCKING_POOL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn walk_recorder_processes_on_blocking_pool() -> Vec<(u32, Vec<String>)> {
    #[cfg(test)]
    WALKING_ON_BLOCKING_POOL.with(|walking| walking.set(true));
    let recorders = walk_recorder_processes();
    #[cfg(test)]
    WALKING_ON_BLOCKING_POOL.with(|walking| walking.set(false));
    recorders
}

/// One walk of the process table, counted and timed by [`process_table_read`].
fn walk_recorder_processes() -> Vec<(u32, Vec<String>)> {
    #[cfg(test)]
    {
        RECORDER_TABLE_WALKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if !WALKING_ON_BLOCKING_POOL.with(std::cell::Cell::get) {
            RECORDER_TABLE_WALKS_OFF_BLOCKING_POOL
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    process_table_read(walk_recorder_processes_impl)
}

/// Whether `args` runs `agent record` (the recorder's subcommand).
fn cmdline_runs_agent_record(args: &[String]) -> bool {
    args.windows(2).any(|pair| pair[0] == "agent" && pair[1] == "record")
}

#[cfg(target_os = "linux")]
fn walk_recorder_processes_impl() -> Vec<(u32, Vec<String>)> {
    linux_process_cmdlines()
        .into_iter()
        .filter(|(_, cmdline)| cmdline_runs_agent_record(cmdline))
        .collect()
}

/// The Codex session file a live Codex under the recorder `recorder_pid`
/// writes in `workspace_path`. It walks the recorder's descendants, so it
/// runs on the blocking pool.
#[cfg(target_os = "linux")]
fn live_codex_session_file_for_recorder(
    recorder_pid: u32,
    workspace_path: &FsPath,
) -> Option<PathBuf> {
    let candidates =
        linux_descendant_pids_with_depth(recorder_pid)
            .into_iter()
            .filter_map(|(pid, depth)| {
                let env = linux_process_env(pid)?;
                let pwd = env.get("PWD").map(PathBuf::from);
                if pwd.as_deref() != Some(workspace_path) {
                    return None;
                }
                if let Some(session_file) = linux_codex_session_file_from_process(pid) {
                    return Some(LiveCodexSessionCandidate::new(
                        session_file,
                        LiveCodexSessionSource::OpenFile,
                        depth,
                    ));
                }
                let home = env.get("HOME").map(PathBuf::from)?;
                newest_codex_session_file(&home).map(|path| {
                    LiveCodexSessionCandidate::new(path, LiveCodexSessionSource::HomeScan, depth)
                })
            });
    select_live_codex_session_file(candidates)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LiveCodexSessionSource {
    OpenFile,
    HomeScan,
}

#[cfg(target_os = "linux")]
impl LiveCodexSessionSource {
    fn rank(self) -> u8 {
        match self {
            Self::OpenFile => 0,
            Self::HomeScan => 1,
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Eq, PartialEq)]
struct LiveCodexSessionCandidate {
    path: PathBuf,
    source: LiveCodexSessionSource,
    depth: usize,
    modified: SystemTime,
}

#[cfg(target_os = "linux")]
impl LiveCodexSessionCandidate {
    fn new(path: PathBuf, source: LiveCodexSessionSource, depth: usize) -> Self {
        let modified = fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        Self {
            path,
            source,
            depth,
            modified,
        }
    }
}

#[cfg(target_os = "linux")]
fn select_live_codex_session_file(
    candidates: impl IntoIterator<Item = LiveCodexSessionCandidate>,
) -> Option<PathBuf> {
    candidates
        .into_iter()
        .min_by(|left, right| {
            left.source
                .rank()
                .cmp(&right.source.rank())
                .then_with(|| left.depth.cmp(&right.depth))
                .then_with(|| right.modified.cmp(&left.modified))
        })
        .map(|candidate| candidate.path)
}

/// `ps -axo command=`, which lists every process's command line where there is
/// no /proc to read. It is the server's child, so it inherits none of the
/// server's secrets (ah_core::server_secrets).
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn agent_record_ps_command() -> std::process::Command {
    let mut command = std::process::Command::new("ps");
    ah_core::server_secrets::scrub_std(&mut command);
    command.args(["-axo", "command="]);
    command
}

/// The recorders `ps` lists, without process ids (0): `ps -axo command=`
/// prints commands alone, and only Linux reads a recorder's descendants.
#[cfg(not(target_os = "linux"))]
fn walk_recorder_processes_impl() -> Vec<(u32, Vec<String>)> {
    use ah_process_output::ReliableOutput;
    let Ok(output) = agent_record_ps_command().reliable_output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|args| cmdline_runs_agent_record(args))
        .map(|args| (0, args))
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn live_codex_session_file_for_recorder(
    _recorder_pid: u32,
    _workspace_path: &FsPath,
) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
fn linux_process_cmdlines() -> Vec<(u32, Vec<String>)> {
    linux_process_cmdlines_from(FsPath::new("/proc"))
}

#[cfg(target_os = "linux")]
fn linux_process_cmdlines_from(proc_root: &FsPath) -> Vec<(u32, Vec<String>)> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            // Linux exposes the executable name independently of its argv.
            // Narrow to Agent Harbor CLI candidates before touching cmdline:
            // reading every process's argv can block on an unrelated task in
            // uninterruptible kernel sleep. See proc_pid_comm(5):
            // https://man7.org/linux/man-pages/man5/proc_pid_comm.5.html
            let comm = fs::read_to_string(entry.path().join("comm")).ok()?;
            if !linux_comm_may_be_ah_cli(comm.trim()) {
                return None;
            }
            let bytes = fs::read(entry.path().join("cmdline")).ok()?;
            if bytes.is_empty() {
                return None;
            }
            let cmdline = bytes
                .split(|byte| *byte == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect::<Vec<_>>();
            Some((pid, cmdline))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn linux_comm_may_be_ah_cli(comm: &str) -> bool {
    comm == "ah"
        || comm.starts_with("ah-")
        || comm == "agent-harbor"
        || comm.starts_with("agent-harbor-")
}

#[cfg(target_os = "linux")]
fn linux_descendant_pids_with_depth(root_pid: u32) -> Vec<(u32, usize)> {
    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Some(parent_pid) = linux_process_parent_pid(pid) else {
            continue;
        };
        children_by_parent.entry(parent_pid).or_default().push(pid);
    }

    let mut descendants = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root_pid, 0usize)]);
    while let Some((parent_pid, parent_depth)) = queue.pop_front() {
        let Some(children) = children_by_parent.get(&parent_pid) else {
            continue;
        };
        for child in children {
            let depth = parent_depth + 1;
            descendants.push((*child, depth));
            queue.push_back((*child, depth));
        }
    }
    descendants
}

#[cfg(target_os = "linux")]
fn linux_process_parent_pid(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("PPid:").and_then(|value| value.trim().parse::<u32>().ok())
    })
}

#[cfg(target_os = "linux")]
fn linux_process_env(pid: u32) -> Option<HashMap<String, String>> {
    let bytes = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let mut env = HashMap::new();
    for item in bytes.split(|byte| *byte == 0).filter(|item| !item.is_empty()) {
        let text = String::from_utf8_lossy(item);
        let Some((name, value)) = text.split_once('=') else {
            continue;
        };
        env.insert(name.to_string(), value.to_string());
    }
    Some(env)
}

#[cfg(target_os = "linux")]
fn linux_codex_session_file_from_process(pid: u32) -> Option<PathBuf> {
    let entries = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    entries
        .flatten()
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .filter(|path| is_codex_native_session_file(path))
        .max_by_key(|path| {
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        })
}

#[cfg(any(test, target_os = "linux"))]
fn newest_codex_session_file(native_home: &FsPath) -> Option<PathBuf> {
    let root = native_home.join(".codex").join("sessions");
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    collect_codex_session_files(&root, &mut newest);
    newest.map(|(_, path)| path)
}

#[cfg(any(test, target_os = "linux"))]
fn collect_codex_session_files(dir: &FsPath, newest: &mut Option<(SystemTime, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            collect_codex_session_files(&path, newest);
            continue;
        }
        if !is_codex_native_session_file(&path) {
            continue;
        }
        let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(current, _)| modified > *current) {
            *newest = Some((modified, path));
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn is_codex_native_session_file(path: &FsPath) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    (file_name.starts_with("rollout-") && file_name.ends_with(".jsonl"))
        || file_name.ends_with(".rollout.jsonl")
}

fn legacy_internal_session_from_summary(
    tenant_ctx: &TenantContext,
    session_id: &str,
    summary: LegacySessionEventSummary,
) -> InternalSession {
    let recorders = recorder_processes_without_waiting();
    legacy_internal_session_from_summary_and_recorders(
        tenant_ctx,
        session_id,
        summary,
        |session_id| recorders.has_live(session_id),
    )
}

/// [`legacy_internal_session_from_summary`], asking `live_recorder` whether
/// the session's recorder is running (a list passes its one snapshot).
fn legacy_internal_session_from_summary_and_recorders(
    tenant_ctx: &TenantContext,
    session_id: &str,
    summary: LegacySessionEventSummary,
    live_recorder: impl Fn(&str) -> bool,
) -> InternalSession {
    let now = Utc::now();
    let started_at = summary.started_at.or(Some(now));
    let active_at = summary.latest_activity_at();
    let wait = summary.wait.clone();
    let execution_ended = summary.recorder_ended_its_execution();
    let status = summary.status.unwrap_or(SessionStatus::Completed);
    let ended_at = if status.is_terminal() {
        summary.latest_event_at.or(started_at)
    } else {
        None
    };

    let mut internal = InternalSession {
        created_from_request: false,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session: Session {
            cost: None,
            id: session_id.to_string(),
            org_id: Some(tenant_id_string(tenant_ctx)),
            project_id: None,
            task: TaskInfo {
                prompt: summary
                    .task_prompt
                    .filter(|prompt| !placeholder_session_prompt(prompt))
                    .or(summary.first_prompt_title)
                    .unwrap_or_default(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: summary.agent.unwrap_or_else(default_session_agent),
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: None,
                transport: None,
                snapshot_provider: summary
                    .workspace_provider
                    .unwrap_or_else(|| "in_place".to_string()),
                snapshot_preference: Vec::new(),
                mount_path: summary.workspace_path.unwrap_or_else(|| "/tmp/workspace".to_string()),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: status.clone(),
            created_at: started_at.unwrap_or(now),
            updated_at: active_at.or(started_at).unwrap_or(now),
            started_at,
            ended_at,
            parent_session_ids: Vec::new(),
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: summary.activity,
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: SessionLinks {
                self_link: format!("/api/v1/sessions/{session_id}"),
                events: format!("/api/v1/sessions/{session_id}/events"),
                logs: format!("/api/v1/sessions/{session_id}/logs"),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        },
        logs: Vec::new(),
        events: Vec::new(),
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };
    let live =
        session_status_is_terminal(&internal.session.status) && live_recorder(&internal.session.id);
    reconcile_session_with_live_recorder_flag(&mut internal.session, live, execution_ended);
    internal.session.activity =
        session_activity_for_status(&internal.session.activity, &wait, &internal.session.status);
    internal
}

fn session_event_datetime(event: &SessionEvent) -> Option<DateTime<Utc>> {
    event_timestamp_to_datetime(event.timestamp())
}

/// Accept legacy second-based recordings while exposing one public unit.
fn session_event_timestamp_ms(event: &SessionEvent) -> u64 {
    event_timestamp_to_ms(event.timestamp())
}

/// An event timestamp in milliseconds: legacy recordings carry seconds,
/// current events milliseconds.
pub(crate) fn event_timestamp_to_ms(timestamp: u64) -> u64 {
    if timestamp < SECONDS_TIMESTAMP_BOUND {
        timestamp.saturating_mul(1000)
    } else {
        timestamp
    }
}

/// An event timestamp as a time: legacy recordings carry seconds, current
/// events milliseconds. `0` is an event without a time of its own (the
/// usage gap marker, built from defaults), not 1970-01-01: `None`, so it
/// moves neither a session's start (the earliest event's time) nor its
/// latest update.
pub(crate) fn event_timestamp_to_datetime(timestamp: u64) -> Option<DateTime<Utc>> {
    if timestamp == 0 {
        return None;
    }
    let seconds = timestamp < SECONDS_TIMESTAMP_BOUND;
    let timestamp = i64::try_from(timestamp).ok()?;
    if seconds {
        DateTime::<Utc>::from_timestamp(timestamp, 0)
    } else {
        DateTime::<Utc>::from_timestamp_millis(timestamp)
    }
}

fn named_header_value(name: &str, value: impl AsRef<str>) -> ServerResult<HeaderValue> {
    HeaderValue::from_str(value.as_ref())
        .map_err(|err| ServerError::Internal(format!("invalid {name} header value: {err}")))
}

#[path = "session_history.rs"]
mod session_history;
pub use session_history::history_loads;
#[cfg(test)]
pub(crate) use session_history::history_loads_of;
#[cfg(test)]
use session_history::select_ahr_events_path;
pub(crate) use session_history::{
    count_history_gap_read, count_history_load, last_known_ahr_events_path, load_session_events,
    load_session_events_batch, load_session_events_with_ahr, load_session_history,
    load_session_history_reduced, session_ahr_events_path,
};
#[cfg(test)]
pub(crate) use session_history::{merge_reduced_sources_of, reduced_read_held};

pub(crate) fn merge_session_event_sources(
    sql_events: Vec<SessionEvent>,
    ahr_events: Vec<SessionEvent>,
) -> Vec<SessionEvent> {
    // One store's events are already in event order (its rows, its
    // recording's records): kept as they are, so an event with a coarser
    // timestamp than its neighbours (whole seconds) is not moved ahead of
    // events written before it, and a stream numbers the same events the same
    // way live and in replay. Readers that need time order (the task stream,
    // the paginated history) key the history themselves.
    if sql_events.is_empty() {
        return ahr_events;
    }
    if ahr_events.is_empty() {
        return sql_events;
    }

    let mut sql_status_counts = status_counts(&sql_events);
    let mut sql_event_counts = history_replay_filter(&sql_events);
    let mut ahr_only = Vec::with_capacity(ahr_events.len());
    for event in ahr_events {
        if let SessionEvent::Status(status) = &event {
            if consume_status_count(&mut sql_status_counts, &status.status) {
                continue;
            }
        }
        let key = history_replay_key(&event);
        if let Some(count) = sql_event_counts.get_mut(&key) {
            if *count > 0 {
                *count -= 1;
                if *count == 0 {
                    sql_event_counts.remove(&key);
                }
                continue;
            }
        }
        ahr_only.push(event);
    }
    // Each source is keyed in its own store order before the two are
    // interleaved: a seconds-era budget event is ordered by the next event
    // of its own store (`chronological_keys`), never by an event of the
    // other source that the concatenation happens to put after it (an
    // approval that is the last SQL row would otherwise take the first
    // recording-only event, whatever its time, for its successor).
    interleaved_by_store_keys([sql_events, ahr_only])
}

/// The events of several stores of one session, interleaved in time order:
/// each store's events are keyed by [`chronological_keys`] in that store's
/// order, apart from the others, and the concatenation is stable-sorted by
/// those keys. A seconds-era budget event so takes its millisecond time from
/// the next event of its own store, never from the first event of the store
/// concatenated after it (M5 round E2). A history this function has already
/// interleaved may be passed as one store: keying it again gives the keys it
/// was sorted by (see [`chronological_keys`]).
fn interleaved_by_store_keys<const N: usize>(stores: [Vec<SessionEvent>; N]) -> Vec<SessionEvent> {
    let mut keyed = Vec::with_capacity(stores.iter().map(Vec::len).sum());
    for events in stores {
        let keys = chronological_keys(&events);
        keyed.extend(keys.into_iter().zip(events));
    }
    sorted_by_keys(keyed)
}

/// A session's merged history with the events of its agent's live native log
/// added, in time order, as the timeline serves it. The live log is a store
/// of its own: a seconds-era approval that ends the history is not ordered
/// by the first live log line of its second (M5 round E2).
fn with_live_native_log(history: Vec<SessionEvent>, live: Vec<SessionEvent>) -> Vec<SessionEvent> {
    interleaved_by_store_keys([history, live])
}

#[cfg(test)]
fn chronologically_sorted_session_events(mut events: Vec<SessionEvent>) -> Vec<SessionEvent> {
    sort_session_events_chronologically(&mut events);
    events
}

/// `keyed`'s events in the order of their keys; the sort is stable, so
/// events of one key keep the order they are given in.
fn sorted_by_keys(mut keyed: Vec<(u64, SessionEvent)>) -> Vec<SessionEvent> {
    keyed.sort_by_key(|(key, _)| *key);
    keyed.into_iter().map(|(_, event)| event).collect()
}

/// The boundary below which an event `timestamp` is read as whole seconds
/// (a millisecond time below it falls in April 1970), as
/// [`event_timestamp_to_datetime`] reads it.
const SECONDS_TIMESTAMP_BOUND: u64 = 10_000_000_000;

/// Sort the events of one store of one session (in that store's order) into
/// time order.
///
/// The sort is stable, so events of one time keep their order, while the
/// history satisfies the REST contract's timestamp ordering requirement. The
/// keys are [`chronological_keys`]. Events of several stores (a SQL history
/// and an AHR recording, or a merged history and the live native log) are
/// not concatenated and sorted here: [`interleaved_by_store_keys`] keys each
/// in its own store order first.
///
/// Only the tests sort one store this way now: a history keeps each store's
/// own order ([`merge_session_event_sources`]), and its readers that need
/// time order key it with [`chronological_keys`].
#[cfg(test)]
pub(crate) fn sort_session_events_chronologically(events: &mut Vec<SessionEvent>) {
    let keys = chronological_keys(events);
    let keyed: Vec<(u64, SessionEvent)> = keys.into_iter().zip(events.drain(..)).collect();
    events.extend(sorted_by_keys(keyed));
}

/// The time each event of one session's history (the events of one store,
/// in that store's order) is ordered by, in milliseconds: the time it is
/// served with ([`session_event_timestamp_ms`], which reads a `timestamp`
/// in whole seconds as the start of its second), except for the
/// spend circuit-breaker events (a trip, an approval, a soft warning)
/// recorded before M5 round E, which carried whole seconds while every other
/// lifecycle event carries milliseconds (`specs/Spend-Circuit-Breakers.md`
/// § "`SessionStatus::PausedByBudget`", round E). Sorted by those
/// seconds, a trip and an approval went before every status and resume, so
/// a re-trip after an approval folded before the approval's resume, which
/// released it.
///
/// - A seconds-era `BudgetCircuitBreakerTripped` (its `timestamp` is
///   `tripped_at_ms / 1000`) is ordered by its own `tripped_at_ms`.
/// - A seconds-era `BudgetOverrideApproved` or `SpendWarning` has no
///   millisecond time of its own. It is ordered at the time of the event
///   that follows it in store order when that event falls in its second (for
///   an approval, its `SessionResumed`, written right after it), so the
///   stable sort keeps it just before that event; otherwise at the last
///   millisecond of its second, since nothing stored after it shares that
///   second. The start of the second would not do: it would sort an approval
///   before a trip of the same second that it released.
///
/// "Follows it in store order" is within the store the event came from: the
/// SQL rows by their row order, the recording-only AHR events by their
/// recording order, and (on the timeline) the live native log's events by
/// their log order. [`interleaved_by_store_keys`] keys the sources apart
/// before it interleaves them (M5 round E2), so an approval that is the last
/// SQL row is ordered at the end of its second, not at the first
/// recording-only event or live log line.
///
/// Applied to a history this order has already sorted, merged or not, it
/// gives the same keys, so a reader of [`load_session_events`] may key it
/// again (the task stream and the paginated history do): a seconds-era event
/// keyed at the next event of its store sorts before that event with only
/// events of the same key between them, so its next event in the sorted
/// history has its key; one keyed at the last millisecond of its second is
/// followed by an event of that millisecond or of a later second.
pub(crate) fn chronological_keys(events: &[SessionEvent]) -> Vec<u64> {
    let mut keys = vec![0; events.len()];
    let mut next_key: Option<u64> = None;
    for (index, event) in events.iter().enumerate().rev() {
        // The key, and whether a seconds-era budget event stored before
        // this one may take it: only a millisecond time of this event's own.
        let (key, in_second) = match event {
            SessionEvent::BudgetCircuitBreakerTripped(trip)
                if trip.timestamp < SECONDS_TIMESTAMP_BOUND
                    && trip.timestamp == trip.tripped_at_ms / 1_000 =>
            {
                (trip.tripped_at_ms, true)
            }
            SessionEvent::BudgetOverrideApproved(_) | SessionEvent::SpendWarning(_)
                if event.timestamp() < SECONDS_TIMESTAMP_BOUND =>
            {
                let second = event.timestamp().saturating_mul(1_000);
                let last = second.saturating_add(999);
                (
                    next_key.filter(|next| (second..=last).contains(next)).unwrap_or(last),
                    true,
                )
            }
            // Every other event at the millisecond time it is served with
            // ([`session_event_timestamp_ms`]): the events dated in whole
            // seconds (the badge, usage and deep-research events, whose
            // specs keep that unit) at the start of their second. Keyed by
            // the raw seconds they sorted ahead of every millisecond event
            // of the session, so the history's order disagreed with the
            // times it serves (`specs/REST-Service/API.md` § "Paginated
            // Event History";
            // `issues/2026-11-20-session-events-dated-in-seconds-sort-ahead-of-every-millisecond-event-in-the-history.org`).
            //
            // Such a start of a second says nothing of where in that second
            // a seconds-era approval stored before it came; taken, it would
            // sort the approval before the trip of that second it released.
            // So it is not offered to one, which falls to the end of its
            // second as it did when these events were keyed by raw seconds.
            other => (
                session_event_timestamp_ms(other),
                other.timestamp() >= SECONDS_TIMESTAMP_BOUND,
            ),
        };
        keys[index] = key;
        next_key = in_second.then_some(key);
    }
    keys
}

fn status_counts(events: &[SessionEvent]) -> Vec<(SessionStatus, usize)> {
    let mut counts = Vec::new();
    for event in events {
        let SessionEvent::Status(status) = event else {
            continue;
        };
        if let Some((_, count)) =
            counts.iter_mut().find(|(candidate, _)| candidate == &status.status)
        {
            *count += 1;
        } else {
            counts.push((status.status.clone(), 1));
        }
    }
    counts
}

fn consume_status_count(counts: &mut Vec<(SessionStatus, usize)>, status: &SessionStatus) -> bool {
    let Some((_, count)) = counts.iter_mut().find(|(candidate, _)| candidate == status) else {
        return false;
    };
    *count -= 1;
    if *count == 0 {
        counts.retain(|(_, count)| *count > 0);
    }
    true
}

async fn session_snapshot_records(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Vec<FsSnapshotRecord>> {
    let store = FsSnapshotStore::new(state.db.as_ref(), tenant_ctx);
    store
        .list_by_session(session_id)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to load session snapshots: {err}")))
}

async fn event_anchor_for_session(
    state: &AppState,
    session_id: &str,
) -> (Option<usize>, Option<u64>) {
    let events = load_session_events(state, session_id, "event_anchor").await;
    events
        .iter()
        .enumerate()
        .next_back()
        .map(|(idx, event)| (Some(idx), Some(event.timestamp())))
        .unwrap_or((None, None))
}

async fn persist_timeline_snapshot_record(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    snapshot: &SnapshotMetadata,
    mut metadata: TimelineSnapshotMetadata,
    executor_id: Option<&str>,
) -> ServerResult<()> {
    let provider = match executor_id {
        Some(executor_id) => {
            metadata.executor = Some(ExecutorHeldSnapshot {
                executor_id: executor_id.to_string(),
                snapshot: snapshot.clone(),
            });
            EXECUTOR_SNAPSHOT_PROVIDER
        }
        None => "agentharborfs",
    };
    let has_session_row = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await?
        .is_some();
    if !has_session_row {
        warn!(
            session_id = %session_id,
            snapshot_id = %snapshot.id,
            "skipping timeline snapshot metadata persistence for AHR-only legacy session"
        );
        return Ok(());
    }

    let store = FsSnapshotStore::new(state.db.as_ref(), tenant_ctx);
    let record = FsSnapshotRecord {
        id: 0,
        session_id: session_id.to_string(),
        ts: snapshot.created_at.to_rfc3339(),
        provider: provider.to_string(),
        ref_: Some(snapshot.id.clone()),
        path: Some(snapshot.workspace_path.clone()),
        parent_id: None,
        metadata: Some(serde_json::to_string(&metadata).map_err(|err| {
            ServerError::Internal(format!("failed to serialize snapshot metadata: {err}"))
        })?),
    };
    store.insert(&record).await.map_err(|err| {
        ServerError::Internal(format!("failed to persist timeline snapshot: {err}"))
    })?;
    Ok(())
}

fn nearest_snapshot_for_event(
    event_timestamp: u64,
    snapshots: &[SnapshotMetadata],
) -> Option<&SnapshotMetadata> {
    let event_time = event_timestamp_to_datetime(event_timestamp)?;
    snapshots
        .iter()
        .filter(|snapshot| snapshot.created_at <= event_time)
        .max_by(|left, right| left.created_at.cmp(&right.created_at))
        .or_else(|| snapshots.first())
}

async fn build_timeline_data(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<TimelineData> {
    let mut internal_session = require_tenant_session(state, tenant_ctx, session_id).await?;

    // The authorization above already rebuilt the session's history; it is
    // the same merge `load_session_events` would read a second time.
    let events = with_live_native_log(
        std::mem::take(&mut internal_session.events),
        load_live_native_session_log_events(session_id, &internal_session.session).await,
    );

    let records = session_snapshot_records(state, tenant_ctx, session_id).await?;
    // A hosted session's snapshots are held by its executor; the server holds
    // only their registry entries.
    let mut snapshots = if crate::hosted_workspace::served_by_executors(state) {
        executor_snapshots_from_records(&records)
    } else {
        state
            .agentharborfs_snapshots
            .list_snapshots_for_tenant(
                &ListSnapshotsQuery {
                    workspace_path: None,
                    session_id: Some(session_id.to_string()),
                    branch_id: None,
                },
                &tenant_id_string(tenant_ctx),
                false,
            )?
            .snapshots
    };
    snapshots.sort_by(|left, right| {
        left.created_at.cmp(&right.created_at).then_with(|| left.id.cmp(&right.id))
    });

    let metadata_by_ref = timeline_metadata_keyed_by_ref(&records);
    let base_time = choose_base_time(&internal_session, &events, &snapshots);

    let branches = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                org_id: None,
                task_id: None,
                ..FilterQuery::default()
            },
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await
        .unwrap_or_default();
    let mut branches_by_snapshot: HashMap<String, Vec<String>> = HashMap::new();
    for branch in branches {
        if branch
            .forked_from
            .as_ref()
            .is_some_and(|fork| fork.parent_session_id == session_id)
        {
            if let Some(fork) = branch.forked_from.as_ref() {
                branches_by_snapshot
                    .entry(fork.snapshot.id.clone())
                    .or_default()
                    .push(branch.id.clone());
            }
        }
    }

    let provider_label = session_snapshot_provider_label(&internal_session.session.workspace);
    // The session's current/active snapshot is the most recent one on the
    // timeline; it is pinned so time-travel/branch flows are not broken.
    let active_snapshot_id = snapshots
        .iter()
        .max_by(|left, right| {
            left.created_at.cmp(&right.created_at).then_with(|| left.id.cmp(&right.id))
        })
        .map(|snapshot| snapshot.id.clone());

    let mut fs_snapshots = Vec::new();
    for snapshot in &snapshots {
        let metadata = metadata_by_ref
            .get(&snapshot.id)
            .or_else(|| metadata_by_ref.get(&snapshot.content_id))
            .cloned()
            .unwrap_or_default();
        let label = metadata
            .label
            .clone()
            .or_else(|| snapshot.name.clone())
            .unwrap_or_else(|| snapshot.id.clone());
        let moment_id = metadata.moment_id.clone().or_else(|| snapshot.name.clone());
        let used_in_branches = branches_by_snapshot.get(&snapshot.id).cloned().unwrap_or_default();
        let nominal_bytes = snapshot.size_bytes;
        let reportability = session_snapshot_reportability(&provider_label, nominal_bytes);
        let is_active = active_snapshot_id.as_deref() == Some(snapshot.id.as_str());
        let pin_reason = snapshot_pin_reason(is_active, !used_in_branches.is_empty());
        fs_snapshots.push(SessionFsSnapshot {
            id: snapshot.id.clone(),
            ts: relative_seconds(base_time, snapshot.created_at),
            label,
            provider: provider_label.clone(),
            snapshot: SessionFsSnapshotRef {
                id: snapshot.id.clone(),
                content_id: snapshot.content_id.clone(),
                mount: Some(snapshot.workspace_path.clone()),
                size_bytes: snapshot.size_bytes,
                created_at: snapshot.created_at,
            },
            nominal_bytes,
            reclaimable_bytes: reportability.reclaimable_bytes(),
            reportability: reportability.label().to_string(),
            pinned: pin_reason.is_some(),
            pinned_reason: pin_reason.map(|reason| reason.label().to_string()),
            branchable: true,
            used_in_branches,
            description: metadata.description.clone(),
            kind: metadata.kind.clone().or_else(|| Some("snapshot".to_string())),
            moment_id,
            event_index: metadata.event_index,
            event_timestamp: metadata.event_timestamp,
        });
    }

    let mut moments = session_event_timeline_moments(&events, &snapshots, base_time);
    let mut moment_ids = moments.iter().map(|moment| moment.id.clone()).collect::<HashSet<_>>();

    for snapshot in &fs_snapshots {
        let moment_id = snapshot.moment_id.clone().unwrap_or_else(|| snapshot.id.clone());
        if !moment_ids.insert(moment_id.clone()) {
            continue;
        }
        let kind = snapshot.kind.clone().unwrap_or_else(|| "snapshot".to_string());
        moments.push(SessionMoment {
            id: moment_id,
            ts: snapshot.ts,
            label: snapshot.label.clone(),
            kind: kind.clone(),
            type_: if kind == "moment" {
                "user".to_string()
            } else {
                "snapshot".to_string()
            },
            description: snapshot.description.clone(),
            fs_snapshot_id: Some(snapshot.id.clone()),
            snapshot_id: Some(snapshot.id.clone()),
            event_index: snapshot.event_index,
            event_timestamp: snapshot.event_timestamp,
        });
    }

    moments.sort_by(|left, right| {
        left.ts
            .partial_cmp(&right.ts)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.id.cmp(&right.id))
    });

    let duration_sec = fs_snapshots
        .iter()
        .map(|snapshot| snapshot.ts)
        .chain(moments.iter().map(|moment| moment.ts))
        .fold(0.0_f64, f64::max);

    Ok(TimelineData {
        session: internal_session.session,
        events,
        snapshots,
        fs_snapshots,
        moments,
        base_time,
        duration_sec,
    })
}

fn session_event_timeline_moments(
    events: &[SessionEvent],
    snapshots: &[SnapshotMetadata],
    base_time: DateTime<Utc>,
) -> Vec<SessionMoment> {
    events
        .iter()
        .enumerate()
        .map(|(idx, event)| {
            let timestamp = event.timestamp();
            let event_time = session_event_datetime(event).unwrap_or(base_time);
            let snapshot = nearest_snapshot_for_event(timestamp, snapshots);
            SessionMoment {
                id: format!("event-{idx}"),
                ts: relative_seconds(base_time, event_time),
                label: event_label(event),
                kind: "event".to_string(),
                type_: event_kind(event).to_string(),
                description: event_timeline_description(event),
                fs_snapshot_id: snapshot.map(|snapshot| snapshot.id.clone()),
                snapshot_id: snapshot.map(|snapshot| snapshot.id.clone()),
                event_index: Some(idx),
                event_timestamp: Some(timestamp),
            }
        })
        .collect()
}

fn timeline_elapsed_time(data: &TimelineData) -> f64 {
    let wall_clock_time = data
        .session
        .ended_at
        .or_else(|| data.session.started_at.map(|_| Utc::now()))
        .map(|time| relative_seconds(data.base_time, time))
        .unwrap_or(data.duration_sec);
    data.duration_sec.max(wall_clock_time)
}

fn timeline_response(data: &TimelineData) -> SessionTimelineResponse {
    let has_input = data
        .events
        .iter()
        .any(|event| matches!(event, SessionEvent::UserInput(_) | SessionEvent::Log(_)));
    let current_time = timeline_elapsed_time(data);
    SessionTimelineResponse {
        session_id: data.session.id.clone(),
        duration_sec: current_time,
        current_time,
        recording: Some(SessionTimelineRecording {
            format: "ahr-json".to_string(),
            uri: Some(format!("/api/v1/sessions/{}/recording", data.session.id)),
            width: None,
            height: None,
            has_input,
        }),
        moments: data.moments.clone(),
        fs_snapshots: data.fs_snapshots.clone(),
    }
}

fn snapshot_ts_from_timeline(data: &TimelineData, snapshot_id: &str) -> f64 {
    data.fs_snapshots
        .iter()
        .find(|entry| entry.id == snapshot_id || entry.snapshot.content_id == snapshot_id)
        .map(|entry| entry.ts)
        .unwrap_or(data.duration_sec)
}

fn find_snapshot_by_id<'a>(
    snapshots: &'a [SnapshotMetadata],
    id: &str,
) -> Option<&'a SnapshotMetadata> {
    snapshots.iter().find(|snapshot| snapshot.id == id || snapshot.content_id == id)
}

fn find_snapshot_by_moment<'a>(
    data: &'a TimelineData,
    moment_id: &str,
) -> Option<&'a SnapshotMetadata> {
    if let Some(moment) = data.moments.iter().find(|moment| moment.id == moment_id) {
        if let Some(snapshot_id) =
            moment.fs_snapshot_id.as_deref().or(moment.snapshot_id.as_deref())
        {
            if let Some(snapshot) = find_snapshot_by_id(&data.snapshots, snapshot_id) {
                return Some(snapshot);
            }
        }
    }
    data.snapshots.iter().find(|snapshot| {
        snapshot.id == moment_id
            || snapshot.content_id == moment_id
            || snapshot.name.as_deref() == Some(moment_id)
    })
}

fn find_snapshot_by_ts(data: &TimelineData, ts: f64) -> Option<&SnapshotMetadata> {
    let target_millis = (ts.max(0.0) * 1000.0).round() as i64;
    let target_time = data.base_time + chrono::Duration::milliseconds(target_millis);
    data.snapshots
        .iter()
        .filter(|snapshot| snapshot.created_at <= target_time)
        .max_by(|left, right| left.created_at.cmp(&right.created_at))
        .or_else(|| data.snapshots.first())
}

async fn resolve_timeline_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    snapshot_id: Option<&str>,
    fs_snapshot_id: Option<&str>,
    moment_id: Option<&str>,
    ts: Option<f64>,
) -> ServerResult<(TimelineData, SnapshotMetadata, f64)> {
    let data = build_timeline_data(state, tenant_ctx, session_id).await?;
    let snapshot = if let Some(id) = fs_snapshot_id.or(snapshot_id) {
        find_snapshot_by_id(&data.snapshots, id).cloned()
    } else if let Some(moment_id) = moment_id {
        find_snapshot_by_moment(&data, moment_id).cloned()
    } else if let Some(ts) = ts {
        find_snapshot_by_ts(&data, ts).cloned()
    } else {
        data.snapshots.last().cloned()
    }
    .ok_or_else(|| {
        if data.snapshots.is_empty() {
            ServerError::NotFound(format!(
                "no filesystem snapshots exist for session '{}'",
                session_id
            ))
        } else {
            ServerError::NotFound("timeline reference did not resolve to a snapshot".to_string())
        }
    })?;

    if snapshot.session_id.as_deref() != Some(session_id) {
        return Err(ServerError::BadRequest(format!(
            "snapshot '{}' does not belong to session '{}'",
            snapshot.id, session_id
        )));
    }

    let seek_ts = if let Some(ts) = ts {
        ts.max(0.0)
    } else {
        snapshot_ts_from_timeline(&data, &snapshot.id)
    };
    Ok((data, snapshot, seek_ts))
}

async fn resolve_branch_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_id: &str,
    request: &SessionBranchRequest,
) -> ServerResult<SnapshotMetadata> {
    if request.snapshot_id.is_none() && request.moment_id.is_none() {
        return Err(ServerError::BadRequest(
            "snapshotId or momentId is required".to_string(),
        ));
    }

    let snapshot_by_id = request
        .snapshot_id
        .as_deref()
        .map(|id| {
            require_agentharborfs_snapshot_access(state, tenant_ctx, id)?;
            state.agentharborfs_snapshots.get_snapshot(id)
        })
        .transpose()?;

    let snapshot_by_moment = if let Some(moment_id) = request.moment_id.as_deref() {
        let snapshots = state
            .agentharborfs_snapshots
            .list_snapshots_for_tenant(
                &ListSnapshotsQuery {
                    workspace_path: None,
                    session_id: Some(parent_session_id.to_string()),
                    branch_id: None,
                },
                &tenant_id_string(tenant_ctx),
                false,
            )?
            .snapshots;
        snapshots.into_iter().find(|snapshot| {
            snapshot.id == moment_id
                || snapshot.content_id == moment_id
                || snapshot.name.as_deref() == Some(moment_id)
        })
    } else {
        None
    };

    let snapshot = match (snapshot_by_id, snapshot_by_moment) {
        (Some(snapshot), Some(moment_snapshot)) => {
            if snapshot.id != moment_snapshot.id
                && snapshot.content_id != moment_snapshot.content_id
            {
                return Err(ServerError::BadRequest(format!(
                    "snapshotId '{}' does not match momentId '{}'",
                    snapshot.id,
                    request.moment_id.as_deref().unwrap_or_default()
                )));
            }
            snapshot
        }
        (Some(snapshot), None) => snapshot,
        (None, Some(snapshot)) => snapshot,
        (None, None) => {
            return Err(ServerError::NotFound(format!(
                "moment '{}' did not resolve to a snapshot for session '{}'",
                request.moment_id.as_deref().unwrap_or_default(),
                parent_session_id
            )));
        }
    };

    if snapshot.session_id.as_deref() != Some(parent_session_id) {
        return Err(ServerError::BadRequest(format!(
            "snapshot '{}' does not belong to session '{}'",
            snapshot.id, parent_session_id
        )));
    }

    Ok(snapshot)
}

/// A session one of this module's creation paths places on an organization
/// executor (see [`crate::hosted_placement`]).
pub(crate) struct HostedSessionSpec {
    pub(crate) internal: InternalSession,
    pub(crate) record: ah_local_db::SessionRecord,
    pub(crate) launch_params: Option<TaskLaunchParamsRecord>,
    pub(crate) task_id: Option<String>,
    pub(crate) team: Option<ah_local_db::TeamId>,
    /// The workspace on the executor (`None`: the executor's default).
    pub(crate) cwd: Option<String>,
    pub(crate) fs_snapshots: Option<String>,
    /// The principal the session is placed for, which unlocks that person's
    /// own self-enrolled executors (Fleet Connect M1 §2.4.5).
    pub(crate) owner_user: Option<String>,
}

/// Place a session created outside `POST /api/v1/tasks` (a direct
/// `POST /api/v1/sessions`, or ACP `session/new`) on one of its organization's
/// executors: the session's team scopes the candidates, and a session bound to
/// a task prefers the executor the task already runs on (its workspace is a
/// path there). Nothing connected is a `503`, as for `POST /api/v1/tasks`.
///
/// The returned job is started by the caller with
/// [`crate::hosted_placement::spawn_jobs`] once the session's other records
/// exist.
pub(crate) async fn place_hosted_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    spec: HostedSessionSpec,
) -> ServerResult<crate::hosted_placement::HostedByoExecutionJob> {
    let preferred = match spec.task_id.as_ref() {
        Some(task_id) => {
            let sessions = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
                .get_sessions(&TaskId(task_id.clone()))
                .await
                .map_err(|err| {
                    ServerError::Internal(format!("Failed to read the task's sessions: {err}"))
                })?;
            crate::hosted_placement::task_executor(
                state,
                tenant_ctx,
                &sessions.into_iter().map(|session| session.id).collect::<Vec<_>>(),
            )
            .await?
        }
        None => None,
    };
    // A session whose role the server assembles a prompt for runs only where
    // the executor delivers it (Enabled-Practices EP2).
    let required_features = crate::hosted_placement::prompt_snapshot_requirements(
        &spec.internal.session.task.labels,
        &spec.internal.session.agent.agent.software.to_string(),
    );
    let query = crate::hosted_placement::PlacementQuery {
        team: spec.team.as_ref().map(ah_local_db::TeamId::as_str),
        preferred_executor: preferred.as_deref(),
        required_features: &required_features,
        owner_user: spec.owner_user.as_deref(),
        ..Default::default()
    };
    let executor_id = crate::hosted_placement::choose_executor(state, tenant_ctx, &query)
        .await?
        .map_err(crate::hosted_placement::PlacementRefusal::into_unavailable)?;
    let agent = &spec.internal.session.agent;
    let execute = crate::hosted_placement::execute_agent_request(
        &spec.record.id,
        &agent.agent.software.to_string(),
        &agent.model,
        &spec.internal.session.task.prompt,
        spec.cwd,
        spec.fs_snapshots,
        Vec::new(),
    );
    crate::hosted_placement::place_session(
        state,
        tenant_ctx,
        crate::hosted_placement::PlacedSession {
            internal: spec.internal,
            record: spec.record,
            launch_params: spec.launch_params,
            task_id: spec.task_id,
            team: spec.team,
            executor_id,
            request: execute,
            extensions_request: None,
            workspace_uid: None,
        },
    )
    .await
}

/// Create a new session within a task
///
/// POST /api/v1/sessions
///
/// This endpoint allows creating sessions for each phase of a long-horizon task.
/// Sessions can be:
/// - Standalone: Created without a task_id for simple, one-off executions
/// - Task-bound: Created with a task_id for multi-session long-horizon tasks
///
/// When task_id is provided, the session inherits workspace settings from the task
/// unless explicitly overridden. The role field identifies the session's function
/// in the loop (implementation, coordinator, reviewer, supervisor).
///
/// # Tenant Isolation
///
/// The TenantContext is extracted from request extensions (injected by the tenant
/// middleware). In single-user mode, this is always the default tenant. In multi-tenant
/// mode, it's extracted from the JWT claims.
#[utoipa::path(
    post,
    path = "/api/v1/sessions",
    request_body = CreateSessionRequest,
    responses(
        (status = 201, description = "Session created successfully", body = CreateSessionResponse),
        (status = 400, description = "Invalid request"),
        (status = 404, description = "Task not found (if task_id provided)"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    sdk_caller: Option<Extension<crate::sdk_auth::SdkAuthContext>>,
    State(state): State<AppState>,
    Json(request): Json<CreateSessionRequest>,
) -> ServerResult<Json<CreateSessionResponse>> {
    use ah_local_db::models::{SessionRecord, SessionStore as DbSessionStore};

    // The server's own launch/workspace record is not a caller's to write —
    // the same refusal `POST /api/v1/tasks` and the SDK spawn make.
    crate::sub_session_workspace::refuse_server_owned_launch_labels(&request.labels)
        .map_err(ServerError::BadRequest)?;

    // Validate prompt is not empty
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Prompt cannot be empty".to_string(),
        ));
    }
    validate_create_session_acp_launch_command(&request, state.config.deployment_mode)?;
    crate::shield_refusal::refuse_a_request(request.secret_shielding.as_ref())?;
    crate::handlers::tasks::refuse_posture_with_disabled_sandbox(request.sandbox.as_ref(), None)?;
    // A session created here has no contract that records where its sudo
    // settings came from, so its launch would be refused
    // (`crate::sudo_authority`).
    let sudo = request.sandbox.as_ref().and_then(|sandbox| sandbox.sudo.as_ref());
    if sudo.is_some_and(|sudo| sudo.is_armed()) {
        return Err(ServerError::Forbidden(
            "a session request may not allow sudo commands; create a task instead".to_string(),
        ));
    }
    // SH-AREQ2: the refusal names the rule broken, never the name sent.
    if let Some(name) = request.name.as_deref() {
        ah_domain_types::session_handle::SessionName::parse(name).map_err(|error| {
            ServerError::BadRequest(format!("name is not a session name: {error}"))
        })?;
    }
    // A hosted deployment places this session on one of the org's own
    // executors and never runs it here (Hosted-Tenant-Isolation.md "Hosted
    // session placement"); one with no executor gateway refuses outright.
    let hosted = crate::hosted_placement::refuse_unavailable_execution(&state.config)?
        == crate::hosted_placement::SessionExecution::OrgExecutor;
    // A placed session is not given a sandbox restriction its executor's
    // launch does not carry (`hosted_placement`).
    if hosted {
        crate::hosted_placement::refuse_restrictions_a_placed_launch_drops(
            request.sandbox.as_ref(),
            crate::hosted_placement::PLACED_REQUEST_INSTEAD,
        )
        .map_err(ServerError::BadRequest)?;
    }
    crate::session_sandbox_over_acp::refuse_restrictions(
        request.sandbox.as_ref(),
        request.agent.as_ref(),
    )?;
    if let Some(why) = crate::handlers::tasks::sandbox_profile_problem(request.sandbox.as_ref()) {
        return Err(ServerError::BadRequest(why));
    }
    if let Some(sandbox) = &request.sandbox {
        crate::handlers::tasks::validate_sandbox_posture_for(sandbox, request.agent.as_slice())?;
    }
    // Completion criteria are evaluated by this server's executor only
    // (Task-Completion-Criteria.md TCC-AREQ1, TCC-AREQ9).
    crate::completion_criteria::admit_completion_criteria(
        request.completion_criteria.as_ref(),
        request
            .sandbox
            .as_ref()
            .map(|sandbox| sandbox.rw_paths.as_slice())
            .unwrap_or_default(),
        state.config.deployment_mode,
        hosted,
        request.task_executor.as_ref().is_none_or(|executor| {
            executor.engine == ah_rest_api_contract::TaskExecutorEngineConfig::Native
        }),
    )?;
    // Only the server's user may name a validator (TCC-AREQ9). The SDK
    // allow-list keeps an SDK token off this route today; the check keeps
    // any future delegated path to it from naming one.
    crate::completion_criteria::admit_validator_caller(
        request.completion_criteria.as_ref(),
        crate::completion_criteria::CriteriaCaller::of_request(sdk_caller.is_some()),
    )?;

    // The front-end the session records as its origin (FES-AREQ10).
    let origin_front_end = crate::models::origin_front_end_of(
        state.session_store.as_ref(),
        request.origin_front_end.as_ref(),
        request.parent_session_id.as_deref(),
    )
    .await
    .map_err(|error| ServerError::Internal(format!("{error:#}")))?;

    // Use workspace path from the request
    let output = request.output.unwrap_or_default();
    let workspace_path = request.workspace_path.clone();
    let task_id = request.task_id.clone();

    // Validate workspace path if provided. A hosted session's workspace is a
    // path on its executor, which this server neither reads nor checks against
    // its own filesystem layout: it is checked lexically, and the executor
    // checks it against the roots it serves (the same rule `POST
    // /api/v1/tasks` applies).
    if let Some(ws_path) = workspace_path.as_ref() {
        let checked = if hosted {
            crate::hosted_workspace::validate_executor_workspace_path(ws_path)
        } else {
            validate_workspace_path(ws_path, &state.config.execution)
        };
        checked.map_err(|e| {
            tracing::warn!(
                workspace_path = %ws_path,
                error = %e,
                "Workspace path validation failed - rejecting session creation"
            );
            ServerError::BadRequest(e)
        })?;
    }

    if let Some(task_id) = task_id.as_ref() {
        let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
        let task = task_store
            .get(&TaskId(task_id.clone()))
            .await
            .map_err(|err| ServerError::Internal(format!("Failed to look up task: {err}")))?
            .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;
        // The session is given no limit of the task and may work only in the
        // task's workspace (`crate::task_limits`).
        Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
            &state.db,
            &state.db,
            &tenant_ctx,
            Some(task_id),
            crate::task_limits::Entry::Added {
                workspace: workspace_path.as_deref(),
                task_workspace: task.workspace_path.as_deref(),
                on_executor: hosted,
            },
        ))
        .await?;
    }

    // Generate a session ID
    let session_id = uuid::Uuid::new_v4().to_string();

    // Create the session record using the tenant context from the request.
    // Org-Team OT4: stamp the active team so team-scoped dashboards can filter
    // this session; `team = None` leaves it org-level.
    let session_store = DbSessionStore::for_database(state.db.as_ref(), &tenant_ctx)
        .with_team(team_ctx.team().cloned());

    // Serialize sandbox config alongside runtime config for later retrieval.
    // We use a wrapper structure that includes both runtime and sandbox configs.
    let runtime_config_json = {
        #[derive(serde::Serialize)]
        struct ExtendedRuntimeConfig {
            output: OutputConfig,
            #[serde(skip_serializing_if = "Option::is_none")]
            sandbox: Option<SandboxConfig>,
        }
        let extended = ExtendedRuntimeConfig {
            output,
            sandbox: request.sandbox.clone(),
        };
        let mut config = serde_json::to_value(&extended).map_err(|err| {
            ServerError::Internal(format!(
                "failed to serialize runtime configuration for session {session_id}: {err}"
            ))
        })?;
        // The name the store claims for the session when its row is written
        // (Session-Handles.md SH-AREQ5); a held one is refused, as `409`.
        if let serde_json::Value::Object(map) = &mut config {
            // This server creates the session from the request
            // (`InternalSession::created_from_request`), read back after a
            // restart as the other server-created sessions' marker is.
            map.insert(
                crate::models::PERSISTED_CREATED_FROM_REQUEST_KEY.to_string(),
                json!(true),
            );
            if let Some(name) = request.name.as_deref() {
                map.insert(
                    ah_local_db::session_handles::RUNTIME_CONFIG_NAME_KEY.to_string(),
                    json!(name),
                );
            }
            if request.replace {
                map.insert(
                    ah_local_db::session_handles::RUNTIME_CONFIG_REPLACE_KEY.to_string(),
                    json!(true),
                );
            }
            // The Manager's consent, under the key a task's is persisted
            // under, so a restarted server reads it back the same way
            // (Manager-Agent.md FM-AREQ8).
            if let Some(manager) = request.manager.as_ref() {
                let value = serde_json::to_value(manager).map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to serialize the Manager settings of session {session_id}: {err}"
                    ))
                })?;
                map.insert(
                    crate::models::PERSISTED_MANAGER_REQUEST_KEY.to_string(),
                    value,
                );
            }
            // The completion criteria, under the key a task's are persisted
            // under, so every turn and a restarted server evaluate the same
            // ones (Task-Completion-Criteria.md TCC-AREQ1).
            if let Some(criteria) = request.completion_criteria.as_ref() {
                let value = serde_json::to_value(criteria).map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to serialize the completion criteria of session {session_id}: {err}"
                    ))
                })?;
                map.insert(
                    crate::models::PERSISTED_COMPLETION_CRITERIA_KEY.to_string(),
                    value,
                );
            }
        }
        Some(config.to_string())
    };

    // The order is kept as the request gives it: `parentSessionIds` first, in
    // its own order, then `parentSessionId` (the fan-out parent) when it is
    // not among them. The first entry is the session's spawner — the session
    // a blocker message names and the one a deletion's reason is delivered to
    // (`specs/Session-Activity-States.md` § Abandoning a session is deleting
    // it) — so a client naming both lists the spawner first in
    // `parentSessionIds`; one naming only `parentSessionId` gets it first.
    let mut parent_session_ids = request.parent_session_ids.clone();
    if let Some(parent_id) = request.parent_session_id.as_ref() {
        if !parent_session_ids.iter().any(|id| id == parent_id) {
            parent_session_ids.push(parent_id.clone());
        }
    }
    require_tenant_parent_sessions(
        &state,
        &tenant_ctx,
        &parent_session_ids,
        request.continues_from.as_deref(),
    )
    .await?;

    let serialized_agent_config =
        request.agent.as_ref().map(serde_json::to_string).transpose().map_err(|err| {
            ServerError::Internal(format!(
                "failed to serialize agent configuration for session {session_id}: {err}"
            ))
        })?;
    // One encoding of parentage for the whole tree. This route used to spell it
    // itself, `ah review`'s registrar spelled it a second way, and the durable
    // session store a third; three spellings of one fact is how a `children`
    // query comes to answer correctly for sessions one route created and wrongly
    // for the others.
    let session_parentage = ah_local_db::SpawnParentage::from_ids(&parent_session_ids);
    let session_record = SessionRecord {
        id: session_id.clone(),
        task_id: request.task_id.clone(),
        role: request
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                request
                    .labels
                    .get("sdk.role")
                    .or_else(|| request.labels.get("role"))
                    .map(|role| role.trim())
                    .filter(|role| !role.is_empty())
                    .map(ToOwned::to_owned)
            }),
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "queued".to_string(),
        log_path: None,
        workspace_path: workspace_path.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        agent_config: serialized_agent_config,
        runtime_config: runtime_config_json,
        parent_session_ids: session_parentage.encode(),
        continues_from: request.continues_from.clone(),
        forked_from_session_id: request.parent_session_id.clone(),
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: origin_front_end.clone(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    };

    // Create TaskLaunchParamsRecord with the prompt so the executor can run the agent.
    // This record is required by the TaskExecutor to get the prompt and other launch params.
    let task_launch_params = TaskLaunchParamsRecord {
        id: 0, // Will be set by database
        session_id: session_id.clone(),
        prompt: request.prompt.clone(),
        repo_url: None,
        branch: None,
        commit: None,
        delivery: None,
        instances: None,
        labels: if request.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&request.labels).unwrap_or_default())
        },
        browser_automation: 1, // Default enabled
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    };

    // One transaction: a queued row is runnable by every executor polling the
    // shared database, so it must never be visible without the prompt and
    // labels it is launched with. A hosted session is written by its
    // placement instead, in the transaction that also assigns its executor.
    if !hosted {
        session_store
            .insert_with_launch_params(&session_record, &task_launch_params)
            .await
            .map_err(|e| match e {
                // The caller's conflict, naming the session that holds the
                // name (SH-AREQ5).
                held @ ah_local_db::Error::SessionNameHeld { .. } => ServerError::Database(held),
                e => {
                    tracing::error!(error = %e, session_id = %session_id, "Failed to create session");
                    ServerError::Internal(format!("Failed to create session: {}", e))
                }
            })?;
    }

    let now = chrono::Utc::now();
    let internal_session = InternalSession {
        created_from_request: true,
        extensions_request: None,
        // The consent the evaluation scheduler enforces, as for a task.
        manager_request: request.manager.clone(),
        provisioned_workspace_cleanup: None,
        session: Session {
            cost: None,
            id: session_id.clone(),
            org_id: Some(tenant_id_string(&tenant_ctx)),
            project_id: None,
            task: TaskInfo {
                prompt: request.prompt.clone(),
                attachments: HashMap::new(),
                labels: request.labels.clone(),
            },
            agent: request.agent.clone().unwrap_or_else(default_session_agent),
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::Off),
                transport: None,
                snapshot_provider: "in_place".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: workspace_path.clone().unwrap_or_else(|| "/tmp/workspace".to_string()),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: request.sandbox.clone(),
            llm_provider: None,
            status: SessionStatus::Queued,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            ended_at: None,
            parent_session_ids: parent_session_ids.clone(),
            continues_from: request.continues_from.clone(),
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: SessionLinks {
                self_link: format!("/api/v1/sessions/{}", session_id),
                events: format!("/api/v1/sessions/{}/events", session_id),
                logs: format!("/api/v1/sessions/{}/logs", session_id),
            },
            priority: Default::default(),
            origin_front_end: origin_front_end.clone(),
            allowed_tools: None,
        },
        logs: Vec::new(),
        events: Vec::new(),
        observed_timeline: None,
        output: Some(output),
        fleet_assignment: None,
        completion_criteria: request.completion_criteria.clone(),
    };
    let hosted_job = if hosted {
        Some(
            place_hosted_session(
                &state,
                &tenant_ctx,
                HostedSessionSpec {
                    internal: internal_session,
                    record: session_record,
                    launch_params: Some(task_launch_params),
                    task_id: task_id.clone(),
                    team: team_ctx.team().cloned(),
                    cwd: workspace_path.clone(),
                    fs_snapshots: None,
                    owner_user: principal.and_then(|Extension(principal)| principal.user_id),
                },
            )
            .await?,
        )
    } else {
        state
            .session_store
            .cache_persisted_session_for_team(
                internal_session,
                task_id.clone(),
                team_ctx.team(),
            )
            .await
            .map_err(|e| {
                tracing::error!(error = %e, session_id = %session_id, "Failed to cache persisted session");
                ServerError::Internal(format!("Failed to cache persisted session: {}", e))
            })?;
        None
    };

    // Register parent-child relationship for event fan-out if parent_session_id is provided
    if let Some(ref parent_id) = request.parent_session_id {
        let registered = state
            .session_store
            .register_parent_session(&session_id, parent_id)
            .await
            .map_err(|e| {
                tracing::error!(
                    error = %e,
                    session_id = %session_id,
                    parent_id = %parent_id,
                    "Failed to register parent session"
                );
                ServerError::Internal(format!("Failed to register parent session: {}", e))
            });
        if let Err(err) = registered {
            if hosted_job.is_some() {
                crate::hosted_placement::withdraw_placement(&state, &tenant_ctx, &session_id).await;
            }
            return Err(err);
        }
        tracing::info!(
            session_id = %session_id,
            parent_session_id = %parent_id,
            "Registered parent-child session relationship for event fan-out"
        );
    }
    if let Some(job) = hosted_job {
        crate::hosted_placement::spawn_jobs(&state, &tenant_ctx, vec![job]);
    }

    tracing::info!(
        session_id = %session_id,
        prompt_len = request.prompt.len(),
        has_sandbox = request.sandbox.is_some(),
        "Created session with task launch params"
    );

    Ok(Json(CreateSessionResponse {
        session_id: session_id.clone(),
        task_id,
        status: SessionStatus::Queued,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", session_id),
            events: format!("/api/v1/sessions/{}/events", session_id),
            logs: format!("/api/v1/sessions/{}/logs", session_id),
        },
    }))
}

/// `response` as the JSON bytes axum's `Json` writes, serialized on the
/// blocking pool ([`list_sessions_route`]).
async fn serialize_off_worker(response: SessionListResponse) -> ServerResult<Vec<u8>> {
    off_worker(move || serde_json::to_vec(&response)).await?.map_err(|error| {
        ServerError::Internal(format!("serializing the session list failed: {error}"))
    })
}

/// `GET /api/v1/sessions` as routed: [`list_sessions`], with its response
/// serialized on the blocking pool (production 0.6.18 HF6): a status-filtered
/// list's page can hold the whole store, and serializing 20,000 sessions held
/// an async worker for about 950 ms. The bytes are the ones axum's `Json`
/// writes. [`list_sessions`] keeps its signature for its callers.
pub async fn list_sessions_route(
    tenant_ctx: Extension<TenantContext>,
    team_ctx: Extension<ah_local_db::TeamContext>,
    state: State<AppState>,
    filters: Query<FilterQuery>,
    extensions: axum::http::Extensions,
) -> ServerResult<Response> {
    let Json(response) = list_sessions(tenant_ctx, team_ctx, state, filters, extensions).await?;
    let body = serialize_off_worker(response).await?;
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response())
}

/// List sessions with optional filtering
pub async fn list_sessions(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Query(filters): Query<FilterQuery>,
    extensions: axum::http::Extensions,
) -> ServerResult<Json<SessionListResponse>> {
    crate::session_list_filters::validate(&filters)?;
    // Hub Hot-Path Performance L4: a keyset page, `400` for a malformed
    // cursor before anything is read.
    let cursor = crate::session_list_cursor::requested(&filters)?;
    let live_recorder_session_ids = recorder_processes().await.session_ids();
    let org_id = tenant_id_string(&tenant_ctx);
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = allow_unscoped_sessions(&state);
    let has_recording_store = allow_unscoped && state.config.recordings_dir.is_some();
    let status_requires_recording_reconciliation = session_list_status_requires_reconciliation(
        &filters,
        !live_recorder_session_ids.is_empty(),
        has_recording_store,
    );
    let agent_requires_recording_reconciliation = filters.agent.is_some() && has_recording_store;
    let filtered_list_requires_recording_reconciliation =
        status_requires_recording_reconciliation || agent_requires_recording_reconciliation;
    let prefix_limit =
        session_list_prefix_limit(&filters, filtered_list_requires_recording_reconciliation)?;
    // Hub Hot-Path Performance HHP-M3: a list of the active sessions is
    // answered from the roster of active sessions, already reconciled with
    // their recordings and the recorders running now, without the store's
    // scan of the history; `None` when the roster cannot answer it.
    let roster_sessions = match Box::pin(crate::roster::list_active(
        &state,
        &org_id,
        team,
        &filters,
        &live_recorder_session_ids,
    ))
    .await
    {
        Ok(sessions) => sessions,
        Err(error) => {
            warn!(
                "listing the active sessions from the roster failed; listing from the store: {error:#}"
            );
            None
        }
    };
    let from_roster = roster_sessions.is_some();
    let legacy_candidates = if from_roster {
        Vec::new()
    } else {
        legacy_recording_candidates_for_list(&state, &tenant_ctx, &filters).await
    };
    let mut store_filters = filters.clone();
    if prefix_limit.is_none() {
        // The whole list is read and counted anyway; it is cut at the cursor
        // below, after the count.
        store_filters.after = None;
    }
    if status_requires_recording_reconciliation {
        // A recording can move a persisted row both into and out of the
        // requested status. Fetching only SQL matches would make that
        // reconciliation one-directional and corrupt totals.
        store_filters.status = None;
    }
    if agent_requires_recording_reconciliation {
        // Legacy task rows can recover their authoritative agent from recording
        // metadata. Filtering their conservative persisted projection first
        // would omit matches and produce incorrect totals.
        store_filters.agent = None;
    }
    let persisted_legacy_ids = state
        .session_store
        .existing_session_ids_for_team(&legacy_candidates, &org_id, team, allow_unscoped)
        .await?;
    let snapshot = match roster_sessions {
        Some(sessions) => crate::models::SessionListSnapshot {
            total: sessions.len(),
            sessions,
            persisted_agent_config_states: HashMap::new(),
        },
        None => {
            state
                .session_store
                .list_session_prefix_for_team(
                    &store_filters,
                    &org_id,
                    team,
                    allow_unscoped,
                    prefix_limit,
                )
                .await?
        }
    };

    // Sessions are already filtered by the session store. In single-user local
    // mode, also surface daemon-recorded foreground sessions that only have
    // durable events. This keeps direct launcher sessions inspectable while
    // preserving tenant-scoped hosted deployments.
    let mut filtered_sessions = snapshot.sessions;
    let persisted_agent_config_states = snapshot.persisted_agent_config_states;
    let store_candidate_count = filtered_sessions.len();
    let full_reconciliation = session_list_requests_full_reconciliation(&filters)
        || filtered_list_requires_recording_reconciliation;
    if from_roster {
        // Reconciled by the roster.
    } else if full_reconciliation {
        reconcile_listed_sessions_with_legacy_recordings(
            &state,
            &persisted_agent_config_states,
            &live_recorder_session_ids,
            &mut filtered_sessions,
        )
        .await?;
    } else {
        reconcile_listed_sessions_with_live_recorder_processes(
            &state,
            &mut filtered_sessions,
            &live_recorder_session_ids,
        )
        .await?;
    }
    filter_listed_off_worker(&mut filtered_sessions, &filters).await?;
    let reconciled_store_candidate_count = filtered_sessions.len();
    let appended_legacy = append_legacy_recording_sessions(
        &state,
        &tenant_ctx,
        &filters,
        &legacy_candidates,
        &persisted_legacy_ids,
        &live_recorder_session_ids,
        &mut filtered_sessions,
    )
    .await?;
    // Self-Hosted-Fleet M15: on the workstation's daemon, the sessions of its
    // connected servers, from its lifecycle index, with their origin. Added
    // before sorting and paging like the legacy recordings above: the page is
    // a window over local and fleet sessions together, and the store's prefix
    // still holds every local session that window can show.
    let fleet_candidates = crate::handlers::fleet_sessions::fleet_session_ids(&state, &filters);
    let local_fleet_ids = if fleet_candidates.is_empty() {
        HashSet::new()
    } else {
        state
            .session_store
            .existing_session_ids_for_team(&fleet_candidates, &org_id, team, allow_unscoped)
            .await?
    };
    // A connected server's session shows that server's wait state, not a
    // row of this one's.
    let fleet_only_ids = fleet_candidates
        .iter()
        .filter(|session_id| !local_fleet_ids.contains(*session_id))
        .cloned()
        .collect::<HashSet<_>>();
    // FES-AREQ10: on the daemon, its own sessions name this machine as their
    // host, as the fleet sessions appended next name theirs.
    crate::handlers::fleet_sessions::stamp_local_host(&state, filtered_sessions.iter_mut());
    let appended_fleet = crate::handlers::fleet_sessions::append_fleet_sessions(
        &state,
        &filters,
        &local_fleet_ids,
        &mut filtered_sessions,
    );
    sort_listed_off_worker(&mut filtered_sessions).await?;

    let removed_store_candidates =
        store_candidate_count.saturating_sub(reconciled_store_candidate_count);
    let total = if filtered_list_requires_recording_reconciliation {
        filtered_sessions.len()
    } else {
        snapshot
            .total
            .saturating_sub(removed_store_candidates)
            .saturating_add(
                listed_recording_only_count(
                    &state,
                    &tenant_ctx,
                    &filters,
                    from_roster,
                    appended_legacy,
                    (&org_id, team, allow_unscoped),
                )
                .await?,
            )
            .saturating_add(appended_fleet)
    };
    if let Some(cursor) = cursor.as_ref() {
        // Every source cut at the cursor, as the store cut its rows.
        filtered_sessions.retain(|session| cursor.precedes(session));
    }
    let (mut start, mut end, mut more) =
        session_list_page_window(&filters, total, filtered_sessions.len())?;
    let mut total = total;
    // `total` comes from the store's count and the reconciliation's
    // bookkeeping, the rows from separate reads. When they disagree (seen
    // under load on a test daemon whose reads also failed:
    // `issues/2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic.org`)
    // slicing by the count panicked the request. The rows collected are what
    // the page can show, so the count follows them.
    if end > filtered_sessions.len() {
        tracing::warn!(
            counted = total,
            collected = filtered_sessions.len(),
            "the session list counted more sessions than it collected; listing those collected"
        );
        total = filtered_sessions.len();
        (start, end, more) = session_list_page_window(&filters, total, filtered_sessions.len())?;
    }
    let listed_from = filters.offset.map(|_| start);
    filtered_sessions = filtered_sessions[start..end].to_vec();
    // The next page starts after this one's last session, before any is
    // left out of it below.
    let next_page = more
        .then(|| session_list_next_page(&filters, end, filtered_sessions.last()))
        .flatten();
    if !full_reconciliation {
        reconcile_listed_sessions_with_legacy_recordings(
            &state,
            &persisted_agent_config_states,
            &live_recorder_session_ids,
            &mut filtered_sessions,
        )
        .await?;
        apply_recording_reconciled_filters(&mut filtered_sessions, &filters);
    }
    // Each session's wait and state, copied from its persisted wait-state row
    // as the inbox and the session detail copy it, so the three agree
    // (`specs/Session-Activity-States.md` § The wait state is kept per
    // session). Only the page being returned.
    if crate::wait_state::rows_kept(&state) {
        crate::wait_state::copy_rows_into(
            &state,
            filtered_sessions
                .iter_mut()
                .filter(|session| !fleet_only_ids.contains(&session.id)),
        )
        .await;
    }

    // Triage without opening every report: the `outcome:` each settled
    // session's report states (`specs/Sub-Session-Reporting.md`). Only the
    // page being returned, and only where the report store is this machine's.
    if allow_unscoped {
        attach_local_report_outcomes(
            FsPath::new(&state.config.database_path),
            &mut filtered_sessions,
        )
        .await;
    }
    // Each session's prompt-cache warmth estimate (`specs/Inbox-Prioritization.md`
    // § "Where it lives"), for the page being returned only: the estimates
    // the tracker holds, with the others rebuilt in the background rather
    // than one whole history per row before the page is answered.
    // A request for the whole table (`perPage=0`) queues no rebuilds.
    state.cache_warmth.attach_held(
        &mut filtered_sessions,
        !session_list_requests_full_reconciliation(&filters),
    );
    // The `running` sessions whose recorder has not reconnected since this
    // daemon started (`specs/Live-Upgrades.md` OD-5).
    state.reconnect_window.attach(&mut filtered_sessions);
    // Each running session's checkpoint report as its runner last repeated
    // it: repetitions are noted in memory, not recorded (R1).
    state.checkpoint_liveness.attach(&mut filtered_sessions);
    // The running sessions whose runner is on an older build than the
    // installed one, or with an agent upgrade pending
    // (`specs/Live-Upgrades.md` § Display).
    state.upgrade_marks.attach(&mut filtered_sessions).await;
    // Each item's compact cost, for the page being returned only
    // (`specs/REST-Service/API.md` § list sessions, `cost`).
    crate::handlers::usage_summary::attach_list_costs(
        &state,
        &tenant_ctx,
        &extensions,
        &mut filtered_sessions,
    )
    .await;

    let response_total = session_list_response_total(total)?;
    Ok(Json(SessionListResponse {
        items: filtered_sessions,
        next_page,
        total: Some(response_total),
        offset: listed_from.map(session_list_response_total).transpose()?,
    }))
}

fn session_list_requests_full_reconciliation(filters: &FilterQuery) -> bool {
    filters.per_page == Some(0)
}

fn apply_recording_reconciled_filters(sessions: &mut Vec<Session>, filters: &FilterQuery) {
    if let Some(status) = filters.status.as_deref() {
        sessions.retain(|session| {
            ah_rest_api_contract::session_status_filter_matches(status, &session.status)
        });
    }
    if let Some(agent) = filters.agent.as_deref() {
        sessions.retain(|session| {
            agent.eq_ignore_ascii_case(&session.agent.agent.software.to_string())
        });
    }
}

fn session_list_status_requires_reconciliation(
    filters: &FilterQuery,
    has_live_recorder: bool,
    has_recording_store: bool,
) -> bool {
    filters.status.is_some() && (has_live_recorder || has_recording_store)
}

fn session_list_response_total(total: usize) -> ServerResult<u32> {
    u32::try_from(total).map_err(|_| {
        ServerError::Internal(format!(
            "session list total {total} exceeds the REST response capacity"
        ))
    })
}

fn session_list_prefix_limit(
    filters: &FilterQuery,
    status_requires_recording_reconciliation: bool,
) -> ServerResult<Option<usize>> {
    let page = filters.page.unwrap_or(DEFAULT_SESSION_LIST_PAGE);
    let per_page = filters.per_page.unwrap_or(DEFAULT_SESSION_LIST_PER_PAGE);
    if page == 0 {
        return Err(ServerError::BadRequest(
            "page must be at least 1".to_string(),
        ));
    }
    if per_page > MAX_SESSION_LIST_PER_PAGE {
        return Err(ServerError::BadRequest(format!(
            "perPage must be between 0 and {MAX_SESSION_LIST_PER_PAGE}"
        )));
    }
    // Recording state can move persisted rows both into and out of a status
    // filter, so that path must reconcile the full store-backed set. The
    // common unfiltered monitoring path stays bounded.
    if per_page == 0 || status_requires_recording_reconciliation {
        return Ok(None);
    }
    // A keyset page reads one session past its end: whether another page
    // follows.
    if filters.after.is_some() {
        return Ok(Some(per_page as usize + 1));
    }
    Ok(Some(session_list_window_end(filters, page, per_page)))
}

/// Where the requested page ends in the list: the prefix of the list it
/// needs.
fn session_list_window_end(filters: &FilterQuery, page: u32, per_page: u32) -> usize {
    let start = match filters.offset {
        Some(offset) => offset as usize,
        None => (page.saturating_sub(1) as usize).saturating_mul(per_page as usize),
    };
    start.saturating_add(per_page as usize)
}

/// The window of the list a request names, `start..end`, and whether more
/// sessions follow it. `total` counts the whole list; `collected` is the
/// number of sessions gathered for the window, which for a keyset page
/// (`after`) are the sessions from the cursor on, one more than a page when
/// another page follows.
fn session_list_page_window(
    filters: &FilterQuery,
    total: usize,
    collected: usize,
) -> ServerResult<(usize, usize, bool)> {
    let page = filters.page.unwrap_or(DEFAULT_SESSION_LIST_PAGE);
    let per_page = filters.per_page.unwrap_or(DEFAULT_SESSION_LIST_PER_PAGE);

    if page == 0 {
        return Err(ServerError::BadRequest(
            "page must be at least 1".to_string(),
        ));
    }
    if per_page > MAX_SESSION_LIST_PER_PAGE {
        return Err(ServerError::BadRequest(format!(
            "perPage must be between 0 and {MAX_SESSION_LIST_PER_PAGE}"
        )));
    }
    if per_page == 0 {
        return Ok((0, total, false));
    }
    let per_page_usize = per_page as usize;
    if filters.after.is_some() {
        return Ok((0, per_page_usize.min(collected), collected > per_page_usize));
    }

    let unclamped_end = session_list_window_end(filters, page, per_page);
    let start = unclamped_end.saturating_sub(per_page_usize).min(total);
    let end = unclamped_end.min(total);
    Ok((start, end, unclamped_end < total))
}

/// The request for the page after one that ends at `end` with `last`: a
/// keyset page after `last` (Hub Hot-Path Performance L4), or, for a reader
/// paging by `offset`, the offset where it ends. `None` when a keyset page
/// has no last session to start after.
fn session_list_next_page(
    filters: &FilterQuery,
    end: usize,
    last: Option<&Session>,
) -> Option<String> {
    let per_page = filters.per_page.unwrap_or(DEFAULT_SESSION_LIST_PER_PAGE);
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if let Some(status) = &filters.status {
        serializer.append_pair("status", status);
    }
    if let Some(agent) = &filters.agent {
        serializer.append_pair("agent", agent);
    }
    if let Some(project_id) = &filters.project_id {
        serializer.append_pair("project_id", project_id);
    }
    if let Some(org_id) = &filters.org_id {
        serializer.append_pair("org_id", org_id);
    }
    if let Some(task_id) = &filters.task_id {
        serializer.append_pair("task_id", task_id);
    }
    if let Some(handle) = &filters.handle {
        serializer.append_pair("handle", handle);
    }
    if let Some(manager) = &filters.manager {
        serializer.append_pair("manager", manager);
    }
    if let Some(parent) = &filters.parent_session_id {
        serializer.append_pair("parentSessionId", parent);
    }
    if filters.offset.is_some() {
        // `end` is at most an offset plus a `perPage`, both `u32`s.
        serializer.append_pair("offset", &end.to_string());
    } else {
        let cursor = crate::session_list_cursor::Cursor::of(last?);
        serializer.append_pair("after", &cursor.encode());
    }
    serializer.append_pair("perPage", &per_page.to_string());
    Some(format!("/api/v1/sessions?{}", serializer.finish()))
}

/// Reconcile a page of listed sessions with the recorders running now, from
/// their rows alone (a list that does not reconcile with recordings).
///
/// Only an `interrupted` row with a live recorder needs its recording: whether
/// that recorder reported its agent's end
/// ([`reconcile_session_with_live_recorder_flag`]). So only those sessions'
/// stored recording summaries are read (none, usually), never the page's.
/// Run the session list's synchronous work over a whole store page on the
/// blocking pool, not on an async worker (production 0.6.18, 2026-12-01: with
/// tens of thousands of sessions, the list's per-row loops and its sort held
/// a worker for hundreds of ms per poll, and with 2-3 workers two lists in
/// flight stalled the whole hub; lists took 13 s at p50). A panic in `work`
/// is raised again here, as if it ran inline; a task the shutting-down runtime
/// cancelled is a `503`.
pub(crate) async fn off_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> ServerResult<T> {
    joined(tokio::task::spawn_blocking(work)).await
}

/// The result of a blocking task [`off_worker`] spawned: its value, its
/// panic raised again, or, for a task the shutting-down runtime cancelled, a
/// `503`.
async fn joined<T>(handle: tokio::task::JoinHandle<T>) -> ServerResult<T> {
    match handle.await {
        Ok(value) => Ok(value),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // Cancelled: a blocking task is cancelled only when the runtime
        // shuts down (dropping its handle does not cancel it). An error, not a
        // panic, so the request ends and a draining server stops (production
        // 0.6.18: a worker panicked here at a stop, which then hung).
        Err(_) => Err(ServerError::ServiceUnavailable(
            "the server is shutting down".to_string(),
        )),
    }
}

/// [`apply_recording_reconciled_filters`] over the whole list, off the async
/// worker ([`off_worker`]).
async fn filter_listed_off_worker(
    sessions: &mut Vec<Session>,
    filters: &FilterQuery,
) -> ServerResult<()> {
    let mut owned = std::mem::take(sessions);
    let filters = filters.clone();
    *sessions = off_worker(move || {
        apply_recording_reconciled_filters(&mut owned, &filters);
        owned
    })
    .await?;
    Ok(())
}

/// [`sort_sessions_newest_first`] over the whole list, off the async worker
/// ([`off_worker`]).
async fn sort_listed_off_worker(sessions: &mut Vec<Session>) -> ServerResult<()> {
    let mut owned = std::mem::take(sessions);
    *sessions = off_worker(move || {
        sort_sessions_newest_first(&mut owned);
        owned
    })
    .await?;
    Ok(())
}

async fn reconcile_listed_sessions_with_live_recorder_processes(
    state: &AppState,
    sessions: &mut Vec<Session>,
    live_recorder_session_ids: &HashSet<String>,
) -> ServerResult<()> {
    let interrupted: Vec<String> = sessions
        .iter()
        .filter(|session| {
            session.status == SessionStatus::Interrupted
                && live_recorder_session_ids.contains(&session.id)
        })
        .map(|session| session.id.clone())
        .collect();
    let summaries = if interrupted.is_empty()
        || !allow_unscoped_sessions(state)
        || state.config.recordings_dir.is_none()
    {
        HashMap::new()
    } else {
        crate::recording_summaries::listed_summaries(state, &interrupted).await
    };
    let mut owned = std::mem::take(sessions);
    let live = live_recorder_session_ids.clone();
    *sessions = off_worker(move || {
        for session in &mut owned {
            let execution_ended = summaries
                .get(&session.id)
                .is_some_and(LegacySessionEventSummary::recorder_ended_its_execution);
            reconcile_session_with_live_recorder_flag(
                session,
                live.contains(&session.id),
                execution_ended,
            );
        }
        owned
    })
    .await?;
    Ok(())
}

/// Reconcile a page of listed sessions with their recordings and with the
/// recorders running now. `live_recorder_session_ids` is the one process-table
/// snapshot the request took: asking the process table per session ran `ps`
/// once per listed session on macOS (about 40 ms each), which made a
/// 200-session list take 9 s.
async fn reconcile_listed_sessions_with_legacy_recordings(
    state: &AppState,
    persisted_agent_config_states: &HashMap<String, PersistedAgentConfigState>,
    live_recorder_session_ids: &HashSet<String>,
    sessions: &mut Vec<Session>,
) -> ServerResult<()> {
    if !allow_unscoped_sessions(state) || state.config.recordings_dir.is_none() {
        return Ok(());
    }
    let session_ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
    let summaries = crate::recording_summaries::listed_summaries(state, &session_ids).await;

    // Per row, over the whole page: off the async worker ([`off_worker`]).
    let mut owned = std::mem::take(sessions);
    let persisted = persisted_agent_config_states.clone();
    let live = live_recorder_session_ids.clone();
    *sessions = off_worker(move || {
        for session in &mut owned {
            match summaries.get(&session.id) {
                Some(summary) => reconcile_listed_session_with_summary(
                    session,
                    summary,
                    listed_agent_config_authority(persisted.get(&session.id).copied()),
                    &live,
                ),
                None => reconcile_with_live_recorder(session, &live, None),
            }
        }
        owned
    })
    .await?;
    Ok(())
}

/// Reconcile one listed session with its recording's summary and the
/// recorders running now: the rule the session list applies to each row of a
/// single-user server's list ([`reconcile_listed_sessions_with_legacy_recordings`]),
/// and the roster to each of its sessions ([`crate::roster`]).
fn reconcile_listed_session_with_summary(
    session: &mut Session,
    summary: &LegacySessionEventSummary,
    agent_config_authority: AgentConfigAuthority,
    live_recorder_session_ids: &HashSet<String>,
) {
    reconcile_session_with_event_summary_and_recorders(
        session,
        summary,
        agent_config_authority,
        |id| live_recorder_session_ids.contains(id),
    );
    reconcile_with_live_recorder(session, live_recorder_session_ids, Some(summary));
}

/// [`reconcile_listed_session_with_summary`] for a row whose persisted agent
/// configuration is in `agent_config` (the roster's sessions).
pub(crate) fn reconcile_with_summary(
    session: &mut Session,
    summary: &LegacySessionEventSummary,
    agent_config: PersistedAgentConfigState,
    live_recorder_session_ids: &HashSet<String>,
) {
    reconcile_listed_session_with_summary(
        session,
        summary,
        listed_agent_config_authority(Some(agent_config)),
        live_recorder_session_ids,
    );
}

/// Revive a listed session that a live recorder still runs, unless its
/// recording (`summary`) says that recorder ended its execution.
pub(crate) fn reconcile_with_live_recorder(
    session: &mut Session,
    live_recorder_session_ids: &HashSet<String>,
    summary: Option<&LegacySessionEventSummary>,
) {
    reconcile_session_with_live_recorder_flag(
        session,
        live_recorder_session_ids.contains(&session.id),
        summary.is_some_and(LegacySessionEventSummary::recorder_ended_its_execution),
    );
}

/// The session a recording alone describes, reconciled with the recorders
/// running now, before any status filter ([`recording_only_session`]).
pub(crate) fn recording_only_projection(
    tenant_ctx: &TenantContext,
    session_id: &str,
    summary: LegacySessionEventSummary,
    live_recorder_session_ids: &HashSet<String>,
) -> Session {
    legacy_internal_session_from_summary_and_recorders(tenant_ctx, session_id, summary, |id| {
        live_recorder_session_ids.contains(id)
    })
    .session
}

/// Whether this server lists sessions from their recordings too (a
/// single-user server with a recordings directory), reconciling each listed
/// row with its recording.
pub(crate) fn lists_recordings(state: &AppState) -> bool {
    allow_unscoped_sessions(state) && state.config.recordings_dir.is_some()
}

/// How recently a recording-only session's recording must have been written
/// for a list under an active status filter to show it.
pub(crate) fn active_recording_window() -> Duration {
    ACTIVE_LEGACY_RECORDING_SCAN_WINDOW
}

/// [`recording_only_sessions_admitted`], for the roster.
pub(crate) fn recording_only_admitted(filters: &FilterQuery, org_id: &str) -> bool {
    recording_only_sessions_admitted(filters, org_id)
}

fn listed_agent_config_authority(state: Option<PersistedAgentConfigState>) -> AgentConfigAuthority {
    match state {
        None => AgentConfigAuthority::Persisted,
        Some(state) => agent_config_authority_from_state(state),
    }
}

async fn append_legacy_recording_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    filters: &FilterQuery,
    candidates: &[String],
    persisted_ids: &HashSet<String>,
    live_recorder_session_ids: &HashSet<String>,
    sessions: &mut Vec<Session>,
) -> ServerResult<usize> {
    if !allow_unscoped_sessions(state)
        || !recording_only_sessions_admitted(filters, &tenant_id_string(tenant_ctx))
    {
        return Ok(0);
    }
    if state.config.recordings_dir.is_none() {
        return Ok(0);
    }
    let mut existing_ids =
        sessions.iter().map(|session| session.id.clone()).collect::<HashSet<_>>();
    existing_ids.extend(persisted_ids.iter().cloned());
    let initial_len = sessions.len();
    let unlisted = candidates
        .iter()
        .filter(|session_id| !existing_ids.contains(*session_id))
        .cloned()
        .collect::<Vec<_>>();
    let mut summaries = crate::recording_summaries::listed_summaries(state, &unlisted).await;

    // Per candidate: off the async worker ([`off_worker`]).
    let mut owned = std::mem::take(sessions);
    let candidates = candidates.to_vec();
    let tenant_ctx = tenant_ctx.clone();
    let filters = filters.clone();
    let live = live_recorder_session_ids.clone();
    *sessions = off_worker(move || {
        for session_id in &candidates {
            if existing_ids.contains(session_id) {
                continue;
            }
            let Some(summary) = summaries.remove(session_id) else {
                continue;
            };
            let Some(legacy) =
                recording_only_session(&tenant_ctx, session_id, summary, &filters, |id| {
                    live.contains(id)
                })
            else {
                continue;
            };
            existing_ids.insert(session_id.clone());
            owned.push(legacy);
        }
        owned
    })
    .await?;
    Ok(sessions.len().saturating_sub(initial_len))
}

/// How many sessions that exist only as a recording the whole list holds, for
/// its `total` (FES-AREQ9: `total` 463 at `perPage=50`, 888 at
/// `perPage=200`, on one daemon). A page reads recordings only as deep as it
/// needs ([`legacy_recording_scan_limit`]); the list as a whole holds the
/// newest [`LEGACY_RECORDING_SCAN_MAX`] of them, the window an offset or
/// keyset reader pages through, so every page of one list reports the same
/// `total`. `appended` (what this page appended) is exact when the page's own
/// scan already reached that window.
async fn listed_recording_only_count(
    state: &AppState,
    tenant_ctx: &TenantContext,
    filters: &FilterQuery,
    from_roster: bool,
    appended: usize,
    (org_id, team, allow_unscoped): (&str, Option<&str>, bool),
) -> ServerResult<usize> {
    let window_reached =
        legacy_recording_scan_limit(filters).is_none_or(|limit| limit >= LEGACY_RECORDING_SCAN_MAX);
    if from_roster
        || window_reached
        || !allow_unscoped_sessions(state)
        || !recording_only_sessions_admitted(filters, &tenant_id_string(tenant_ctx))
        || state.config.recordings_dir.is_none()
    {
        return Ok(appended);
    }
    let candidates = crate::recording_summaries::listable_session_ids(
        state,
        legacy_recording_modified_since(filters, SystemTime::now()),
        Some(LEGACY_RECORDING_SCAN_MAX),
    )
    .await;
    let persisted = state
        .session_store
        .existing_session_ids_for_team(&candidates, org_id, team, allow_unscoped)
        .await?;
    let unlisted = candidates.iter().filter(|id| !persisted.contains(*id)).count();
    // Never fewer than the page itself showed.
    Ok(unlisted.max(appended))
}

/// Whether the session list's rules admit, under `filters`, the sessions
/// that exist only as a recording for a caller of organization `org_id`:
/// such a session carries no project, task or agent, and belongs to the
/// caller's organization.
fn recording_only_sessions_admitted(filters: &FilterQuery, org_id: &str) -> bool {
    // A session known only from its recording has no handle and no parent
    // edge the list could test, so a list narrowed by either holds none.
    filters.project_id.is_none()
        && filters.task_id.is_none()
        && filters.agent.is_none()
        && !filters.has_identity_filter()
        && filters.org_id.as_deref().is_none_or(|filter_org| filter_org == org_id)
}

/// The session a recording alone describes, as the session list shows it
/// (reconciled with `live_recorder`), or `None` when the list's status
/// filter excludes it.
fn recording_only_session(
    tenant_ctx: &TenantContext,
    session_id: &str,
    summary: LegacySessionEventSummary,
    filters: &FilterQuery,
    live_recorder: impl Fn(&str) -> bool,
) -> Option<Session> {
    let session = legacy_internal_session_from_summary_and_recorders(
        tenant_ctx,
        session_id,
        summary,
        live_recorder,
    )
    .session;
    let excluded = filters.status.as_deref().is_some_and(|status| {
        !ah_rest_api_contract::session_status_filter_matches(status, &session.status)
    });
    (!excluded).then_some(session)
}

/// The sessions `GET /api/v1/sessions` lists from their recording alone (no
/// store row for the caller's organization and team), for the inbox: the
/// list's tenant and filter rules (only for a caller that may see unscoped
/// sessions, which is single-user mode; none under a project, task or agent
/// filter, or under another organization's filter) and its recorder
/// reconciliation, but over **every** recording. The list reads only a page
/// window of the newest recordings; the inbox has no pages, and a parked
/// session stops writing to its recording, so a window would drop it.
///
/// `listed` are the sessions the caller already has from the store; they are
/// not repeated, and neither are the sessions the store holds; only sessions
/// `candidate` accepts are kept, and only those `among` names when it is
/// given (the inbox's waiting sessions, read from their persisted wait
/// state). Each is read from its recording summary
/// ([`crate::recording_summaries`]), never from its recording, so a read of
/// the inbox (each park and release wakes the cache-expiry notifier into
/// one) decodes nothing.
///
/// See `specs/Inbox-Prioritization.md` § How the server serves it and
/// `issues/2026-11-08-the-inbox-misses-sessions-that-exist-only-as-a-recording.org`.
// The list's scope (organization, team, unscoped access, filters) plus the
// inbox's two narrowings: grouping them would only rename the call site.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn recording_only_inbox_sessions(
    state: &AppState,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
    filters: &FilterQuery,
    listed: &[Session],
    among: Option<&HashSet<&str>>,
    candidate: impl Fn(&SessionStatus) -> bool,
) -> anyhow::Result<Vec<Session>> {
    if !allow_unscoped
        || !recording_only_sessions_admitted(filters, org_id)
        || state.config.recordings_dir.is_none()
    {
        return Ok(Vec::new());
    }
    // Built only here, where the caller may see unscoped sessions, so an
    // organization id that is no tenant id never fails the whole inbox.
    let tenant_ctx = TenantContext::new(
        TenantId::new(org_id)
            .map_err(|error| anyhow::anyhow!("the inbox's organization {org_id:?}: {error}"))?,
    );
    let listed = listed.iter().map(|session| session.id.as_str()).collect::<HashSet<_>>();
    // Narrowed to `among`, the candidates are those ids, read by id below
    // (`listed_summaries` keeps only the listable ones): never every
    // recording summary, which grows with the history (HHP-M3, L6).
    let recorded_ids = match among {
        Some(among) => among.iter().map(|session_id| session_id.to_string()).collect(),
        None => crate::recording_summaries::listable_session_ids(state, None, None).await,
    };
    let unlisted = recorded_ids
        .into_iter()
        .filter(|session_id| !listed.contains(session_id.as_str()))
        .collect::<Vec<_>>();
    if unlisted.is_empty() {
        return Ok(Vec::new());
    }
    let persisted = state
        .session_store
        .existing_session_ids_for_team(&unlisted, org_id, team, allow_unscoped)
        .await?;
    let unrecorded_in_store = unlisted
        .into_iter()
        .filter(|session_id| !persisted.contains(session_id))
        .collect::<Vec<_>>();
    let mut summaries =
        crate::recording_summaries::listed_summaries(state, &unrecorded_in_store).await;
    // A running recorder revives a recording whose status is final (or
    // missing, which reads as completed); read the process table only when
    // such a recording exists.
    let may_be_revived = summaries
        .values()
        .any(|summary| summary.status.as_ref().is_none_or(SessionStatus::is_terminal));
    let live = if may_be_revived {
        recorder_processes().await.session_ids()
    } else {
        HashSet::new()
    };
    Ok(unrecorded_in_store
        .into_iter()
        .filter_map(|session_id| {
            let summary = summaries.remove(&session_id)?;
            recording_only_session(&tenant_ctx, &session_id, summary, filters, |id| {
                live.contains(id)
            })
        })
        .filter(|session| candidate(&session.status))
        .collect())
}

/// The sessions a list may show from their recording alone, newest recording
/// first, read from the recording summaries: only those whose recording
/// changed within [`ACTIVE_LEGACY_RECORDING_SCAN_WINDOW`] under an active
/// status filter, and at most [`legacy_recording_scan_limit`].
async fn legacy_recording_candidates_for_list(
    state: &AppState,
    tenant_ctx: &TenantContext,
    filters: &FilterQuery,
) -> Vec<String> {
    if !allow_unscoped_sessions(state)
        || !recording_only_sessions_admitted(filters, &tenant_id_string(tenant_ctx))
        || state.config.recordings_dir.is_none()
    {
        return Vec::new();
    }
    crate::recording_summaries::listable_session_ids(
        state,
        legacy_recording_modified_since(filters, SystemTime::now()),
        legacy_recording_scan_limit(filters),
    )
    .await
}

fn legacy_recording_scan_limit(filters: &FilterQuery) -> Option<usize> {
    let per_page = filters.per_page.unwrap_or(DEFAULT_SESSION_LIST_PER_PAGE);
    if per_page == 0 {
        return None;
    }
    // A reader paging by offset compares pages with one another, and steps
    // back up the list: the same recordings for every page keep the list
    // from moving under it as the window does. A keyset page is cut from the
    // same list, wherever it is in it.
    if filters.offset.is_some() || filters.after.is_some() {
        return Some(LEGACY_RECORDING_SCAN_MAX);
    }
    let page = filters.page.unwrap_or(DEFAULT_SESSION_LIST_PAGE).max(1);
    let desired = session_list_window_end(filters, page, per_page)
        .saturating_mul(LEGACY_RECORDING_SCAN_MULTIPLIER);
    Some(desired.clamp(LEGACY_RECORDING_SCAN_MIN, LEGACY_RECORDING_SCAN_MAX))
}

#[cfg(test)]
fn legacy_recording_events_metadata(events_path: &FsPath) -> Option<std::fs::Metadata> {
    let metadata = std::fs::symlink_metadata(events_path).ok()?;
    if metadata.is_file() {
        return Some(metadata);
    }
    warn!(
        path = %events_path.display(),
        "ignoring legacy recording events path that is not a regular file"
    );
    None
}

/// Whether every status the filter names (one, or several separated by
/// commas) is one a recent recording can still hold.
fn active_legacy_recording_status_filter(status: &str) -> bool {
    status.split(',').all(|entry| {
        matches!(
            entry.trim().to_ascii_lowercase().as_str(),
            "queued" | "running" | "paused"
        )
    })
}

/// The oldest modification time of a recording a list under `filters` shows
/// at `now`: under an active status filter, the start of
/// [`ACTIVE_LEGACY_RECORDING_SCAN_WINDOW`]; otherwise any.
fn legacy_recording_modified_since(filters: &FilterQuery, now: SystemTime) -> Option<SystemTime> {
    filters
        .status
        .as_deref()
        .is_some_and(active_legacy_recording_status_filter)
        .then(|| now.checked_sub(ACTIVE_LEGACY_RECORDING_SCAN_WINDOW))
        .flatten()
}

/// The summary of a recording decoded whole: what its recording summary
/// must equal ([`crate::recording_summaries`]), for the tests that check it.
#[cfg(test)]
fn legacy_recording_summary(
    recordings_dir: &FsPath,
    session_id: &str,
) -> Option<LegacySessionEventSummary> {
    let events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
    legacy_recording_events_metadata(&events_path)?;
    let mut summary = LegacySessionEventSummary::default();
    let visited = ahr_events::visit_session_info_events_and_latest_record(&events_path, |event| {
        summary.observe(&event)
    });
    match visited {
        Ok((0, _)) => None,
        Ok((agent_event_count, latest_record_ns)) => {
            summary.event_count = agent_event_count;
            // When the recording last grew, as its recording summary's fold
            // keeps it (`latest_activity_at`).
            summary.latest_record_at = latest_record_ns
                .and_then(|ns| i64::try_from(ns).ok())
                .map(DateTime::<Utc>::from_timestamp_nanos);
            Some(summary)
        }
        Err(err) => {
            warn!(
                session_id = %session_id,
                path = %events_path.display(),
                error = %err,
                "failed to read legacy recording session-info events while listing sessions"
            );
            None
        }
    }
}

/// Detached-run failures predate structured error events. Keep those reports
/// inspectable through the session API without leaking a hosted tenant's file.
///
/// The stored report is the one the session's launch wrote, and a resume
/// does not rewrite it. So when the session's events name its latest start
/// (`execution_started`, [`latest_execution_start`]), the report's failure is
/// read only when the report was finished (`assembledAt`) at or after that
/// start, i.e. by the current execution: a resumed session that a reboot or
/// a daemon's startup mark later interrupts, with no error of its own, does
/// not show the earlier execution's failure. Without a known start (no
/// events), the report is read as before.
async fn local_report_failure(
    database: &FsPath,
    session_id: &str,
    execution_started: Option<DateTime<Utc>>,
) -> Option<String> {
    let report = local_report(database, session_id).await?;
    if let Some(started) = execution_started {
        let finished = report
            .get("assembledAt")
            .and_then(serde_json::Value::as_str)
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())?;
        if finished.with_timezone(&Utc) < started {
            return None;
        }
    }
    report
        .get("failure")?
        .as_str()
        .filter(|reason| !reason.trim().is_empty())
        .map(str::to_owned)
}

/// When the session's latest execution started, from its events: the latest
/// event that [`starts_an_execution`]. `None` when the events name none.
fn latest_execution_start(events: &[SessionEvent]) -> Option<DateTime<Utc>> {
    events
        .iter()
        .filter(|event| starts_an_execution(event))
        .filter_map(session_event_datetime)
        .max()
}

/// Fill each local session's reported outcome from its stored report: the
/// `outcome:` word, validated against the closed vocabulary
/// (`ReportedOutcome`) so nothing else a report file holds can reach a
/// session listing. Read from the in-memory index of the reports
/// (`crate::report_outcomes`, Hub Hot-Path Performance L5): a page costs no
/// file access while its directory watcher runs, and a `stat` per session
/// otherwise.
async fn attach_local_report_outcomes(database: &FsPath, sessions: &mut [Session]) {
    let Some(index) = crate::report_outcomes::ReportOutcomes::for_database(database) else {
        return;
    };
    let mut outcomes = {
        let wanted = sessions
            .iter()
            .filter(|session| session.activity.reported_outcome.is_none())
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return;
        }
        index.outcomes(&wanted).await
    };
    for session in sessions {
        if session.activity.reported_outcome.is_none() {
            session.activity.reported_outcome = outcomes.remove(&session.id);
        }
    }
}

/// The stored `ah session report` document beside the daemon database, for a
/// single-user local deployment; bounded and id-validated.
async fn local_report(database: &FsPath, session_id: &str) -> Option<serde_json::Value> {
    if session_id.is_empty()
        || session_id.contains("..")
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return None;
    }
    let path = database.parent()?.join("session-reports").join(format!("{session_id}.json"));
    if tokio::fs::metadata(&path).await.ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// `GET /api/v1/sessions/resolve?ref=<reference>` (`specs/Session-Handles.md`
/// SH-AREQ7): the session a reference names — an exact id, a full handle, a
/// short handle or an id prefix, tried in that order
/// ([`crate::session_handles::resolve_reference`]) — as
/// `GET /api/v1/sessions/{id}` shows it, `superseded` when the reference was
/// a handle the session no longer holds; `409` with every candidate when it
/// names more than one; `404` when it names none.
///
/// Only sessions the caller may address count: a candidate outside the
/// selected team is dropped as the `{id}` routes would refuse it
/// ([`caller_may_address_session`]), so the answer never discloses another
/// team's session.
pub async fn resolve_session_reference(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    request_principal: Option<Extension<RequestPrincipal>>,
    State(state): State<AppState>,
    Query(query): Query<ResolveSessionQuery>,
) -> ServerResult<Response> {
    use crate::session_handles::{SessionResolution, resolve_reference_with};
    let principal = principal.map(|Extension(principal)| principal).unwrap_or_default();
    let request_principal =
        request_principal.map(|Extension(principal)| principal).unwrap_or_default();
    let may_address = |session_id: String| {
        let (state, team_ctx, principal, request_principal) =
            (&state, &team_ctx, &principal, &request_principal);
        async move {
            caller_may_address_session(state, team_ctx, principal, request_principal, &session_id)
                .await
        }
    };
    let context = crate::session_handles::ResponsibilityContext::of(&state, &tenant_ctx);
    let resolution = resolve_reference_with(&state.db, &tenant_ctx, &query.reference, &context)
        .await
        .map_err(ServerError::Database)?;
    let (session_id, superseded) = match resolution {
        SessionResolution::Found {
            session_id,
            superseded,
        } => (session_id, superseded),
        SessionResolution::Ambiguous(candidates) => {
            let mut visible = visible_candidates(
                &state,
                &team_ctx,
                &principal,
                &request_principal,
                candidates,
            )
            .await?;
            match visible.len() {
                0 => return Err(ServerError::SessionNotFound(query.reference)),
                1 => (visible.remove(0).id, false),
                _ => {
                    return Ok(crate::session_handles::ambiguous_reference_response(
                        visible,
                    ));
                }
            }
        }
        // Not in the database: the reference may still be a session this
        // server holds only in memory, or one of a connected server's
        // (Self-Hosted-Fleet M15), which `get_session` serves by its id.
        SessionResolution::NotFound => (query.reference.clone(), false),
        // SH-AREQ9: a responsibility that names no one session.
        SessionResolution::ResponsibilityRefused(refusal) => {
            return Ok(crate::session_handles::responsibility_refusal_response(
                *refusal,
            ));
        }
    };
    if !may_address(session_id.clone()).await? {
        return Err(ServerError::SessionNotFound(query.reference));
    }
    let Json(view) = get_session(Extension(tenant_ctx), State(state), Path(session_id)).await?;
    Ok(Json(ResolvedSession { view, superseded }).into_response())
}

/// What a [`session_view`] computes besides the session's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDetail {
    /// Everything `GET /api/v1/sessions/{id}` answers, including the
    /// prompt-cache warmth estimate, which reads the session's history the
    /// first time the tracker sees the session.
    Full,
    /// The view without the estimate, so without reading the history: for a
    /// caller that uses only the record's fields, such as the daemon's
    /// upstream registering the session with a server on every upload pass
    /// (`ah_server::direct_upstream`). Reading a recording of hundreds of
    /// megabytes there decoded all of it, gigabytes in memory, each time
    /// (AH-MEM-CAP, bare-001 2026-11-25, `specs/Process-Memory-Bounds.md`
    /// PMB-AREQ1).
    Registration,
}

/// Get a specific session
pub async fn get_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionView>> {
    session_view(&state, &tenant_ctx, &session_id, SessionDetail::Full)
        .await
        .map(Json)
}

/// The session `session_id` as [`get_session`] answers it, with `detail`.
pub async fn session_view(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    detail: SessionDetail,
) -> ServerResult<SessionView> {
    let state = state.clone();
    let tenant_ctx = tenant_ctx.clone();
    let session_id = session_id.to_string();
    let found = match detail {
        SessionDetail::Registration => {
            require_tenant_session_without_history(&state, &tenant_ctx, &session_id).await
        }
        _ => require_tenant_session(&state, &tenant_ctx, &session_id).await,
    };
    let mut internal_session = match found {
        Ok(session) => session,
        // Self-Hosted-Fleet M15: a session of one of the daemon's connected
        // servers, as that server reports it, with its origin.
        Err(ServerError::SessionNotFound(missing)) => {
            if let Some((upstream, entry)) = fleet_session_of(&state, &session_id) {
                let session =
                    crate::handlers::fleet_sessions::fleet_session_view(upstream.as_ref(), &entry)
                        .await;
                return Ok(SessionView::new(session));
            }
            if let Some(upstream) = crate::handlers::fleet_sessions::upstream(&state) {
                if let Some(session) = crate::handlers::fleet_sessions::unindexed_fleet_session(
                    upstream.as_ref(),
                    &session_id,
                )
                .await
                {
                    return Ok(SessionView::new(session));
                }
            }
            return Err(ServerError::SessionNotFound(missing));
        }
        Err(error) => return Err(error),
    };
    // Its wait and state, copied from its persisted wait-state row as the
    // session list and the inbox copy it (`specs/Session-Activity-States.md`
    // § The wait state is kept per session).
    if crate::wait_state::rows_kept(&state) {
        crate::wait_state::copy_rows_into(&state, std::iter::once(&mut internal_session.session))
            .await;
    }
    crate::recording_summaries::raise_to_latest_record(&state, &mut internal_session.session).await;
    if allow_unscoped_sessions(&state)
        && status_carries_failure_reason(&internal_session.session.status)
        && internal_session.session.activity.failure_reason.is_none()
    {
        internal_session.session.activity.failure_reason = local_report_failure(
            FsPath::new(&state.config.database_path),
            &session_id,
            latest_execution_start(&internal_session.events),
        )
        .await;
    }
    if allow_unscoped_sessions(&state) {
        attach_local_report_outcomes(
            FsPath::new(&state.config.database_path),
            std::slice::from_mut(&mut internal_session.session),
        )
        .await;
    }
    // The session's prompt-cache warmth estimate (`specs/Inbox-Prioritization.md`
    // § "Where it lives"); a registration view leaves it out rather than read
    // the history for it.
    if detail == SessionDetail::Full {
        internal_session.session.activity.cache_warmth = state
            .cache_warmth
            .session_warmth_reduced(&internal_session.session, || async {
                // Only the estimate's inputs, read as a stream (HF-warmth-stream).
                let (inputs, events_read) = load_session_history_reduced(
                    state.session_store.as_ref(),
                    state.config.recordings_dir.as_deref(),
                    &session_id,
                    "session_detail",
                    crate::cache_warmth::warmth_input,
                )
                .await;
                crate::cache_warmth::WarmthHistory::from_inputs(inputs, events_read)
            })
            .await;
    }
    // Whether its recorder has not reconnected since this daemon started
    // (`specs/Live-Upgrades.md` OD-5).
    state
        .reconnect_window
        .attach(std::slice::from_mut(&mut internal_session.session));
    // Its checkpoint report as its runner last repeated it (R1).
    state
        .checkpoint_liveness
        .attach(std::slice::from_mut(&mut internal_session.session));
    // Whether its runner is on an older build than the installed one, or an
    // agent upgrade is pending (`specs/Live-Upgrades.md` § Display).
    state
        .upgrade_marks
        .attach(std::slice::from_mut(&mut internal_session.session))
        .await;
    // Expose the authoritative Live/Dormant/Resuming liveness alongside the
    // session (Session-Lifecycle M0). A dormant session resolved here is fully
    // addressable; clients deserializing a bare `Session` ignore the extra
    // `liveness` field (it is `#[serde(flatten)]`ed).
    // A session another machine's daemon registered names that daemon
    // (`specs/Fleet-Observability.md` D6). Only such a session withholds
    // anything (only `direct_sessions::runtime_config` sets `withheld`; the
    // record's round trip keeps it), so no other session pays for the extra
    // read. The origin
    // is supplementary: a failed read leaves it out rather than failing the
    // whole answer.
    let origin = if internal_session.session.withheld.is_empty() {
        None
    } else {
        use ah_local_db::models::SessionStore as DbSessionStore;
        match DbSessionStore::for_database(state.db.as_ref(), &tenant_ctx)
            .get(&session_id)
            .await
        {
            Ok(record) => record.and_then(|record| {
                super::direct_sessions::stored_origin(record.runtime_config.as_deref())
            }),
            Err(error) => {
                tracing::warn!(
                    session_id = %session_id,
                    error = %format!("{error:#}"),
                    "cannot read a direct session's origin; answering without it"
                );
                None
            }
        }
    };
    // Read after the reconciliation above: the row may have caught up since,
    // which is still the truth about the status reported.
    let stored = state
        .session_store
        .get_session_for_tenant(
            &session_id,
            &tenant_id_string(&tenant_ctx),
            allow_unscoped_sessions(&state),
        )
        .await?;
    let persisted = terminal_status_is_persisted(
        &internal_session.session.status,
        stored.as_ref().map(|stored| &stored.session.status),
    );
    crate::handlers::fleet_sessions::stamp_local_host(
        &state,
        std::iter::once(&mut internal_session.session),
    );
    // Its `manager` block, the row's copy first: whoever registered the
    // session writes it to the row (`models::merge_cached_session_with_persisted`).
    // Another server's evaluation scheduler reads the session's consent and
    // timing from here when it evaluates its item (`specs/Manager-Agent.md`
    // § The evaluation scheduler, "Sessions on other servers").
    internal_session.session.manager = stored
        .as_ref()
        .and_then(|stored| stored.manager_request.clone())
        .or(internal_session.manager_request);
    let mut view =
        SessionView::new(internal_session.session).with_terminal_status_persisted(persisted);
    // The responsibilities it holds (Session-Handles.md SH-AREQ9). A store
    // that cannot answer leaves them out rather than failing the read.
    let context = crate::session_handles::ResponsibilityContext::of(&state, &tenant_ctx);
    match crate::session_handles::responsibilities_of(&state.db, &tenant_ctx, &context, &session_id)
        .await
    {
        Ok(labels) => view.responsibilities = labels,
        Err(error) => tracing::warn!(
            %error,
            session_id,
            "the responsibilities a session holds could not be read"
        ),
    }
    // Every name it has held (SH-AREQ5, SH-AREQ8), for `ah session show`.
    // Supplementary, like the responsibilities.
    match crate::session_handles::handle_history_of(&state.db, &tenant_ctx, &session_id).await {
        Ok(history) => view.handle_history = history,
        Err(error) => tracing::warn!(
            %error,
            session_id,
            "the handle history of a session could not be read"
        ),
    }
    Ok(match origin {
        Some(origin) => view.with_origin(origin),
        None => view,
    })
}

/// Whether the store (`stored`, the status its row holds) already holds the
/// terminal status the API reports (`reported`, which while a row is not
/// terminal comes from the latest status event,
/// [`reconcile_session_with_event_summary`]). The window this closes is the
/// second between a session's end reaching its event log and the server
/// writing its row after the teardown (Session-Lifecycle.md).
pub(crate) fn terminal_status_is_persisted(
    reported: &SessionStatus,
    stored: Option<&SessionStatus>,
) -> bool {
    session_status_is_terminal(reported) && stored == Some(reported)
}

/// Why a branch is being created, and therefore what it owes (M35).
///
/// `POST /sessions/{id}/branch` was built to fork a session for a HUMAN
/// inspecting a timeline. M34 gave it a second caller — the milestone loop,
/// creating an isolated reviewer — without giving it that caller's obligations,
/// so the spend ceiling was enforced for `spawnSession` work and silently not
/// enforced for branched work, and a branched reviewer ran whatever agent its
/// PARENT happened to be running.
///
/// The two jobs share one route because they share the whole of what the route
/// does: resolve a snapshot from a named parent, materialise it into a distinct
/// workspace, create the AgentHarborFS branch, and start the child session there.
/// Splitting the route would have duplicated all of that to attach two checks
/// to one of the copies. What differs is only the ENVELOPE, and that is this
/// enum.
///
/// **The discriminator is the credential, not the body.** A request carrying a
/// task-scoped SDK token is a loop admitting work; anything else is a human
/// (or an operator tool) forking a timeline. Keying it on "did the caller fill
/// in `role`" would let any SDK caller escape the ceiling by omitting a field,
/// which is not a check.
pub(crate) enum BranchIntent {
    /// A human forking a session timeline — the endpoint's original job.
    ///
    /// Names no role, resolves no agent of its own and consumes no budget. It
    /// is not admitting work into a task: it is opening a fork of a timeline
    /// someone is looking at, and the agent it continues with is the agent whose
    /// timeline it is. That is not a default, silent or otherwise — it is the
    /// definition of the operation.
    TimelineFork,
    /// A loop admitting work into the task's envelope.
    ///
    /// Owes everything `spawnSession` owes: a role, an agent nobody had to
    /// guess at, and admission through the per-task lock against the spend
    /// ceiling.
    WorkInTask { task_id: String },
}

/// What a branch admitted as WORK carries, and the admission still held.
struct BranchEnvelope {
    role: String,
    agent: AgentChoice,
    labels: HashMap<String, String>,
    /// Dropped once the child session row exists, which is what makes two
    /// concurrent branches against one ceiling admit at most one.
    _admission: crate::handlers::sdk::TaskAdmission,
}

/// Apply the obligations of the branch's [`BranchIntent`], before any work
/// starts.
///
/// Ordered deliberately: this runs BEFORE `materialize_snapshot`, which is a
/// recursive copy of the parent's whole workspace. Admitting after that would
/// mean a refused branch had already done the expensive half of the job, and
/// "checked before work starts" is the property M17 states and M27 serialized.
async fn resolve_branch_envelope(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent: &InternalSession,
    parent_session_id: &str,
    parent_task_id: Option<&str>,
    request: &SessionBranchRequest,
    intent: &BranchIntent,
) -> ServerResult<Option<BranchEnvelope>> {
    let task_id = match intent {
        BranchIntent::TimelineFork => {
            // A field that only means something for admitted work is REFUSED
            // rather than dropped. Silently ignoring a named `agent` would run
            // the parent's agent while the caller asked for another — the exact
            // shape M22 closed, one line from where M35 closes it.
            let named = request.names_envelope_fields();
            if !named.is_empty() {
                return Err(ServerError::BadRequest(format!(
                    "a session-timeline fork names [{}], which only mean something for a \
                     branch that ADMITS WORK into a task's envelope. Those fields are honoured \
                     for a caller holding a task-scoped SDK token, where they are checked \
                     against the task's spend ceiling; ignoring them here would run this fork \
                     as something other than what was asked for",
                    named.join(", ")
                )));
            }
            return Ok(None);
        }
        BranchIntent::WorkInTask { task_id } => task_id,
    };

    // Belt and braces on the middleware's own path check: a branch admitted
    // into task A must fork a session that belongs to task A, or its spend
    // would be charged to a task it is not part of.
    if parent_task_id != Some(task_id.as_str()) {
        return Err(ServerError::Forbidden(format!(
            "session {parent_session_id} does not belong to task {task_id}"
        )));
    }

    // A role is REQUIRED, because the ceiling is checked against it: there is no
    // estimate for a branch that declined to say what it is, and guessing one
    // would be the ceiling enforcing itself against a number nobody chose.
    let role = request
        .role
        .as_deref()
        .map(str::trim)
        .filter(|role| !role.is_empty())
        .ok_or_else(|| {
            ServerError::BadRequest(
                "a branch that admits work into a task must name its `role`. The spend \
                 ceiling is checked against the role's estimate, so a branch without one \
                 cannot be admitted, only guessed at"
                    .to_string(),
            )
        })?
        .to_string();

    // WHICH AGENT — through the same rule `spawnSession` uses, with `inherit`
    // set to NOTHING. A branch that names no agent is refused rather than
    // resolving to its parent's: inheriting is a default wearing a different
    // name, and a loop whose `--agent` differs from its task's would otherwise
    // silently review as the TASK's agent (M22, extended here).
    let crate::handlers::sdk::AgentResolution { agent, tier } =
        crate::handlers::sdk::resolve_envelope_agent(
            state,
            task_id,
            request.agent.as_ref(),
            request.tier.as_deref(),
            None,
            "branched session",
            "branchSession",
        )?;
    // The rule of a person's branch ([`agent_of_a_branch`]), before the branch
    // is admitted or anything is forked. The parent is held to it although the
    // branch runs the agent it names: a proxy or a limit the workspace
    // configured for the session it goes on from is not left out unsaid. The
    // named agent is held to it too, since a tier is an entry of the task's own
    // `agents[]`.
    agent_of_a_branch(&parent.session.agent)?;
    let agent = agent_of_a_branch(&agent)?;

    // A declared schema is compiled HERE, where the caller declared it — the
    // same rule and the same reason as `create_sub_session`.
    if let Some(schema) = request.output_schema.as_ref() {
        crate::output_schema::compile(schema).map_err(|err| {
            ServerError::BadRequest(format!("outputSchema is not a valid JSON Schema: {err}"))
        })?;
    }
    if request.output_repair_attempts.is_some() && request.output_schema.is_none() {
        return Err(ServerError::BadRequest(
            "outputRepairAttempts has no meaning without an outputSchema".to_string(),
        ));
    }

    // The child's labels start from the parent's — that is how the task's own
    // labels reach it — with everything the SERVER owns and everything the
    // PARENT declared about ITSELF removed. A branched reviewer that inherited
    // its parent's `sdk.result` would look like it had already reported, and one
    // that inherited its parent's `sdk.outputSchema` would be held to a shape
    // nobody asked this session for.
    // `ah.workspace.*` (the PARENT's workspace and its cleanup token) is
    // dropped here too — `crate::sub_session_workspace::inherited_by_branch`.
    let mut labels = crate::sub_session_workspace::inherited_by_branch(&parent.session.task.labels);
    labels.retain(|key, _| {
        !crate::output_schema::is_server_owned_label(key)
            && key != crate::output_schema::OUTPUT_SCHEMA_LABEL
            && key != crate::output_schema::OUTPUT_REPAIR_ATTEMPTS_LABEL
            && key != "sdk.role"
            && key != "sdk.metadata"
            && key != "sdk.timeoutMinutes"
    });
    labels.insert("sdk.role".to_string(), role.clone());
    if let Some(tier) = tier.as_ref() {
        labels.insert(crate::placement::TIER_LABEL.to_string(), tier.clone());
    }
    if !request.metadata.is_null() {
        labels.insert(
            "sdk.metadata".to_string(),
            serde_json::to_string(&request.metadata).unwrap_or_else(|_| "{}".to_string()),
        );
    }
    if let Some(schema) = request.output_schema.as_ref() {
        labels.insert(
            crate::output_schema::OUTPUT_SCHEMA_LABEL.to_string(),
            schema.to_string(),
        );
        labels.insert(
            crate::output_schema::OUTPUT_REPAIR_ATTEMPTS_LABEL.to_string(),
            request
                .output_repair_attempts
                .unwrap_or(crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS)
                .to_string(),
        );
    }

    // ADMISSION: the per-task lock and the ceiling, through the one function
    // `spawnSession` and the graph scheduler already go through. Held until this
    // envelope is dropped, which the caller arranges for after the child session
    // row exists.
    let admission = crate::handlers::sdk::admit_into_task_envelope(
        state,
        tenant_ctx,
        task_id,
        &role,
        &agent.model,
        "branched session",
    )
    .await?;

    Ok(Some(BranchEnvelope {
        role,
        agent,
        labels,
        _admission: admission,
    }))
}

/// What a branch's child takes over from its parent, or is given by the
/// envelope of a branch admitted as work.
struct BranchInheritance {
    labels: HashMap<String, String>,
    agent: AgentChoice,
    origin_front_end: ah_domain_types::OriginFrontEnd,
}

/// `agent` as a branch may run it: without the settings only the Manager's own
/// launches use. The one rule for a person's branch and for a branch made
/// through the task's SDK (`specs/Manager-Agent.md`, "A session that goes on
/// from a Manager session").
///
/// # Errors
///
/// `400` when the launch configuration sets a variable that is not left out
/// unsaid
/// ([`ah_domain_types::manager_feed_launch::drop_manager_launch_settings`]).
/// The message names the variable and never its value.
fn agent_of_a_branch(agent: &AgentChoice) -> ServerResult<AgentChoice> {
    let mut agent = agent.clone();
    ah_domain_types::manager_feed_launch::drop_manager_launch_settings(&mut agent.settings)
        .map_err(|lost| {
            ServerError::BadRequest(format!("this session cannot be branched: {lost}"))
        })?;
    Ok(agent)
}

/// Decide what the child of `parent` takes over, once for a local and a hosted
/// branch and before anything is forked.
///
/// The ENVELOPE decides the labels and the agent, and only for a branch
/// admitted as work. A human timeline fork continues the timeline it forked, its
/// parent's labels and its parent's agent, which is what forking a timeline
/// means.
///
/// Neither inherits the parent's `ah.workspace.*`: the child works in its
/// own materialised copy, and the parent's record (path, provisioning
/// state, cleanup token) would make the child advertise (and release) the
/// parent's tree. See `crate::sub_session_workspace::inherited_by_branch`.
///
/// A person's branch of a Manager session is an ordinary session
/// (`specs/Manager-Agent.md` FM-AREQ52): it takes over neither the settings
/// only the Manager's own launches use ([`agent_of_a_branch`], which an
/// envelope's agent went through already) nor the origin that says the
/// Manager's host started it, and keeps the account, the model, the sandbox
/// and the tool allow-list. The decision reads what the parent carries, so a
/// branch of a branch stored before this rule is covered too.
fn branch_inheritance(
    parent: &Session,
    envelope: Option<&BranchEnvelope>,
) -> ServerResult<BranchInheritance> {
    if let Some(envelope) = envelope {
        return Ok(BranchInheritance {
            labels: envelope.labels.clone(),
            agent: envelope.agent.clone(),
            origin_front_end: parent.origin_front_end.clone(),
        });
    }
    let agent = agent_of_a_branch(&parent.agent)?;
    let started_by_the_managers_host =
        parent.task.labels.contains_key(crate::manager_session::MANAGER_ROLE_LABEL)
            && parent.origin_front_end == ah_domain_types::OriginFrontEnd::Manager;
    Ok(BranchInheritance {
        labels: crate::sub_session_workspace::inherited_by_branch(&parent.task.labels),
        agent,
        origin_front_end: if started_by_the_managers_host {
            ah_domain_types::OriginFrontEnd::Unknown
        } else {
            parent.origin_front_end.clone()
        },
    })
}

/// What [`create_hosted_session_branch`] forks.
struct HostedBranch<'a> {
    parent: &'a InternalSession,
    parent_session_id: &'a str,
    parent_task_id: Option<String>,
    parent_team: Option<ah_local_db::TeamId>,
    request: SessionBranchRequest,
    inherited: BranchInheritance,
}

/// The snapshot a hosted branch forks from, resolved against the parent's
/// timeline: the registry entries of the snapshots its executor holds.
async fn resolve_hosted_branch_snapshot(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_id: &str,
    request: &SessionBranchRequest,
) -> ServerResult<SnapshotMetadata> {
    if request.snapshot_id.is_none() && request.moment_id.is_none() {
        return Err(ServerError::BadRequest(
            "snapshotId or momentId is required".to_string(),
        ));
    }
    let data = build_timeline_data(state, tenant_ctx, parent_session_id).await?;
    let by_id = match request.snapshot_id.as_deref() {
        Some(id) => Some(
            find_snapshot_by_id(&data.snapshots, id).cloned().ok_or_else(|| {
                ServerError::NotFound(format!(
                    "snapshot '{id}' is not on the timeline of session '{parent_session_id}'"
                ))
            })?,
        ),
        None => None,
    };
    let by_moment = request
        .moment_id
        .as_deref()
        .and_then(|moment_id| find_snapshot_by_moment(&data, moment_id).cloned());
    let snapshot = match (by_id, by_moment) {
        (Some(snapshot), Some(moment_snapshot)) => {
            if snapshot.id != moment_snapshot.id
                && snapshot.content_id != moment_snapshot.content_id
            {
                return Err(ServerError::BadRequest(format!(
                    "snapshotId '{}' does not match momentId '{}'",
                    snapshot.id,
                    request.moment_id.as_deref().unwrap_or_default()
                )));
            }
            snapshot
        }
        (Some(snapshot), None) => snapshot,
        (None, Some(snapshot)) => snapshot,
        (None, None) => {
            return Err(ServerError::NotFound(format!(
                "moment '{}' did not resolve to a snapshot for session '{}'",
                request.moment_id.as_deref().unwrap_or_default(),
                parent_session_id
            )));
        }
    };
    if snapshot.session_id.as_deref() != Some(parent_session_id) {
        return Err(ServerError::BadRequest(format!(
            "snapshot '{}' does not belong to session '{}'",
            snapshot.id, parent_session_id
        )));
    }
    Ok(snapshot)
}

/// A branch or fork of a session that runs under a tool allow-list
/// (`Session::allowed_tools`) inherits the list; refuse it where the child
/// could not run under it: a child agent whose launcher cannot enforce it, or
/// a hosted branch, whose executor launch carries no list.
pub(crate) fn refuse_branching_an_allow_listed_session(
    parent: &Session,
    child_agent: &AgentChoice,
    hosted: bool,
) -> ServerResult<()> {
    if parent.allowed_tools.is_none() {
        return Ok(());
    }
    if hosted {
        return Err(ServerError::BadRequest(
            "a session under a tool allow-list (allowedTools) cannot be branched onto an \
             executor, whose launch does not carry the list"
                .to_string(),
        ));
    }
    if !child_agent.agent.software.supports_tool_allow_list() {
        return Err(ServerError::BadRequest(format!(
            "a session under a tool allow-list (allowedTools) cannot be branched to agent '{}', \
             whose launcher cannot enforce it",
            child_agent.agent.software.cli_arg()
        )));
    }
    Ok(())
}

/// Branch a hosted session (`Hosted-Tenant-Isolation.md` §"Hosted session
/// placement", "Branches"): the parent's executor forks the parent's workspace
/// at the snapshot it holds, into a new workspace beside the parent's, with an
/// AgentHarborFS branch of its own; the child is placed on that executor, and
/// only there, atomically with its row, exactly as every hosted session is
/// placed; the hosted server materializes, writes and runs nothing.
///
/// The branch inherits the parent's placement: the executor already passed the
/// owner predicate for the parent's work, and it holds the snapshot.
async fn create_hosted_session_branch(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch: HostedBranch<'_>,
) -> ServerResult<SessionBranchResponse> {
    let HostedBranch {
        parent,
        parent_session_id,
        parent_task_id,
        parent_team,
        request,
        inherited,
    } = branch;
    let snapshot =
        resolve_hosted_branch_snapshot(state, tenant_ctx, parent_session_id, &request).await?;
    let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
        state,
        tenant_ctx,
        parent_session_id,
        &parent.session.workspace.mount_path,
    )
    .await?;
    let child_session_id = uuid::Uuid::new_v4().to_string();
    let branch_name = request
        .name
        .clone()
        .or_else(|| request.moment_id.as_ref().map(|moment| format!("branch-{moment}")))
        .unwrap_or_else(|| format!("branch-{}", &child_session_id[..8]));
    // The parent's conversation, from the parent's executor's own recording of
    // its run, read before anything is forked: a branch whose conversation
    // cannot be read is refused having created nothing.
    let conversation: RecordedConversation = workspace
        .call_json(ah_executor_control_proto::WorkspaceOp::SessionConversation {})
        .await?;
    // Until the child's row exists the fork is the child's alone, and is
    // discarded on the executor when the branch fails (or the request is
    // dropped) before that. Armed before the fork is asked for: a fork the
    // executor made although its answer never arrived (a timeout, a dropped
    // connection) is discarded too, and discarding one that was never made
    // is no error.
    let rollback = HostedForkRollback::new(tenant_ctx, &workspace, &child_session_id);
    let forked: MaterializedSnapshot = workspace
        .call_json(
            ah_executor_control_proto::WorkspaceOp::SnapshotMaterialize {
                snapshot_id: snapshot.id.clone(),
                purpose: ah_executor_control_proto::MaterializePurpose::Fork {
                    child_session_id: child_session_id.clone(),
                    branch_name: Some(branch_name.clone()),
                },
            },
        )
        .await?;
    let executor_branch = forked.branch.ok_or_else(|| {
        ServerError::Internal(format!(
            "executor {} forked snapshot '{}' without a branch",
            workspace.executor_id(),
            snapshot.id
        ))
    })?;
    let workspace_mount = forked.mount_path;

    let now = chrono::Utc::now();
    let status_event = SessionEvent::status(SessionStatus::Queued, now.timestamp_millis() as u64);
    let base_snapshot = executor_branch.base_snapshot.clone();
    let head_snapshot = executor_branch.head_snapshot.clone();
    let injected_message_id = request
        .injected_message
        .as_ref()
        .map(|_| format!("msg-{}", uuid::Uuid::new_v4()));
    let BranchInheritance {
        labels: child_labels,
        agent: child_agent,
        origin_front_end,
    } = inherited;
    // The child carries the parent's conversation by prompt replay: its
    // executor's `ExecuteAgent` launch takes no native resume arguments
    // (`specs/Hosted-Tenant-Isolation.md` §"Branches").
    let own_prompt = request
        .injected_message
        .clone()
        .unwrap_or_else(|| parent.session.task.prompt.clone());
    let replay = hosted_branch_replay(&conversation, &own_prompt, &child_agent);
    let (prompt, context_reconstruction_warning) = match replay {
        Some((prompt, warning)) => (prompt, Some(warning)),
        None => (own_prompt, None),
    };
    let context_reconstruction = context_reconstruction_warning
        .as_ref()
        .map(|_| ah_core::RestoreMethod::Replay.as_str().to_string());
    let context_reconstruction_events = match context_reconstruction_warning.as_deref() {
        Some(warning) => crate::resume_machinery::context_reconstruction_events(
            ah_core::RestoreMethod::Replay,
            Some(warning),
            now.timestamp_millis() as u64,
        ),
        None => Vec::new(),
    };

    let child_session = Session {
        cost: None,
        id: child_session_id.clone(),
        org_id: parent.session.org_id.clone(),
        project_id: parent.session.project_id.clone(),
        task: TaskInfo {
            prompt: prompt.clone(),
            attachments: parent.session.task.attachments.clone(),
            labels: child_labels.clone(),
        },
        agent: child_agent,
        runtime: parent.session.runtime.clone(),
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: Some(crate::auto_snapshot::inherited_continuous_snapshots(
                &parent.session.workspace,
                &parent.session.workspace.snapshot_provider,
            )),
            transport: None,
            snapshot_provider: parent.session.workspace.snapshot_provider.clone(),
            snapshot_preference: parent.session.workspace.snapshot_preference.clone(),
            mount_path: workspace_mount.clone(),
            host: parent.session.workspace.host.clone(),
            devcontainer_details: parent.session.workspace.devcontainer_details.clone(),

            bound_clone: None,
        },
        vcs: parent.session.vcs.clone(),
        sandbox: parent.session.sandbox.clone(),
        llm_provider: parent.session.llm_provider.clone(),
        status: SessionStatus::Queued,
        created_at: now,
        updated_at: now,
        started_at: None,
        ended_at: None,
        parent_session_ids: vec![parent_session_id.to_string()],
        continues_from: None,
        forked_from: Some(SessionForkPoint {
            parent_session_id: parent_session_id.to_string(),
            moment_id: request.moment_id.clone(),
            snapshot: snapshot_reference(&snapshot),
            branch_id: Some(executor_branch.id.clone()),
        }),
        agentharborfs_branch_id: Some(executor_branch.id.clone()),
        base_snapshot: Some(base_snapshot.clone()),
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: Some(head_snapshot.clone()),
        activity: ah_rest_api_contract::types::SessionActivity {
            context_reconstruction: context_reconstruction.clone(),
            context_reconstruction_warning: context_reconstruction_warning.clone(),
            ..Default::default()
        },
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", child_session_id),
            events: format!("/api/v1/sessions/{}/events", child_session_id),
            logs: format!("/api/v1/sessions/{}/logs", child_session_id),
        },
        // A branch inherits its parent's priority at creation and is
        // independent afterwards (`specs/Inbox-Prioritization.md`, Session
        // Priority).
        priority: parent.session.priority,
        origin_front_end,
        // A branch or fork runs under its parent's tool allow-list, as it
        // runs under its sandbox.
        allowed_tools: parent.session.allowed_tools.clone(),
    };
    let mut child_events = vec![status_event];
    child_events.extend(context_reconstruction_events);
    let child_internal = InternalSession {
        created_from_request: true,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session: child_session,
        logs: vec![],
        events: child_events,
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };
    let labels = if child_labels.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&child_labels).unwrap_or_default())
    };
    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: child_session_id.clone(),
        prompt: prompt.clone(),
        repo_url: parent.session.vcs.repo_url.as_deref().and_then(redact_remote_url),
        branch: parent.session.vcs.branch.clone(),
        commit: parent.session.vcs.commit.clone(),
        delivery: None,
        instances: Some(1),
        labels,
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: Some(workspace_mount.clone()),
    };
    let record = crate::models::DatabaseSessionStore::record_for_insert(
        &child_internal,
        parent_task_id.clone(),
    )
    .map_err(|err| ServerError::Internal(format!("failed to build the branched session: {err}")))?;
    let agent = &child_internal.session.agent;
    let execute = crate::hosted_placement::execute_agent_request(
        &child_session_id,
        &agent.agent.software.to_string(),
        &agent.model,
        &prompt,
        Some(workspace_mount.clone()),
        None,
        Vec::new(),
    );
    let job = crate::hosted_placement::place_session(
        state,
        tenant_ctx,
        crate::hosted_placement::PlacedSession {
            internal: child_internal,
            record,
            launch_params: Some(launch_params),
            task_id: parent_task_id,
            team: parent_team,
            executor_id: workspace.executor_id().to_string(),
            request: execute,
            extensions_request: None,
            workspace_uid: None,
        },
    )
    .await?;
    // The child's row exists: the fork is its workspace from here on.
    rollback.keep();
    if let Err(err) = state
        .session_store
        .register_parent_session(&child_session_id, parent_session_id)
        .await
    {
        crate::hosted_placement::withdraw_placement(state, tenant_ctx, &child_session_id).await;
        return Err(ServerError::Internal(format!(
            "failed to register session DAG parent: {err}"
        )));
    }
    crate::hosted_placement::spawn_jobs(state, tenant_ctx, vec![job]);
    tracing::info!(
        parent_session_id = %parent_session_id,
        child_session_id = %child_session_id,
        executor_id = %workspace.executor_id(),
        snapshot_id = %snapshot.id,
        "branched a hosted session on its parent's executor"
    );

    Ok(SessionBranchResponse {
        id: child_session_id,
        name: Some(branch_name),
        parent_session_id: parent_session_id.to_string(),
        parent_session_ids: vec![parent_session_id.to_string()],
        moment_id: request.moment_id,
        snapshot_id: snapshot.id,
        branch_id: executor_branch.id,
        base_snapshot,
        head_snapshot,
        workspace_mount,
        status: SessionStatus::Queued,
        injected_message_id,
        context_reconstruction,
        context_reconstruction_warning,
    })
}

/// What a hosted parent's executor recorded of its conversation
/// (`WorkspaceOp::SessionConversation`).
#[derive(Debug, Default, Deserialize)]
struct RecordedConversation {
    /// The user turns, oldest first.
    #[serde(default)]
    turns: Vec<String>,
    /// Older turns were left out to keep the answer bounded.
    #[serde(default)]
    truncated: bool,
}

/// The prompt a hosted branch's child replays its parent's conversation with,
/// and the warning that says so; `None` when the parent's executor recorded no
/// user turn (the child starts from `own_prompt` alone, as a local branch of a
/// parent with no observed timeline does).
///
/// The turns, then `own_prompt`, joined as a local branch's replay prompt is
/// (`ah_core::replay_turns`).
fn hosted_branch_replay(
    conversation: &RecordedConversation,
    own_prompt: &str,
    agent: &AgentChoice,
) -> Option<(String, String)> {
    if conversation.turns.is_empty() {
        return None;
    }
    let mut turns = conversation.turns.clone();
    turns.push(own_prompt.to_string());
    let agent = native_fork_agent_type(agent)
        .map(|agent| agent.display_name().to_string())
        .unwrap_or_else(|| agent.agent.software.to_string());
    let mut warning = format!(
        "{agent} runs on an executor whose launch cannot resume a restored native session; \
         falling back to prompt replay, which reconstructs the conversation context only \
         approximately"
    );
    if conversation.truncated {
        warning.push_str(
            "; the oldest turns of the parent's conversation were left out to keep the replay \
             bounded",
        );
    }
    Some((turns.join("\n\n"), warning))
}

/// The fork a hosted branch made on its parent's executor, discarded there
/// when the branch fails before the child's session row exists
/// (`specs/Hosted-Tenant-Isolation.md` §"Branches").
///
/// The discard runs on drop unless [`Self::keep`] was called, so every way out
/// of the handler before the row is written is covered: an early return, and a
/// request whose future is dropped (the client went away). It is an
/// executor-side operation, so it runs as its own task: the AgentHarborFS
/// branch registered for the fork, then the fork's directory
/// (`WorkspaceOp::ForkDiscard`). A failure is logged, not returned: the
/// caller is already reporting the error that made the branch fail.
struct HostedForkRollback {
    tenant: TenantContext,
    workspace: crate::hosted_workspace::HostedWorkspace,
    child_session_id: String,
    armed: bool,
}

impl HostedForkRollback {
    fn new(
        tenant: &TenantContext,
        workspace: &crate::hosted_workspace::HostedWorkspace,
        child_session_id: &str,
    ) -> Self {
        Self {
            tenant: tenant.clone(),
            workspace: workspace.clone(),
            child_session_id: child_session_id.to_string(),
            armed: true,
        }
    }

    /// The child's session row exists: its fork goes with the child.
    fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for HostedForkRollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let workspace = self.workspace.clone();
        let child_session_id = self.child_session_id.clone();
        let tenant = self.tenant.clone();
        let discard = async move {
            let result = workspace
                .call_json::<serde_json::Value>(
                    ah_executor_control_proto::WorkspaceOp::ForkDiscard {
                        child_session_id: child_session_id.clone(),
                    },
                )
                .await;
            match result {
                Ok(answer) => tracing::info!(
                    child_session_id,
                    executor_id = %workspace.executor_id(),
                    org_id = %tenant.org_id().as_str(),
                    discarded = %answer,
                    "discarded the fork of a hosted branch that was not created"
                ),
                Err(err) => tracing::warn!(
                    child_session_id,
                    executor_id = %workspace.executor_id(),
                    error = %err,
                    "failed to discard the fork of a hosted branch that was not created"
                ),
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(discard);
            }
            Err(_) => tracing::warn!(
                child_session_id = %self.child_session_id,
                "no runtime to discard the fork of a hosted branch that was not created"
            ),
        }
    }
}

async fn create_session_branch_from_request(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_id: &str,
    request: SessionBranchRequest,
    intent: BranchIntent,
) -> ServerResult<SessionBranchResponse> {
    use ah_local_db::models::SessionStore as DbSessionStore;

    // THE authorization. Everything read after this is read because the branch
    // needs it, not to decide whether the caller may have one — which is why
    // the two reads below may come back empty for a session this one admits.
    let parent = require_tenant_session(state, tenant_ctx, parent_session_id).await?;
    let parent_team = state
        .session_store
        .session_team_scope_for_tenant(
            parent_session_id,
            tenant_ctx.org_id().as_str(),
            allow_unscoped_sessions(state),
        )
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to resolve parent session team: {error}"))
        })?;

    // The parent's DB row is read UP FRONT rather than just before the insert:
    // admitting a branch needs the task it belongs to, and admission has to
    // happen before the snapshot is materialised.
    let db_session_store = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx);
    let parent_record = db_session_store.get(parent_session_id).await?;

    // **A timeline fork does not need either of those rows, and requiring them
    // made the endpoint unusable for exactly the sessions it was built for.**
    //
    // Measured (agentic-UX M10) against a real local daemon: a session started
    // by `ah claude` resolves through `require_tenant_session`'s *legacy
    // session material* path — on-disk recording state, no `sessions` row — so
    // `ah session show` and `ah session moment` answer for it while
    // `ah session branch` answered `404 Session Not Found` for the same id,
    // with full REST authority and no sandbox anywhere in the picture. The
    // CLI's own comment calls `ah session branch` "the HUMAN timeline fork",
    // and the human could not take one.
    //
    // Neither read is a check. `require_tenant_session` above is the tenant
    // boundary and it already passed; `session_team_scope_for_tenant`'s own
    // first act is that same lookup, so an outer `None` here means "no durable
    // team metadata", not "not yours" (its real implementation returns an
    // **error** for the genuinely ambiguous case, which is still propagated);
    // and `parent_record` is read only for `task_id`, which a session with no
    // task does not have. So for a fork both resolve to "nothing to carry over"
    // rather than to a refusal.
    //
    // **Work admitted into a task keeps the strict reading**, and gets it from
    // the envelope rather than from here: `resolve_branch_envelope`'s
    // `WorkInTask` arm refuses unless `parent_task_id == Some(task_id)`, so a
    // missing row fails closed there, naming the task it could not confirm.
    // That is the one place the task matters, which is where the requirement
    // belongs.
    //
    // **And the relaxation is scoped to the deployment it is about** — though
    // the verification pass measured that the scoping is belt rather than
    // braces, and the reason is worth stating because it is the actual
    // argument that multi-tenant behaviour is unchanged.
    //
    // A row-less session is a *locally launched* one, and the only way
    // `require_tenant_session` admits one is its legacy session-material path,
    // whose own first act is `if !allow_unscoped_sessions(state) { return
    // Ok(false) }`. So in a hosted deployment a session with no durable row is
    // not resolvable **at all**, and both arms below are unreachable there
    // whatever this flag says. `session_team_scope_for_tenant`'s outer `None`
    // is likewise unreachable once that lookup has succeeded: its real
    // implementation returns `Some(..)` or an **error** for the ambiguous
    // cache-before-DB case, never `None`.
    //
    // Measured both ways, by
    // `a_branch_is_refused_across_orgs_and_outside_its_envelope_in_multi_tenant_mode`:
    // with the relaxation and with both 404s restored, a cross-org branch, a
    // cross-team branch and a task-scoped branch outside its envelope answer
    // identically. And a mutation making this flag an unconditional `true`
    // kills nothing — which is not a gap in the cell but the fact that the
    // flag's arms cannot be reached in the mode it excludes. It is kept
    // because it is the one line that states the intent locally, and because
    // a future session store that admitted a row-less session in a hosted
    // deployment would then find the strict reading still in force here.
    let relax_for_a_rowless_local_session =
        matches!(intent, BranchIntent::TimelineFork) && allow_unscoped_sessions(state);
    let parent_team = match parent_team {
        Some(scope) => scope,
        None if relax_for_a_rowless_local_session => None,
        None => return Err(ServerError::SessionNotFound(parent_session_id.to_string())),
    }
    .map(ah_local_db::TeamId::new)
    .transpose()
    .map_err(|error| {
        ServerError::Internal(format!(
            "parent session has invalid team ownership: {error}"
        ))
    })?;
    let parent_task_id = match parent_record.as_ref() {
        Some(record) => record.task_id.clone(),
        None if relax_for_a_rowless_local_session => None,
        None => return Err(ServerError::SessionNotFound(parent_session_id.to_string())),
    };

    // The limits of the parent's task (`crate::task_limits`): a branch the
    // task's token starts is new work in the task; a person's branch runs
    // under what its parent records.
    let entering = match (&intent, parent_record.as_ref()) {
        (BranchIntent::WorkInTask { task_id }, _) => Some((
            Some(task_id.as_str()),
            crate::task_limits::Entry::New("a branch"),
        )),
        (BranchIntent::TimelineFork, Some(record)) => Some((
            record.task_id.as_deref(),
            crate::task_limits::Entry::Stored("a branch of this session", record),
        )),
        (BranchIntent::TimelineFork, None) => None,
    };
    if let Some((task_id, entry)) = entering {
        Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
            &state.db, &state.db, tenant_ctx, task_id, entry,
        ))
        .await?;
    }

    // A session that leaves repositories of its starting point out is not
    // started in this release, and neither is a branch of one.
    Box::pin(crate::admission::refuse_source_leaving_repositories_out(
        state.db.as_ref(),
        tenant_ctx,
        parent_session_id,
    ))
    .await?;

    // M35 — what this branch owes, applied before any work starts.
    let envelope = resolve_branch_envelope(
        state,
        tenant_ctx,
        &parent,
        parent_session_id,
        parent_task_id.as_deref(),
        &request,
        &intent,
    )
    .await?;

    if crate::hosted_workspace::served_by_executors(state) {
        // A hosted branch launches on an executor whose `ExecuteAgent` carries
        // no tool allow-list (task creation refuses one for a hosted session):
        // refused here, before anything is forked on the executor.
        refuse_branching_an_allow_listed_session(&parent.session, &parent.session.agent, true)?;
        // Nor any sandbox restriction the child is given a copy of: that
        // launch carries none of it (`hosted_placement`).
        crate::hosted_placement::refuse_restrictions_a_placed_launch_drops(
            parent.session.sandbox.as_ref(),
            crate::hosted_placement::PLACED_COPY_INSTEAD,
        )
        .map_err(ServerError::BadRequest)?;
        // A hosted branch runs on its parent's executor, forked there from the
        // parent's snapshot, which that executor holds.
        return create_hosted_session_branch(
            state,
            tenant_ctx,
            HostedBranch {
                parent: &parent,
                parent_session_id,
                parent_task_id,
                parent_team,
                request,
                inherited: branch_inheritance(&parent.session, envelope.as_ref())?,
            },
        )
        .await;
    }
    let inherited = branch_inheritance(&parent.session, envelope.as_ref())?;
    if let Some(why) =
        crate::handlers::tasks::sandbox_profile_problem(parent.session.sandbox.as_ref())
    {
        return Err(ServerError::BadRequest(why));
    }
    // The child runs under a copy of the parent's sandbox, maybe with another
    // agent: refused here, before its workspace is made.
    if let Some(why) = crate::handlers::tasks::path_lists_problem(
        parent.session.sandbox.as_ref(),
        std::slice::from_ref(&inherited.agent),
    ) {
        return Err(ServerError::BadRequest(why));
    }
    let snapshot = resolve_branch_snapshot(state, tenant_ctx, parent_session_id, &request).await?;
    let child_session_id = uuid::Uuid::new_v4().to_string();
    let workspace_path =
        child_workspace_path(&parent.session.workspace.mount_path, &child_session_id)?;
    let workspace_mount = workspace_path.to_string_lossy().to_string();

    // Until the child's session row exists, a failure leaves nothing behind:
    // the materialised copy and (once created) the AgentHarborFS branch are
    // the child's alone and are removed. The snapshot the copy came from is
    // the parent's and is kept.
    let mut rollback = BranchCreationRollback::new(
        Arc::clone(&state.agentharborfs_snapshots),
        workspace_path.clone(),
    );
    state
        .agentharborfs_snapshots
        .materialize_snapshot(&snapshot.id, &workspace_path)?;

    let branch_name = request
        .name
        .clone()
        .or_else(|| request.moment_id.as_ref().map(|moment| format!("branch-{moment}")))
        .unwrap_or_else(|| format!("branch-{}", &child_session_id[..8]));

    let now = chrono::Utc::now();
    let status_event = SessionEvent::status(SessionStatus::Queued, now.timestamp_millis() as u64);
    let injected_message_id = request
        .injected_message
        .as_ref()
        .map(|_| format!("msg-{}", uuid::Uuid::new_v4()));
    let mut prompt = request
        .injected_message
        .clone()
        .unwrap_or_else(|| parent.session.task.prompt.clone());

    let BranchInheritance {
        labels: mut child_labels,
        agent: child_agent,
        origin_front_end,
    } = inherited;
    refuse_branching_an_allow_listed_session(&parent.session, &child_agent, false)?;

    // The parent's history is seeded for the agent the child runs, before the
    // branch is recorded: a branch whose history cannot be seeded is refused,
    // and its materialised copy removed, without ever having been listed.
    let seeded_native_session =
        seed_native_session_for_branch(&parent, &child_agent, &snapshot, &workspace_path, &prompt)
            .await?;
    let branch = state.agentharborfs_snapshots.create_branch(CreateAgentHarborFsBranch {
        from_snapshot: snapshot.id.clone(),
        session_id: Some(child_session_id.clone()),
        name: Some(branch_name.clone()),
        workspace_path: Some(workspace_mount.clone()),
        org_id: Some(tenant_id_string(tenant_ctx)),
    })?;
    rollback.branch_id = Some(branch.id.clone());
    let base_snapshot = branch.base_snapshot.clone();
    let head_snapshot = branch.head_snapshot.clone();
    if let Some(seeded) = seeded_native_session.as_ref() {
        tracing::info!(
            parent_session_id = %parent_session_id,
            child_session_id = %child_session_id,
            session_file_path = %seeded.session_file_path.display(),
            restore_method = seeded.restore_method.as_str(),
            "Seeded native agent session files for branched session"
        );
    }
    // An agent that cannot resume the parent's session is launched fresh with
    // the parent's user turns, then the injected message, replayed as its
    // prompt; the branch records that (`contextReconstruction: "replay"`) and
    // the warning (`specs/Agent-Time-Travel.md`).
    // A child that resumes runs in place in the workspace its native session
    // was written to (re-provisioning a copy would leave the session behind,
    // and the branch's AgentHarborFS branch is bound to this workspace), and
    // records the session it resumes for the executor.
    let mut child_snapshot_provider = parent.session.workspace.snapshot_provider.clone();
    if let Some(resume) = seeded_native_session.as_ref().and_then(|seeded| seeded.resume.as_ref()) {
        let (key, value) = resume.to_label();
        child_labels.insert(key, value);
        child_snapshot_provider = "in_place".to_string();
    }
    let (context_reconstruction, context_reconstruction_warning, context_reconstruction_events) =
        match seeded_native_session {
            Some(SeededBranchSession {
                restore_method: method @ ah_core::RestoreMethod::Replay,
                restore_warning,
                replay_prompt,
                ..
            }) => {
                if let Some(replay_prompt) = replay_prompt {
                    prompt = replay_prompt;
                }
                let events = crate::resume_machinery::context_reconstruction_events(
                    method,
                    restore_warning.as_deref(),
                    now.timestamp_millis() as u64,
                );
                (Some(method.as_str().to_string()), restore_warning, events)
            }
            _ => (None, None, Vec::new()),
        };

    let child_session = Session {
        cost: None,
        id: child_session_id.clone(),
        org_id: parent.session.org_id.clone(),
        project_id: parent.session.project_id.clone(),
        task: TaskInfo {
            prompt: prompt.clone(),
            attachments: parent.session.task.attachments.clone(),
            labels: child_labels.clone(),
        },
        agent: child_agent,
        runtime: parent.session.runtime.clone(),
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: Some(crate::auto_snapshot::inherited_continuous_snapshots(
                &parent.session.workspace,
                &child_snapshot_provider,
            )),
            transport: None,
            snapshot_provider: child_snapshot_provider,
            snapshot_preference: parent.session.workspace.snapshot_preference.clone(),
            mount_path: workspace_mount.clone(),
            host: parent.session.workspace.host.clone(),
            devcontainer_details: parent.session.workspace.devcontainer_details.clone(),

            bound_clone: None,
        },
        vcs: parent.session.vcs.clone(),
        sandbox: parent.session.sandbox.clone(),
        llm_provider: parent.session.llm_provider.clone(),
        status: SessionStatus::Queued,
        created_at: now,
        updated_at: now,
        started_at: None,
        ended_at: None,
        parent_session_ids: vec![parent_session_id.to_string()],
        continues_from: None,
        forked_from: Some(SessionForkPoint {
            parent_session_id: parent_session_id.to_string(),
            moment_id: request.moment_id.clone(),
            snapshot: snapshot_reference(&snapshot),
            branch_id: Some(branch.id.clone()),
        }),
        agentharborfs_branch_id: Some(branch.id.clone()),
        base_snapshot: Some(base_snapshot.clone()),
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: Some(head_snapshot.clone()),
        activity: ah_rest_api_contract::types::SessionActivity {
            context_reconstruction: context_reconstruction.clone(),
            context_reconstruction_warning: context_reconstruction_warning.clone(),
            ..Default::default()
        },
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", child_session_id),
            events: format!("/api/v1/sessions/{}/events", child_session_id),
            logs: format!("/api/v1/sessions/{}/logs", child_session_id),
        },
        // A fork inherits its parent's priority at creation and is independent
        // afterwards (`specs/Inbox-Prioritization.md`, Session Priority).
        priority: parent.session.priority,
        origin_front_end,
        // A branch or fork runs under its parent's tool allow-list, as it
        // runs under its sandbox.
        allowed_tools: parent.session.allowed_tools.clone(),
    };

    let mut child_events = vec![status_event];
    child_events.extend(context_reconstruction_events);
    let child_internal = InternalSession {
        created_from_request: true,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session: child_session,
        logs: vec![],
        events: child_events,
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };

    let labels = if child_labels.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&child_labels).unwrap_or_default())
    };
    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: child_session_id.clone(),
        prompt,
        // Launch records keep repository identity, never URL credentials.
        repo_url: parent.session.vcs.repo_url.as_deref().and_then(redact_remote_url),
        branch: parent.session.vcs.branch.clone(),
        commit: parent.session.vcs.commit.clone(),
        delivery: None,
        instances: Some(1),
        labels,
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: Some(workspace_mount.clone()),
    };

    state
        .session_store
        .insert_session_for_team(
            child_internal,
            parent_task_id,
            Some(launch_params),
            parent_team.as_ref(),
        )
        .await
        .map_err(|err| {
            ServerError::Internal(format!("failed to persist branched session: {err}"))
        })?;
    // The child's row exists from here on, so its workspace and branch are
    // released with the session, not rolled back.
    rollback.keep();
    state
        .session_store
        .register_parent_session(&child_session_id, parent_session_id)
        .await
        .map_err(|err| {
            ServerError::Internal(format!("failed to register session DAG parent: {err}"))
        })?;

    // RAR-AREQ6: the branch carries the parent's transcript over the parent's
    // repositories, so it inherits the parent's account (its first turn hits
    // the parent's warm prompt cache), its repository LLM policy and its
    // cumulative history exposure. A row-less local parent has no recorded
    // affinity to inherit; the child's launch then binds as a fresh session.
    if let Some(parent_record) = parent_record.as_ref() {
        let parent_affinity = parent_record.account_affinity();
        if !parent_affinity.is_empty() {
            let inherited =
                ah_core::resolve_fork_account_affinity(&ah_core::ForkAccountAffinityRequest {
                    parent: parent_affinity,
                    at_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
                    ..ah_core::ForkAccountAffinityRequest::default()
                })
                .map_err(|err| {
                    ServerError::Internal(format!("failed to resolve the branch's account: {err}"))
                })?;
            db_session_store
                .record_account_affinity(&child_session_id, &inherited)
                .await
                .map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to persist the branch's inherited account: {err}"
                    ))
                })?;
        }
    }

    if let Some(envelope) = envelope.as_ref() {
        // The admission is released when `envelope` drops at the end of this
        // function — i.e. after the row above exists, which is the whole point
        // of holding it: the next branch's budget snapshot sees this one.
        tracing::info!(
            parent_session_id = %parent_session_id,
            child_session_id = %child_session_id,
            role = %envelope.role,
            agent = %envelope.agent.agent.software,
            "branched session admitted into its task's spend envelope"
        );
    }

    Ok(SessionBranchResponse {
        id: child_session_id,
        name: Some(branch_name),
        parent_session_id: parent_session_id.to_string(),
        parent_session_ids: vec![parent_session_id.to_string()],
        moment_id: request.moment_id,
        snapshot_id: snapshot.id,
        branch_id: branch.id,
        base_snapshot,
        head_snapshot,
        workspace_mount,
        status: SessionStatus::Queued,
        injected_message_id,
        context_reconstruction,
        context_reconstruction_warning,
    })
}

/// Create a child session from a persisted AgentHarborFS snapshot or minimal moment ID.
///
/// `POST /api/v1/sessions/{id}/branch`
///
/// The child workspace is restored from that snapshot before an AgentHarborFS branch
/// is created, so later parent workspace changes cannot leak into the fork.
///
/// **Two callers, one route (M35).** `sdk` is `Option` because that extension is
/// inserted only by [`crate::sdk_auth::sdk_auth_middleware`], i.e. only when the
/// caller presented a task-scoped SDK token. Its presence is what distinguishes
/// a LOOP admitting work into a task's envelope — which owes a role, a named
/// agent and admission against the task's spend ceiling — from a HUMAN forking a
/// session timeline, which owes none of that and is the job this endpoint was
/// built for. See [`BranchIntent`] for why the credential and not the body is
/// the discriminator.
pub async fn branch_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    sdk: Option<Extension<crate::sdk_auth::SdkAuthContext>>,
    State(state): State<AppState>,
    Path(parent_session_id): Path<String>,
    Json(request): Json<SessionBranchRequest>,
) -> ServerResult<(StatusCode, Json<SessionBranchResponse>)> {
    let intent = match sdk {
        Some(Extension(sdk)) => BranchIntent::WorkInTask {
            task_id: sdk.task_id,
        },
        None => BranchIntent::TimelineFork,
    };
    let response = create_session_branch_from_request(
        &state,
        &tenant_ctx,
        &parent_session_id,
        request,
        intent,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(response)))
}

/// Return the durable session timeline from persisted events and AgentHarborFS snapshots.
pub async fn get_session_timeline(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionTimelineResponse>> {
    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    Ok(Json(timeline_response(&data)))
}

/// List filesystem snapshots associated with a session timeline.
pub async fn list_session_fs_snapshots(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<ListSessionFsSnapshotsQuery>,
) -> ServerResult<Response> {
    // A direct session's snapshots are on the machine running it; this server
    // has none of them, so they are asked of it, as its logs are.
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
        let answer = state
            .daemon_channels
            .request_fs_snapshots(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &query,
            )
            .await;
        return relay_direct_session_answer::<ListSessionFsSnapshotsResponse>(answer, "snapshots");
    }
    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let snapshots_disabled =
        fs_snapshots_disabled(&load_session_events(&state, &session_id, "fs_snapshots").await);
    let mut snapshots: Vec<_> = data
        .fs_snapshots
        .into_iter()
        .filter(|snapshot| query.branchable != Some(true) || snapshot.branchable)
        .collect();
    let total = snapshots.len();
    // Footprint reflects the full (unpaginated) snapshot set for the session.
    let footprint = footprint_for_snapshots(&snapshots);
    if let Some(limit) = query.limit {
        snapshots.truncate(limit.min(200));
    }
    Ok(Json(ListSessionFsSnapshotsResponse {
        snapshots,
        total,
        footprint,
        snapshots_disabled,
    })
    .into_response())
}

/// Whether the session runs with filesystem snapshots disabled: its launch
/// records the `--fs-snapshots` it ran with as `fs_snapshots` in its
/// `session_metadata` event, and `disable` takes none.
fn fs_snapshots_disabled(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .rev()
        .filter_map(|event| match event {
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"session_metadata" =>
            {
                orchestration.payload.as_deref()
            }
            _ => None,
        })
        .filter_map(|payload| serde_json::from_slice::<serde_json::Value>(payload).ok())
        .filter_map(|payload| payload["fs_snapshots"].as_str().map(str::to_owned))
        .next()
        .is_some_and(|selector| selector == "disable")
}

/// Reclaim (delete) a selection of session timeline snapshots, enforcing
/// the pinning guard, then recompute the footprint (Session-Analytics M2).
///
/// The active snapshot and any branch point with live descendants
/// (`usedInBranches`) are rejected rather than deleted.
pub async fn reclaim_session_fs_snapshots(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<ReclaimSessionFsSnapshotsRequest>,
) -> ServerResult<Json<ReclaimSessionFsSnapshotsResponse>> {
    // Authorize the session up-front.
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    let before = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let snapshots_by_id: HashMap<String, SessionFsSnapshot> = before
        .fs_snapshots
        .into_iter()
        .map(|snapshot| (snapshot.id.clone(), snapshot))
        .collect();

    let mut deleted = Vec::new();
    let mut rejected = Vec::new();
    for id in &request.snapshot_ids {
        let Some(snapshot) = snapshots_by_id.get(id) else {
            rejected.push(ReclaimSnapshotRejection {
                id: id.clone(),
                reason: "notFound".to_string(),
                message: "snapshot is not part of this session's timeline".to_string(),
            });
            continue;
        };

        let pin_reason = snapshot_pin_reason(
            is_active_pin(snapshot),
            !snapshot.used_in_branches.is_empty(),
        );
        if let Some(reason) = pin_reason {
            rejected.push(ReclaimSnapshotRejection {
                id: id.clone(),
                reason: reason.label().to_string(),
                message: reason.message().to_string(),
            });
            continue;
        }

        // Guard passed — perform the physical delete through the AgentHarborFS
        // snapshot service (the wired reclaim backend for session
        // timeline snapshots; ZFS/btrfs route through the provider's
        // trait-level delete verb). A hosted session's snapshots are held by
        // its executor, which deletes it; then its registry entry goes.
        if crate::hosted_workspace::served_by_executors(&state) {
            if delete_executor_held_snapshot(&state, &tenant_ctx, id).await?.is_none() {
                rejected.push(ReclaimSnapshotRejection {
                    id: id.clone(),
                    reason: "notFound".to_string(),
                    message: "snapshot is not held by this session's executor".to_string(),
                });
                continue;
            }
        } else {
            state.agentharborfs_snapshots.delete_snapshot(id)?;
        }
        deleted.push(id.clone());
    }

    // Recompute the footprint from the surviving snapshots so the
    // indicator updates live.
    let after = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let footprint = footprint_for_snapshots(&after.fs_snapshots);

    Ok(Json(ReclaimSessionFsSnapshotsResponse {
        deleted,
        rejected,
        footprint,
    }))
}

/// A snapshot is pinned as "active" when the timeline flagged it so.
fn is_active_pin(snapshot: &SessionFsSnapshot) -> bool {
    snapshot.pinned_reason.as_deref() == Some(SnapshotPinReason::ActiveSnapshot.label())
}

/// Create a named filesystem snapshot for a session timeline.
pub async fn create_session_fs_snapshot(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<CreateSessionFsSnapshotRequest>,
) -> ServerResult<(StatusCode, Json<SessionFsSnapshot>)> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let label = request
        .label
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| format!("Snapshot {}", Utc::now().format("%H:%M:%S")));
    let (snapshot, executor_id) = take_session_snapshot(
        &state,
        &tenant_ctx,
        &internal_session,
        internal_session.session.agentharborfs_branch_id.clone(),
        label.clone(),
    )
    .await?;
    let (event_index, event_timestamp) = event_anchor_for_session(&state, &session_id).await;
    persist_timeline_snapshot_record(
        &state,
        &tenant_ctx,
        &session_id,
        &snapshot,
        TimelineSnapshotMetadata {
            kind: Some("snapshot".to_string()),
            label: Some(label),
            description: request.description,
            moment_id: snapshot.name.clone(),
            event_index,
            event_timestamp,
            snapshot_id: Some(snapshot.id.clone()),
            content_id: Some(snapshot.content_id.clone()),
            type_: Some("snapshot".to_string()),
            executor: None,
        },
        executor_id.as_deref(),
    )
    .await?;

    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let snapshot_entry = data
        .fs_snapshots
        .into_iter()
        .find(|entry| entry.id == snapshot.id)
        .ok_or_else(|| {
            ServerError::Internal(format!(
                "created snapshot '{}' was not returned by timeline",
                snapshot.id
            ))
        })?;
    Ok((StatusCode::CREATED, Json(snapshot_entry)))
}

/// Create a user-named moment and an associated branchable filesystem snapshot.
pub async fn create_session_moment(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<CreateSessionMomentRequest>,
) -> ServerResult<(StatusCode, Json<SessionMoment>)> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let label = request
        .label
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| "Moment".to_string());
    let moment_id = format!(
        "moment-{}-{}",
        slugify_label(&label),
        Utc::now().timestamp_millis()
    );
    let (snapshot, executor_id) = take_session_snapshot(
        &state,
        &tenant_ctx,
        &internal_session,
        internal_session.session.agentharborfs_branch_id.clone(),
        moment_id.clone(),
    )
    .await?;
    let (event_index, event_timestamp) = event_anchor_for_session(&state, &session_id).await;
    persist_timeline_snapshot_record(
        &state,
        &tenant_ctx,
        &session_id,
        &snapshot,
        TimelineSnapshotMetadata {
            kind: Some("moment".to_string()),
            label: Some(label),
            description: request.description,
            moment_id: Some(moment_id.clone()),
            event_index,
            event_timestamp,
            snapshot_id: Some(snapshot.id.clone()),
            content_id: Some(snapshot.content_id.clone()),
            type_: request.type_.or_else(|| Some("user".to_string())),
            executor: None,
        },
        executor_id.as_deref(),
    )
    .await?;

    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let moment = data.moments.into_iter().find(|entry| entry.id == moment_id).ok_or_else(|| {
        ServerError::Internal(format!(
            "created moment '{}' was not returned by timeline",
            moment_id
        ))
    })?;
    Ok((StatusCode::CREATED, Json(moment)))
}

/// Create an editor-initiated checkpoint for a session's current workspace.
pub async fn create_session_checkpoint(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<CreateSessionCheckpointRequest>,
) -> ServerResult<(StatusCode, Json<CreateSessionCheckpointResponse>)> {
    let mut internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let message = request
        .message
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| "Agent Harbor checkpoint".to_string());
    // A hosted session's branches are on its executor, which this server's
    // branch registry does not hold: its checkpoint names no branch.
    let branch = if crate::hosted_workspace::served_by_executors(&state) {
        None
    } else {
        resolve_session_checkpoint_branch(&state, &tenant_ctx, &internal_session).await?
    };
    let branch_id = branch.as_ref().map(|branch| branch.id.clone());
    let base_snapshot = branch
        .as_ref()
        .map(|branch| branch.base_snapshot.clone())
        .or_else(|| internal_session.session.base_snapshot.clone());
    let snapshot_name = format!(
        "checkpoint-{}-{}",
        slugify_label(&message),
        Utc::now().timestamp_millis()
    );
    let (snapshot, executor_id) = take_session_snapshot(
        &state,
        &tenant_ctx,
        &internal_session,
        branch_id.clone(),
        snapshot_name.clone(),
    )
    .await?;

    let snapshot_ref = snapshot_reference(&snapshot);
    internal_session.session.agentharborfs_branch_id = branch_id.clone();
    if internal_session.session.base_snapshot.is_none() {
        internal_session.session.base_snapshot = base_snapshot.clone();
    }
    internal_session.session.head_snapshot = Some(snapshot_ref.clone());
    internal_session.touch();
    state
        .session_store
        .update_session(&session_id, &internal_session)
        .await
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to update checkpoint session metadata: {err}"
            ))
        })?;

    let (event_index, event_timestamp) = event_anchor_for_session(&state, &session_id).await;
    persist_timeline_snapshot_record(
        &state,
        &tenant_ctx,
        &session_id,
        &snapshot,
        TimelineSnapshotMetadata {
            kind: Some("checkpoint".to_string()),
            label: Some(message.clone()),
            description: Some(message.clone()),
            moment_id: Some(snapshot_name),
            event_index,
            event_timestamp,
            snapshot_id: Some(snapshot.id.clone()),
            content_id: Some(snapshot.content_id.clone()),
            type_: Some("checkpoint".to_string()),
            executor: None,
        },
        executor_id.as_deref(),
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateSessionCheckpointResponse {
            session_id,
            branch_id,
            message,
            snapshot: snapshot_ref,
            base_snapshot,
            recorded: true,
        }),
    ))
}

async fn resolve_session_checkpoint_branch(
    state: &AppState,
    tenant_ctx: &TenantContext,
    internal_session: &InternalSession,
) -> ServerResult<Option<AgentHarborFsBranchInfo>> {
    if let Some(branch_id) = internal_session.session.agentharborfs_branch_id.as_deref() {
        require_agentharborfs_branch_access(state, tenant_ctx, branch_id)?;
        return Ok(Some(state.agentharborfs_snapshots.get_branch(branch_id)?));
    }

    let branches = state
        .agentharborfs_snapshots
        .list_branches_for_tenant(
            &ListAgentHarborFsBranchesQuery {
                workspace_path: None,
                session_id: Some(internal_session.session.id.clone()),
            },
            &tenant_id_string(tenant_ctx),
            false,
        )?
        .branches;

    Ok(branches.into_iter().max_by(|left, right| {
        left.updated_at
            .cmp(&right.updated_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    }))
}

/// What an executor answers for a materialized snapshot
/// ([`ah_executor_control_proto::WorkspaceOp::SnapshotMaterialize`]).
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaterializedSnapshot {
    /// The materialized directory on the executor.
    mount_path: String,
    /// A fork's AgentHarborFS branch on the executor.
    #[serde(default)]
    branch: Option<AgentHarborFsBranchInfo>,
}

/// Seek to a timeline moment/snapshot through a read-only view response.
pub async fn seek_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<SessionSeekRequest>,
) -> ServerResult<Json<SessionSeekResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let (data, snapshot, seek_time) = resolve_timeline_snapshot(
        &state,
        &tenant_ctx,
        &session_id,
        request.snapshot_id.as_deref(),
        request.fs_snapshot_id.as_deref(),
        request.moment_id.as_deref(),
        request.ts,
    )
    .await?;
    let mount_path = if crate::hosted_workspace::served_by_executors(&state) {
        // The view is materialized on the session's executor, beside its
        // workspace there; the hosted server writes nothing.
        let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
            &state,
            &tenant_ctx,
            &session_id,
            &data.session.workspace.mount_path,
        )
        .await?;
        let materialized: MaterializedSnapshot = workspace
            .call_json(
                ah_executor_control_proto::WorkspaceOp::SnapshotMaterialize {
                    snapshot_id: snapshot.id.clone(),
                    purpose: ah_executor_control_proto::MaterializePurpose::Seek,
                },
            )
            .await?;
        materialized.mount_path
    } else {
        let mount_path = seek_workspace_path(&data.session, &snapshot.id, &state)?;
        state.agentharborfs_snapshots.materialize_snapshot(&snapshot.id, &mount_path)?;
        mount_path.to_string_lossy().to_string()
    };
    Ok(Json(SessionSeekResponse {
        seek_time,
        fs_snapshot_id: snapshot.id.clone(),
        snapshot_id: snapshot.id.clone(),
        mount_path,
        player_paused: request.pause_player.unwrap_or(true),
        workspace_view: "readonly".to_string(),
        snapshot: snapshot_reference(&snapshot),
    }))
}

/// Create a branch from a timeline timestamp, moment, or snapshot.
pub async fn branch_session_from_moment(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(parent_session_id): Path<String>,
    Json(request): Json<SessionBranchFromMomentRequest>,
) -> ServerResult<(StatusCode, Json<SessionBranchFromMomentResponse>)> {
    // Authorize first. A hosted parent's timeline is the registry of the
    // snapshots its executor holds, and its branch is forked there
    // (`create_hosted_session_branch`).
    require_tenant_session_row(&state, &tenant_ctx, &parent_session_id).await?;
    let (data, snapshot, branch_from_ts) = resolve_timeline_snapshot(
        &state,
        &tenant_ctx,
        &parent_session_id,
        request.snapshot_id.as_deref(),
        request.fs_snapshot_id.as_deref(),
        request.moment_id.as_deref(),
        request.from_ts,
    )
    .await?;
    let branch_request = SessionBranchRequest {
        snapshot_id: Some(snapshot.id.clone()),
        moment_id: request.moment_id.clone().or_else(|| {
            data.fs_snapshots
                .iter()
                .find(|entry| entry.id == snapshot.id)
                .and_then(|entry| entry.moment_id.clone())
        }),
        name: request.name,
        injected_message: request.injected_message,
        ..SessionBranchRequest::default()
    };
    // M12's time-travel route is a HUMAN inspecting a timeline by definition —
    // it forks at a timestamp someone scrubbed to — and it carries no envelope
    // fields to admit with.
    let branch = create_session_branch_from_request(
        &state,
        &tenant_ctx,
        &parent_session_id,
        branch_request,
        BranchIntent::TimelineFork,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(SessionBranchFromMomentResponse {
            branch,
            branch_from_ts,
            fs_snapshot_id: snapshot.id,
        }),
    ))
}

/// List branches in the session DAG that fork from this session.
pub async fn list_session_branches(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionBranchesResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let sessions = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                org_id: None,
                task_id: None,
                ..FilterQuery::default()
            },
            &tenant_id_string(&tenant_ctx),
            allow_unscoped_sessions(&state),
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to list sessions: {err}")))?;
    let mut branches = Vec::new();
    for session in sessions {
        let Some(fork) = session.forked_from.as_ref() else {
            continue;
        };
        if fork.parent_session_id != session_id {
            continue;
        }
        branches.push(SessionBranchSummary {
            id: session.id.clone(),
            name: None,
            parent_session_id: fork.parent_session_id.clone(),
            parent_session_ids: session.parent_session_ids.clone(),
            moment_id: fork.moment_id.clone(),
            snapshot_id: fork.snapshot.id.clone(),
            branch_id: session.agentharborfs_branch_id.clone().or_else(|| fork.branch_id.clone()),
            status: session.status.clone(),
            workspace_mount: session.workspace.mount_path.clone(),
        });
    }
    branches.sort_by(|left, right| left.id.cmp(&right.id));
    let total = branches.len();
    Ok(Json(SessionBranchesResponse { branches, total }))
}

/// Produce a deterministic lightweight summary for a session.
pub async fn summarize_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<SessionSummarizeRequest>,
) -> ServerResult<Json<SessionSummarizeResponse>> {
    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let source = request
        .prompt
        .filter(|prompt| !prompt.trim().is_empty())
        .unwrap_or_else(|| data.session.task.prompt.clone());
    let max_length = request.max_length.unwrap_or(80).clamp(16, 240);
    let mut summary = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if summary.chars().count() > max_length {
        summary = summary.chars().take(max_length).collect::<String>();
        while summary.ends_with(char::is_whitespace)
            || matches!(
                summary.chars().last(),
                Some('.') | Some(',') | Some(';') | Some(':')
            )
        {
            summary.pop();
        }
        summary.push_str("...");
    }
    if request.style.as_deref() == Some("kebab-case") {
        summary = slugify_summary(&summary, max_length);
    } else if request.style.as_deref() == Some("title") {
        summary = summary
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| {
                        first
                            .to_uppercase()
                            .chain(chars.flat_map(char::to_lowercase))
                            .collect::<String>()
                    })
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    let alternatives =
        data.moments.iter().rev().take(3).map(|moment| moment.label.clone()).collect();
    Ok(Json(SessionSummarizeResponse {
        summary,
        confidence: if data.events.is_empty() && data.snapshots.is_empty() {
            0.5
        } else {
            0.85
        },
        alternatives,
    }))
}

/// Fail with `404` naming `session_id` unless it is a session of the
/// request's tenant. Unlike [`require_tenant_session`] it loads none of the
/// session's events.
pub(crate) async fn require_tenant_session_row(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    // HHP-M6: a row the roster holds in the tenant's scope answers with no
    // read; anything else asks the store, its legacy-material probe included.
    if roster_holds_tenant_row(state, tenant_ctx, session_id) {
        return Ok(());
    }
    // HHP-M6: a row the roster does not hold, read once on the read pool
    // (memoized for the request, so its card reads it no more).
    let org = tenant_ctx.org_id().as_ref();
    if let Some(Some(row)) = crate::wait_state::card_row_of(state, org, session_id, true).await {
        if crate::models::org_matches_tenant(
            row.org_id.as_deref(),
            org,
            allow_unscoped_sessions(state),
        ) {
            return Ok(());
        }
    }
    let found = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await?
        .is_some();
    if found || legacy_session_material_exists(state, tenant_ctx, session_id).await? {
        Ok(())
    } else {
        Err(ServerError::SessionNotFound(session_id.to_string()))
    }
}

/// Whether the roster holds `session_id`'s stored row in the tenant's scope
/// ([`crate::roster::session_for`], the store's tenant rule).
pub(crate) fn roster_holds_tenant_row(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> bool {
    state.session_store.active_sessions().is_some_and(|topics| {
        crate::roster::session_for(&topics, session_id, &tenant_id_string(tenant_ctx), None)
            .is_some()
    })
}

/// `session_id`'s row as the tenant's store holds it, with the activity its
/// persisted wait state projects (`awaiting_input` among it), and none of its
/// history: `None` when the tenant has no row for it (a legacy recording,
/// another tenant's session). Its status is the row's, not reconciled with the
/// recording or a live recorder as [`require_tenant_session`]'s is.
///
/// For a reader that polls a session's status (the `/watch` card facts,
/// HHP-M2 F8), where a history rebuild per read cost one full decode of the
/// recording every 2 s per open card.
pub(crate) async fn tenant_session_row_view(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<Session>> {
    let Some(internal) = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_sessions(state),
        )
        .await?
    else {
        return Ok(None);
    };
    let mut session = internal.session;
    crate::wait_state::copy_rows_into(state, std::iter::once(&mut session)).await;
    Ok(Some(session))
}

/// `GET /api/v1/sessions/{id}/recording?format=ahr`: the session's
/// `events.ahr`, byte for byte, for a client that converts it itself (an AHR
/// import, Fleet-Session-Archive.md §5). `404` names the session when it is
/// not the tenant's, or when it has no recording.
async fn download_session_recording_ahr(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Response> {
    // The id becomes a path under the recordings directory, so an unsafe one
    // is refused before anything derives a path from it, the tenant check's
    // legacy-material probe included.
    if !ahr_events::is_safe_session_id_component(session_id) {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    require_tenant_session_row(state, tenant_ctx, session_id).await?;
    let registry = state.ahr_event_writers.clone();
    let recordings_dir = state.config.recordings_dir.clone();
    if registry.is_none() && recordings_dir.is_none() {
        return Err(ServerError::NotImplemented(
            "recordings_dir not configured on this server".into(),
        ));
    }
    // HHP-M2 F10: the recording is opened, its writer flushed and its length
    // taken under the session's events lock on the blocking pool, then
    // streamed; it is never read into memory or on an async worker.
    let owned_id = session_id.to_string();
    let (file, len) = tokio::task::spawn_blocking(move || match (registry, recordings_dir) {
        (Some(registry), _) => registry.flushed_session_file(&owned_id),
        (None, Some(recordings_dir)) => {
            let path = ahr_events::events_ahr_path(&recordings_dir, &owned_id);
            match std::fs::File::open(&path) {
                Ok(file) => {
                    let len = file.metadata().map_err(anyhow::Error::new)?.len();
                    Ok(Some((file, len)))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(anyhow::Error::new(error)),
            }
        }
        (None, None) => Ok(None),
    })
    .await
    .map_err(|error| ServerError::Internal(format!("opening the recording: {error}")))?
    .map_err(|error| {
        ServerError::Internal(format!(
            "failed to read the recording of session {session_id}: {error:#}"
        ))
    })?
    .ok_or_else(|| ServerError::NotFound(format!("session {session_id} has no recording")))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(ah_rest_api_contract::SESSION_RECORDING_AHR_CONTENT_TYPE),
    );
    headers.insert(
        CONTENT_DISPOSITION,
        named_header_value(
            "content-disposition",
            format!("attachment; filename=\"session-{session_id}.ahr\""),
        )?,
    );
    headers.insert(
        "x-ah-session-id",
        named_header_value("x-ah-session-id", session_id)?,
    );
    headers.insert("x-ah-recording-format", HeaderValue::from_static("ahr"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    Ok((
        StatusCode::OK,
        headers,
        Body::from_stream(file_prefix_stream(file, len)),
    )
        .into_response())
}

/// The first `len` bytes of `file`, as a body stream read in chunks by the
/// runtime's file reader (off the async workers), never held whole in memory.
fn file_prefix_stream(
    file: std::fs::File,
    len: u64,
) -> impl futures::Stream<Item = std::io::Result<axum::body::Bytes>> + Send + 'static {
    use tokio::io::AsyncReadExt as _;
    const CHUNK: usize = 64 * 1024;
    let reader = tokio::fs::File::from_std(file).take(len);
    futures::stream::try_unfold(reader, |mut reader| async move {
        let mut chunk = vec![0u8; CHUNK];
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        chunk.truncate(read);
        Ok(Some((axum::body::Bytes::from(chunk), reader)))
    })
}

/// Download durable session recording data reconstructed from AHR events.
pub async fn download_session_recording(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<SessionRecordingQuery>,
    upload_auth: Option<Extension<crate::recording_upload_auth::RecordingUploadAuthorization>>,
) -> ServerResult<Response> {
    // An executor's recording credential reaches one download: the AHR of the
    // session its continuation continues (Fleet-Session-Archive.md §5,
    // "Executor targeting"). The tenant middleware admitted the route; the
    // continuation's link and placement are checked here, at use time.
    if let Some(Extension(authorization)) = upload_auth.as_ref() {
        if query.format.as_deref() != Some(ah_rest_api_contract::SESSION_RECORDING_FORMAT_AHR) {
            return Err(ServerError::Forbidden(
                "an executor's recording credential downloads only the AHR of the session its \
                 continuation continues"
                    .to_string(),
            ));
        }
        crate::recording_upload_auth::authorize_continuation_source_download(
            state.db.as_ref(),
            &tenant_ctx,
            authorization,
            &session_id,
        )
        .await?;
    }
    match query.format.as_deref() {
        None => {}
        Some(ah_rest_api_contract::SESSION_RECORDING_FORMAT_AHR) => {
            return download_session_recording_ahr(&state, &tenant_ctx, &session_id).await;
        }
        Some(other) => {
            return Err(ServerError::BadRequest(format!(
                "unknown recording format {other:?}; the formats are the default JSON document \
                 and `{}`",
                ah_rest_api_contract::SESSION_RECORDING_FORMAT_AHR
            )));
        }
    }
    let data = build_timeline_data(&state, &tenant_ctx, &session_id).await?;
    let events = data
        .events
        .iter()
        .map(|event| {
            let event_ts = session_event_datetime(event).unwrap_or(data.base_time);
            SessionRecordingEvent {
                ts: relative_seconds(data.base_time, event_ts),
                stream: event_kind(event).to_string(),
                data: event_label(event),
            }
        })
        .filter(|event| query.start_time.is_none_or(|start| event.ts >= start))
        .filter(|event| query.end_time.is_none_or(|end| event.ts <= end))
        .collect::<Vec<_>>();
    let response = SessionRecordingResponse {
        format: "ahr-json".to_string(),
        width: None,
        height: None,
        moments: data.moments,
        events,
    };
    let event_count = response.events.len().to_string();
    let moment_count = response.moments.len().to_string();
    let body = serde_json::to_vec(&response).map_err(|err| {
        ServerError::Internal(format!(
            "failed to encode session recording response: {err}"
        ))
    })?;
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        CONTENT_DISPOSITION,
        named_header_value(
            "content-disposition",
            format!(
                "attachment; filename=\"{}\"",
                recording_download_filename(&session_id)
            ),
        )?,
    );
    headers.insert(
        "x-ah-session-id",
        named_header_value("x-ah-session-id", &session_id)?,
    );
    headers.insert(
        "x-ah-recording-format",
        HeaderValue::from_static("ahr-json"),
    );
    headers.insert(
        "x-ah-recording-event-count",
        named_header_value("x-ah-recording-event-count", event_count)?,
    );
    headers.insert(
        "x-ah-recording-moment-count",
        named_header_value("x-ah-recording-moment-count", moment_count)?,
    );

    Ok((StatusCode::OK, headers, Body::from(body)).into_response())
}

/// Get a snapshot-backed diff for a session.
///
/// `GET /api/v1/sessions/{id}/diff`
///
/// Resolves the session to AgentHarborFS snapshot identities and computes the diff
/// from those persisted snapshots. It never shells out against the live
/// workspace as the primary source of truth.
///
/// M15: when the session is executor-resident (i.e. the
/// [`AppState::executor_session_router`] resolves the id to a remote
/// executor), the handler dispatches a `GetSessionDiff` pull-RPC over the
/// enrollment QUIC channel instead of reading local AgentHarborFS state. If the
/// executor's presence is `Lost`/`Reaped` it returns
/// `503 Service Unavailable` with the structured `executor_unreachable`
/// body.
/// Serialize a value into a JSON response, applying `policy` to its string
/// leaves (Redaction milestone **S2**). Under [`RedactionPolicy::None`] the
/// value is serialized directly — byte-identical to
/// `Json(value).into_response()`, with no traversal — so the owner path pays
/// zero redaction cost. This is the single seam every response-building
/// handler routes through so a viewer scope can be redacted uniformly.
pub(crate) fn redacted_json_response<T: serde::Serialize>(
    value: T,
    policy: RedactionPolicy,
) -> Response {
    if policy == RedactionPolicy::None {
        return Json(value).into_response();
    }
    let mut json = serde_json::to_value(value).unwrap_or_else(|_| json!({}));
    redact_value(&mut json, policy);
    Json(json).into_response()
}

pub async fn get_session_diff(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: an external `?st=<token>` grant authorizes a REDACTED read under the
    // grant's owning tenant; the no-token owner path stays `None` (byte-identical).
    let (eff_tenant, policy) = crate::handlers::sharing::resolve_share_view_scope(
        &state,
        &session_id,
        share.st.as_deref(),
        &tenant_ctx,
    )
    .await?;
    get_session_diff_scoped(&eff_tenant, &state, session_id, policy).await
}

/// Redaction milestone **S2**: the internal, policy-aware diff builder. The
/// public [`get_session_diff`] handler passes [`RedactionPolicy::None`] so
/// behavior is unchanged this stage; an external viewer scope will be wired to
/// a redacting policy in a later stage. See [`redacted_json_response`].
async fn get_session_diff_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    session_id: String,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    require_tenant_session_row(state, tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: a direct session's workspace is on the machine
    // that registered it; that machine's daemon answers the diff over its
    // reverse stream (Auto-Daemonization.md § Daemon as local proxy, item 6).
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(state, tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_diff(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
            )
            .await;
        return Ok(
            match direct_session_answer::<SessionDiffResponse>(answer, "diff")? {
                Ok(diff) => redacted_json_response(diff, policy),
                Err(relayed) => relayed,
            },
        );
    }

    // M15 executor-routing path. The router returning `None` (no opinion)
    // or `Some(Local)` both fall through to the existing local-only
    // implementation; `Some(Executor)` either dispatches the RPC or
    // surfaces the `executor_unreachable` 503.
    if let Some(route) = route_verified_session(state, tenant_ctx, &session_id).await {
        if let Some(response) = try_dispatch_session_diff(
            state,
            &session_id,
            &route,
            &crate::executor_presence::PresenceScope::for_request(
                state.config.deployment_mode,
                tenant_ctx.org_id().as_str(),
            ),
            policy,
        )
        .await?
        {
            return Ok(response);
        }
    }

    if let Some(inspection) =
        load_durable_session_inspection(state, tenant_ctx, &session_id).await?
    {
        return run_durable_inspection_blocking(move || {
            Ok(redacted_json_response(
                durable_session_diff_response(&session_id, &inspection)?,
                policy,
            ))
        })
        .await;
    }

    local_session_diff(state, tenant_ctx, session_id, policy).await
}

fn durable_session_diff_response(
    session_id: &str,
    inspection: &LoadedSessionInspection,
) -> ServerResult<SessionDiffResponse> {
    let payload = inspection.diff();
    let files_changed = usize::try_from(payload.files_changed)
        .map_err(|_| ServerError::Internal("durable changed-file count overflow".to_string()))?;
    let lines_added = usize::try_from(payload.lines_added)
        .map_err(|_| ServerError::Internal("durable lines-added count overflow".to_string()))?;
    let lines_removed = usize::try_from(payload.lines_removed)
        .map_err(|_| ServerError::Internal("durable lines-removed count overflow".to_string()))?;
    Ok(SessionDiffResponse {
        subject: SessionReference {
            kind: "session".to_string(),
            id: session_id.to_string(),
        },
        from: inspection.from_snapshot(),
        to: inspection.to_snapshot(),
        diff: payload.diff.clone(),
        stat: payload.stat.clone(),
        files_changed,
        lines_added,
        lines_removed,
        files: inspection.files().cloned().collect(),
    })
}

/// Internal: dispatch the M15 pull-RPC and translate the result into the
/// existing [`SessionDiffResponse`] shape. Returns `Ok(None)` when the
/// route is `Local` (caller falls through).
async fn try_dispatch_session_diff(
    state: &AppState,
    session_id: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
    policy: RedactionPolicy,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{
        DispatchDecision, current_presence, ensure_executor_available, resolve_executor_dispatch,
    };

    // Look up presence for this executor (if any).
    let executor_id_for_presence = match route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };

    // LR1: if the executor is enrolled but not currently registered as
    // `Available`/`Degraded`, ask the service supervisor to materialize
    // it and wait up to `executor_activation_wait` for it to come
    // online before falling through to the existing `503` path.
    if let Some(id) = executor_id_for_presence.as_deref() {
        let current = current_presence(state.executor_presence.as_ref(), id, scope).await;
        let needs_activation = !matches!(
            current,
            Some(
                crate::executor_presence::ExecutorPresence::Available
                    | crate::executor_presence::ExecutorPresence::Degraded
            )
        );
        if needs_activation {
            if let Err(tag) = ensure_executor_available(
                state.executor_presence.as_ref(),
                state.executor_activator.as_ref(),
                id,
                scope,
                state.executor_activation_wait,
            )
            .await
            {
                return Ok(Some(executor_unreachable_response(id, tag)));
            }
        }
    }

    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, scope).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(route, presence.as_ref());

    match decision {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Ok(Some(executor_unreachable_response(&executor_id, presence))),
        DispatchDecision::Dispatch {
            executor_id,
            executor_session_id,
            client,
        } => {
            let payload = client
                .session_diff(executor_session_id)
                .await
                .map_err(|e| map_pull_error("get_session_diff", &executor_id, e))?;
            // Shape the executor's payload into the existing SessionDiffResponse.
            let resp = SessionDiffResponse {
                subject: SessionReference {
                    kind: "session".to_string(),
                    id: session_id.to_string(),
                },
                from: SnapshotReference {
                    kind: "snapshot".to_string(),
                    id: payload.from_snapshot_id.clone(),
                    content_id: payload.from_snapshot_id,
                },
                to: SnapshotReference {
                    kind: "snapshot".to_string(),
                    id: payload.to_snapshot_id.clone(),
                    content_id: payload.to_snapshot_id,
                },
                diff: payload.diff,
                stat: payload.stat,
                files_changed: payload.files_changed as usize,
                lines_added: payload.lines_added as usize,
                lines_removed: payload.lines_removed as usize,
                files: payload
                    .files
                    .into_iter()
                    .filter_map(|v| serde_json::from_value::<SnapshotDiffFileStat>(v).ok())
                    .collect(),
            };
            Ok(Some(redacted_json_response(resp, policy)))
        }
    }
}

/// Build the `503 Service Unavailable` response body the REST handlers
/// emit when an executor's presence is `Lost` or `Reaped`.
pub(crate) fn executor_unreachable_response(executor_id: &str, presence: &str) -> Response {
    let body = json!({
        "code": "executor_unreachable",
        "executor": executor_id,
        "presence": presence,
    });
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

/// Map a pull-RPC failure onto a `ServerError`. Transport-level failures
/// are session-inspection availability failures, not server bugs: a VM or
/// devcontainer executor may have torn down between route resolution and the
/// RPC dispatch.
pub(crate) fn map_pull_error(
    method: &'static str,
    executor_id: &str,
    err: crate::executor_routing::PullClientError,
) -> ServerError {
    use crate::executor_routing::PullClientError;
    match err {
        PullClientError::Transport(msg) => ServerError::ServiceUnavailable(format!(
            "executor {executor_id} pull-RPC {method} transport failure: {msg}"
        )),
        PullClientError::Responder { code, message } if code == "not_found" => {
            ServerError::NotFound(format!("executor {executor_id}: {message}"))
        }
        PullClientError::Responder { code, message } if code == "bad_request" => {
            ServerError::BadRequest(format!("executor {executor_id}: {message}"))
        }
        PullClientError::Responder { code, message } => ServerError::Internal(format!(
            "executor {executor_id} pull-RPC {method} returned {code}: {message}"
        )),
        PullClientError::UnexpectedVariant { .. } => ServerError::Internal(format!(
            "executor {executor_id} returned wrong variant for {method}"
        )),
    }
}

/// Local-only diff: the pre-M15 codepath. Kept as a free function so the
/// new dispatch entry point can share it for the `Local` / `None` fallback
/// without duplicating the snapshot lookup.
async fn local_session_diff(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: String,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let branches = state
        .agentharborfs_snapshots
        .list_branches_for_tenant(
            &ListAgentHarborFsBranchesQuery {
                workspace_path: None,
                session_id: Some(session_id.clone()),
            },
            &tenant_id_string(tenant_ctx),
            false,
        )?
        .branches;

    if let Some(branch) = branches.iter().max_by(|left, right| {
        left.updated_at
            .cmp(&right.updated_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    }) {
        let diff = state.agentharborfs_snapshots.diff_branch(&branch.id)?;
        return Ok(redacted_json_response(
            SessionDiffResponse {
                subject: SessionReference {
                    kind: "session".to_string(),
                    id: session_id,
                },
                from: diff.from,
                to: diff.to,
                diff: diff.diff,
                stat: diff.stat,
                files_changed: diff.files_changed,
                lines_added: diff.lines_added,
                lines_removed: diff.lines_removed,
                files: diff.files,
            },
            policy,
        ));
    }

    let snapshots = state
        .agentharborfs_snapshots
        .list_snapshots_for_tenant(
            &ListSnapshotsQuery {
                workspace_path: None,
                session_id: Some(session_id.clone()),
                branch_id: None,
            },
            &tenant_id_string(tenant_ctx),
            false,
        )?
        .snapshots;
    let Some(first) = snapshots.first() else {
        let internal_session = require_tenant_session(state, tenant_ctx, &session_id).await?;
        // The git-worktree fallback reads the session's workspace on THIS
        // server. A hosted session's workspace is a tenant-chosen path on its
        // executor, so a hosted deployment never falls back to it.
        crate::hosted_placement::refuse_server_filesystem(
            &state.config,
            "Reading a session's workspace without its executor",
        )?;
        let inspection =
            load_git_inspection(state.session_store.as_ref(), &internal_session.session).await?;
        let git_diff = run_durable_inspection_blocking(move || {
            git_worktree_session_diff(inspection, &internal_session.session)
        })
        .await?;
        return Ok(redacted_json_response(
            SessionDiffResponse {
                subject: SessionReference {
                    kind: "session".to_string(),
                    id: session_id,
                },
                from: git_diff.base_snapshot,
                to: git_diff.snapshot,
                diff: git_diff.diff,
                stat: git_diff.stat,
                files_changed: git_diff.files.len(),
                lines_added: git_diff.files.iter().map(|file| file.lines_added).sum(),
                lines_removed: git_diff.files.iter().map(|file| file.lines_removed).sum(),
                files: git_diff.files,
            },
            policy,
        ));
    };
    let last = snapshots.last().unwrap_or(first);
    let diff = state.agentharborfs_snapshots.diff_snapshots(&last.id, &first.id)?;

    Ok(redacted_json_response(
        SessionDiffResponse {
            subject: SessionReference {
                kind: "session".to_string(),
                id: session_id,
            },
            from: diff.from,
            to: diff.to,
            diff: diff.diff,
            stat: diff.stat,
            files_changed: diff.files_changed,
            lines_added: diff.lines_added,
            lines_removed: diff.lines_removed,
            files: diff.files,
        },
        policy,
    ))
}

const SESSION_FILE_DEFAULT_PER_PAGE: usize = 50;
const SESSION_FILE_MAX_PER_PAGE: usize = 100;
const SESSION_FILE_DEFAULT_CONTEXT: usize = 3;
const SESSION_FILE_MAX_CONTEXT: usize = 10;

#[derive(Debug, Clone)]
struct SessionFileContext {
    session_id: String,
    base_snapshot: SnapshotReference,
    snapshot: SnapshotReference,
}

/// List files modified between a session's base and selected/head snapshot.
/// On-demand fallback path resolution for manually selected text (M4).
///
/// `POST /api/v1/sessions/{id}/resolve-path`. The broker forwards to the
/// executor that owns the workspace; here (local mode) we resolve against the
/// session's workspace using the same eager filter the recorder uses, reusing
/// the file-index machinery behind `list_session_files`. Returns ranked
/// candidates + a `none | unique | ambiguous` resolution outcome. Off the hot
/// path (see `specs/Click-To-Open-File.md` §Transport).
pub async fn resolve_session_path(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<ah_rest_api_contract::ResolvePathRequest>,
) -> ServerResult<Json<ah_rest_api_contract::ResolvePathResponse>> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    // A hosted session's workspace is a path on its executor: indexing it here
    // would walk whatever this server holds at that tenant-chosen path. The
    // executor indexes its own workspace instead (`resolve_path_in_workspace`).
    if crate::hosted_workspace::served_by_executors(&state) {
        let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
            &state,
            &tenant_ctx,
            &session_id,
            &internal_session.session.workspace.mount_path,
        )
        .await?;
        let request_json = serde_json::to_string(&request).map_err(|err| {
            ServerError::Internal(format!("failed to encode the resolve-path request: {err}"))
        })?;
        let response: ah_rest_api_contract::ResolvePathResponse = workspace
            .inspect(ah_executor_control_proto::WorkspaceInspection::ResolvePath { request_json })
            .await?;
        return Ok(Json(response));
    }
    let workspace_root = PathBuf::from(&internal_session.session.workspace.mount_path);

    Ok(Json(resolve_path_in_workspace(&workspace_root, &request)?))
}

/// Resolve `request` against the file index of the workspace at
/// `workspace_root` on this machine: the body of [`resolve_session_path`].
///
/// A local server runs it on the session's workspace; a hosted executor runs
/// it on the session's workspace on its own disk
/// ([`ah_executor_control_proto::WorkspaceInspection::ResolvePath`]).
pub fn resolve_path_in_workspace(
    workspace_root: &std::path::Path,
    request: &ah_rest_api_contract::ResolvePathRequest,
) -> ServerResult<ah_rest_api_contract::ResolvePathResponse> {
    // Build the workspace filename index at the viewed snapshot (whole
    // workspace, honoring ignore rules) and resolve the token.
    let index = ah_recorder::link_resolver::WorkspaceIndex::build(workspace_root)
        .map_err(|e| ServerError::Internal(format!("failed to index workspace: {e}")))?;
    let resolver = ah_recorder::link_resolver::LinkResolver::new(
        index,
        request.cwd.clone(),
        std::collections::HashSet::new(),
    );
    let mut candidates = resolver.resolve(&request.token);

    // Explicit line/col hints from the request override any suffix on the token.
    if request.line.is_some() || request.col.is_some() {
        for target in candidates.iter_mut() {
            if let Some(line) = request.line {
                target.line = line;
            }
            if let Some(col) = request.col {
                target.col = col;
            }
        }
    }

    Ok(ah_rest_api_contract::ResolvePathResponse::from_candidates(
        candidates,
    ))
}

pub async fn list_session_files(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<ListSessionFilesQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: external `?st=` ⇒ redacted read under the grant's tenant; owner ⇒ None.
    let (eff_tenant, policy) = crate::handlers::sharing::resolve_share_view_scope(
        &state,
        &session_id,
        share.st.as_deref(),
        &tenant_ctx,
    )
    .await?;
    list_session_files_scoped(&eff_tenant, &state, session_id, query, policy).await
}

/// Redaction milestone **S2**: policy-aware `list_session_files` builder. The
/// public handler passes [`RedactionPolicy::None`] (behavior unchanged this
/// stage); a later stage wires an external viewer scope to a redacting policy
/// so file bodies/paths are scrubbed. See [`redacted_json_response`].
async fn list_session_files_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    session_id: String,
    query: ListSessionFilesQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    require_tenant_session_row(state, tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: a direct session's workspace, and the Git launch
    // baseline its changes are measured from, are on the machine that
    // registered it; that machine's daemon answers over its reverse stream,
    // for the client's query, as it answers the diff (Auto-Daemonization.md
    // § Daemon as local proxy, item 6).
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(state, tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_files(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &query,
            )
            .await;
        return Ok(
            match direct_session_answer::<ListSessionFilesResponse>(answer, "file list")? {
                Ok(files) => redacted_json_response(files, policy),
                Err(relayed) => relayed,
            },
        );
    }

    if query.snapshot_id.is_none() {
        if let Some(route) = route_verified_session(state, tenant_ctx, &session_id).await {
            if let Some(response) = try_dispatch_session_files(
                state,
                &session_id,
                &route,
                &crate::executor_presence::PresenceScope::for_request(
                    state.config.deployment_mode,
                    tenant_ctx.org_id().as_str(),
                ),
                &query,
            )
            .await?
            {
                return Ok(redacted_json_response(response, policy));
            }
        }
    }

    if let Some(inspection) = load_matching_durable_session_inspection(
        state,
        tenant_ctx,
        &session_id,
        query.snapshot_id.as_deref(),
    )
    .await?
    {
        return run_durable_inspection_blocking(move || {
            let response = list_durable_session_files(&session_id, &inspection, &query)?;
            Ok(redacted_json_response(response, policy))
        })
        .await;
    }

    let context =
        resolve_session_file_context(state, tenant_ctx, &session_id, query.snapshot_id.as_deref())
            .await;
    let context = match context {
        Ok(context) => context,
        Err(ServerError::NotFound(_)) if query.snapshot_id.is_none() => {
            let internal_session = require_tenant_session(state, tenant_ctx, &session_id).await?;
            // The git-worktree fallback reads the session's workspace on THIS
            // server. A hosted session's workspace is a tenant-chosen path on its
            // executor, so a hosted deployment never falls back to it.
            crate::hosted_placement::refuse_server_filesystem(
                &state.config,
                "Reading a session's workspace without its executor",
            )?;
            let inspection =
                load_git_inspection(state.session_store.as_ref(), &internal_session.session)
                    .await?;
            return run_durable_inspection_blocking(move || {
                list_git_worktree_session_files(inspection, &internal_session.session, query)
                    .map(|response| redacted_json_response(response, policy))
            })
            .await;
        }
        Err(err) => return Err(err),
    };
    let diff = state
        .agentharborfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let status_filters = status_filters(query.status.as_deref());
    let path_filter = query.path.as_deref();

    let mut items = diff
        .files
        .iter()
        .filter(|file| {
            status_filters
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|status| status == &file.status))
        })
        .filter(|file| {
            path_filter.is_none_or(|filter| {
                path_matches_filter(&file.path, filter)
                    || file
                        .old_path
                        .as_deref()
                        .is_some_and(|old_path| path_matches_filter(old_path, filter))
            })
        })
        .map(|file| session_file_metadata(state, &context, file))
        .collect::<ServerResult<Vec<_>>>()?;
    items.sort_by(|left, right| left.path.cmp(&right.path));

    let total = items.len();
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(SESSION_FILE_DEFAULT_PER_PAGE)
        .clamp(1, SESSION_FILE_MAX_PER_PAGE);
    let start = (page - 1).saturating_mul(per_page).min(total);
    let end = start.saturating_add(per_page).min(total);
    let next_page = (end < total).then_some(page + 1);
    let paged_items = items[start..end].to_vec();

    Ok(redacted_json_response(
        ListSessionFilesResponse {
            items: paged_items,
            total,
            page,
            per_page,
            next_page,
            base_snapshot: context.base_snapshot,
            snapshot: context.snapshot,
        },
        policy,
    ))
}

fn list_durable_session_files(
    session_id: &str,
    inspection: &LoadedSessionInspection,
    query: &ListSessionFilesQuery,
) -> ServerResult<ListSessionFilesResponse> {
    let status_filters = status_filters(query.status.as_deref());
    let path_filter = query.path.as_deref();
    let mut items = inspection
        .files()
        .filter(|file| {
            status_filters
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|status| status == &file.status))
        })
        .filter(|file| {
            path_filter.is_none_or(|filter| {
                path_matches_filter(&file.path, filter)
                    || file
                        .old_path
                        .as_deref()
                        .is_some_and(|old_path| path_matches_filter(old_path, filter))
            })
        })
        .map(|file| durable_session_file_metadata(session_id, inspection, file))
        .collect::<ServerResult<Vec<_>>>()?;
    items.sort_by(|left, right| left.path.cmp(&right.path));

    let total = items.len();
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(SESSION_FILE_DEFAULT_PER_PAGE)
        .clamp(1, SESSION_FILE_MAX_PER_PAGE);
    let start = (page - 1).saturating_mul(per_page).min(total);
    let end = start.saturating_add(per_page).min(total);
    let next_page = (end < total).then_some(page + 1);

    Ok(ListSessionFilesResponse {
        items: items[start..end].to_vec(),
        total,
        page,
        per_page,
        next_page,
        base_snapshot: inspection.from_snapshot(),
        snapshot: inspection.to_snapshot(),
    })
}

fn durable_session_file_metadata(
    session_id: &str,
    inspection: &LoadedSessionInspection,
    stat: &SnapshotDiffFileStat,
) -> ServerResult<SessionFileMetadata> {
    let file = inspection
        .file(&stat.path)
        .expect("durable file originated from this inspection");
    Ok(SessionFileMetadata {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: stat.binary,
        size_bytes: file.size_bytes(),
        content_type: file.content_type().map(ToOwned::to_owned),
        session_id: session_id.to_string(),
        base_snapshot: inspection.from_snapshot(),
        snapshot: inspection.to_snapshot(),
    })
}

async fn try_dispatch_session_files(
    state: &AppState,
    session_id: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
    query: &ListSessionFilesQuery,
) -> ServerResult<Option<ListSessionFilesResponse>> {
    let Some(decision) = resolve_session_file_dispatch(state, route, scope).await? else {
        return Ok(None);
    };
    let crate::executor_routing::DispatchDecision::Dispatch {
        executor_id,
        executor_session_id,
        client,
    } = decision
    else {
        unreachable!("resolve_session_file_dispatch only returns dispatch decisions");
    };

    let payload = client
        .session_diff(executor_session_id)
        .await
        .map_err(|err| map_pull_error("list_session_files", &executor_id, err))?;

    let (base_snapshot, snapshot) = session_diff_payload_snapshots(&payload);
    let status_filters = status_filters(query.status.as_deref());
    let path_filter = query.path.as_deref();
    let mut items = payload
        .files
        .into_iter()
        .filter_map(|value| serde_json::from_value::<SnapshotDiffFileStat>(value).ok())
        .filter(|file| {
            status_filters
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|status| status == &file.status))
        })
        .filter(|file| {
            path_filter.is_none_or(|filter| {
                path_matches_filter(&file.path, filter)
                    || file
                        .old_path
                        .as_deref()
                        .is_some_and(|old_path| path_matches_filter(old_path, filter))
            })
        })
        .map(|file| remote_session_file_metadata(session_id, &base_snapshot, &snapshot, file))
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.path.cmp(&right.path));

    let total = items.len();
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(SESSION_FILE_DEFAULT_PER_PAGE)
        .clamp(1, SESSION_FILE_MAX_PER_PAGE);
    let start = (page - 1).saturating_mul(per_page).min(total);
    let end = start.saturating_add(per_page).min(total);
    let next_page = (end < total).then_some(page + 1);
    let paged_items = items[start..end].to_vec();

    Ok(Some(ListSessionFilesResponse {
        items: paged_items,
        total,
        page,
        per_page,
        next_page,
        base_snapshot,
        snapshot,
    }))
}

pub(crate) async fn resolve_session_file_dispatch<'a>(
    state: &AppState,
    route: &'a crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
) -> ServerResult<Option<crate::executor_routing::DispatchDecision<'a>>> {
    use crate::executor_routing::{
        DispatchDecision, current_presence, ensure_executor_available, resolve_executor_dispatch,
    };

    let executor_id_for_presence = match route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };

    if let Some(id) = executor_id_for_presence.as_deref() {
        let current = current_presence(state.executor_presence.as_ref(), id, scope).await;
        let needs_activation = !matches!(
            current,
            Some(
                crate::executor_presence::ExecutorPresence::Available
                    | crate::executor_presence::ExecutorPresence::Degraded
            )
        );
        if needs_activation {
            if let Err(tag) = ensure_executor_available(
                state.executor_presence.as_ref(),
                state.executor_activator.as_ref(),
                id,
                scope,
                state.executor_activation_wait,
            )
            .await
            {
                return Err(ServerError::ServiceUnavailable(format!(
                    "executor '{id}' is unreachable: {tag}"
                )));
            }
        }
    }

    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, scope).await,
        None => None,
    };

    match resolve_executor_dispatch(route, presence.as_ref()) {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Err(ServerError::ServiceUnavailable(format!(
            "executor '{executor_id}' is unreachable: {presence}"
        ))),
        dispatch @ DispatchDecision::Dispatch { .. } => Ok(Some(dispatch)),
    }
}

fn session_diff_payload_snapshots(
    payload: &ah_executor_control_proto::SessionDiffPayload,
) -> (SnapshotReference, SnapshotReference) {
    (
        SnapshotReference {
            kind: "snapshot".to_string(),
            id: payload.from_snapshot_id.clone(),
            content_id: payload.from_snapshot_id.clone(),
        },
        SnapshotReference {
            kind: "snapshot".to_string(),
            id: payload.to_snapshot_id.clone(),
            content_id: payload.to_snapshot_id.clone(),
        },
    )
}

fn remote_session_file_metadata(
    session_id: &str,
    base_snapshot: &SnapshotReference,
    snapshot: &SnapshotReference,
    file: SnapshotDiffFileStat,
) -> SessionFileMetadata {
    SessionFileMetadata {
        path: file.path,
        old_path: file.old_path,
        status: file.status,
        lines_added: file.lines_added,
        lines_removed: file.lines_removed,
        binary: file.binary,
        size_bytes: None,
        content_type: None,
        session_id: session_id.to_string(),
        base_snapshot: base_snapshot.clone(),
        snapshot: snapshot.clone(),
    }
}

async fn try_dispatch_session_file_metadata(
    state: &AppState,
    session_id: &str,
    requested_path: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
) -> ServerResult<Option<SessionFileMetadata>> {
    let Some(decision) = resolve_session_file_dispatch(state, route, scope).await? else {
        return Ok(None);
    };
    let crate::executor_routing::DispatchDecision::Dispatch {
        executor_id,
        executor_session_id,
        client,
    } = decision
    else {
        unreachable!("resolve_session_file_dispatch only returns dispatch decisions");
    };

    let payload = client
        .session_diff(executor_session_id)
        .await
        .map_err(|err| map_pull_error("get_session_file_metadata", &executor_id, err))?;
    let (base_snapshot, snapshot) = session_diff_payload_snapshots(&payload);
    let files = payload
        .files
        .into_iter()
        .filter_map(|value| serde_json::from_value::<SnapshotDiffFileStat>(value).ok())
        .collect::<Vec<_>>();
    let stat = find_session_diff_file(&files, requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in routed executor session",
            session_id, requested_path
        ))
    })?;

    Ok(Some(remote_session_file_metadata(
        session_id,
        &base_snapshot,
        &snapshot,
        stat.clone(),
    )))
}

async fn try_dispatch_session_file_diff(
    state: &AppState,
    session_id: &str,
    requested_path: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
    query: &SessionFileDiffQuery,
) -> ServerResult<Option<SessionFileDiffResponse>> {
    let Some(decision) = resolve_session_file_dispatch(state, route, scope).await? else {
        return Ok(None);
    };
    let crate::executor_routing::DispatchDecision::Dispatch {
        executor_id,
        executor_session_id,
        client,
    } = decision
    else {
        unreachable!("resolve_session_file_dispatch only returns dispatch decisions");
    };

    let payload = client
        .session_diff(executor_session_id.clone())
        .await
        .map_err(|err| map_pull_error("get_session_file_diff", &executor_id, err))?;
    let (base_snapshot, snapshot) = session_diff_payload_snapshots(&payload);
    let files = payload
        .files
        .into_iter()
        .filter_map(|value| serde_json::from_value::<SnapshotDiffFileStat>(value).ok())
        .collect::<Vec<_>>();
    let stat = find_session_diff_file(&files, requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in routed executor session",
            session_id, requested_path
        ))
    })?;
    let path_payload = client
        .session_diff_path(executor_session_id, requested_path.to_string())
        .await
        .map_err(|err| map_pull_error("get_session_diff_path", &executor_id, err))?;

    Ok(Some(SessionFileDiffResponse {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        diff: path_payload.diff,
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: stat.binary,
        context_lines: query
            .context
            .unwrap_or(SESSION_FILE_DEFAULT_CONTEXT)
            .min(SESSION_FILE_MAX_CONTEXT),
        session_id: session_id.to_string(),
        base_snapshot,
        snapshot,
    }))
}

async fn try_dispatch_session_file_content(
    state: &AppState,
    session_id: &str,
    requested_path: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
    headers: HeaderMap,
) -> ServerResult<Option<Response>> {
    let Some(decision) = resolve_session_file_dispatch(state, route, scope).await? else {
        return Ok(None);
    };
    let crate::executor_routing::DispatchDecision::Dispatch {
        executor_id,
        executor_session_id,
        client,
    } = decision
    else {
        unreachable!("resolve_session_file_dispatch only returns dispatch decisions");
    };

    let payload = client
        .session_diff(executor_session_id.clone())
        .await
        .map_err(|err| map_pull_error("read_session_file", &executor_id, err))?;
    let files = payload
        .files
        .into_iter()
        .filter_map(|value| serde_json::from_value::<SnapshotDiffFileStat>(value).ok())
        .collect::<Vec<_>>();
    let stat = find_session_diff_file(&files, requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in routed executor session",
            session_id, requested_path
        ))
    })?;
    if stat.status == "deleted" {
        return Err(ServerError::NotFound(format!(
            "session '{}' file '{}' was deleted in routed executor session",
            session_id, requested_path
        )));
    }

    let payload = client
        .read_session_file(executor_session_id, stat.path.clone())
        .await
        .map_err(|err| map_pull_error("read_session_file", &executor_id, err))?;
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    let bytes = B64.decode(&payload.bytes_b64).map_err(|err| {
        ServerError::Internal(format!(
            "executor {executor_id} returned non-base64 bytes for read_session_file: {err}"
        ))
    })?;

    Ok(Some(raw_file_response(
        &headers,
        bytes,
        &payload.content_type,
        payload.size_bytes,
        &[
            ("x-ah-session-id", session_id.to_string()),
            ("x-ah-snapshot-id", payload.snapshot_id),
            ("x-ah-file-path", payload.path),
        ],
    )?))
}

/// Return metadata for one file modified in a session diff.
pub async fn get_session_file_metadata(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileQuery>,
) -> ServerResult<Response> {
    let requested_path = normalize_session_request_path(&path)?;
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: asked of a direct session's origin, as the file
    // list is (`list_session_files_scoped`).
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_file_metadata(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &requested_path,
                &query,
            )
            .await;
        return Ok(
            match direct_session_answer::<SessionFileMetadata>(answer, "file metadata")? {
                Ok(metadata) => Json(metadata).into_response(),
                Err(relayed) => relayed,
            },
        );
    }

    if query.snapshot_id.is_none() {
        if let Some(route) = route_verified_session(&state, &tenant_ctx, &session_id).await {
            if let Some(metadata) = try_dispatch_session_file_metadata(
                &state,
                &session_id,
                &requested_path,
                &route,
                &crate::executor_presence::PresenceScope::for_request(
                    state.config.deployment_mode,
                    tenant_ctx.org_id().as_str(),
                ),
            )
            .await?
            {
                return Ok(Json(metadata).into_response());
            }
        }
    }

    if let Some(inspection) = load_matching_durable_session_inspection(
        &state,
        &tenant_ctx,
        &session_id,
        query.snapshot_id.as_deref(),
    )
    .await?
    {
        return run_durable_inspection_blocking(move || {
            let stat = inspection
                .file(&requested_path)
                .ok_or_else(|| {
                    ServerError::NotFound(format!(
                        "session '{}' file '{}' was not modified in the durable terminal snapshot",
                        session_id, requested_path
                    ))
                })?
                .stat();
            durable_session_file_metadata(&session_id, &inspection, stat)
                .map(|metadata| Json(metadata).into_response())
        })
        .await;
    }

    let context = resolve_session_file_context(
        &state,
        &tenant_ctx,
        &session_id,
        query.snapshot_id.as_deref(),
    )
    .await;
    let context = match context {
        Ok(context) => context,
        Err(ServerError::NotFound(_)) if query.snapshot_id.is_none() => {
            let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
            // The git-worktree fallback reads the session's workspace on THIS
            // server. A hosted session's workspace is a tenant-chosen path on its
            // executor, so a hosted deployment never falls back to it.
            crate::hosted_placement::refuse_server_filesystem(
                &state.config,
                "Reading a session's workspace without its executor",
            )?;
            let inspection =
                load_git_inspection(state.session_store.as_ref(), &internal_session.session)
                    .await?;
            return run_durable_inspection_blocking(move || {
                get_git_worktree_session_file_metadata(
                    inspection,
                    &internal_session.session,
                    &requested_path,
                )
                .map(|metadata| Json(metadata).into_response())
            })
            .await;
        }
        Err(err) => return Err(err),
    };
    let diff = state
        .agentharborfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let unchanged;
    let stat = match find_session_diff_file(&diff.files, &requested_path) {
        Some(stat) => stat,
        None => {
            // A file unchanged between the base and the viewed snapshot is
            // described from that snapshot; a path not in it stays 404.
            unchanged = unchanged_session_file_stat(&requested_path)?;
            state
                .agentharborfs_snapshots
                .read_snapshot_file(&context.snapshot.id, &unchanged.path)?;
            &unchanged
        }
    };

    Ok(Json(session_file_metadata(&state, &context, stat)?).into_response())
}

/// Read raw file content from a session's selected/head snapshot.
pub async fn read_session_file_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    // A5: external `?st=` ⇒ redacted body under the grant's tenant; owner ⇒ None.
    // The raw body scrub is governed by the `file_content` category (secrets
    // always; full-body only when the operator opted the category in) — see
    // `read_session_file_content_scoped`.
    let (eff_tenant, policy) = crate::handlers::sharing::resolve_share_view_scope(
        &state,
        &session_id,
        share.st.as_deref(),
        &tenant_ctx,
    )
    .await?;
    read_session_file_content_scoped(
        &eff_tenant,
        &state,
        session_id,
        path,
        query,
        headers,
        policy,
    )
    .await
}

/// Redact a raw file body under `policy`, adjusting the reported size. Binary
/// (non-UTF-8) content and the [`RedactionPolicy::None`] owner path are returned
/// untouched (zero-overhead). Redaction milestone **S2**; A5 file-content
/// category.
///
/// A raw body carries no JSON field name, so the structural
/// [`RedactionPolicy::ContentCategory`] pass (which keys off field names) cannot
/// recognize it. The `file_content` category is therefore honored HERE: when the
/// operator opted it in, the whole body is replaced with the
/// [`FILE_CONTENT_REDACTED`](ah_rest_api_contract::redaction::FILE_CONTENT_REDACTED)
/// placeholder. Otherwise (`SecretsOnly`, or a `ContentCategory` without
/// `file_content`) only the always-on secret scrub applies — never exposing a
/// raw un-redacted body to an external audience.
fn maybe_redact_file_bytes(bytes: Vec<u8>, policy: RedactionPolicy) -> Vec<u8> {
    use ah_rest_api_contract::redaction::{FILE_CONTENT_REDACTED, RedactionPolicy as RP};
    match policy {
        RP::None => bytes,
        RP::ContentCategory(categories) if categories.file_content => {
            // Full-body redaction: the operator opted the file_content category in.
            FILE_CONTENT_REDACTED.as_bytes().to_vec()
        }
        RP::SecretsOnly | RP::ContentCategory(_) => match std::str::from_utf8(&bytes) {
            Ok(text) => match ah_rest_api_contract::redaction::redact_text(text, policy) {
                std::borrow::Cow::Borrowed(_) => bytes,
                std::borrow::Cow::Owned(scrubbed) => scrubbed.into_bytes(),
            },
            // Binary content: no text redaction applies.
            Err(_) => bytes,
        },
    }
}

/// Redaction milestone **S2**: policy-aware raw file-content builder. The public
/// handler passes [`RedactionPolicy::None`] (behavior unchanged this stage); a
/// later stage wires an external viewer scope to a redacting policy so file
/// bodies are scrubbed. See [`maybe_redact_file_bytes`].
#[allow(clippy::too_many_arguments)]
async fn read_session_file_content_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    session_id: String,
    path: String,
    query: SessionFileQuery,
    headers: HeaderMap,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let requested_path = normalize_session_request_path(&path)?;
    require_tenant_session_row(state, tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: asked of a direct session's origin, as the file
    // list is (`list_session_files_scoped`). The bytes cross the JSON reverse
    // stream base64-encoded; this server decodes them, so the redaction below
    // and the `Range` handling of `raw_file_response` apply to them as to any
    // file it serves.
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(state, tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_file_content(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &requested_path,
                &query,
            )
            .await;
        let file = match direct_session_answer::<ah_rest_api_contract::DaemonFileContent>(
            answer,
            "file content",
        )? {
            Ok(file) => file,
            Err(relayed) => return Ok(relayed),
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
        let bytes = B64.decode(&file.bytes_b64).map_err(|err| {
            ServerError::Internal(format!(
                "the session's machine answered non-base64 file content: {err}"
            ))
        })?;
        let bytes = maybe_redact_file_bytes(bytes, policy);
        let size_bytes = bytes.len() as u64;
        return raw_file_response(
            &headers,
            bytes,
            &file.content_type,
            size_bytes,
            &[
                ("x-ah-session-id", session_id),
                ("x-ah-snapshot-id", file.snapshot_id),
                ("x-ah-file-path", file.path),
            ],
        );
    }

    // A5 fail-closed: the executor-dispatched raw body is an opaque `Response`
    // that is NOT redaction-aware, so it is only taken on the owner path
    // (`None`). An external (redacting) policy skips it and falls through to the
    // AgentHarborFS snapshot path below, which IS redacted — an un-redacted body never
    // reaches an external audience.
    if query.snapshot_id.is_none() && policy == RedactionPolicy::None {
        if let Some(route) = route_verified_session(state, tenant_ctx, &session_id).await {
            if let Some(response) = try_dispatch_session_file_content(
                state,
                &session_id,
                &requested_path,
                &route,
                &crate::executor_presence::PresenceScope::for_request(
                    state.config.deployment_mode,
                    tenant_ctx.org_id().as_str(),
                ),
                headers.clone(),
            )
            .await?
            {
                return Ok(response);
            }
        }
    }

    if let Some(inspection) = load_matching_durable_session_inspection(
        state,
        tenant_ctx,
        &session_id,
        query.snapshot_id.as_deref(),
    )
    .await?
    {
        let file = inspection.file(&requested_path).ok_or_else(|| {
            ServerError::NotFound(format!(
                "session '{}' file '{}' was not modified in the durable terminal snapshot",
                session_id, requested_path
            ))
        })?;
        if file.stat().status == "deleted" {
            return Err(ServerError::NotFound(format!(
                "session '{}' file '{}' was deleted in the durable terminal snapshot",
                session_id, requested_path
            )));
        }
        let content = file
            .content_async()
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?
            .ok_or_else(|| {
                ServerError::Internal(format!(
                    "durable terminal snapshot omitted content for '{}'",
                    requested_path
                ))
            })?;
        return run_durable_inspection_blocking(move || {
            let bytes = maybe_redact_file_bytes(content.bytes, policy);
            let size_bytes = u64::try_from(bytes.len()).map_err(|_| {
                ServerError::Internal(
                    "durable file size does not fit response metadata".to_string(),
                )
            })?;
            raw_file_response(
                &headers,
                bytes,
                &content.content_type,
                size_bytes,
                &[
                    ("x-ah-session-id", session_id),
                    ("x-ah-snapshot-id", content.snapshot_id),
                    ("x-ah-file-path", content.path),
                ],
            )
        })
        .await;
    }

    let context =
        resolve_session_file_context(state, tenant_ctx, &session_id, query.snapshot_id.as_deref())
            .await;
    let context = match context {
        Ok(context) => context,
        Err(ServerError::NotFound(_)) if query.snapshot_id.is_none() => {
            let internal_session = require_tenant_session(state, tenant_ctx, &session_id).await?;
            // The git-worktree fallback reads the session's workspace on THIS
            // server. A hosted session's workspace is a tenant-chosen path on its
            // executor, so a hosted deployment never falls back to it.
            crate::hosted_placement::refuse_server_filesystem(
                &state.config,
                "Reading a session's workspace without its executor",
            )?;
            // A5: the git-worktree fallback is now redaction-aware (scrubs the
            // body under a redacting policy; byte-identical on the owner path).
            let inspection =
                load_git_inspection(state.session_store.as_ref(), &internal_session.session)
                    .await?;
            return run_durable_inspection_blocking(move || {
                read_git_worktree_session_file_content(
                    inspection,
                    &internal_session.session,
                    &requested_path,
                    headers,
                    policy,
                )
            })
            .await;
        }
        Err(err) => return Err(err),
    };
    let file = state
        .agentharborfs_snapshots
        .read_snapshot_file(&context.snapshot.id, &requested_path)?;

    // Owner path (`None`) is byte-identical to pre-change: same bytes, same
    // reported size. Only a redacting policy re-derives the size from the
    // scrubbed body.
    let (bytes, size_bytes) = if policy == RedactionPolicy::None {
        (file.bytes, file.size_bytes)
    } else {
        let scrubbed = maybe_redact_file_bytes(file.bytes, policy);
        let len = scrubbed.len() as u64;
        (scrubbed, len)
    };
    raw_file_response(
        &headers,
        bytes,
        &file.content_type,
        size_bytes,
        &[
            ("x-ah-session-id", session_id),
            ("x-ah-snapshot-id", file.snapshot_id),
            ("x-ah-file-path", file.path),
        ],
    )
}

/// Return a per-path diff chunk for a file modified in a session.
pub async fn get_session_file_diff(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileDiffQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: external `?st=` ⇒ redacted diff under the grant's tenant; owner ⇒ None.
    let (eff_tenant, policy) = crate::handlers::sharing::resolve_share_view_scope(
        &state,
        &session_id,
        share.st.as_deref(),
        &tenant_ctx,
    )
    .await?;
    get_session_file_diff_scoped(&eff_tenant, &state, session_id, path, query, policy).await
}

/// Redaction milestone **S2**: policy-aware `get_session_file_diff` builder.
/// The public handler passes [`RedactionPolicy::None`] (behavior unchanged this
/// stage); a later stage wires an external viewer scope to a redacting policy
/// so the diff hunk / paths are scrubbed. See [`redacted_json_response`].
async fn get_session_file_diff_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    session_id: String,
    path: String,
    query: SessionFileDiffQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let requested_path = normalize_session_request_path(&path)?;
    require_tenant_session_row(state, tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: asked of a direct session's origin, as the file
    // list is (`list_session_files_scoped`).
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(state, tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_file_diff(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &requested_path,
                &query,
            )
            .await;
        return Ok(
            match direct_session_answer::<SessionFileDiffResponse>(answer, "file diff")? {
                Ok(diff) => redacted_json_response(diff, policy),
                Err(relayed) => relayed,
            },
        );
    }

    if query.snapshot_id.is_none() {
        if let Some(route) = route_verified_session(state, tenant_ctx, &session_id).await {
            if let Some(diff) = try_dispatch_session_file_diff(
                state,
                &session_id,
                &requested_path,
                &route,
                &crate::executor_presence::PresenceScope::for_request(
                    state.config.deployment_mode,
                    tenant_ctx.org_id().as_str(),
                ),
                &query,
            )
            .await?
            {
                return Ok(redacted_json_response(diff, policy));
            }
        }
    }

    if let Some(inspection) = load_matching_durable_session_inspection(
        state,
        tenant_ctx,
        &session_id,
        query.snapshot_id.as_deref(),
    )
    .await?
    {
        return run_durable_inspection_blocking(move || {
            let file = inspection.file(&requested_path).ok_or_else(|| {
                ServerError::NotFound(format!(
                    "session '{}' file '{}' was not modified in the durable terminal snapshot",
                    session_id, requested_path
                ))
            })?;
            let stat = file.stat();
            Ok(redacted_json_response(
                SessionFileDiffResponse {
                    path: stat.path.clone(),
                    old_path: stat.old_path.clone(),
                    status: stat.status.clone(),
                    diff: file.diff().to_string(),
                    lines_added: stat.lines_added,
                    lines_removed: stat.lines_removed,
                    binary: stat.binary,
                    context_lines: query
                        .context
                        .unwrap_or(SESSION_FILE_DEFAULT_CONTEXT)
                        .min(SESSION_FILE_MAX_CONTEXT),
                    session_id,
                    base_snapshot: inspection.from_snapshot(),
                    snapshot: inspection.to_snapshot(),
                },
                policy,
            ))
        })
        .await;
    }

    let context =
        resolve_session_file_context(state, tenant_ctx, &session_id, query.snapshot_id.as_deref())
            .await;
    let context = match context {
        Ok(context) => context,
        Err(ServerError::NotFound(_)) if query.snapshot_id.is_none() => {
            let internal_session = require_tenant_session(state, tenant_ctx, &session_id).await?;
            // The git-worktree fallback reads the session's workspace on THIS
            // server. A hosted session's workspace is a tenant-chosen path on its
            // executor, so a hosted deployment never falls back to it.
            crate::hosted_placement::refuse_server_filesystem(
                &state.config,
                "Reading a session's workspace without its executor",
            )?;
            let inspection =
                load_git_inspection(state.session_store.as_ref(), &internal_session.session)
                    .await?;
            return run_durable_inspection_blocking(move || {
                get_git_worktree_session_file_diff(
                    inspection,
                    &internal_session.session,
                    &requested_path,
                    query,
                )
                .map(|diff| redacted_json_response(diff, policy))
            })
            .await;
        }
        Err(err) => return Err(err),
    };
    let diff = state
        .agentharborfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let stat = find_session_diff_file(&diff.files, &requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in snapshot '{}'",
            session_id, requested_path, context.snapshot.id
        ))
    })?;
    let chunk = extract_file_diff_chunk(&diff.diff, stat).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' diff for file '{}' was not found",
            session_id, requested_path
        ))
    })?;

    Ok(redacted_json_response(
        SessionFileDiffResponse {
            path: stat.path.clone(),
            old_path: stat.old_path.clone(),
            status: stat.status.clone(),
            diff: chunk,
            lines_added: stat.lines_added,
            lines_removed: stat.lines_removed,
            binary: stat.binary,
            context_lines: query
                .context
                .unwrap_or(SESSION_FILE_DEFAULT_CONTEXT)
                .min(SESSION_FILE_MAX_CONTEXT),
            session_id,
            base_snapshot: context.base_snapshot,
            snapshot: context.snapshot,
        },
        policy,
    ))
}

async fn resolve_session_file_context(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    snapshot_id: Option<&str>,
) -> ServerResult<SessionFileContext> {
    require_tenant_session_row(state, tenant_ctx, session_id).await?;

    let snapshots = state
        .agentharborfs_snapshots
        .list_snapshots_for_tenant(
            &ListSnapshotsQuery {
                workspace_path: None,
                session_id: Some(session_id.to_string()),
                branch_id: None,
            },
            &tenant_id_string(tenant_ctx),
            false,
        )?
        .snapshots;
    let first = snapshots.first().ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' has no AgentHarborFS snapshots for file browsing",
            session_id
        ))
    })?;

    if let Some(snapshot_id) = snapshot_id {
        require_agentharborfs_snapshot_access(state, tenant_ctx, snapshot_id)?;
        let snapshot = state.agentharborfs_snapshots.get_snapshot(snapshot_id)?;
        if snapshot.session_id.as_deref() != Some(session_id) {
            return Err(ServerError::BadRequest(format!(
                "snapshot '{}' does not belong to session '{}'",
                snapshot.id, session_id
            )));
        }

        let base_snapshot = if let Some(branch_id) = snapshot.branch_id.as_deref() {
            require_agentharborfs_branch_access(state, tenant_ctx, branch_id)?;
            state.agentharborfs_snapshots.get_branch(branch_id)?.base_snapshot
        } else {
            snapshot_reference(first)
        };

        return Ok(SessionFileContext {
            session_id: session_id.to_string(),
            base_snapshot,
            snapshot: snapshot_reference(&snapshot),
        });
    }

    let branches = state
        .agentharborfs_snapshots
        .list_branches_for_tenant(
            &ListAgentHarborFsBranchesQuery {
                workspace_path: None,
                session_id: Some(session_id.to_string()),
            },
            &tenant_id_string(tenant_ctx),
            false,
        )?
        .branches;
    if let Some(branch) = branches.iter().max_by(|left, right| {
        left.updated_at
            .cmp(&right.updated_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    }) {
        return Ok(SessionFileContext {
            session_id: session_id.to_string(),
            base_snapshot: branch.base_snapshot.clone(),
            snapshot: branch.head_snapshot.clone(),
        });
    }

    let last = snapshots.last().unwrap_or(first);
    Ok(SessionFileContext {
        session_id: session_id.to_string(),
        base_snapshot: snapshot_reference(first),
        snapshot: snapshot_reference(last),
    })
}

fn normalize_session_request_path(path: &str) -> ServerResult<String> {
    Ok(safe_agentharborfs_snapshot_relative_path(path)?
        .to_string_lossy()
        .replace('\\', "/"))
}

async fn load_matching_durable_session_inspection(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    snapshot_id: Option<&str>,
) -> ServerResult<Option<LoadedSessionInspection>> {
    let Some(inspection) = load_durable_session_inspection(state, tenant_ctx, session_id).await?
    else {
        return Ok(None);
    };
    if !inspection.matches_head_snapshot(snapshot_id) {
        return Err(ServerError::NotFound(format!(
            "snapshot '{}' is not available in the durable terminal inspection for session '{}'",
            snapshot_id.unwrap_or_default(),
            session_id
        )));
    }
    Ok(Some(inspection))
}

async fn load_durable_session_inspection(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<LoadedSessionInspection>> {
    // A current local or executor binding always outranks a bundle left by an
    // earlier owner of the same parent alias. Explicit snapshot queries skip
    // live RPC dispatch, so this guard is also required there to prevent a
    // matching stale snapshot id from reviving superseded inspection state.
    if route_verified_session(state, tenant_ctx, session_id).await.is_some() {
        return Ok(None);
    }
    let Some(recordings_dir) = state.config.recordings_dir.as_ref() else {
        return Ok(None);
    };
    DurableSessionInspectionStore::new(recordings_dir)
        .load_async(&tenant_id_string(tenant_ctx), session_id)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))
}

async fn run_durable_inspection_blocking<T>(
    operation: impl FnOnce() -> ServerResult<T> + Send + 'static,
) -> ServerResult<T>
where
    T: Send + 'static,
{
    // `blocking_read` keeps a relayed read relayed on the blocking thread (PLB-AREQ7).
    crate::session_git::blocking_read(operation).await.map_err(|error| {
        ServerError::Internal(format!(
            "durable terminal inspection response task failed: {error}"
        ))
    })?
}

#[derive(Debug, Clone)]
struct GitWorktreeDiff {
    inspection: crate::session_git::Inspection,
    base_snapshot: SnapshotReference,
    snapshot: SnapshotReference,
    diff: String,
    stat: String,
    files: Vec<SnapshotDiffFileStat>,
}

async fn load_git_inspection(
    store: &dyn crate::models::SessionStore,
    session: &Session,
) -> ServerResult<crate::session_git::Inspection> {
    // A workspace that lives in a VM or a container has no worktree on this
    // server to inspect, recorded baseline or not: report it as unroutable
    // (503) before a missing local baseline could report it as absent (404).
    if session_requires_remote_executor(session) {
        return Err(remote_workspace_unavailable(
            session,
            "inspect files or diffs",
        ));
    }
    let inspection = crate::session_git::load(store, &session.id).await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::NotFound(format!("session '{}' has no recorded Git launch baseline; its changes cannot be reconstructed from the current HEAD", session.id)))?;
    // A launch that started its agent before its baseline was captured
    // publishes a pending marker first (`specs/CLI/session.md` § "Launch wait").
    match inspection.status() {
        crate::session_git::BaselineStatus::Ready => Ok(inspection),
        crate::session_git::BaselineStatus::Capturing => Err(ServerError::InspectionInProgress {
            retry_after_secs: 5,
        }),
        crate::session_git::BaselineStatus::Interrupted(reason) => {
            Err(ServerError::SessionInspectionIncomplete(reason))
        }
    }
}

fn git_worktree_session_diff(
    inspection: crate::session_git::Inspection,
    session: &Session,
) -> ServerResult<GitWorktreeDiff> {
    let workspace = git_worktree_workspace(session)?;
    let captured = inspection.diff(&workspace, session.status.is_terminal()).map_err(|error| {
        if let Some(busy) = error.downcast_ref::<crate::session_git::CaptureInProgress>() {
            return ServerError::InspectionInProgress {
                retry_after_secs: busy.retry_after.as_secs().max(1),
            };
        }
        match error.downcast_ref::<crate::session_git::IncompleteInspection>() {
            Some(reason) => ServerError::SessionInspectionIncomplete(reason.to_string()),
            None => ServerError::Internal(error.to_string()),
        }
    })?;
    Ok(GitWorktreeDiff {
        inspection,
        base_snapshot: git_worktree_reference(&format!("{}:start", session.id)),
        snapshot: git_worktree_reference(&format!(
            "{}:{}",
            session.id,
            if session.status.is_terminal() {
                "end"
            } else {
                "worktree"
            }
        )),
        diff: captured.diff,
        stat: captured.stat,
        files: captured.files,
    })
}

fn list_git_worktree_session_files(
    inspection: crate::session_git::Inspection,
    session: &Session,
    query: ListSessionFilesQuery,
) -> ServerResult<ListSessionFilesResponse> {
    let diff = git_worktree_session_diff(inspection, session)?;
    let status_filters = status_filters(query.status.as_deref());
    let path_filter = query.path.as_deref();
    let mut items = diff
        .files
        .iter()
        .filter(|file| {
            status_filters
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|status| status == &file.status))
        })
        .filter(|file| {
            path_filter.is_none_or(|filter| {
                path_matches_filter(&file.path, filter)
                    || file
                        .old_path
                        .as_deref()
                        .is_some_and(|old_path| path_matches_filter(old_path, filter))
            })
        })
        .map(|file| git_worktree_session_file_metadata(session, &diff, file))
        .collect::<ServerResult<Vec<_>>>()?;
    items.sort_by(|left, right| left.path.cmp(&right.path));

    let total = items.len();
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(SESSION_FILE_DEFAULT_PER_PAGE)
        .clamp(1, SESSION_FILE_MAX_PER_PAGE);
    let start = (page - 1).saturating_mul(per_page).min(total);
    let end = start.saturating_add(per_page).min(total);
    let next_page = (end < total).then_some(page + 1);
    let paged_items = items[start..end].to_vec();

    Ok(ListSessionFilesResponse {
        items: paged_items,
        total,
        page,
        per_page,
        next_page,
        base_snapshot: diff.base_snapshot,
        snapshot: diff.snapshot,
    })
}

fn get_git_worktree_session_file_metadata(
    inspection: crate::session_git::Inspection,
    session: &Session,
    requested_path: &str,
) -> ServerResult<SessionFileMetadata> {
    let diff = git_worktree_session_diff(inspection, session)?;
    if let Some(stat) = find_session_diff_file(&diff.files, requested_path) {
        return git_worktree_session_file_metadata(session, &diff, stat);
    }
    // A file the session did not change: read it strictly, so a missing file
    // stays 404 and a symlink stays refused, then describe it as `unchanged`.
    let stat = unchanged_session_file_stat(requested_path)?;
    let bytes = read_git_worktree_unchanged_file(session, &diff, &stat.path)?;
    Ok(SessionFileMetadata {
        path: stat.path.clone(),
        old_path: None,
        status: stat.status.clone(),
        lines_added: 0,
        lines_removed: 0,
        binary: std::str::from_utf8(&bytes).is_err(),
        size_bytes: Some(bytes.len() as u64),
        content_type: Some(content_type_for_bytes(&bytes)),
        session_id: session.id.clone(),
        base_snapshot: diff.base_snapshot.clone(),
        snapshot: diff.snapshot.clone(),
    })
}

fn read_git_worktree_session_file_content(
    inspection: crate::session_git::Inspection,
    session: &Session,
    requested_path: &str,
    headers: HeaderMap,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let diff = git_worktree_session_diff(inspection, session)?;
    let workspace = git_worktree_workspace(session)?;
    let (file_path, raw) = match find_session_diff_file(&diff.files, requested_path) {
        Some(stat) => {
            if stat.status == "deleted" {
                return Err(ServerError::NotFound(format!(
                    "session '{}' file '{}' was deleted in git worktree",
                    session.id, requested_path
                )));
            }
            let raw = if session.status.is_terminal() {
                diff.inspection
                    .terminal_content(&stat.path)
                    .map_err(|error| ServerError::Internal(error.to_string()))?
                    .ok_or_else(|| {
                        ServerError::BadRequest("session file is not a regular file".into())
                    })?
            } else {
                read_git_worktree_regular_file(session, &workspace, &stat.path)?
            };
            (stat.path.clone(), raw)
        }
        None => {
            // Clickable-Identifiers.md § WebUI: an unmodified file is shown
            // read-only, so its content is served from the workspace too.
            let stat = unchanged_session_file_stat(requested_path)?;
            let raw = read_git_worktree_unchanged_file(session, &diff, &stat.path)?;
            (stat.path, raw)
        }
    };
    // A5: never expose an un-redacted body to an external audience. `None`
    // (owner) is byte-identical; a redacting policy scrubs secrets / honors the
    // file_content category before the body leaves the server.
    let bytes = maybe_redact_file_bytes(raw, policy);
    let content_type = content_type_for_bytes(&bytes);
    raw_file_response(
        &headers,
        bytes.clone(),
        &content_type,
        bytes.len() as u64,
        &[
            ("x-ah-session-id", session.id.clone()),
            ("x-ah-snapshot-id", diff.snapshot.id),
            ("x-ah-file-path", file_path),
        ],
    )
}

fn get_git_worktree_session_file_diff(
    inspection: crate::session_git::Inspection,
    session: &Session,
    requested_path: &str,
    query: SessionFileDiffQuery,
) -> ServerResult<SessionFileDiffResponse> {
    let diff = git_worktree_session_diff(inspection, session)?;
    let stat = find_session_diff_file(&diff.files, requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in git worktree",
            session.id, requested_path
        ))
    })?;
    let chunk = extract_file_diff_chunk(&diff.diff, stat).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' diff for file '{}' was not found",
            session.id, requested_path
        ))
    })?;

    Ok(SessionFileDiffResponse {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        diff: chunk,
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: stat.binary,
        context_lines: query
            .context
            .unwrap_or(SESSION_FILE_DEFAULT_CONTEXT)
            .min(SESSION_FILE_MAX_CONTEXT),
        session_id: session.id.clone(),
        base_snapshot: diff.base_snapshot,
        snapshot: diff.snapshot,
    })
}

fn git_worktree_session_file_metadata(
    session: &Session,
    diff: &GitWorktreeDiff,
    stat: &SnapshotDiffFileStat,
) -> ServerResult<SessionFileMetadata> {
    let workspace = git_worktree_workspace(session)?;
    let content = if stat.status == "deleted" {
        None
    } else {
        let bytes = if session.status.is_terminal() {
            diff.inspection
                .terminal_content(&stat.path)
                .map_err(|error| ServerError::Internal(error.to_string()))?
        } else {
            try_read_git_worktree_regular_file(&workspace, &stat.path)?
        };
        bytes.map(|bytes| (bytes.len() as u64, content_type_for_bytes(&bytes)))
    };

    Ok(SessionFileMetadata {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: stat.binary,
        size_bytes: content.as_ref().map(|(size, _)| *size),
        content_type: content.map(|(_, content_type)| content_type),
        session_id: session.id.clone(),
        base_snapshot: diff.base_snapshot.clone(),
        snapshot: diff.snapshot.clone(),
    })
}

fn git_worktree_workspace(session: &Session) -> ServerResult<PathBuf> {
    if session_requires_remote_executor(session) {
        return Err(remote_workspace_unavailable(
            session,
            "inspect files or diffs",
        ));
    }

    let workspace = PathBuf::from(&session.workspace.mount_path);
    if !workspace.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "session '{}' workspace '{}' is not absolute",
            session.id,
            workspace.display()
        )));
    }
    if !workspace.is_dir() {
        return Err(ServerError::NotFound(format!(
            "session '{}' workspace '{}' is not available for Git inspection",
            session.id,
            workspace.display()
        )));
    }
    Ok(workspace)
}

fn session_requires_remote_executor(session: &Session) -> bool {
    matches!(
        session.workspace.snapshot_provider.as_str(),
        "vm" | "remote-vm" | "devcontainer" | "remote-devcontainer"
    )
}

fn remote_workspace_unavailable(session: &Session, action: &str) -> ServerError {
    let host = session.workspace.host.as_deref().unwrap_or("unknown host");
    ServerError::ServiceUnavailable(format!(
        "session '{}' uses remote workspace provider '{}' on '{}'; cannot {action} without a live executor route",
        session.id, session.workspace.snapshot_provider, host
    ))
}

fn read_git_worktree_regular_file(
    session: &Session,
    workspace: &FsPath,
    relative_path: &str,
) -> ServerResult<Vec<u8>> {
    let path = safe_agentharborfs_snapshot_relative_path(relative_path)?;
    let display_path = workspace.join(&path);
    match read_regular_file_no_follow(workspace, &path) {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(ServerError::BadRequest(format!(
            "session '{}' file '{}' is not a regular file in git worktree",
            session.id, relative_path
        ))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(ServerError::NotFound(format!(
                "session '{}' file '{}' was not found in git worktree",
                session.id, relative_path
            )))
        }
        Err(err) if is_symlink_follow_error(&err) => Err(ServerError::BadRequest(format!(
            "session '{}' file '{}' is a symlink; refusing to follow it from git worktree",
            session.id, relative_path
        ))),
        Err(err) => Err(ServerError::Internal(format!(
            "failed to read '{}': {err}",
            display_path.display()
        ))),
    }
}

fn try_read_git_worktree_regular_file(
    workspace: &FsPath,
    relative_path: &str,
) -> ServerResult<Option<Vec<u8>>> {
    let path = safe_agentharborfs_snapshot_relative_path(relative_path)?;
    let display_path = workspace.join(&path);
    match read_regular_file_no_follow(workspace, &path) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound || is_symlink_follow_error(&err) => {
            Ok(None)
        }
        Err(err) => Err(ServerError::Internal(format!(
            "failed to read '{}': {err}",
            display_path.display()
        ))),
    }
}

fn read_regular_file_no_follow(
    workspace: &FsPath,
    relative_path: &FsPath,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = open_regular_file_no_follow(workspace, relative_path)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() {
        return Ok(None);
    }

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

#[cfg(unix)]
fn open_regular_file_no_follow(
    workspace: &FsPath,
    relative_path: &FsPath,
) -> std::io::Result<fs::File> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::path::Component;

    let mut dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(workspace)?;
    let mut components = relative_path.components().peekable();

    while let Some(component) = components.next() {
        let Component::Normal(part) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "git worktree file path must be relative",
            ));
        };
        let name = CString::new(part.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "git worktree file path contains an interior NUL byte",
            )
        })?;
        let is_leaf = components.peek().is_none();
        let flags = if is_leaf {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        let fd = unsafe {
            // SAFETY: `dir` is an open directory file descriptor and `name` is a
            // NUL-terminated component derived from a validated relative path.
            libc::openat(dir.as_raw_fd(), name.as_ptr(), flags)
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let opened = unsafe {
            // SAFETY: `fd` was returned by a successful `openat` call above and
            // is transferred exactly once into `File` ownership here.
            fs::File::from_raw_fd(fd)
        };
        if is_leaf {
            return Ok(opened);
        }
        dir = opened;
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "git worktree file path must name a file",
    ))
}

#[cfg(not(unix))]
fn open_regular_file_no_follow(
    workspace: &FsPath,
    relative_path: &FsPath,
) -> std::io::Result<fs::File> {
    reject_symlinks_in_workspace_path(workspace, relative_path)?;
    fs::OpenOptions::new().read(true).open(workspace.join(relative_path))
}

const SYMLINK_TRAVERSAL_ERROR_MESSAGE: &str = "workspace file path traverses a symlink";

#[cfg(any(not(unix), test))]
fn reject_symlinks_in_workspace_path(
    workspace: &FsPath,
    relative_path: &FsPath,
) -> std::io::Result<()> {
    let mut current = workspace.to_path_buf();
    for component in relative_path.components() {
        let std::path::Component::Normal(part) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "workspace file path must be relative",
            ));
        };
        current.push(part);
        let metadata = std::fs::symlink_metadata(&current)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other(SYMLINK_TRAVERSAL_ERROR_MESSAGE));
        }
    }
    Ok(())
}

fn is_symlink_follow_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        if err.raw_os_error() == Some(libc::ELOOP) {
            return true;
        }
    }

    err.kind() == std::io::ErrorKind::Other
        && err.to_string().contains(SYMLINK_TRAVERSAL_ERROR_MESSAGE)
}

fn git_worktree_reference(id: &str) -> SnapshotReference {
    SnapshotReference {
        kind: "git".to_string(),
        id: id.to_string(),
        content_id: id.to_string(),
    }
}

fn content_type_for_bytes(bytes: &[u8]) -> String {
    if is_text_bytes(bytes) {
        "text/plain; charset=utf-8".to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

fn is_text_bytes(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

fn session_file_metadata(
    state: &AppState,
    context: &SessionFileContext,
    stat: &SnapshotDiffFileStat,
) -> ServerResult<SessionFileMetadata> {
    let content = if stat.status == "deleted" {
        None
    } else {
        match state
            .agentharborfs_snapshots
            .read_snapshot_file(&context.snapshot.id, &stat.path)
        {
            Ok(file) => Some(file),
            Err(ServerError::NotFound(_)) => None,
            Err(err) => return Err(err),
        }
    };

    Ok(SessionFileMetadata {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: content.as_ref().map(|file| file.binary).unwrap_or(stat.binary),
        size_bytes: content.as_ref().map(|file| file.size_bytes),
        content_type: content.map(|file| file.content_type),
        session_id: context.session_id.clone(),
        base_snapshot: context.base_snapshot.clone(),
        snapshot: context.snapshot.clone(),
    })
}

/// The status the file routes give a file the session did not change.
const UNCHANGED_FILE_STATUS: &str = "unchanged";

/// The stat of a file the session did not change, opened by path
/// (Clickable-Identifiers.md § WebUI: "if it is an unmodified file, its content
/// is fetched and shown read-only"; § Transport: the content route resolves
/// against the session's workspace). The path is checked for containment here
/// (no absolute path, no `..`); the read that follows refuses symlinks, so a
/// link out of the workspace is never followed.
fn unchanged_session_file_stat(requested_path: &str) -> ServerResult<SnapshotDiffFileStat> {
    let relative = safe_agentharborfs_snapshot_relative_path(requested_path)?;
    Ok(SnapshotDiffFileStat {
        path: relative.to_string_lossy().replace('\\', "/"),
        old_path: None,
        status: UNCHANGED_FILE_STATUS.to_string(),
        lines_added: 0,
        lines_removed: 0,
        binary: false,
    })
}

/// Read a file the session did not change from its git worktree: the frozen
/// ending tree of a finished session, the live workspace otherwise. Both reads
/// refuse a symlink; a path that is not a regular file there is 404. Like a
/// changed file's read, it first requires the workspace to be available.
fn read_git_worktree_unchanged_file(
    session: &Session,
    diff: &GitWorktreeDiff,
    path: &str,
) -> ServerResult<Vec<u8>> {
    let workspace = git_worktree_workspace(session)?;
    if session.status.is_terminal() {
        diff.inspection
            .terminal_content(path)
            .map_err(|error| ServerError::Internal(error.to_string()))?
            .ok_or_else(|| {
                ServerError::NotFound(format!(
                    "session '{}' file '{}' is not a regular file in the session's ending snapshot",
                    session.id, path
                ))
            })
    } else {
        read_git_worktree_regular_file(session, &workspace, path)
    }
}

fn find_session_diff_file<'a>(
    files: &'a [SnapshotDiffFileStat],
    path: &str,
) -> Option<&'a SnapshotDiffFileStat> {
    files
        .iter()
        .find(|file| file.path == path || file.old_path.as_deref() == Some(path))
}

fn status_filters(status: Option<&str>) -> Option<Vec<String>> {
    let filters = status?
        .split(',')
        .map(str::trim)
        .filter(|status| !status.is_empty() && *status != "all")
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    (!filters.is_empty()).then_some(filters)
}

fn path_matches_filter(path: &str, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if !filter.contains('*') {
        return path.contains(filter);
    }

    let mut remainder = path;
    let anchored_start = !filter.starts_with('*');
    let anchored_end = !filter.ends_with('*');
    let parts = filter.split('*').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    if parts.is_empty() {
        return true;
    }

    for (index, part) in parts.iter().enumerate() {
        let Some(position) = remainder.find(part) else {
            return false;
        };
        if index == 0 && anchored_start && position != 0 {
            return false;
        }
        remainder = &remainder[position + part.len()..];
    }

    !anchored_end || remainder.is_empty()
}

fn extract_file_diff_chunk(diff: &str, stat: &SnapshotDiffFileStat) -> Option<String> {
    let mut current = String::new();
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            if chunk_matches_file(&current, stat) {
                return Some(current);
            }
            current = String::new();
        }
        current.push_str(line);
    }

    if !current.is_empty() && chunk_matches_file(&current, stat) {
        return Some(current);
    }

    None
}

fn chunk_matches_file(chunk: &str, stat: &SnapshotDiffFileStat) -> bool {
    let Some(header) = chunk.lines().next() else {
        return false;
    };
    let Some((old_path, new_path)) = parse_diff_header_paths(header) else {
        return false;
    };
    old_path == stat.path
        || new_path == stat.path
        || stat.old_path.as_deref() == Some(old_path.as_str())
        || stat.old_path.as_deref() == Some(new_path.as_str())
}

fn parse_diff_header_paths(header: &str) -> Option<(String, String)> {
    let rest = header.strip_prefix("diff --git ")?;
    let (old_path, new_path) = rest.split_once(" b/")?;
    Some((
        strip_diff_prefix(old_path),
        strip_diff_prefix(&format!("b/{new_path}")),
    ))
}

fn strip_diff_prefix(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .to_string()
}

/// Update the client-changeable fields of a session: today, its priority.
///
/// `PATCH /api/v1/sessions/{id}` with `{ "priority": "high" }`
/// (`specs/Inbox-Prioritization.md`, Session Priority). A change is recorded
/// as a `priority_changed` timeline event and broadcast over SSE, so every open
/// view re-sorts; setting the level the session already has changes nothing
/// and records nothing. An unknown level, an unknown field or an empty body is
/// a `400` and leaves the session untouched.
#[utoipa::path(
    patch,
    path = "/api/v1/sessions/{id}",
    params(("id" = String, Path, description = "Session to update")),
    request_body = UpdateSessionRequest,
    responses(
        (status = 200, description = "The session after the update", body = Session),
        (status = 400, description = "Unknown priority level, unknown field or nothing to update"),
        (status = 404, description = "No such session for this tenant"),
        (status = 409, description = "The session has no record that can store a priority")
    ),
    tag = "sessions"
)]
pub async fn update_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    body: Result<Json<UpdateSessionRequest>, axum::extract::rejection::JsonRejection>,
) -> ServerResult<Json<SessionView>> {
    // Authorization first: a caller who may not see the session learns
    // nothing about which bodies it would have accepted.
    let fleet = match require_tenant_session_row(&state, &tenant_ctx, &session_id).await {
        Ok(_) => None,
        // Self-Hosted-Fleet M15: a session of one of the daemon's connected
        // servers changes on that server (`specs/Inbox-Prioritization.md`
        // § "A fleet's inbox through the local daemon", acting on an item).
        Err(ServerError::SessionNotFound(missing)) => match fleet_session_of(&state, &session_id) {
            Some(found) => Some(found),
            None => return Err(ServerError::SessionNotFound(missing)),
        },
        Err(error) => return Err(error),
    };
    // axum answers a body it cannot deserialize with 422; this endpoint's
    // contract is 400 for an unknown level, the same as every other invalid
    // request here.
    let Json(request) = body.map_err(|rejection| ServerError::BadRequest(rejection.body_text()))?;
    // The name is checked before anything is written, so a body with a valid
    // priority and an invalid name changes nothing (SH-AREQ2: refused, never
    // rewritten).
    let name = request
        .name
        .as_deref()
        .map(|name| {
            ah_domain_types::session_handle::SessionName::parse(name)
                .map_err(|error| ServerError::BadRequest(format!("invalid session name: {error}")))
        })
        .transpose()?;
    if request.priority.is_none() && name.is_none() {
        return Err(ServerError::BadRequest(
            "nothing to update: the body names no field (supported: priority, name)".to_string(),
        ));
    }

    if let Some(name) = name {
        if fleet.is_some() {
            // A session of a connected server is named there; its daemon's
            // registration carries a rename the other way only.
            return Err(ServerError::Conflict(format!(
                "session {session_id} runs under another server; rename it there"
            )));
        }
        // SH-AREQ8 under SH-AREQ5: a held name is a conflict naming its
        // holder, an ended session cannot be renamed.
        let binding = crate::session_handles::rename(&state.db, &tenant_ctx, &session_id, &name)
            .await
            .map_err(ServerError::Database)?;
        // The sessions' lists and the inbox read the handle per request; the
        // ingest facts of the session cache its row; a follower of the
        // lifecycle feed learns the new name from a frame.
        crate::ingest_facts::invalidate(&state, &session_id);
        crate::session_handles::announce_rename(&state, &session_id, &binding);
    }
    let Some(priority) = request.priority else {
        return Ok(Json(renamed_view(&state, &tenant_ctx, &session_id).await?));
    };

    if let Some((upstream, entry)) = fleet {
        let mut session = upstream
            .update_session_priority(&entry.server, &entry.session_id, priority)
            .await?;
        crate::handlers::fleet_sessions::set_origin_labels(&mut session.task.labels, &entry);
        return Ok(Json(SessionView::new(session)));
    }

    let previous = state
        .session_store
        .set_session_priority(&session_id, priority)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to store the session priority: {error:#}"))
        })?
        // `require_tenant_session` above found the session, so a store that
        // holds no record of it means it is reconstructed from a recording (a
        // direct local launch): there is no session record to keep a level on.
        .ok_or_else(|| {
            ServerError::Conflict(format!(
                "session {session_id} has no session record that can store a priority; it is \
                 reconstructed from its recording"
            ))
        })?;

    if previous != priority {
        // Who made the change, as the timeline should show it: the
        // authenticated user when the request carried one.
        let by = principal
            .and_then(|Extension(principal)| principal.user_id)
            .filter(|user_id| !user_id.trim().is_empty())
            .unwrap_or_else(|| "user".to_string());
        state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::priority_changed(
                    previous,
                    priority,
                    &by,
                    Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
            .map_err(|error| {
                ServerError::Internal(format!(
                    "priority changed but its timeline event was not recorded: {error:#}"
                ))
            })?;
    }

    if request.name.is_some() {
        return Ok(Json(renamed_view(&state, &tenant_ctx, &session_id).await?));
    }
    let updated = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    Ok(Json(SessionView::new(updated.session)))
}

/// The answer to a rename: the session as `GET /api/v1/sessions/{id}`
/// shows it, its new handle and its handle history included.
async fn renamed_view(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<SessionView> {
    session_view(state, tenant_ctx, session_id, SessionDetail::Registration).await
}

/// Cancel a session and delete it: the only way to abandon a session
/// (operator decision NI-OD6, `specs/Session-Activity-States.md` §
/// "Abandoning a session is deleting it").
///
/// Once it answers, the session is in no channel — the session list and
/// detail and the inbox — whatever its status was, a session the server
/// holds only as a recording included. A sub-session's parent is told, with
/// the reason the optional body gives.
#[utoipa::path(
    delete,
    path = "/api/v1/sessions/{id}",
    params(("id" = String, Path, description = "Session to delete")),
    request_body(
        content = Option<DeleteSessionRequest>,
        description = "Optional. Why the session is deleted; a sub-session's parent agent is told",
        content_type = "application/json"
    ),
    responses(
        (status = 200, description = "The session is cancelled and deleted"),
        (status = 400, description = "The body is neither empty nor a DeleteSessionRequest"),
        (status = 404, description = "No such session for this tenant"),
        (status = 500, description = "The cancellation failed; the session is not deleted")
    ),
    tag = "sessions"
)]
pub async fn delete_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    body: axum::body::Bytes,
) -> ServerResult<()> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    // Read before anything changes, so a body the server cannot read deletes
    // nothing.
    let reason = crate::session_deletion::parse_delete_body(&body)?;
    delete_held_session(
        &state,
        &tenant_ctx,
        &session_id,
        internal_session,
        reason.as_deref(),
        ParentNotice::Tell(&team_ctx),
    )
    .await
}

/// Whether a deletion tells a sub-session's parent.
enum ParentNotice<'a> {
    /// Tell it, when this caller can see it ([`crate::session_deletion::tell_the_parent`]).
    Tell(&'a ah_local_db::TeamContext),
    /// Tell it nothing: it was told already, by the server whose deletion
    /// this one follows.
    Skip,
}

/// Delete this machine's copy of `session_id` because a server it uploads
/// the session to deleted it there (operator decision, 2026-11-12,
/// `specs/Session-Activity-States.md` § How an execution ends, decision 6):
/// the deletion `DELETE /api/v1/sessions/{id}` makes, without telling a
/// parent a second time. `Ok` once this machine holds no copy, also when it
/// held none.
pub async fn delete_session_deleted_upstream(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    let internal_session = match require_tenant_session(state, tenant_ctx, session_id).await {
        Ok(internal_session) => internal_session,
        Err(ServerError::SessionNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    delete_held_session(
        state,
        tenant_ctx,
        session_id,
        internal_session,
        None,
        ParentNotice::Skip,
    )
    .await
}

/// The deletion itself, of a session this server holds.
async fn delete_held_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    internal_session: InternalSession,
    reason: Option<&str>,
    parent: ParentNotice<'_>,
) -> ServerResult<()> {
    let was_terminal = internal_session.session.status.is_terminal();

    // The executor is the only authoritative source for remote workspace
    // inspection. Capture it before task-controller cancellation, status
    // events, database deletion, or durable-alias reclamation can destroy the
    // route, executor, or metadata needed by the capture.
    teardown_active_vm_session_for_lifecycle(state, session_id, "delete session").await?;

    // Force-cancel the task if it's running. A cancel failure that is_db_unavailable
    // classifies as a Postgres outage falls back to the emergency safety path
    // (Durable-Execution-State-and-HA M8b §4). Any other cancel failure fails
    // the delete BEFORE the session is deleted: the cancellation is what stops
    // the agent and releases the session's workspace, and a delete that
    // succeeded anyway would report a session gone whose agent may still run
    // or whose workspace is still held — with no row left to retry the
    // release from. The caller sees the failure and the session stays
    // addressable, so `DELETE` can be retried.
    if let Some(controller) = state.task_controller.as_ref() {
        if let Err(e) = controller.cancel_task(session_id).await {
            if is_db_unavailable(&e) {
                maybe_safety_fallback_stop(state, session_id, &e, "cancel session").await?;
            } else {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "cancelling the session failed; it is not deleted"
                );
                return Err(ServerError::Internal(format!(
                    "failed to cancel session '{session_id}'; it was not deleted: {e:#}"
                )));
            }
        }
    }

    if !was_terminal {
        let event = SessionEvent::status(
            SessionStatus::Cancelled,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        if let Err(e) = state.session_store.add_session_event(session_id, event).await {
            maybe_safety_fallback_stop(state, session_id, &e, "cancel session").await?;
        }
    }

    if let Some(recordings_dir) = state.config.recordings_dir.as_ref() {
        DurableSessionInspectionStore::new(recordings_dir)
            .remove_session_async(tenant_ctx.org_id().as_str(), session_id)
            .await
            .map_err(|error| {
                ServerError::Internal(format!(
                    "failed to reclaim durable terminal inspection for session '{session_id}': {error}"
                ))
            })?;
        // The recording stays on disk; the marker keeps it from listing the
        // session again, now and after a restart. Written before the row is
        // removed, so a failure leaves the session in place for a retry.
        crate::session_deletion::mark_recording_deleted(recordings_dir, session_id, reason)
            .await
            .map_err(|error| {
                ServerError::Internal(format!(
                    "failed to mark the recording of session '{session_id}' deleted; it was not \
                 deleted: {error}"
                ))
            })?;
        // Nor does its recording summary list it.
        crate::recording_summaries::forget(state, session_id).await;
    }

    // A direct session's origin deletes its own copy too (decision 6). Its
    // origin goes with the row, so the deletion is kept for it first; a
    // failure leaves the session in place for a retry.
    let origin = crate::session_deletion::record_for_origin(state, tenant_ctx, session_id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to record the deletion of session '{session_id}' for its origin \
                 machine; it was not deleted: {error}"
            ))
        })?;

    // Delete from database. The session-store write IS the OLTP control write;
    // an outage here is exactly the §4 case the safety path covers. Deleting
    // the row is what ends a hosted session on its executor: the store
    // enqueues its `EndSession` in the delete's own transaction
    // (Executor-Enrollment §3.1.1, D8; `ah_local_db::SessionStore::delete`).
    let deleted = state.session_store.delete_session(session_id).await;
    if let Err(e) = &deleted {
        let fallback = maybe_safety_fallback_stop(state, session_id, e, "cancel session").await;
        if let Err(error) = fallback {
            // The row stays, so the origin must not delete its copy: the
            // deletion recorded for it above is forgotten, and a retried
            // DELETE records it again.
            if let Some(origin) = &origin {
                crate::session_deletion::forget_for_origin(
                    state,
                    tenant_ctx.org_id().as_str(),
                    origin,
                    session_id,
                )
                .await;
            }
            return Err(error);
        }
    }
    // The safety path can stop a session without deleting its row; its
    // origin is told only of a session this server no longer holds.
    let origin = match origin {
        Some(origin) if deleted.is_err() => {
            crate::session_deletion::forget_for_origin(
                state,
                tenant_ctx.org_id().as_str(),
                &origin,
                session_id,
            )
            .await;
            None
        }
        origin => origin,
    };

    // A session's stored usage records go with it (LRC-AREQ7, "A retention
    // bound"). A failed delete is logged; the retention sweep removes them
    // later.
    if deleted.is_ok() && state.config.llm_proxy_persist_usage {
        if let Err(error) = ah_local_db::ProxyUsageRecordStore::new(state.db.pool())
            .delete_session(tenant_ctx.org_id().as_str(), session_id)
            .await
        {
            warn!(
                session_id = %session_id,
                error = %error,
                "deleting a deleted session's stored usage records failed; the retention \
                 sweep removes them"
            );
        }
    }

    // The session index (session search, the chat history) holds an entry
    // for the session; it goes too, so neither finds the session again.
    crate::session_deletion::forget_index_entry(state, tenant_ctx.org_id().as_str(), session_id)
        .await;
    if let Some(origin) = origin {
        crate::session_deletion::tell_the_origin(
            state,
            tenant_ctx.org_id().as_str(),
            &origin,
            vec![session_id.to_string()],
            None,
        );
    }
    if let ParentNotice::Tell(team_ctx) = parent {
        crate::session_deletion::tell_the_parent(
            state,
            team_ctx,
            &internal_session.session,
            reason,
        )
        .await;
    }
    Ok(())
}

/// Stop a session gracefully
pub async fn stop_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    let mut internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    // Stop can delete the executor-side workspace. Finalize any active remote
    // launch before invoking the controller or mutating terminal state.
    teardown_active_vm_session_for_lifecycle(&state, &session_id, "stop session").await?;
    if let Some(controller) = state.task_controller.as_ref() {
        if let Err(e) = controller.stop_task(&session_id).await {
            // Durable-Execution-State-and-HA M8b (§4): if the normal stop failed
            // because Postgres is unavailable, fall back to the OLTP-independent
            // emergency safety path so stop/terminate stays available during the
            // outage. Otherwise surface the original error unchanged.
            maybe_safety_fallback_stop(&state, &session_id, &e, "stop session").await?;
        }
    } else if !internal_session.session.status.is_terminal() {
        internal_session.session.status = SessionStatus::Stopped;
        internal_session.session.ended_at = Some(chrono::Utc::now());
        if let Err(e) = state.session_store.update_session(&session_id, &internal_session).await {
            // The session-store write IS the OLTP control write; an outage here
            // is exactly the §4 case the safety path covers.
            maybe_safety_fallback_stop(&state, &session_id, &e, "stop session").await?;
        }
    }
    Ok(())
}

async fn teardown_active_vm_session_for_lifecycle(
    state: &AppState,
    session_id: &str,
    reason: &str,
) -> ServerResult<()> {
    let tore_down = match crate::handlers::vm_sessions::teardown_active_vm_session_launch(
        state, session_id, reason,
    )
    .await
    {
        Ok(tore_down) => tore_down,
        Err(detail) => {
            warn!(session_id, reason, error = %detail, "active VM session teardown failed");
            return Err(ServerError::Internal(detail));
        }
    };
    if tore_down {
        tracing::info!(session_id, reason, "tore down active VM session launch");
    }

    Ok(())
}

/// Map an [`anyhow::Error`] to `true` when it (or a source in its chain) is a
/// Postgres/SQLite connectivity failure — i.e. the primary is unavailable, not
/// a logical/constraint error. Used to decide whether a failed OLTP control
/// write should fall back to the emergency safety path (§4). Fails CLOSED:
/// anything that is not a clear connectivity failure does NOT trigger the
/// fallback (so genuine logical errors surface as themselves).
fn is_db_unavailable(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(sqlx_err) = cause.downcast_ref::<sqlx::Error>() {
            match sqlx_err {
                // Pool / transport-level failures: the primary is unreachable or
                // saturated to the point of timing out acquiring a connection.
                // A CLOSED pool (the production signal that the OLTP layer has
                // been torn down during an outage) is exactly this case.
                sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed
                | sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
                | sqlx::Error::WorkerCrashed => return true,
                // A connection-level database error (server shutting down /
                // connection lost) — distinguished from a constraint violation,
                // which carries a SQLSTATE that is not connectivity-related.
                sqlx::Error::Database(dberr) => {
                    if let Some(code) = dberr.code() {
                        // Postgres class 08 = connection exception; 57P0x =
                        // admin/operator shutdown / cannot connect now.
                        if code.starts_with("08") || code.starts_with("57P") {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Shared §4 fallback for the stop/terminate handlers: when `err` indicates the
/// primary is unavailable AND a safety registration exists for `session_id`,
/// route the stop through the emergency safety path (the controller verifies the
/// pre-minted capability, fences the sealed descriptor, conditionally creates
/// the durable record, then runs the idempotent provider op). Returns `Ok(())`
/// when the safety path accepted the action; otherwise propagates the original
/// error so callers fail exactly as before when the fallback does not apply.
async fn maybe_safety_fallback_stop(
    state: &AppState,
    session_id: &str,
    err: &anyhow::Error,
    op: &str,
) -> ServerResult<()> {
    let Some(safety) = state.safety_controller.as_ref() else {
        return Err(ServerError::Internal(format!("failed to {op}: {err}")));
    };
    if !is_db_unavailable(err) || !safety.has_registration(session_id) {
        return Err(ServerError::Internal(format!("failed to {op}: {err}")));
    }

    // The action_id is the stable provider idempotency key: derive it
    // deterministically from the session + verb so a retried stop during the
    // outage is a provider no-op (the conditional create short-circuits).
    let action_id = format!("safety-{session_id}-terminate");
    warn!(
        %session_id,
        %op,
        "M8b: normal OLTP stop write failed under a Postgres outage; routing \
         stop/terminate through the independent safety-action store"
    );
    match safety
        .request_session_stop(
            session_id,
            crate::safety_fallback::SafetyStopKind::Terminate,
            &action_id,
        )
        .await
    {
        Ok(accepted) => {
            warn!(
                %session_id,
                action_id = %accepted.action_id,
                newly_created = accepted.newly_created,
                "M8b: emergency stop/terminate accepted via the safety path during the DB outage"
            );
            Ok(())
        }
        Err(crate::safety_fallback::SafetyStopError::NotRegistered(_)) => {
            // Race: registration vanished between the check and the call — surface
            // the original DB error.
            Err(ServerError::Internal(format!("failed to {op}: {err}")))
        }
        Err(safety_err) => Err(ServerError::Internal(format!(
            "failed to {op} via safety path: {safety_err}"
        ))),
    }
}

/// Pause a session
pub async fn pause_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    let mut internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    internal_session.session.status = SessionStatus::Pausing;
    state.session_store.update_session(&session_id, &internal_session).await?;
    Ok(())
}

/// Resume a session (Session-Lifecycle M2, deliverable 2).
///
/// Continues a `Dormant` session from its canonical history: runs the
/// production resume continuation recipe (`SessionForker` +
/// the agent's adapter check + per-agent `--resume`/`--session` flags +
/// snapshot restore) via [`crate::session_delivery::resume_session_continuation`],
/// materializing a fresh live process adopted under the same session id and
/// flipping the persisted status to `Running`. Previously this handler only
/// flipped the status to `Resuming` without materializing anything.
pub async fn resume_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    // A budget pause: refused naming the cap that blocks it, or, when none
    // does, released, which resumes and wakes the session
    // (`specs/Spend-Circuit-Breakers.md` § "Release when no cap blocks").
    if Box::pin(crate::budget_release::admit_continuation(
        &state,
        &internal_session.session,
    ))
    .await?
    .is_some()
    {
        return Ok(());
    }

    let resumed = crate::session_delivery::resume_session_continuation(
        state.session_store.clone(),
        state.task_controller.clone(),
        &session_id,
        internal_session.session.status,
    )
    .await?;

    // Fallback for deployments without a task controller / snapshot provider
    // (the continuation returns a NotImplemented error handled above only when a
    // controller is missing): if nothing was resumed because the session was
    // already live, this is a no-op. Otherwise the continuation already
    // persisted the Running status.
    if !resumed {
        // Session was already Live — nothing to continue.
        return Ok(());
    }
    Ok(())
}

pub(crate) fn validate_delivery_operation_id(operation_id: &str) -> ServerResult<()> {
    if operation_id.is_empty()
        || operation_id.len() > 128
        || !operation_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ServerError::BadRequest(
            "delivery operation id must contain 1-128 ASCII identifier characters".to_string(),
        ));
    }
    Ok(())
}

fn session_prompt_delivery_response(
    session_id: String,
    operation_id: String,
    state: ah_local_db::SessionDeliveryState,
    structured_prompt_unavailable: Option<String>,
    recorded_error: Option<String>,
    prompt_status: Option<ah_local_db::PromptStatus>,
) -> SessionPromptResponse {
    use ah_local_db::SessionDeliveryState;

    // The cause travels with the code (`stopDetail`): a caller handed only
    // `structured_prompt_unavailable` or `delivery_uncertain` cannot tell a
    // session nothing is subscribed to from a transport that failed mid-send,
    // and before this the only place the difference was written down was the
    // daemon's own error. See
    // issue `2026-10-07-session-prompt-exits-zero-when-the-prompt-is-rejected`, fixed in `3378bd7130`.
    let structured_prompt_unavailable_reason = structured_prompt_unavailable;
    let structured_prompt_unavailable = structured_prompt_unavailable_reason.is_some();

    let (accepted, stop_reason) = match state {
        SessionDeliveryState::Pending => (true, None),
        SessionDeliveryState::Acknowledged | SessionDeliveryState::Delivered => (true, None),
        SessionDeliveryState::Reconciled => (false, Some("delivery_reconciled".to_string())),
        SessionDeliveryState::InFlight | SessionDeliveryState::Uncertain => {
            (false, Some("delivery_uncertain".to_string()))
        }
        SessionDeliveryState::Rejected if structured_prompt_unavailable => {
            (false, Some("structured_prompt_unavailable".to_string()))
        }
        // A resume refused before launch (a generic ACP agent that cannot load
        // its session): `specs/REST-Service/API.md` § Send Prompt to Existing
        // Session, the proposed amendment of 2026-12-02.
        SessionDeliveryState::Rejected
            if recorded_error
                .as_deref()
                .is_some_and(|error| error.contains("resume_unsupported")) =>
        {
            (false, Some("resume_unsupported".to_string()))
        }
        SessionDeliveryState::Rejected => (false, Some("delivery_rejected".to_string())),
        // The exact payload is durably reserved and may still be completed by
        // the request which owns this live pre-transport claim. A stable retry
        // must report that accepted reservation instead of returning an HTTP
        // error while the original request can later deliver it.
        SessionDeliveryState::Claimed => (true, None),
    };

    // Only for a prompt that was not accepted: an accepted one has no cause to
    // report, and a stale error from an earlier attempt of a now-delivered
    // operation would read as one.
    let stop_detail = if accepted {
        None
    } else {
        structured_prompt_unavailable_reason
            .or(recorded_error)
            .map(|detail| detail.trim().to_string())
            .filter(|detail| !detail.is_empty())
    };

    SessionPromptResponse {
        session_id,
        accepted,
        relayed: false,
        operation_id: Some(operation_id),
        delivery_state: Some(state.as_str().to_string()),
        // How far an accepted message got into the agent; nothing for one
        // that was not accepted.
        prompt_status: prompt_status.filter(|_| accepted).map(|status| status.as_str().to_string()),
        stop_reason,
        stop_detail,
        limit_chars: None,
        used_chars: None,
        current_chars: None,
        over_limit_by: None,
        remaining_chars: None,
        origin_queued: false,
    }
}

fn prompt_delivery_error_has_reportable_operation(
    error: &ServerError,
    state: ah_local_db::SessionDeliveryState,
) -> bool {
    use ah_local_db::SessionDeliveryState;

    matches!(
        state,
        SessionDeliveryState::Acknowledged
            | SessionDeliveryState::Delivered
            | SessionDeliveryState::InFlight
            | SessionDeliveryState::Uncertain
    ) || (state == SessionDeliveryState::Rejected
        // A losing concurrent caller can observe the winner's terminal
        // rejection after its own immutable-payload reservation failed. The
        // stored state belongs to the winner and must never turn that caller's
        // payload conflict into a successful replay response.
        && !matches!(error, ServerError::Conflict(_)))
        || (state == SessionDeliveryState::Claimed
            && matches!(
                error,
                ServerError::Conflict(detail)
                    if detail.contains("owned by another worker")
            ))
}

/// Inject a prompt/message into a running session
/// (`POST /api/v1/sessions/{id}/prompt`).
///
/// A direct session is delivered by its origin, over the origin's reverse
/// stream, and the origin's answer is relayed ([`relay_direct_session_prompt`]);
/// a session of one of the daemon's connected servers is delivered by that
/// server, and its answer relayed (`specs/REST-Service/API.md` § Send Prompt
/// to Existing Session, "a fleet session on a daemon"); every other session
/// is delivered here ([`deliver_admitted_prompt`]).
pub async fn prompt_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<crate::middleware::tenant::RequestPrincipal>,
    data_principal: Option<Extension<crate::data_auth::DataPrincipal>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<SessionPromptRequest>,
) -> ServerResult<Response> {
    // A session sending as itself, by its own capability token (ANC-AREQ7):
    // the token alone names the sender, from the server's record.
    let sender = match data_principal {
        Some(Extension(crate::data_auth::DataPrincipal::AgentSession {
            session_id: sender_id,
            ..
        })) => Some(session_sender_of(&state, &sender_id, &session_id, &payload).await?),
        _ => None,
    };
    // The body is checked first, so an invalid one is refused here for a
    // fleet session too; a session this server does not hold is looked up
    // in its fleet, as for a priority change.
    let (session, participant) =
        match admit_prompt(&state, &tenant_ctx, &principal, &session_id, &payload).await {
            Ok(admitted) => admitted,
            Err(ServerError::SessionNotFound(missing)) => {
                let Some((upstream, entry)) = fleet_session_of(&state, &session_id) else {
                    return Err(ServerError::SessionNotFound(missing));
                };
                let payload =
                    match relayed_from_session(&state, sender.as_ref(), &session_id, payload) {
                        Ok(payload) => payload,
                        Err(refused) => return Ok(*refused),
                    };
                let answer =
                    upstream.prompt_session(&entry.server, &entry.session_id, &payload).await?;
                return Ok(Json(answer).into_response());
            }
            Err(error) => return Err(error),
        };
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        let payload = match relayed_from_session(&state, sender.as_ref(), &session_id, payload) {
            Ok(payload) => payload,
            Err(refused) => return Ok(*refused),
        };
        return Ok(relay_direct_session_prompt(
            &state,
            &tenant_ctx,
            &direct.origin_device_id,
            &session_id,
            payload,
        )
        .await);
    }
    if let Some(sender) = &sender {
        if let Err(refused) = admit_session_message(&state, sender, &session_id) {
            return Ok(*refused);
        }
    }
    let participant = sender.as_ref().map(|sender| sender.participant()).or(participant);
    deliver_admitted_prompt(
        &state,
        &tenant_ctx,
        session_id,
        session,
        participant,
        payload,
        sender.as_ref(),
    )
    .await
    .map(IntoResponse::into_response)
}

/// The sending session a session capability token names, for a message to
/// `target`: from the server's record of it. A body `from` beside the token,
/// or a message to itself, is `400` (`specs/REST-Service/API.md` § Send
/// Prompt to Existing Session, "A session as the sender").
async fn session_sender_of(
    state: &AppState,
    sender_id: &str,
    target: &str,
    payload: &SessionPromptRequest,
) -> ServerResult<crate::session_sender::SenderIdentity> {
    if payload.from.is_some() {
        return Err(ServerError::BadRequest(
            "a session's capability token names the sender; a request carrying one takes no \
             `from`"
                .to_string(),
        ));
    }
    if sender_id == target {
        return Err(ServerError::BadRequest(
            "a session cannot send a message to itself".to_string(),
        ));
    }
    let sender = state
        .session_store
        .get_session(sender_id)
        .await
        .map_err(|error| ServerError::Internal(format!("look up the sending session: {error}")))?
        .ok_or_else(|| {
            ServerError::DataAuthRequired(
                "the session capability token's session does not exist".to_string(),
            )
        })?;
    Ok(crate::session_sender::SenderIdentity::of(&sender.session))
}

/// Take a message from `sender` to `target` within both bounds, or the `429`
/// that refuses it. A taken message counts whether or not its delivery then
/// succeeds, and a retry counts again (`specs/REST-Service/API.md`).
fn admit_session_message(
    state: &AppState,
    sender: &crate::session_sender::SenderIdentity,
    target: &str,
) -> Result<(), Box<Response>> {
    crate::session_sender::admit(
        &sender.session_id,
        target,
        state.config.rate_limit.session_messages_per_minute,
        state.config.rate_limit.session_messages_per_target_per_minute,
        std::time::Instant::now(),
    )
    .map_err(|wait| Box::new(session_message_bound_reached(wait)))
}

/// `payload` as relayed to the server that holds `target` (a fleet session
/// or a direct session's origin device). That server cannot authenticate
/// `sender`, whose token is this daemon's, so a session's message is bounded
/// here and opens with the client claim tag naming it from this daemon's
/// record (ANC-AREQ7): otherwise it would arrive as an untagged operator
/// turn. A person's prompt passes unchanged.
fn relayed_from_session(
    state: &AppState,
    sender: Option<&crate::session_sender::SenderIdentity>,
    target: &str,
    mut payload: SessionPromptRequest,
) -> Result<SessionPromptRequest, Box<Response>> {
    let Some(sender) = sender else {
        return Ok(payload);
    };
    admit_session_message(state, sender, target)?;
    payload.prompt = format!(
        "{}\n{}",
        ah_rest_api_contract::agent_message_claim_tag(&sender.name, sender.host.as_deref()),
        payload.prompt
    );
    Ok(payload)
}

/// `429` for a session message past its sender's or its target's bound, with
/// when to try again. Nothing was recorded.
fn session_message_bound_reached(wait: std::time::Duration) -> Response {
    let mut response = (
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({
            "code": "session_message_bound",
            "message": "too many messages from this session, or to that one, in the last \
                        minute; nothing was sent",
            "retryAfterSeconds": wait.as_secs(),
        })),
    )
        .into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(&wait.as_secs().to_string()) {
        response.headers_mut().insert(axum::http::header::RETRY_AFTER, value);
    }
    response
}

/// Deliver a prompt to a session this server runs, never relaying it: what a
/// daemon calls for the `prompt` request its reverse stream carries
/// (specs/REST-Service/API.md § Send Prompt to Existing Session, "A direct
/// session"). The checks and the delivery are [`prompt_session`]'s. Not
/// relaying is what keeps a relayed prompt from being relayed again, whatever
/// this server's own direct-session table holds.
pub async fn prompt_session_here(
    tenant_ctx: &TenantContext,
    principal: &crate::middleware::tenant::RequestPrincipal,
    state: &AppState,
    session_id: String,
    payload: SessionPromptRequest,
) -> ServerResult<Json<SessionPromptResponse>> {
    let (session, participant) =
        admit_prompt(state, tenant_ctx, principal, &session_id, &payload).await?;
    // The relaying server took the send as the user's, and so does the
    // origin, which holds the item's claims: the user's send wins over a
    // Manager composing for the session here (`specs/Manager-Agent.md`
    // § The evaluation scheduler, "The user's send wins").
    crate::handlers::inbox::the_user_answers(state, &session_id);
    let delivered = deliver_admitted_prompt(
        state,
        tenant_ctx,
        session_id.clone(),
        session,
        participant,
        payload,
        None,
    )
    .await;
    if delivered.is_err() {
        state.config.inbox_claims.operator_withdraws(&session_id);
    }
    delivered
}

/// The checks every prompt passes before it is delivered or relayed: a
/// non-empty prompt, a well-formed operation id, a session of the caller's
/// tenant and a `from` the caller may assert. Returns the session and the
/// authorized sender.
async fn admit_prompt(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &crate::middleware::tenant::RequestPrincipal,
    session_id: &str,
    payload: &SessionPromptRequest,
) -> ServerResult<(InternalSession, Option<ah_rest_api_contract::Participant>)> {
    if payload.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest("prompt cannot be empty".into()));
    }
    if let Some(operation_id) = payload.operation_id.as_deref() {
        validate_delivery_operation_id(operation_id)?;
    }
    let session = require_tenant_session(state, tenant_ctx, session_id).await?;

    // Multi-Participant-Sessions M0: authorize the additive `from` sender
    // against the caller's credential. Omitting `from` attributes the delivery
    // to the caller unchanged (back-compatible); an identity the caller is not
    // authorized for is rejected before anything is recorded or relayed.
    let participant = match payload.from.as_ref() {
        Some(from) => Some(
            crate::handlers::running_agent::authorize_prompt_from_for_request(
                state, principal, tenant_ctx, &session, from,
            )
            .await?,
        ),
        None => None,
    };
    Ok((session, participant))
}

/// Relay a prompt for a direct session to its origin and answer what the
/// origin answers (specs/REST-Service/API.md § Send Prompt to Existing
/// Session, "A direct session"). Nothing is committed here: the origin owns
/// the session's inbox, journal and context limit. The request always
/// carries an operation id, so a `503` names the operation a retry must
/// repeat; after `origin_no_answer` the prompt may or may not have been
/// delivered, and the origin's journal answers that retry.
/// How the origin answered a relayed prompt, for
/// `ah_hub_direct_prompt_relays_total{outcome}` (G1 f4).
fn direct_prompt_relay_outcome(
    status: axum::http::StatusCode,
    body: &serde_json::Value,
) -> &'static str {
    if status == axum::http::StatusCode::TOO_MANY_REQUESTS {
        return "busy";
    }
    if !status.is_success() || !body.is_object() {
        return if status.is_success() {
            "error"
        } else {
            "refused"
        };
    }
    if body["accepted"].as_bool() == Some(true) {
        "answered"
    } else if body["originQueued"].as_bool() == Some(true) {
        "queued"
    } else {
        "refused"
    }
}

fn count_direct_prompt_relay(outcome: &'static str) {
    ah_hub_metrics::hub().direct_prompt_relays_total.with(&[outcome]).inc();
}

async fn relay_direct_session_prompt(
    state: &AppState,
    tenant_ctx: &TenantContext,
    origin_device_id: &str,
    session_id: &str,
    mut payload: SessionPromptRequest,
) -> Response {
    let operation_id = payload
        .operation_id
        .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
        .clone();
    // A retry of a prompt the hub answered `202 relayed` for, whose origin
    // has answered since: answered with that, without asking again.
    let recorded = state.daemon_channels.recorded_prompt_answer(
        tenant_ctx.org_id().as_str(),
        session_id,
        &operation_id,
    );
    let answer = match recorded {
        Some(answer) => Ok(crate::daemon_channel::PromptRelay::Answered(answer)),
        None => {
            state
                .daemon_channels
                .request_prompt_relayed(
                    tenant_ctx.org_id().as_str(),
                    origin_device_id,
                    session_id,
                    payload,
                )
                .await
        }
    };
    let answer = match answer {
        Ok(crate::daemon_channel::PromptRelay::Answered(answer)) => answer,
        Ok(crate::daemon_channel::PromptRelay::Relayed) => {
            // Handed to the origin, which has not answered within the short
            // wait: neither a commit nor a refusal. Its answer arrives on the
            // session's event stream (`prompt_delivery`) and answers a retry.
            count_direct_prompt_relay("relayed");
            // Exactly the approved shape: no `accepted` (nothing is
            // committed, and a client that predates `relayed` must not read
            // `accepted: false` as a refusal) and no `promptStatus`.
            return (
                axum::http::StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "sessionId": session_id,
                    "operationId": operation_id,
                    "relayed": true,
                    "deliveryState": "relayed",
                })),
            )
                .into_response();
        }
        Err(error) => {
            count_direct_prompt_relay("error");
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "code": crate::handlers::direct_sessions::origin_error_code(&error),
                    "message": error.to_string(),
                    "operationId": operation_id,
                })),
            )
                .into_response();
        }
    };
    let status = axum::http::StatusCode::from_u16(answer.status)
        .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
    count_direct_prompt_relay(direct_prompt_relay_outcome(status, &answer.body));
    if status.is_success() {
        // Passed through as the origin sent it, so fields this server does
        // not know survive. An answer that is not a JSON object cannot be a
        // prompt response; the prompt may still have been delivered, so the
        // caller is told which operation to retry.
        if answer.body.is_object() {
            return (status, Json(answer.body)).into_response();
        }
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "code": "origin_malformed_answer",
                "message": "the machine running this session sent an answer that is not a prompt response",
                "operationId": operation_id,
            })),
        )
            .into_response();
    }
    // A refusal is relayed with its status and body, and its Retry-After.
    match direct_session_answer::<serde_json::Value>(Ok(answer), "prompt answer") {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(refusal)) => refusal,
        Err(error) => error.into_response(),
    }
}

/// Deliver a prompt [`admit_prompt`] admitted to a session this server runs.
async fn deliver_admitted_prompt(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: String,
    mut session: InternalSession,
    participant: Option<ah_rest_api_contract::Participant>,
    payload: SessionPromptRequest,
    sender: Option<&crate::session_sender::SenderIdentity>,
) -> ServerResult<Json<SessionPromptResponse>> {
    // A budget pause: refused naming the cap that blocks it, or, when none
    // does, released, and the prompt is delivered to the session as the
    // release left it (`specs/Spend-Circuit-Breakers.md` § "Release when no
    // cap blocks").
    if let Some(status) = Box::pin(crate::budget_release::admit_continuation(
        state,
        &session.session,
    ))
    .await?
    {
        session.session.status = status;
    }
    let message = payload.prompt.trim();

    // Session-Lifecycle M1/M2 is the single prompt-delivery boundary. It
    // selects a dedicated structured live subscriber or the durable dormant
    // resume recipe, and records history only after that route succeeds.
    let operation_id =
        payload.operation_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut identity = serde_json::json!({
        "version": 1,
        "prompt": &payload.prompt,
        "from": &payload.from,
    });
    // The sending session, as the server recorded it from its token: what
    // the channel route reads to frame the text inline (ANC-AREQ7).
    if let Some(sender) = sender {
        identity["fromSession"] = sender.recorded();
    }
    let idempotency_key = serde_json::to_string(&identity)
        .map_err(|error| ServerError::Internal(format!("serialize prompt identity: {error}")))?;
    let delivery_store = state
        .session_store
        .session_delivery_store(tenant_ctx.org_id().as_str())
        .ok_or_else(|| {
        ServerError::NotImplemented("session delivery requires the durable inbox".to_string())
    })?;
    // Once a stable operation exists, its original admission decision is part
    // of that operation. Rechecking the now-larger session context would make
    // an exact replay lie that an already accepted/delivered request was never
    // attempted. A mismatched replay still reaches the journal and conflicts
    // against its immutable full-payload key below.
    let existing_stable_operation = if payload.operation_id.is_some() {
        delivery_store
            .get_for_session(&operation_id, &session_id, tenant_ctx.org_id().as_str())
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?
    } else {
        None
    };
    if existing_stable_operation.as_ref().is_some_and(|existing| {
        existing.message != message
            || existing.idempotency_key != idempotency_key
            || !existing
                .completion
                .retry_compatible(&ah_local_db::SessionDeliveryCompletion::Direct)
    }) {
        return Err(ServerError::Conflict(format!(
            "stable operation id {operation_id} was reused with different input"
        )));
    }
    let is_stable_retry = existing_stable_operation.is_some();
    let message_chars = message.chars().count();
    if !is_stable_retry && message_chars > MAX_CONTEXT_CHARS {
        return Ok(Json(SessionPromptResponse {
            session_id,
            accepted: false,
            relayed: false,
            operation_id: None,
            delivery_state: None,
            prompt_status: None,
            stop_reason: Some("context_limit".into()),
            stop_detail: None,
            limit_chars: Some(MAX_CONTEXT_CHARS),
            used_chars: Some(message_chars),
            current_chars: Some(0),
            over_limit_by: Some(message_chars.saturating_sub(MAX_CONTEXT_CHARS)),
            remaining_chars: Some(0),
            origin_queued: false,
        }));
    }
    if !is_stable_retry {
        let current_context = current_context_chars(state, &session_id, &session.session).await?;
        if current_context + message_chars > MAX_CONTEXT_CHARS {
            let over_by = current_context + message_chars - MAX_CONTEXT_CHARS;
            let remaining = MAX_CONTEXT_CHARS.saturating_sub(current_context);
            return Ok(Json(SessionPromptResponse {
                session_id,
                accepted: false,
                relayed: false,
                operation_id: None,
                delivery_state: None,
                prompt_status: None,
                stop_reason: Some("context_limit".into()),
                stop_detail: None,
                limit_chars: Some(MAX_CONTEXT_CHARS),
                used_chars: Some(current_context + message_chars),
                current_chars: Some(current_context),
                over_limit_by: Some(over_by),
                remaining_chars: Some(remaining),
                origin_queued: false,
            }));
        }
    }
    let delivery = crate::session_delivery::deliver_prompt_operation(
        state.session_store.clone(),
        state.task_controller.clone(),
        crate::session_delivery::PromptDeliveryRequest {
            session_id: &session_id,
            liveness_status: session.session.status,
            message,
            deliverer: if sender.is_some() {
                ah_rest_api_contract::SessionDeliverer::System
            } else {
                ah_rest_api_contract::SessionDeliverer::Human
            },
            from: participant,
            operation_id: operation_id.clone(),
            idempotency_key,
        },
    )
    .await;
    let operation = delivery_store
        .get_for_session(&operation_id, &session_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;

    let prompt_status = match operation.as_ref() {
        Some(operation) => Some(reported_prompt_status(state, operation).await),
        None => None,
    };
    match (delivery, operation) {
        (Ok(_), Some(operation)) => Ok(Json(session_prompt_delivery_response(
            session_id,
            operation_id,
            operation.state,
            None,
            operation.last_error.clone(),
            prompt_status,
        ))),
        (Err(error), Some(operation))
            if prompt_delivery_error_has_reportable_operation(&error, operation.state) =>
        {
            let unavailable = match &error {
                ServerError::StructuredPromptUnavailable(reason) => Some(reason.clone()),
                _ => None,
            };
            Ok(Json(session_prompt_delivery_response(
                session_id,
                operation_id,
                operation.state,
                unavailable,
                operation.last_error.clone().or_else(|| Some(error.to_string())),
                prompt_status,
            )))
        }
        (Err(error), Some(_)) => Err(error),
        (Ok(_), None) => Err(ServerError::Internal(
            "session delivery operation disappeared".to_string(),
        )),
        (Err(error), None) => Err(error),
    }
}

/// Read one durable delivery operation addressed to a session.
///
/// The retrieval half of the agent notification channel's `manager.corrected`
/// and `session.messaged` pointers (`specs/Agent-Notification-Channel.md`
/// § "3. Messages addressed to this agent"): the event names the delivery
/// operation's id, never its text,
/// and this returns the text together with who sent it, so the agent reads
/// the correction deliberately and attributes it correctly. Scoped to the
/// caller's tenant and to the named session: an id that belongs to another
/// session is reported as not found, exactly like an id that does not exist.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{session_id}/delivery-operations/{operation_id}",
    params(
        ("session_id" = String, Path, description = "Session the delivery was addressed to"),
        ("operation_id" = String, Path, description = "Stable delivery operation identifier"),
        ah_rest_api_contract::SessionDeliveryReadQuery
    ),
    responses(
        (status = 200, description = "The delivery operation", body = SessionDeliveryOperationResponse),
        (status = 400, description = "Invalid operation identifier"),
        (status = 401, description = "Authentication required in multi-tenant mode"),
        (status = 404, description = "Session or session-owned delivery operation not found"),
        (status = 501, description = "Durable session delivery inbox is unavailable")
    ),
    security(
        (),
        ("bearer_jwt" = [])
    ),
    tag = "sessions"
)]
pub async fn get_session_delivery(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, operation_id)): Path<(String, String)>,
    Query(read): Query<ah_rest_api_contract::SessionDeliveryReadQuery>,
) -> ServerResult<Json<SessionDeliveryOperationResponse>> {
    validate_delivery_operation_id(&operation_id)?;
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let store = state
        .session_store
        .session_delivery_store(tenant_ctx.org_id().as_str())
        .ok_or_else(|| {
            ServerError::NotImplemented(
                "reading a session delivery requires the durable inbox".to_string(),
            )
        })?;
    let operation = store
        .get_for_session(&operation_id, &session_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::NotFound("session delivery operation not found".to_string()))?;
    // The addressed session reading a message its notification channel
    // carried: the agent retrieved it, so it is processed (ANC-AREQ7). Only
    // the addressed session's own read counts; anyone else reads without a
    // trace.
    let operation = if read.retrieved_by.as_deref() == Some(session_id.as_str()) {
        let recorded = store
            .mark_retrieved(&session_id, &operation_id)
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?;
        if recorded {
            state.session_store.notify_prompt_status(crate::models::PromptStatusChange {
                org_id: tenant_ctx.org_id().as_str().to_string(),
                session_id: session_id.clone(),
                operation_id: operation_id.clone(),
                prompt_status: ah_local_db::PromptStatus::Processed,
            });
            store
                .get_for_session(&operation_id, &session_id, tenant_ctx.org_id().as_str())
                .await
                .map_err(|error| ServerError::Internal(error.to_string()))?
                .unwrap_or(operation)
        } else {
            operation
        }
    } else {
        operation
    };
    let prompt_status = reported_prompt_status(&state, &operation).await;
    Ok(Json(SessionDeliveryOperationResponse {
        session_id: operation.session_id.clone(),
        operation_id: operation.operation_id.clone(),
        state: operation.state.as_str().to_string(),
        source_kind: operation.source_kind.clone(),
        sender: crate::inbound_messages::delivery_sender(&operation).as_str().to_string(),
        message: operation.message,
        prompt_status: Some(prompt_status.as_str().to_string()),
    }))
}

/// How far `operation`'s message got into the agent, as the API reports it
/// (`promptStatus`). The durable row decides, except for a message delivered
/// on the session's notification channel: that is `delivered` once a reader
/// that writes into the agent passed its `session.messaged` pointer, which
/// only the notification store knows (ANC-AREQ7).
pub(crate) async fn reported_prompt_status(
    state: &AppState,
    operation: &ah_local_db::SessionDeliveryOperation,
) -> ah_local_db::PromptStatus {
    let status = operation.prompt_status();
    if status == ah_local_db::PromptStatus::Accepted
        && operation.state == ah_local_db::SessionDeliveryState::Delivered
        && operation.delivery_evidence.as_deref() == Some(ah_local_db::DELIVERY_EVIDENCE_CHANNEL)
        && state.session_store.session_message_reached_agent(operation).await == Some(true)
    {
        return ah_local_db::PromptStatus::Delivered;
    }
    status
}

/// Reconcile an ambiguous durable prompt operation from external evidence.
///
/// In hosted mode this is restricted to an authenticated, bound `task.steer`
/// holder for the addressed session. Single-user mode treats the local user as
/// the operator. The state decision and audit record commit atomically; a
/// proven-delivered operation is finalized without repeating transport.
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile",
    params(
        ("session_id" = String, Path, description = "Session that owns the delivery operation"),
        ("operation_id" = String, Path, description = "Stable delivery operation identifier")
    ),
    request_body = SessionDeliveryReconciliationRequest,
    responses(
        (status = 200, description = "Delivery operation reconciled", body = SessionDeliveryReconciliationResponse),
        (status = 400, description = "Invalid operation identifier or reconciliation evidence"),
        (status = 401, description = "Authentication required in multi-tenant mode"),
        (status = 403, description = "Authenticated caller lacks a bound task.steer grant"),
        (status = 404, description = "Session or session-owned delivery operation not found"),
        (status = 409, description = "Delivery operation is no longer uncertain"),
        (status = 500, description = "Durable reconciliation or projection failed"),
        (status = 501, description = "Durable session delivery inbox is unavailable")
    ),
    security(
        (),
        ("bearer_jwt" = [])
    ),
    tag = "sessions"
)]
pub async fn reconcile_session_delivery(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path((session_id, operation_id)): Path<(String, String)>,
    Json(payload): Json<SessionDeliveryReconciliationRequest>,
) -> ServerResult<Json<SessionDeliveryReconciliationResponse>> {
    validate_delivery_operation_id(&operation_id)?;
    let evidence = payload.evidence.trim();
    if evidence.is_empty() || evidence.len() > 4_096 {
        return Err(ServerError::BadRequest(
            "reconciliation evidence must contain 1-4096 UTF-8 bytes".to_string(),
        ));
    }
    let session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    let authority = crate::handlers::running_agent::request_caller_authority(
        &state,
        &principal,
        &tenant_ctx,
        &session,
    )
    .await;
    if state.config.deployment_mode == DeploymentMode::MultiTenant && !authority.may_impersonate {
        return Err(ServerError::Forbidden(
            "delivery reconciliation requires an authenticated task.steer grant".to_string(),
        ));
    }

    let store = state
        .session_store
        .session_delivery_store(tenant_ctx.org_id().as_str())
        .ok_or_else(|| {
            ServerError::NotImplemented(
                "session delivery reconciliation requires the durable inbox".to_string(),
            )
        })?;
    let existing = store
        .get_for_session(&operation_id, &session_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::NotFound("session delivery operation not found".to_string()))?;
    if existing.state != ah_local_db::SessionDeliveryState::Uncertain {
        return Err(ServerError::Conflict(format!(
            "session delivery operation is {}, not uncertain",
            existing.state.as_str()
        )));
    }

    let delivered = payload.outcome == SessionDeliveryReconciliationOutcome::Delivered;
    let actor = principal
        .0
        .as_ref()
        .map(|claims| claims.sub.as_str())
        .unwrap_or_else(|| tenant_ctx.org_id().as_str());
    let operation = crate::session_delivery::reconcile_session_delivery_operation(
        &state.session_store,
        &operation_id,
        &session_id,
        tenant_ctx.org_id().as_str(),
        delivered,
        evidence,
        actor,
    )
    .await
    .map_err(|error| ServerError::Internal(error.to_string()))?;

    if !delivered {
        // The current launcher may retain process-local knowledge that this
        // operation was accepted or ambiguous. The evidence-backed decision
        // is now authoritative, so close that readiness lease before allowing
        // the same stable id to be retried against a fresh materializer.
        let revoked = if let Some(task_controller) = state.task_controller.as_ref() {
            task_controller.revoke_structured_prompt(&session_id).await
        } else {
            false
        };
        tracing::info!(
            session_id = %session_id,
            operation_id = %operation_id,
            revoked,
            "Revoked structured-prompt lease after not-delivered reconciliation"
        );
    }

    Ok(Json(SessionDeliveryReconciliationResponse {
        session_id,
        operation_id,
        state: operation.state.as_str().to_string(),
        outcome: payload.outcome,
        finalized: operation.state == ah_local_db::SessionDeliveryState::Delivered,
    }))
}

/// List the live participant roster for a session
/// (`GET /api/v1/sessions/{id}/participants`, Multi-Participant-Sessions M0).
///
/// The roster is reconstructed purely by folding the recorded
/// [`SessionEvent::Participant`] transitions over the session's durable event
/// stream, so it survives resume and OS migration.
pub async fn get_session_participants(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionParticipantsResponse>> {
    // Authorize access to the session (tenant scoping) before reading.
    let session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let events = load_session_events(&state, &session_id, "participants").await;
    let roster = SessionRoster::from_events(&events).with_owner();
    let mut attachments: Vec<SessionAttachment> =
        launch_terminal_attachment(&state, &tenant_ctx, &session)
            .await
            .into_iter()
            .collect();
    attachments.extend(state.session_presence.attachments(&session_id));
    Ok(Json(SessionParticipantsResponse {
        session_id,
        participants: roster.participants,
        attachments,
    }))
}

/// `GET /api/v1/sessions/{id}/participants`: [`get_session_participants`],
/// except that a direct session's answer is its origin's, asked over the
/// origin's reverse stream (`specs/Auto-Daemonization.md` § Daemon as local
/// proxy, item 6). The origin serves every attachment of the session — its
/// launch terminal, local attaches and the ones this server relays — so it
/// alone can list them; while it cannot be reached the answer is
/// `503 origin_unreachable`, not a roster without them.
pub async fn session_participants(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Response> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_participants(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
            )
            .await;
        return relay_direct_session_answer::<SessionParticipantsResponse>(answer, "participants");
    }
    get_session_participants(Extension(tenant_ctx), State(state), Path(session_id))
        .await
        .map(IntoResponse::into_response)
}

/// What a direct session's origin answered over its reverse stream, relayed:
/// its refusal as it is, its answer once it is known to be a `T`; `503` when
/// it could not be asked.
fn relay_direct_session_answer<T: serde::de::DeserializeOwned + serde::Serialize>(
    answer: Result<ah_rest_api_contract::DaemonDiffAnswer, crate::daemon_channel::ChannelError>,
    what: &str,
) -> ServerResult<Response> {
    Ok(match direct_session_answer::<T>(answer, what)? {
        Ok(body) => Json(body).into_response(),
        Err(response) => response,
    })
}

/// The terminal a foreground launch runs in, while the session runs: the
/// owner's own, attached read-write on the session's machine. A launch
/// registers its row with `role = "foreground-launch"` (`ah-cli`'s
/// `detach::FOREGROUND_LAUNCH_ROLE`); a detached one has no such terminal.
async fn launch_terminal_attachment(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session: &InternalSession,
) -> Option<SessionAttachment> {
    use ah_local_db::models::SessionStore as DbSessionStore;

    let session = &session.session;
    if session.status.is_terminal() {
        return None;
    }
    let record = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx)
        .get(&session.id)
        .await
        .ok()
        .flatten()?;
    (record.role.as_deref() == Some(FOREGROUND_LAUNCH_ROLE)).then(|| SessionAttachment {
        attachment_id: "launch-terminal".to_string(),
        role: AttachmentRole::Driver,
        relayed: false,
        launch_terminal: true,
        connected_at: session.started_at.unwrap_or(session.created_at),
    })
}

/// The `role` of the session row a foreground direct launch registers.
const FOREGROUND_LAUNCH_ROLE: &str = "foreground-launch";

/// Remove a participant from the live roster
/// (`DELETE /api/v1/sessions/{id}/participants/{participant_id}`,
/// Session-Sharing M7 — the Manage panel's per-participant **Remove**).
///
/// Appends a `Left` roster transition for the participant so the reconstructed
/// roster (and `GET /participants`) reflects the removal on the next read. The
/// participant's identity is carried over from the current roster entry so the
/// transition names a real participant; removing an unknown participant is a
/// 404.
pub async fn remove_session_participant(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, participant_id)): Path<(String, String)>,
) -> ServerResult<StatusCode> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let events = load_session_events(&state, &session_id, "participant_remove").await;
    let roster = SessionRoster::from_events(&events);
    let entry = roster
        .get(&participant_id)
        .ok_or_else(|| ServerError::NotFound(format!("participant {participant_id}")))?;

    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::participant(
                &entry.participant,
                ParticipantTransition::Left,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Downgrade a participant's authority
/// (`PATCH /api/v1/sessions/{id}/participants/{participant_id}`, Session-Sharing
/// M7 — the Manage panel's per-participant **Downgrade to suggest / view**).
///
/// The durable roster projection carries a trust posture, not a share mode, so a
/// downgrade re-emits the participant with `Untrusted` trust (their text becomes
/// data-only, matching a downgrade to suggest/view) while keeping them on the
/// roster (`Active`). Returns the updated roster entry.
pub async fn downgrade_session_participant(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, participant_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Option<Json<DowngradeParticipantRequest>>,
) -> ServerResult<Json<RosterEntry>> {
    let _req = body.map(|Json(b)| b).unwrap_or_default();
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let events = load_session_events(&state, &session_id, "participant_downgrade").await;
    let roster = SessionRoster::from_events(&events);
    let entry = roster
        .get(&participant_id)
        .ok_or_else(|| ServerError::NotFound(format!("participant {participant_id}")))?;

    let mut downgraded = entry.participant.clone();
    downgraded.trust = ParticipantTrust::Untrusted;

    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::participant(
                &downgraded,
                ParticipantTransition::Active,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    // Cross-mode audit (Session-Sharing M11, §"Access Control" → Audit):
    // downgrading a participant's authority is recorded naming the actor (the
    // owner performing it), the affected grant/participant, time, and origin —
    // the same audit posture mint/open/view/suggest/drive/approve/revoke carry.
    let actor = headers.get("x-ah-user-id").and_then(|v| v.to_str().ok());
    audit_participant_authority_change(
        &state,
        &tenant_ctx,
        "downgrade",
        &session_id,
        &participant_id,
        actor,
    )
    .await;

    Ok(Json(RosterEntry {
        participant: downgraded,
        state: ParticipantState::Active,
    }))
}

/// Record a participant authority-change (downgrade / remove) audit event with
/// actor, subject participant (the "grant" whose authority changed), time, and
/// origin — Session-Sharing M11 cross-mode audit parity with the share
/// mint/open/view/suggest/drive/approve/revoke records.
async fn audit_participant_authority_change(
    state: &AppState,
    tenant_ctx: &TenantContext,
    action: &str,
    session_id: &str,
    participant_id: &str,
    actor: Option<&str>,
) {
    let origin = ah_rest_api_contract::sharing::resolve_origins(
        state.config.public_base_url.as_deref(),
        state.config.sharing.share_base_url.as_deref(),
        state.server_port.unwrap_or_else(|| state.config.bind_addr.port()),
    )
    .ok()
    .map(|o| o.share_origin().as_str().to_string());
    let store = AuditEventStore::new(state.db.pool(), tenant_ctx);
    let params = CreateAuditEventParams {
        session_id: Some(session_id.to_string()),
        timestamp: chrono::Utc::now().timestamp(),
        event_type: AuditEventType::ApiAccess,
        path: format!("share:{action}:{participant_id}"),
        operation: FsOperation::Other(action.to_string()),
        pid: 0,
        allowed: true,
        reason: None,
        details: Some(serde_json::json!({
            "action": action,
            "session_id": session_id,
            "grant_id": participant_id,
            "participant_id": participant_id,
            "actor": actor,
            "origin": origin,
            "org_id": tenant_ctx.org_id().as_str(),
        })),
    };
    if let Err(err) = store.create(&params).await {
        tracing::warn!(error = %err, action, "failed to record participant authority-change audit event");
    }
}

/// Get session logs
pub async fn get_session_logs(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<LogQuery>,
) -> ServerResult<Response> {
    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    // Self-Hosted-Fleet M20: a direct session's terminal is on the machine
    // that registered it, so its logs — its terminal output among them — are
    // asked of that machine's daemon over its reverse stream, as its diff is
    // (Auto-Daemonization.md § Daemon as local proxy, item 6). While the
    // machine cannot be reached the answer is `503 origin_unreachable`: what
    // it uploaded holds no terminal output — an ended interactive session's
    // would be its `[exit]` line alone — and an empty or partial list would
    // read as "the session printed nothing".
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        let answer = state
            .daemon_channels
            .request_logs(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                &query,
            )
            .await;
        return Ok(
            match direct_session_answer::<SessionLogsResponse>(answer, "log list")? {
                Ok(logs) => Json(logs).into_response(),
                Err(relayed) => relayed,
            },
        );
    }

    if let Some(route) = route_verified_session(&state, &tenant_ctx, &session_id).await {
        let scope = crate::executor_presence::PresenceScope::for_request(
            state.config.deployment_mode,
            tenant_ctx.org_id().as_str(),
        );
        if let Some(response) = try_dispatch_session_logs(&state, &route, &scope, &query).await? {
            return Ok(response);
        }
    }

    let stored_logs = state.session_store.get_session_logs(&session_id, &query).await?;
    let event_logs = load_session_events(&state, &session_id, "session_logs")
        .await
        .into_iter()
        .filter_map(session_event_log_entry)
        .collect();
    let mut logs = merge_session_log_sources(stored_logs, event_logs);
    logs = merge_session_log_sources(
        logs,
        load_live_native_session_log_entries(&session_id, &internal_session.session).await,
    );
    if logs.is_empty() {
        logs = load_conversation_export_events(&state, &session_id)
            .await
            .into_iter()
            .filter_map(session_event_log_entry)
            .collect();
    }
    // An interactive agent writes no log entries of its own — a session
    // that ended has only its `[exit]` lines — because it talks to its user
    // through its terminal: that output is its log.
    logs = merge_session_log_sources(logs, load_terminal_log_entries(&state, &session_id).await);
    apply_log_query(&mut logs, &query);

    Ok(Json(SessionLogsResponse {
        items: logs,
        next_page: None,
    })
    .into_response())
}

/// What a direct session's origin answered over its reverse stream
/// (Self-Hosted-Fleet M20; Auto-Daemonization.md § Daemon as local proxy,
/// item 6): `Ok(body)` for a success, once it is known to be a `T`, and
/// `Err(response)` for an answer the client gets as it is — the origin's own
/// refusal, or `503 origin_unreachable` (`origin_no_answer`) when the origin
/// could not be asked. Nothing falls back to what this server holds: for a
/// workspace on another machine that is wrong, not merely stale. A success
/// that is not a `T` is a `500`.
fn direct_session_answer<T: serde::de::DeserializeOwned>(
    answer: Result<ah_rest_api_contract::DaemonDiffAnswer, crate::daemon_channel::ChannelError>,
    what: &str,
) -> ServerResult<Result<T, Response>> {
    let answer = match answer {
        Ok(answer) => answer,
        Err(err) => {
            return Ok(Err(
                crate::handlers::direct_sessions::origin_unreachable_response(&err),
            ));
        }
    };
    let status = axum::http::StatusCode::from_u16(answer.status)
        .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        // The answer carries the origin's body, not its headers: a retryable
        // refusal (`503 inspection_in_progress`) names its delay in the body,
        // and the client gets it back as the `Retry-After` the origin sent.
        let retry_after = answer.body.get("retryAfterSeconds").and_then(serde_json::Value::as_u64);
        let mut response = (status, Json(answer.body)).into_response();
        if let Some(seconds) = retry_after {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(seconds),
            );
        }
        return Ok(Err(response));
    }
    serde_json::from_value(answer.body).map(Ok).map_err(|err| {
        ServerError::Internal(format!(
            "the session's machine answered a malformed {what}: {err}"
        ))
    })
}

/// A session's terminal output as log lines
/// ([`crate::terminal_logs::terminal_log_entries`]), from the recording its
/// live recorder writes, else the `recording.ahr` held for it. Empty when
/// neither holds output; an unreadable recording is logged and skipped.
async fn load_terminal_log_entries(state: &AppState, session_id: &str) -> Vec<LogEntry> {
    let mut candidates: Vec<PathBuf> =
        recorder_processes().await.out_file(session_id).into_iter().collect();
    if let Ok(Some(path)) = session_recording_path(state, session_id) {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let session_id = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        for path in candidates {
            match crate::terminal_logs::terminal_log_entries(&path) {
                Ok(entries) if !entries.is_empty() => return entries,
                Ok(_) => {}
                Err(error) => warn!(
                    session_id = %session_id,
                    path = %path.display(),
                    error = %error,
                    "cannot read the session's terminal recording for its logs"
                ),
            }
        }
        Vec::new()
    })
    .await
    .unwrap_or_default()
}

fn session_event_log_entry(event: SessionEvent) -> Option<LogEntry> {
    let SessionEvent::Log(event) = event else {
        return None;
    };
    Some(LogEntry {
        level: session_log_level_to_domain(event.level),
        message: String::from_utf8_lossy(&event.message).to_string(),
        ts: event_timestamp_to_datetime(event.timestamp).unwrap_or_else(Utc::now),
    })
}

fn session_log_level_to_domain(level: SessionLogLevel) -> LogLevel {
    match level {
        SessionLogLevel::Debug => LogLevel::Debug,
        SessionLogLevel::Info => LogLevel::Info,
        SessionLogLevel::Warn => LogLevel::Warn,
        SessionLogLevel::Error => LogLevel::Error,
    }
}

// Remote executor sessions serve logs over pull-RPC. Local sessions still read
// our own session_id-keyed AHR/SQL events instead of scanning native session
// files, which cross-contaminated concurrent same-agent sessions.
async fn try_dispatch_session_logs(
    state: &AppState,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
    query: &LogQuery,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{
        DispatchDecision, current_presence, ensure_executor_available, resolve_executor_dispatch,
    };

    let executor_id_for_presence = match route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };

    if let Some(id) = executor_id_for_presence.as_deref() {
        let current = current_presence(state.executor_presence.as_ref(), id, scope).await;
        let needs_activation = !matches!(
            current,
            Some(
                crate::executor_presence::ExecutorPresence::Available
                    | crate::executor_presence::ExecutorPresence::Degraded
            )
        );
        if needs_activation {
            if let Err(tag) = ensure_executor_available(
                state.executor_presence.as_ref(),
                state.executor_activator.as_ref(),
                id,
                scope,
                state.executor_activation_wait,
            )
            .await
            {
                return Ok(Some(executor_unreachable_response(id, tag)));
            }
        }
    }

    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, scope).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(route, presence.as_ref());

    match decision {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Ok(Some(executor_unreachable_response(&executor_id, presence))),
        DispatchDecision::Dispatch {
            executor_id,
            executor_session_id,
            client,
        } => {
            let payload = client
                .session_logs(executor_session_id, None, None, None)
                .await
                .map_err(|err| map_pull_error("get_session_logs", &executor_id, err))?;
            let mut logs = executor_session_logs_to_entries(payload.entries);
            apply_log_query(&mut logs, query);
            Ok(Some(
                Json(SessionLogsResponse {
                    items: logs,
                    next_page: None,
                })
                .into_response(),
            ))
        }
    }
}

fn executor_session_logs_to_entries(
    entries: Vec<ah_executor_control_proto::SessionLogEntry>,
) -> Vec<LogEntry> {
    entries.into_iter().filter_map(executor_session_log_to_entry).collect()
}

fn executor_session_log_to_entry(
    entry: ah_executor_control_proto::SessionLogEntry,
) -> Option<LogEntry> {
    let payload = B64.decode(entry.payload_b64.as_bytes()).ok()?;
    let event = serde_json::from_slice::<SessionEvent>(&payload).ok()?;
    session_event_log_entry(event)
}

async fn load_live_native_session_log_entries(
    session_id: &str,
    session: &Session,
) -> Vec<LogEntry> {
    if session.agent.agent.software != AgentSoftware::Codex {
        return Vec::new();
    }
    let Some(recorder_pid) = recorder_processes().await.pid_of(session_id) else {
        return Vec::new();
    };

    // The recorder's descendants and the session file are read from /proc
    // and the disk: blocking work, off the async workers.
    let workspace_path = PathBuf::from(&session.workspace.mount_path);
    tokio::task::spawn_blocking(move || {
        live_codex_session_file_for_recorder(recorder_pid, &workspace_path)
            .and_then(|path| codex_native_session_log_entries(&path).ok())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

async fn load_live_native_session_log_events(
    session_id: &str,
    session: &Session,
) -> Vec<SessionEvent> {
    live_native_session_log_entries_to_events(
        load_live_native_session_log_entries(session_id, session).await,
    )
}

fn live_native_session_log_entries_to_events(logs: Vec<LogEntry>) -> Vec<SessionEvent> {
    logs.into_iter()
        .map(|log| {
            SessionEvent::log(
                session_log_level_from_domain(log.level),
                log.message,
                None,
                u64::try_from(log.ts.timestamp_millis()).unwrap_or_default(),
            )
        })
        .collect()
}

fn session_log_level_from_domain(level: LogLevel) -> SessionLogLevel {
    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug | LogLevel::Trace => SessionLogLevel::Debug,
    }
}

fn codex_native_session_log_entries(path: &FsPath) -> std::io::Result<Vec<LogEntry>> {
    let contents = fs::read_to_string(path)?;
    Ok(contents.lines().filter_map(codex_native_session_log_entry).collect())
}

fn codex_native_session_log_entry(line: &str) -> Option<LogEntry> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("type").and_then(serde_json::Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(serde_json::Value::as_str) != Some("agent_message") {
        return None;
    }
    let message = payload.get("message")?.as_str()?.trim();
    if message.is_empty() {
        return None;
    }
    let ts = value
        .get("timestamp")
        .and_then(serde_json::Value::as_str)
        .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);

    Some(LogEntry {
        level: LogLevel::Info,
        message: format!("[codex:agent] {message}"),
        ts,
    })
}

fn merge_session_log_sources(
    stored_logs: Vec<LogEntry>,
    event_logs: Vec<LogEntry>,
) -> Vec<LogEntry> {
    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(stored_logs.len() + event_logs.len());

    for log in stored_logs.into_iter().chain(event_logs) {
        let key = (log.level.clone(), log.message.clone(), log.ts);
        if seen.insert(key) {
            merged.push(log);
        }
    }
    merged.sort_by(|left, right| left.ts.cmp(&right.ts));

    merged
}

fn apply_log_query(logs: &mut Vec<LogEntry>, query: &LogQuery) {
    if let Some(level) = query.level.as_ref() {
        logs.retain(|entry| &entry.level == level);
    }
    if let Some(since) = query.since {
        logs.retain(|entry| entry.ts >= since);
    }
    if let Some(tail) = query.tail {
        let tail = tail as usize;
        if logs.len() > tail {
            logs.drain(0..logs.len() - tail);
        }
    }
}

#[cfg(test)]
mod terminal_viewer_frame_tests {
    use super::*;

    /// TSIZE-AREQ2: a viewer report is read only when it could come from a
    /// terminal window, and says whether the viewer is active.
    #[test]
    fn a_viewer_report_is_read_only_when_well_formed() {
        assert_eq!(
            parse_terminal_ws_text(r#"{"type":"viewer","cols":197,"rows":43,"active":true}"#),
            Some(TerminalWsInput::Viewer {
                cols: 197,
                rows: 43,
                active: true
            })
        );
        for refused in [
            r#"{"type":"viewer","cols":197,"rows":43}"#,
            r#"{"type":"viewer","cols":0,"rows":43,"active":true}"#,
            r#"{"type":"viewer","cols":70000,"rows":43,"active":true}"#,
            r#"{"type":"viewer","cols":1001,"rows":43,"active":true}"#,
        ] {
            assert_eq!(parse_terminal_ws_text(refused), None, "{refused}");
        }
    }

    /// The relays learn the PTY's grid from the resize frames they pass on,
    /// without parsing output frames.
    #[test]
    fn only_a_resize_frame_announces_a_grid() {
        let resize = framed_bytes(&TaskManagerMessage::PtyResize((197, 43)));
        assert_eq!(frame_grid(&resize), Some((197, 43)));
        let output = framed_bytes(&TaskManagerMessage::PtyData(vec![b'x'; 64]));
        assert_eq!(frame_grid(&output), None);
        let tiny = framed_bytes(&TaskManagerMessage::PtyData(b"x".to_vec()));
        assert_eq!(frame_grid(&tiny), None);
    }
}

#[cfg(test)]
mod fs_snapshots_policy_tests {
    use super::*;

    fn metadata(payload: serde_json::Value) -> SessionEvent {
        SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
            kind: b"session_metadata".to_vec(),
            target_session_id: None,
            description: None,
            payload: serde_json::to_vec(&payload).ok(),
            timestamp: 1,
        })
    }

    #[test]
    fn snapshots_are_disabled_only_when_the_launch_recorded_disable() {
        assert!(fs_snapshots_disabled(&[metadata(
            json!({"fs_snapshots": "disable"})
        )]));
        assert!(!fs_snapshots_disabled(&[metadata(
            json!({"fs_snapshots": "auto"})
        )]));
        // A session whose launch recorded nothing is not said to be disabled:
        // its empty list means none were taken yet.
        assert!(!fs_snapshots_disabled(&[metadata(json!({"agent": {}}))]));
        assert!(!fs_snapshots_disabled(&[]));
        // The latest record wins.
        assert!(fs_snapshots_disabled(&[
            metadata(json!({"fs_snapshots": "zfs"})),
            metadata(json!({"fs_snapshots": "disable"})),
        ]));
    }
}

#[cfg(test)]
mod snapshot_provider_label_tests {
    use super::*;

    fn workspace(provider: &str, transport: Option<&str>) -> WorkspaceInfo {
        let mut workspace: WorkspaceInfo =
            serde_json::from_value(json!({ "snapshotProvider": provider, "mountPath": "/w" }))
                .expect("a workspace record");
        workspace.transport = transport.map(str::to_string);
        workspace
    }

    /// An AgentHarborFS record's `transport` decides its timeline snapshots'
    /// label and whether they capture content, whatever the provider says
    /// (`specs/CLI/README.md` § "Session Workspace Recording"): an interpose
    /// branch's are metadata-only, a kernel transport's are not.
    #[test]
    fn the_recorded_transport_labels_an_agentharborfs_sessions_snapshots() {
        for (transport, label, reportable) in [
            ("interpose", "agentharborfs-interpose", false),
            ("fuse", "agentharborfs", true),
            ("fskit", "agentharborfs", true),
            ("winfsp", "agentharborfs", true),
        ] {
            let shown =
                session_snapshot_provider_label(&workspace("agentharborfs", Some(transport)));
            assert_eq!(shown, label, "{transport}");
            assert_eq!(
                session_snapshot_reportability(&shown, 10) != SnapshotReportability::NotReportable,
                reportable,
                "{transport}"
            );
        }
        // The provider string does not override the recorded transport.
        assert_eq!(
            session_snapshot_provider_label(&workspace("agentharborfs-interpose", Some("fuse"))),
            "agentharborfs"
        );
    }

    /// A record without a transport (an older row, or a REST session whose
    /// provider holds a working-copy mode) is labelled from the provider
    /// string, as before.
    #[test]
    fn a_record_without_a_transport_falls_back_to_the_provider() {
        for (provider, label) in [
            ("overlay_interpose", "agentharborfs-interpose"),
            ("agentharborfs-interpose", "agentharborfs-interpose"),
            ("agentharborfs", "agentharborfs"),
            ("zfs", "zfs"),
            ("btrfs", "btrfs"),
            ("git", "git"),
            ("in_place", "agentharborfs"),
            ("", "agentharborfs"),
        ] {
            assert_eq!(
                session_snapshot_provider_label(&workspace(provider, None)),
                label,
                "{provider:?}"
            );
        }
        assert_eq!(
            session_snapshot_provider_label(&workspace("agentharborfs", Some("  "))),
            "agentharborfs",
            "a blank transport is none"
        );
    }
}

#[cfg(test)]
mod session_logs_tests {
    use super::*;

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let workspace_root = FsPath::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("ah-rest-server crate must be inside the workspace");
        let dir = workspace_root.join("target").join("test-logs").join("ah-rest-sessions");
        fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        fs::write(&path, contents).expect("write test log");
        path
    }

    fn log_failure_hint(path: &FsPath) -> String {
        let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    fn create_session_request_with_agent(agent: Option<AgentChoice>) -> CreateSessionRequest {
        CreateSessionRequest {
            task_id: None,
            prompt: "validate direct ACP session request".to_string(),
            role: None,
            workspace_path: Some("/tmp/ah-rest-acp-validation".to_string()),
            sandbox: None,
            secret_shielding: None,
            agent,
            output: None,
            task_executor: None,
            labels: HashMap::new(),
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            parent_session_ids: Vec::new(),
            continues_from: None,
            name: None,
            replace: false,
            manager: None,
            origin_front_end: None,
            completion_criteria: None,
        }
    }

    /// A session request without an agent runs the default one, by its own
    /// launcher.
    #[test]
    fn the_default_agent_of_a_session_is_not_launched_over_acp() {
        let agent = default_session_agent();
        assert!(agent.acp_stdio_launch_command.is_none());
        assert!(agent.agent.software.has_direct_launcher());
    }

    fn acp_agent_choice(acp_stdio_launch_command: Option<AcpLaunchCommand>) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sleep-acp".to_string()),
            acp_stdio_launch_command,
            tier: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn direct_acp_session_requires_launch_command() {
        let log = write_test_log(
            "direct-acp-session-requires-launch-command",
            "verifies REST Acp sessions fail fast when no ACP stdio command is provided\n",
        );
        let request = create_session_request_with_agent(Some(acp_agent_choice(None)));

        let err = validate_create_session_acp_launch_command(&request, DeploymentMode::SingleUser)
            .expect_err("direct Acp sessions without launch command must be rejected");

        assert!(
            matches!(err, ServerError::BadRequest(ref message) if message.contains("acp_stdio_launch_command")),
            "unexpected validation error: {err:?}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn direct_acp_session_allows_launch_command_in_single_user_mode() {
        let log = write_test_log(
            "direct-acp-session-allows-launch-command-single-user",
            "verifies local REST Acp sessions may carry a typed ACP stdio command\n",
        );
        let request =
            create_session_request_with_agent(Some(acp_agent_choice(Some(AcpLaunchCommand {
                binary: PathBuf::from("/bin/sleep"),
                args: vec!["300".to_string()],
            }))));

        validate_create_session_acp_launch_command(&request, DeploymentMode::SingleUser)
            .unwrap_or_else(|err| {
                panic!(
                    "single-user Acp sessions with a launch command should be allowed: {err:?}; {}",
                    log_failure_hint(&log)
                )
            });
    }

    #[test]
    #[serial_test::parallel(env)]
    fn direct_session_rejects_tenant_supplied_acp_launch_command() {
        let log = write_test_log(
            "direct-session-rejects-tenant-acp-launch-command",
            "verifies multi-tenant REST sessions cannot supply host process commands\n",
        );
        let request =
            create_session_request_with_agent(Some(acp_agent_choice(Some(AcpLaunchCommand {
                binary: PathBuf::from("/bin/sleep"),
                args: vec!["300".to_string()],
            }))));

        let err = validate_create_session_acp_launch_command(&request, DeploymentMode::MultiTenant)
            .expect_err("multi-tenant requests must not provide host launch commands");

        assert!(
            matches!(err, ServerError::BadRequest(ref message) if message.contains("not allowed in multi-tenant mode")),
            "unexpected validation error: {err:?}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_event_log_entry_preserves_message_level_and_timestamp() {
        let entry = session_event_log_entry(SessionEvent::log(
            SessionLogLevel::Warn,
            "rate limit exceeded".to_string(),
            None,
            1_700_000_000_123,
        ))
        .expect("log event converts to log entry");

        assert_eq!(entry.level, LogLevel::Warn);
        assert_eq!(entry.message, "rate limit exceeded");
        assert_eq!(entry.ts.timestamp_millis(), 1_700_000_000_123);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn apply_log_query_filters_level_since_and_tail() {
        let base = DateTime::<Utc>::from_timestamp_millis(1_700_000_000_000).unwrap();
        let mut logs = vec![
            LogEntry {
                level: LogLevel::Info,
                message: "old info".to_string(),
                ts: base,
            },
            LogEntry {
                level: LogLevel::Warn,
                message: "new warn".to_string(),
                ts: base + chrono::Duration::seconds(1),
            },
            LogEntry {
                level: LogLevel::Warn,
                message: "latest warn".to_string(),
                ts: base + chrono::Duration::seconds(2),
            },
        ];

        apply_log_query(
            &mut logs,
            &LogQuery {
                tail: Some(1),
                level: Some(LogLevel::Warn),
                since: Some(base + chrono::Duration::milliseconds(500)),
            },
        );

        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].message, "latest warn");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_logs_merge_event_rows_before_tailing() {
        let log_path = write_test_log(
            "session-logs-merge-event-rows-before-tailing",
            "verifies ah session logs --tail can follow event-derived live rows when stale stored rows exist\n",
        );
        let base = DateTime::<Utc>::from_timestamp_millis(1_700_000_000_000).unwrap();
        let duplicate = LogEntry {
            level: LogLevel::Info,
            message: "[session-file:agent] stale stored row".to_string(),
            ts: base,
        };
        let mut logs = merge_session_log_sources(
            vec![duplicate.clone()],
            vec![
                duplicate.clone(),
                LogEntry {
                    level: LogLevel::Info,
                    message: "[session-file:agent] live dogfood progress".to_string(),
                    ts: base + chrono::Duration::seconds(30),
                },
            ],
        );
        logs = merge_session_log_sources(
            logs,
            vec![LogEntry {
                level: LogLevel::Info,
                message: "[codex:agent] older native row".to_string(),
                ts: base - chrono::Duration::seconds(30),
            }],
        );

        apply_log_query(
            &mut logs,
            &LogQuery {
                tail: Some(1),
                level: None,
                since: None,
            },
        );

        assert_eq!(
            logs.len(),
            1,
            "unexpected merged logs; {}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            logs[0].message,
            "[session-file:agent] live dogfood progress",
            "tailing must not stop at stale stored log rows when newer session events exist; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_native_session_log_entries_extract_agent_messages() {
        let log_path = write_test_log(
            "codex-native-session-log-entries",
            "verifies live Codex JSONL agent messages become session log entries\n",
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let session_file = temp.path().join("rollout-2026-07-04T10-09-49-session.jsonl");
        fs::write(
            &session_file,
            r#"{"timestamp":"2026-07-04T10:09:48.000Z","type":"event_msg","payload":{"type":"token_count"}}"#
                .to_string()
                + "\n"
                + r#"{"timestamp":"2026-07-04T10:09:49.567Z","type":"event_msg","payload":{"type":"agent_message","message":"I will verify the live log path."}}"#
                + "\n",
        )
        .expect("write codex session file");

        let logs = codex_native_session_log_entries(&session_file).unwrap_or_else(|err| {
            panic!(
                "Codex native log extraction should parse fixture: {err}; {}",
                log_failure_hint(&log_path)
            )
        });

        assert_eq!(
            logs.len(),
            1,
            "unexpected log rows; {}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            logs[0].message,
            "[codex:agent] I will verify the live log path."
        );
        assert_eq!(logs[0].ts.timestamp_millis(), 1_783_159_789_567);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_native_log_events_render_as_timeline_log_moments() {
        let log_path = write_test_log(
            "codex-native-log-events-render-as-timeline-moments",
            "verifies WebUI timeline hydration receives live Codex progress as log moments\n",
        );
        let base = DateTime::<Utc>::from_timestamp_millis(1_783_159_000_000).unwrap();
        let ts = DateTime::<Utc>::from_timestamp_millis(1_783_159_789_567).unwrap();
        let message = format!("[codex:agent] {}", ["live progress"; 12].join(" "));
        let events = live_native_session_log_entries_to_events(vec![LogEntry {
            level: LogLevel::Info,
            message: message.clone(),
            ts,
        }]);

        let moments = session_event_timeline_moments(&events, &[], base);

        assert_eq!(
            moments.len(),
            1,
            "unexpected timeline moments; {}",
            log_failure_hint(&log_path)
        );
        assert_eq!(moments[0].type_, "log");
        assert_eq!(moments[0].event_timestamp, Some(1_783_159_789_567));
        assert_eq!(moments[0].description.as_deref(), Some(message.as_str()));
        assert_eq!(
            moments[0].label,
            message.chars().take(80).collect::<String>(),
            "timeline label remains compact while description keeps full monitor text; {}",
            log_failure_hint(&log_path)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn live_codex_session_selection_prefers_open_rollout_over_wrapper_home_scan() {
        let log_path = write_test_log(
            "live-codex-session-selection-prefers-open-rollout",
            "verifies live Codex monitoring follows the agent process file, not a wrapper HOME scan\n",
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let parent_open_file = temp.path().join("rollout-2026-07-04T10-00-00-parent.jsonl");
        let newer_home_scan = temp.path().join("rollout-2026-07-04T10-10-00-unrelated.jsonl");
        fs::write(&parent_open_file, "{}\n").expect("write parent rollout");
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&newer_home_scan, "{}\n").expect("write home scan rollout");

        let selected = select_live_codex_session_file([
            LiveCodexSessionCandidate::new(newer_home_scan, LiveCodexSessionSource::HomeScan, 1),
            LiveCodexSessionCandidate::new(
                parent_open_file.clone(),
                LiveCodexSessionSource::OpenFile,
                2,
            ),
        ]);

        assert_eq!(
            selected.as_deref(),
            Some(parent_open_file.as_path()),
            "live Codex monitoring should prefer the session file opened by Codex over a shallower wrapper HOME scan; {}",
            log_failure_hint(&log_path)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn live_codex_session_selection_ignores_newer_nested_agent_rollout() {
        let log_path = write_test_log(
            "live-codex-session-selection-ignores-nested-agent",
            "verifies nested test-agent Codex transcripts do not replace the monitored task transcript\n",
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let parent = temp.path().join("rollout-2026-07-04T10-00-00-parent.jsonl");
        let nested = temp.path().join("rollout-2026-07-04T10-10-00-nested.jsonl");
        fs::write(&parent, "{}\n").expect("write parent rollout");
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&nested, "{}\n").expect("write nested rollout");

        let selected = select_live_codex_session_file([
            LiveCodexSessionCandidate::new(parent.clone(), LiveCodexSessionSource::OpenFile, 2),
            LiveCodexSessionCandidate::new(nested, LiveCodexSessionSource::OpenFile, 8),
        ]);

        assert_eq!(
            selected.as_deref(),
            Some(parent.as_path()),
            "live Codex monitoring should keep following the nearer task agent when tests launch nested Codex agents; {}",
            log_failure_hint(&log_path)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn linux_codex_session_file_from_process_reads_open_rollout_fd() {
        let log_path = write_test_log(
            "linux-codex-session-file-from-process",
            "verifies live Codex fallback prefers the rollout JSONL opened by the agent process\n",
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let session_file = temp.path().join("rollout-2026-07-04T10-09-49-session.jsonl");
        fs::write(&session_file, "{}\n").expect("write codex session file");
        let _open_file = fs::File::open(&session_file).expect("open codex session file");

        let selected = linux_codex_session_file_from_process(std::process::id());

        assert_eq!(
            selected.as_deref(),
            Some(session_file.as_path()),
            "live Codex session discovery should use open file descriptors before scanning HOME; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn newest_codex_session_file_prefers_latest_rollout_under_isolated_home() {
        let log_path = write_test_log(
            "newest-codex-session-file",
            "verifies live Codex fallback reads the latest rollout under the child HOME\n",
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join(".codex/sessions/2026/07/04");
        fs::create_dir_all(&root).expect("create codex session root");
        let older = root.join("rollout-2026-07-04T10-00-00-old.jsonl");
        let newer = root.join("rollout-2026-07-04T10-10-00-new.jsonl");
        fs::write(&older, "{}\n").expect("write old rollout");
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&newer, "{}\n").expect("write new rollout");

        let selected = newest_codex_session_file(temp.path());

        assert_eq!(
            selected.as_deref(),
            Some(newer.as_path()),
            "newest rollout selection should stay inside the isolated Codex home; {}",
            log_failure_hint(&log_path)
        );
    }

    /// Bug A regression (2026-05-30 platform security campaign):
    /// `legacy_internal_session_from_events` with NO events synthesises a
    /// fully-completed session whose `started_at == ended_at == now`. This
    /// is intentionally documented here so future callers don't accidentally
    /// reach for the empty-events shortcut — `require_tenant_session` used
    /// to do exactly that, which made `ah session show <id>` report a live
    /// reviewer as "completed" while `ah session list` (which loads the
    /// events) still showed it Running. `require_tenant_session` now loads
    /// events via `load_session_events` before calling this constructor.
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_with_empty_events_returns_completed_now_placeholder() {
        let tenant = TenantContext::default();
        let session = legacy_internal_session_from_events(&tenant, "stub-session", &[]).session;
        assert_eq!(
            session.status,
            SessionStatus::Completed,
            "empty-events placeholder must remain Completed so callers know to load events first"
        );
        assert_eq!(
            session.started_at, session.ended_at,
            "empty-events placeholder collapses start == end to make the bug obvious"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_reflects_latest_status_event() {
        let tenant = TenantContext::default();
        let session = legacy_internal_session_from_events(
            &tenant,
            "foreground-session",
            &[
                SessionEvent::status(SessionStatus::Running, 1_700_000_000_000),
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "still running".to_string(),
                    None,
                    1_700_000_001_000,
                ),
            ],
        )
        .session;

        assert_eq!(session.status, SessionStatus::Running);
        assert!(session.started_at.is_some());
        assert!(session.ended_at.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_reflects_recorded_agent_choice() {
        let tenant = TenantContext::default();
        let agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.4-mini".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let payload = serde_json::json!({ "agent": agent });

        let session = legacy_internal_session_from_events(
            &tenant,
            "foreground-session",
            &[
                SessionEvent::Orchestration(
                    ah_rest_api_contract::types::SessionOrchestrationEvent {
                        kind: b"session_metadata".to_vec(),
                        target_session_id: Some(b"foreground-session".to_vec()),
                        description: None,
                        payload: Some(serde_json::to_vec(&payload).unwrap()),
                        timestamp: 1_700_000_000,
                    },
                ),
                SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            ],
        )
        .session;

        assert_eq!(session.agent.agent.software, AgentSoftware::Codex);
        assert_eq!(session.agent.model, "gpt-5.4-mini");
    }

    /// A persisted launch configuration that holds only stand-ins for the
    /// version and model (`latest`, `default`: a direct launch's row) takes
    /// the values the recording names — the version the launcher detected,
    /// the `--model` it was given — while one that knows them keeps its own;
    /// and the prompt and working directory of a session whose machine
    /// withholds them are never filled in from its events.
    #[test]
    #[serial_test::parallel(env)]
    fn reconciliation_fills_unreported_agent_details_and_keeps_withheld_fields_withheld() {
        let log = write_test_log(
            "reconciliation-unreported-agent-details",
            "verifies persisted placeholder version/model are filled from session_metadata and \
             withheld prompt/workspace stay empty\n",
        );
        let tenant = TenantContext::default();
        let metadata = |agent: &AgentChoice| {
            SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
                kind: b"session_metadata".to_vec(),
                target_session_id: None,
                description: None,
                payload: Some(
                    serde_json::to_vec(&serde_json::json!({
                        "agent": agent,
                        "task_prompt": "the launch prompt",
                        "workspace_path": "/somewhere/on/the/host",
                    }))
                    .unwrap(),
                ),
                timestamp: 1_700_000_000_000,
            })
        };
        let choice = |version: &str, model: &str| AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: version.to_string(),
            },
            model: model.to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let events = vec![
            metadata(&choice("1.2.3", "opus")),
            SessionEvent::user_input(
                "the first input".into(),
                "text",
                None,
                None,
                1_700_000_001_000,
            ),
        ];

        let mut placeholder = legacy_internal_session_from_events(&tenant, "s-launch", &[]);
        placeholder.session.agent = choice("latest", "default");
        let filled = reconcile_internal_session_with_events(
            placeholder,
            events.clone(),
            AgentConfigAuthority::Persisted,
        );
        assert_eq!(
            filled.session.agent.agent.version,
            "1.2.3",
            "{}",
            log_failure_hint(&log)
        );
        assert_eq!(
            filled.session.agent.model,
            "opus",
            "{}",
            log_failure_hint(&log)
        );

        let mut known = legacy_internal_session_from_events(&tenant, "s-known", &[]);
        known.session.agent = choice("2.0.0", "sonnet");
        let kept = reconcile_internal_session_with_events(
            known,
            events.clone(),
            AgentConfigAuthority::Persisted,
        );
        assert_eq!(
            kept.session.agent,
            choice("2.0.0", "sonnet"),
            "{}",
            log_failure_hint(&log)
        );

        let mut withheld = legacy_internal_session_from_events(&tenant, "s-direct", &[]);
        withheld.session.agent = choice("", "");
        withheld.session.task.prompt = String::new();
        withheld.session.workspace.mount_path = String::new();
        withheld.session.withheld = vec![
            ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE.to_string(),
            ah_rest_api_contract::SESSION_WITHHELD_PROMPT.to_string(),
        ];
        let direct = reconcile_internal_session_with_events(
            withheld,
            events,
            AgentConfigAuthority::Persisted,
        );
        assert_eq!(direct.session.task.prompt, "", "{}", log_failure_hint(&log));
        assert_eq!(
            direct.session.workspace.mount_path,
            "",
            "{}",
            log_failure_hint(&log)
        );
        assert_eq!(
            direct.session.agent.agent.version,
            "1.2.3",
            "{}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn persisted_session_reconciliation_preserves_complete_agent_choice() {
        let log = write_test_log(
            "persisted-session-reconciliation-preserves-complete-agent-choice",
            "verifies recorder metadata cannot erase authoritative ACP launch configuration\n",
        );
        assert!(
            log.is_absolute(),
            "session test diagnostics must use an actionable absolute path"
        );
        let tenant = TenantContext::default();
        let expected_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "operator-pinned".to_string(),
            },
            model: "mock-acp".to_string(),
            count: 1,
            settings: HashMap::from([("profile".to_string(), serde_json::json!("review"))]),
            display_name: Some("delegated-review-agent".to_string()),
            acp_stdio_launch_command: Some(AcpLaunchCommand {
                binary: PathBuf::from("mock-agent"),
                args: vec![
                    "--scenario".to_string(),
                    "/fixtures/complete.yaml".to_string(),
                ],
            }),
            tier: None,
        };
        let recorder_agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let payload = serde_json::json!({ "agent": recorder_agent.clone() });
        let events = vec![
            SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
                kind: b"session_metadata".to_vec(),
                target_session_id: Some(b"persisted-acp-session".to_vec()),
                description: None,
                payload: Some(serde_json::to_vec(&payload).unwrap()),
                timestamp: 1_700_000_000_000,
            }),
            SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
        ];
        let mut persisted =
            legacy_internal_session_from_events(&tenant, "persisted-acp-session", &[]);
        persisted.session.agent = expected_agent.clone();
        persisted.session.status = SessionStatus::Queued;

        let reconciled = reconcile_internal_session_with_events(
            persisted,
            events.clone(),
            AgentConfigAuthority::Persisted,
        );

        assert_eq!(
            reconciled.session.agent,
            expected_agent,
            "recording metadata must not downgrade persisted agent configuration; {}",
            log_failure_hint(&log)
        );
        assert_eq!(reconciled.session.status, SessionStatus::Running);
        assert_eq!(reconciled.events, events);

        let placeholder =
            legacy_internal_session_from_events(&tenant, "legacy-placeholder-session", &[]);
        let recovered = reconcile_internal_session_with_events(
            placeholder,
            vec![SessionEvent::Orchestration(
                ah_rest_api_contract::types::SessionOrchestrationEvent {
                    kind: b"session_metadata".to_vec(),
                    target_session_id: Some(b"legacy-placeholder-session".to_vec()),
                    description: None,
                    payload: Some(
                        serde_json::to_vec(&serde_json::json!({ "agent": recorder_agent.clone() }))
                            .unwrap(),
                    ),
                    timestamp: 1_700_000_000_000,
                },
            )],
            AgentConfigAuthority::RecordingFallback,
        );
        assert_eq!(
            recovered.session.agent,
            recorder_agent,
            "legacy default placeholders must still recover agent metadata; {}",
            log_failure_hint(&log)
        );

        let mut explicit_default =
            legacy_internal_session_from_events(&tenant, "persisted-default-session", &[]);
        explicit_default.session.agent = default_session_agent();
        let preserved_default = reconcile_internal_session_with_events(
            explicit_default,
            vec![SessionEvent::Orchestration(
                ah_rest_api_contract::types::SessionOrchestrationEvent {
                    kind: b"session_metadata".to_vec(),
                    target_session_id: Some(b"persisted-default-session".to_vec()),
                    description: None,
                    payload: Some(
                        serde_json::to_vec(&serde_json::json!({ "agent": recorder_agent }))
                            .unwrap(),
                    ),
                    timestamp: 1_700_000_000_000,
                },
            )],
            AgentConfigAuthority::Persisted,
        );
        assert_eq!(
            preserved_default.session.agent,
            default_session_agent(),
            "an explicitly persisted default-valued choice must not be confused with a legacy missing config; {}",
            log_failure_hint(&log)
        );
        let serialized_default = serde_json::to_string(&default_session_agent()).unwrap();
        assert_eq!(
            agent_config_authority_from_persisted_value(
                Some(&serialized_default),
                "persisted-default-session",
            ),
            AgentConfigAuthority::Persisted,
            "valid persisted JSON must retain provenance even when it encodes the default choice; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            agent_config_authority_from_persisted_value(None, "legacy-null-session"),
            AgentConfigAuthority::RecordingFallback,
            "a legacy nullable config must recover runtime metadata; {}",
            log_failure_hint(&log)
        );
        let legacy_task_launch = serde_json::json!({
            "delivery": "branch",
            "notifications": false,
            "fleet": null,
            "labels": [],
        })
        .to_string();
        assert_eq!(
            agent_config_authority_from_persisted_value(
                Some(&legacy_task_launch),
                "legacy-task-launch-session",
            ),
            AgentConfigAuthority::RecordingFallback,
            "the exact historical task-launch shape must recover runtime metadata; {}",
            log_failure_hint(&log)
        );
        let malformed_lookalike = serde_json::json!({
            "delivery": "branch",
            "notifications": false,
            "fleet": null,
            "labels": [],
            "unexpected": "must not authorize fallback",
        })
        .to_string();
        assert_eq!(
            agent_config_authority_from_persisted_value(
                Some(&malformed_lookalike),
                "malformed-session",
            ),
            AgentConfigAuthority::Persisted,
            "a malformed persisted config must fail closed without adopting recorder metadata; {}",
            log_failure_hint(&log)
        );
    }

    /// Bug C regression (2026-05-30 platform security campaign):
    /// `legacy_internal_session_from_events` used to hardcode
    /// `workspace.mount_path = "/tmp/workspace"`, so every reviewer session
    /// in the campaign reported its workspace as `/tmp/workspace` regardless
    /// of the actual cwd. The launcher now puts `workspace_path` in the
    /// session_metadata payload, and the consumer reads it.
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_reflects_launcher_workspace_path() {
        let tenant = TenantContext::default();
        let agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let payload = serde_json::json!({
            "agent": agent,
            "workspace_path": "/home/me/.cache/ah/git-worktrees/ah_123_456_0_main",
        });
        let session = legacy_internal_session_from_events(
            &tenant,
            "reviewer-session",
            &[
                SessionEvent::Orchestration(
                    ah_rest_api_contract::types::SessionOrchestrationEvent {
                        kind: b"session_metadata".to_vec(),
                        target_session_id: Some(b"reviewer-session".to_vec()),
                        description: None,
                        payload: Some(serde_json::to_vec(&payload).unwrap()),
                        timestamp: 1_700_000_000,
                    },
                ),
                SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            ],
        )
        .session;

        assert_eq!(
            session.workspace.mount_path, "/home/me/.cache/ah/git-worktrees/ah_123_456_0_main",
            "session.workspace.mount_path must reflect the launcher's --cwd, not the /tmp/workspace placeholder"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_reflects_recorded_task_prompt() {
        let log = write_test_log(
            "legacy-session-metadata-task-prompt",
            "verifies session_metadata.task_prompt becomes Session.task.prompt for WebUI/session inspection\n",
        );
        let tenant = TenantContext::default();
        let payload = serde_json::json!({
            "task_prompt": "  ah review security-execution-boundaries reviewer  ",
        });
        let session = legacy_internal_session_from_events(
            &tenant,
            "reviewer-session",
            &[
                SessionEvent::Orchestration(
                    ah_rest_api_contract::types::SessionOrchestrationEvent {
                        kind: b"session_metadata".to_vec(),
                        target_session_id: Some(b"reviewer-session".to_vec()),
                        description: None,
                        payload: Some(serde_json::to_vec(&payload).unwrap()),
                        timestamp: 1_700_000_000,
                    },
                ),
                SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            ],
        )
        .session;

        assert_eq!(
            session.task.prompt,
            "ah review security-execution-boundaries reviewer",
            "session.task.prompt must reflect recorded task metadata; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_reflects_workspace_provider() {
        let log = write_test_log(
            "legacy-session-metadata-workspace-provider",
            "verifies session_metadata.workspace_provider becomes Session.workspace.snapshot_provider for WebUI/session inspection\n",
        );
        let tenant = TenantContext::default();
        let payload = serde_json::json!({
            "workspace_path": "/home/me/agent-harbor",
            "workspace_provider": "  remote-vm  ",
        });
        let session = legacy_internal_session_from_events(
            &tenant,
            "reviewer-session",
            &[
                SessionEvent::Orchestration(
                    ah_rest_api_contract::types::SessionOrchestrationEvent {
                        kind: b"session_metadata".to_vec(),
                        target_session_id: Some(b"reviewer-session".to_vec()),
                        description: None,
                        payload: Some(serde_json::to_vec(&payload).unwrap()),
                        timestamp: 1_700_000_000,
                    },
                ),
                SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            ],
        )
        .session;

        assert_eq!(
            session.workspace.snapshot_provider,
            "remote-vm",
            "session.workspace.snapshot_provider must reflect recorded provider metadata; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            session.workspace.mount_path,
            "/home/me/agent-harbor",
            "workspace path must still be preserved with provider metadata; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_recording_summary_uses_latest_status_and_metadata() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        let registry = crate::ahr_events::AhrEventWriterRegistry::new(
            recordings_dir.clone(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let payload = serde_json::json!({
            "agent": AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.4-mini".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            "workspace_path": "/tmp/live-review-workspace",
        });
        let metadata = SessionEvent::Orchestration(SessionOrchestrationEvent {
            kind: b"session_metadata".to_vec(),
            target_session_id: Some(b"legacy-live".to_vec()),
            description: None,
            payload: Some(serde_json::to_vec(&payload).expect("metadata payload")),
            timestamp: 1_700_000_000_000,
        });
        registry.write_event("legacy-live", &metadata, 0).expect("write metadata");
        registry
            .write_event(
                "legacy-live",
                &SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
                1,
            )
            .expect("write running");
        registry
            .write_event(
                "legacy-live",
                &SessionEvent::status(SessionStatus::Stopped, 1_700_000_002_000),
                2,
            )
            .expect("write stopped");
        registry.flush_session("legacy-live");

        let summary = legacy_recording_summary(&recordings_dir, "legacy-live")
            .expect("summary from legacy recording");
        assert_eq!(summary.status, Some(SessionStatus::Stopped));

        let session =
            legacy_internal_session_from_summary(&TenantContext::default(), "legacy-live", summary)
                .session;
        assert_eq!(session.status, SessionStatus::Stopped);
        assert_eq!(session.agent.agent.software, AgentSoftware::Codex);
        assert_eq!(session.agent.model, "gpt-5.4-mini");
        assert_eq!(session.workspace.mount_path, "/tmp/live-review-workspace");
        assert!(session.ended_at.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_recording_summary_treats_cancel_event_as_terminal() {
        let log_path = write_test_log(
            "legacy-recording-summary-cancel-event-terminal",
            "verifies AHR running->cancelled replay reconstructs a terminal session\n",
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        let registry = crate::ahr_events::AhrEventWriterRegistry::new(
            recordings_dir.clone(),
            ah_core::EventStoragePolicy::AhrOnly,
        );

        registry
            .write_event(
                "legacy-cancelled",
                &SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
                0,
            )
            .expect("write running");
        registry
            .write_event(
                "legacy-cancelled",
                &SessionEvent::status(SessionStatus::Cancelled, 1_700_000_002_000),
                1,
            )
            .expect("write cancelled");
        registry.flush_session("legacy-cancelled");

        let summary = legacy_recording_summary(&recordings_dir, "legacy-cancelled")
            .expect("summary from cancelled legacy recording");
        std::fs::write(&log_path, format!("summary={summary:#?}\n")).expect("write diagnostic log");
        assert_eq!(
            summary.status,
            Some(SessionStatus::Cancelled),
            "DELETE/cancel must append a durable terminal status before the DB row disappears; log={}",
            log_path.display()
        );

        let session = legacy_internal_session_from_summary(
            &TenantContext::default(),
            "legacy-cancelled",
            summary,
        )
        .session;
        assert_eq!(session.status, SessionStatus::Cancelled);
        assert!(
            session.ended_at.is_some(),
            "cancelled recording-backed sessions must not be reconstructed as still running; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_record_cmdline_matcher_requires_exact_session_id() {
        let log_path = write_test_log(
            "agent-record-cmdline-exact-session",
            "verifies process-liveness reconciliation only adopts exact ah agent record session ids\n",
        );
        let session_id = "live-session-123";
        let cmdline = [
            "/repo/target/debug/ah",
            "agent",
            "record",
            "--session-id",
            session_id,
            "--passthrough",
            "--",
            "codex",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        assert!(
            agent_record_cmdline_matches_session(&cmdline, session_id),
            "expected exact --session-id argv to match; {}",
            log_failure_hint(&log_path)
        );

        let equals_cmdline = [
            "/repo/target/debug/ah",
            "agent",
            "record",
            &format!("--session-id={session_id}"),
            "--passthrough",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        assert!(
            agent_record_cmdline_matches_session(&equals_cmdline, session_id),
            "expected --session-id=value argv to match; {}",
            log_failure_hint(&log_path)
        );

        assert!(
            !agent_record_cmdline_matches_session(&cmdline, "live-session-1234"),
            "prefix-like session ids must not match; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            !agent_record_cmdline_matches_session(
                &["ah", "agent", "status", "--session-id", session_id]
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
                session_id,
            ),
            "non-recorder agent commands must not match; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_record_session_id_parser_stops_at_child_separator() {
        let log_path = write_test_log(
            "agent-record-session-id-parser",
            "verifies live-recorder scans extract only recorder session ids\n",
        );
        let cmdline = [
            "/repo/target/debug/ah",
            "agent",
            "record",
            "--session-id",
            "live-session-123",
            "--",
            "target/debug/ah",
            "codex",
            "--session-id",
            "child-session-456",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();

        assert_eq!(
            agent_record_session_id_arg(&cmdline).as_deref(),
            Some("live-session-123"),
            "live-recorder scan must not adopt child command session ids; {}",
            log_failure_hint(&log_path)
        );

        let equals_cmdline = [
            "/repo/target/debug/ah",
            "agent",
            "record",
            "--session-id=equals-session",
            "--passthrough",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        assert_eq!(
            agent_record_session_id_arg(&equals_cmdline).as_deref(),
            Some("equals-session"),
            "equals-form --session-id must be parsed for live-recorder scans; {}",
            log_failure_hint(&log_path)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn linux_live_recorder_scan_ignores_non_ah_processes() {
        let log_path = write_test_log(
            "linux-live-recorder-scan-candidates",
            "verifies procfs command-line reads are limited to Agent Harbor CLI candidates\n",
        );
        let proc_root = tempfile::tempdir().expect("fake proc root");

        let write_process = |pid: u32, comm: &str, cmdline: &[u8]| {
            let process_dir = proc_root.path().join(pid.to_string());
            fs::create_dir_all(&process_dir).expect("create fake process directory");
            fs::write(process_dir.join("comm"), format!("{comm}\n"))
                .expect("write fake process comm");
            fs::write(process_dir.join("cmdline"), cmdline).expect("write fake process cmdline");
        };
        write_process(
            101,
            "sh",
            b"sh\0-c\0ah agent record --session-id unrelated-session\0",
        );
        write_process(
            202,
            "ah",
            b"/repo/target/debug/ah\0agent\0record\0--session-id\0live-session\0--\0codex\0",
        );
        write_process(303, "sleep", b"sleep\x00600\0");

        let processes = linux_process_cmdlines_from(proc_root.path());
        fs::write(&log_path, format!("processes={processes:#?}\n"))
            .expect("write proc scan diagnostic log");
        let session_ids = processes
            .iter()
            .filter_map(|(_, cmdline)| agent_record_session_id_arg(cmdline))
            .collect::<Vec<_>>();

        assert_eq!(
            processes.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(),
            vec![202],
            "non-ah processes must be rejected by comm before their cmdline is considered; {}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            session_ids,
            vec!["live-session"],
            "only the actual ah recorder session may be reported; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn live_recorder_reconciliation_promotes_terminal_session_to_running() {
        let log_path = write_test_log(
            "live-recorder-promotes-terminal-session",
            "verifies a live ah agent record process keeps REST session status running\n",
        );
        let tenant = TenantContext::default();
        let mut session = legacy_internal_session_from_events(
            &tenant,
            "live-session",
            &[SessionEvent::status(
                SessionStatus::Completed,
                1_700_000_002_000,
            )],
        )
        .session;
        assert_eq!(
            session.status,
            SessionStatus::Completed,
            "setup should start from a terminal reconstructed session; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            session.ended_at.is_some(),
            "setup should carry terminal ended_at; {}",
            log_failure_hint(&log_path)
        );

        reconcile_session_with_live_recorder_flag(&mut session, true, false);

        assert_eq!(
            session.status,
            SessionStatus::Running,
            "a live recorder process must override stale terminal status; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            session.ended_at.is_none(),
            "running sessions must clear stale ended_at; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_record_out_file_parser_ignores_child_args_after_separator() {
        let log_path = write_test_log(
            "agent-record-out-file-parser",
            "verifies live recorder AHR path discovery uses recorder args, not child args\n",
        );
        let session_id = "parser-session";
        let args = [
            "target/debug/ah",
            "agent",
            "record",
            "--session-id",
            session_id,
            "--passthrough",
            "--out-file",
            "/tmp/live.ahr",
            "--",
            "target/debug/ah",
            "codex",
            "--out-file",
            "/tmp/child.ahr",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();

        let out_file = agent_record_out_file_for_session(&args, session_id);

        assert_eq!(
            out_file.as_deref(),
            Some(FsPath::new("/tmp/live.ahr")),
            "recorder path discovery must stop at the child command separator; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            agent_record_out_file_for_session(&args, "parser-session-prefix").is_none(),
            "prefix-like session ids must not match active recorder cmdlines; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ahr_event_path_selection_prefers_live_recorder_out_file() {
        let log_path = write_test_log(
            "ahr-event-path-selection-live-precedence",
            "verifies live recorder output wins over stale configured same-id recordings\n",
        );
        let configured = tempfile::tempdir().expect("configured recordings dir");
        let live = tempfile::tempdir().expect("live recordings dir");
        let session_id = "same-session-id";
        let stale_events_path = crate::ahr_events::events_ahr_path(configured.path(), session_id);
        let live_out_file = live.path().join("same-session-id.ahr");

        let selected = select_ahr_events_path(
            Some(live_out_file.clone()),
            Some(configured.path()),
            session_id,
        );

        assert_eq!(
            selected.as_deref(),
            Some(live_out_file.as_path()),
            "a running `ah agent record --out-file` must not read stale events from {}; {}",
            stale_events_path.display(),
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_recording_scan_limit_bounds_paginated_lists() {
        let default_filters = FilterQuery::default();
        assert_eq!(legacy_recording_scan_limit(&default_filters), Some(200));

        let all_filter = FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        };
        assert_eq!(legacy_recording_scan_limit(&all_filter), None);

        let later_page = FilterQuery {
            page: Some(3),
            per_page: Some(25),
            ..FilterQuery::default()
        };
        assert_eq!(legacy_recording_scan_limit(&later_page), Some(300));

        let large_page = FilterQuery {
            page: Some(10),
            per_page: Some(500),
            ..FilterQuery::default()
        };
        assert_eq!(legacy_recording_scan_limit(&large_page), Some(1_000));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_recording_active_filter_ignores_stale_files() {
        let now = UNIX_EPOCH + Duration::from_secs(10 * 24 * 60 * 60);
        let status = |status: &str| FilterQuery {
            status: Some(status.to_string()),
            ..FilterQuery::default()
        };

        assert_eq!(
            legacy_recording_modified_since(&status("running"), now),
            Some(now - ACTIVE_LEGACY_RECORDING_SCAN_WINDOW)
        );
        assert_eq!(
            legacy_recording_modified_since(&status("completed"), now),
            None
        );
        assert_eq!(
            legacy_recording_modified_since(&FilterQuery::default(), now),
            None
        );
        assert!(active_legacy_recording_status_filter("running"));
        assert!(active_legacy_recording_status_filter("Queued"));
        assert!(!active_legacy_recording_status_filter("completed"));
    }

    /// When the session_metadata event is missing `workspace_path` (older
    /// sessions emitted before the Bug C fix), the constructor still falls
    /// back to the `/tmp/workspace` placeholder. Verifies backward compat.
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_metadata_falls_back_when_workspace_path_absent() {
        let tenant = TenantContext::default();
        let session = legacy_internal_session_from_events(
            &tenant,
            "legacy-session",
            &[SessionEvent::status(
                SessionStatus::Running,
                1_700_000_001_000,
            )],
        )
        .session;
        assert_eq!(session.workspace.mount_path, "/tmp/workspace");
    }

    /// Adaptive-Execution-Loops in-place regression: when the reconstructed
    /// `session_metadata` events do not carry a `workspace_path` (as emitted
    /// by the in-place ACP launcher), the DB `SessionRecord.workspace_path`
    /// fallback must be used so `ah session files/diff` resolves the real repo
    /// worktree instead of falling back to the `/tmp/workspace` placeholder
    /// (which yields a 404: "not a git worktree").
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_reconstruction_uses_db_workspace_path_fallback() {
        let tenant = TenantContext::default();
        let repo = "/home/me/agent-harbor";
        let session = legacy_internal_session_from_events_with_workspace(
            &tenant,
            "in-place-session",
            &[SessionEvent::status(
                SessionStatus::Running,
                1_700_000_001_000,
            )],
            Some(repo.to_string()),
        )
        .session;
        assert_eq!(
            session.workspace.mount_path, repo,
            "in-place reconstruction must use the persisted DB workspace_path, \
             not the /tmp/workspace placeholder"
        );
        assert_eq!(session.workspace.snapshot_provider, "in_place");
    }

    /// An explicit `workspace_path` in the `session_metadata` event always wins
    /// over the DB fallback (the event reflects the launcher's actual --cwd).
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_session_reconstruction_prefers_event_workspace_path_over_db_fallback() {
        let tenant = TenantContext::default();
        let event_path = "/home/me/.cache/ah/git-worktrees/ah_1_2_0_main";
        let payload = serde_json::json!({ "workspace_path": event_path });
        let session = legacy_internal_session_from_events_with_workspace(
            &tenant,
            "worktree-session",
            &[
                SessionEvent::Orchestration(
                    ah_rest_api_contract::types::SessionOrchestrationEvent {
                        kind: b"session_metadata".to_vec(),
                        target_session_id: Some(b"worktree-session".to_vec()),
                        description: None,
                        payload: Some(serde_json::to_vec(&payload).unwrap()),
                        timestamp: 1_700_000_000,
                    },
                ),
                SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            ],
            Some("/some/other/db/path".to_string()),
        )
        .session;
        assert_eq!(session.workspace.mount_path, event_path);
    }
}

pub(crate) type SessionSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

#[cfg(test)]
#[path = "session_events_lazy_tests.rs"]
mod session_events_lazy_tests;

/// Stream session events via SSE
pub async fn stream_session_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    extensions: axum::http::Extensions,
) -> ServerResult<Sse<SessionSseStream>> {
    tracing::info!(session_id = %session_id, "SSE: stream_session_events called");
    // LRC-AREQ1: a session this hub holds no row for, admitted by the
    // session scope middleware only because the caller's organization's
    // remote proxy announced its capture session: its usage records alone,
    // whatever row may have appeared since.
    // A shared view gets none of them (they name the serving accounts).
    if request_extensions_admit_proxy_usage_only(&extensions) {
        return match viewer_scope_redacts(&query) {
            RedactionPolicy::None => Ok(proxy_usage_only_sse(
                &state,
                &tenant_ctx,
                &session_id,
                &extensions,
            )),
            _ => Err(ServerError::SessionNotFound(session_id)),
        };
    }
    match require_tenant_session_row(&state, &tenant_ctx, &session_id).await {
        Ok(_) => {}
        // Self-Hosted-Fleet M15: a fleet session's status, from the daemon's
        // lifecycle index.
        Err(ServerError::SessionNotFound(missing)) => {
            return match fleet_session_of(&state, &session_id) {
                // FES-AREQ9 (the daemon federation issue, item 7): the
                // session's own stream from its server, with its ids, so a
                // follower resumes after the last id it read; the lifecycle
                // index's status when the server cannot be read now.
                Some((upstream, entry)) => {
                    let raw_query = (!query.is_empty()).then(|| {
                        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
                        for (key, value) in &query {
                            serializer.append_pair(key, value);
                        }
                        serializer.finish()
                    });
                    let last_event_id =
                        headers.get("last-event-id").and_then(|value| value.to_str().ok());
                    match upstream
                        .session_events(
                            &entry.server,
                            &entry.session_id,
                            raw_query.as_deref(),
                            last_event_id,
                        )
                        .await
                    {
                        Ok(frames) => Ok(crate::handlers::fleet_sessions::relayed_session_events(
                            frames,
                        )),
                        Err(error) => {
                            tracing::debug!(
                                server = %entry.server,
                                session_id = %entry.session_id,
                                error = ?error,
                                "serving a fleet session's events from the lifecycle index"
                            );
                            Ok(crate::handlers::fleet_sessions::fleet_session_events(
                                upstream, entry,
                            ))
                        }
                    }
                }
                // LRC-AREQ1: a session this hub holds no row for, which a
                // remote proxy of the caller's organization bound to the
                // caller, is served the proxy's usage records alone.
                None if usage_bound_to_caller(&state, &tenant_ctx, &extensions, &session_id) => Ok(
                    proxy_usage_only_sse(&state, &tenant_ctx, &session_id, &extensions),
                ),
                None => Err(ServerError::SessionNotFound(missing)),
            };
        }
        Err(error) => return Err(error),
    }

    let cursor = session_event_resume_cursor(&query, &headers)?;
    // Session-Sharing M4: a shared/grantee view (`?view=shared`) has its content
    // scrubbed by the redaction filter; the owner view (no param) is untouched.
    // Session-Sharing M6 forces this scope server-side for a capability-token
    // grantee via the `/s/<id>` permalink route (see `handlers::sharing`); here
    // the scope is still selected explicitly so the owner timeline and any
    // authenticated caller can exercise the redaction path directly.
    let policy = viewer_scope_redacts(&query);
    // The remote proxy's usage records ride the owner's stream; a shared view
    // gets none (they name the serving accounts).
    // ... and only when they are the session's launcher's: records a proxy
    // bound before the row existed, to anyone else, are not served on it.
    // They are pinned to the session's launcher on record: records of anyone
    // else (a binding made before the row existed) are never served on it,
    // not even on a stream opened before a rebinding. A session the store
    // reports but the database holds no launcher row for (a legacy
    // recording) is pinned to its bound owner, when that is the caller.
    let binding = state.proxy_usage.owner_of(tenant_ctx.org_id().as_str(), &session_id);
    let pinned =
        match session_launcher_in_org(&state, tenant_ctx.org_id().as_str(), &session_id).await? {
            Some(launcher) => Some(launcher),
            None => binding
                .as_ref()
                .filter(|_| usage_bound_to_caller(&state, &tenant_ctx, &extensions, &session_id))
                .map(|owner| owner.user_id.clone()),
        };
    let usage = match pinned {
        Some(pinned) if matches!(policy, RedactionPolicy::None) && cursor.keeps_usage() => {
            Some(ProxyUsageFrames {
                announced: binding.as_ref().is_some_and(|owner| owner.user_id == pinned),
                frames: proxy_usage_sse_frames(&state, &tenant_ctx, &session_id, pinned, false),
            })
        }
        _ => None,
    };
    build_session_event_sse(&state, &session_id, cursor, policy, usage).await
}

/// The remote proxy's usage records a session's owner stream merges
/// (LRC-AREQ1, [`build_session_event_sse`]).
pub(crate) struct ProxyUsageFrames {
    /// The records as SSE frames ([`proxy_usage_sse_frames`]).
    frames: SessionSseStream,
    /// Whether a remote proxy of the caller's organization had bound the
    /// session's usage records to an owner when the stream was opened.
    announced: bool,
}

/// The remote proxy's usage records of `session_id` for `tenant_ctx`
/// (`crate::proxy_usage`, LRC-AREQ1) as SSE `session` frames without an id,
/// so a client's `Last-Event-ID` keeps naming the timeline cursor: the
/// records are not part of the durable timeline, and a reconnecting client
/// gets the hub's backlog again (readers count each request once by its
/// request id).
///
/// The frames are `pinned` to one owner's records (`proxy_usage::ProxyUsageBus::stream`):
/// the bound owner's for a session with no row, the launcher's for a session
/// with one. With `end_on_unbind` they end when that owner's binding goes.
fn proxy_usage_sse_frames(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    pinned: Option<String>,
    end_on_unbind: bool,
) -> SessionSseStream {
    Box::pin(
        state
            .proxy_usage
            .stream_with_stored(
                crate::proxy_usage::stored_usage_pool(state),
                tenant_ctx.org_id().as_str(),
                session_id,
                pinned,
                end_on_unbind,
            )
            .map(|event| session_event_to_sse(event, RedactionPolicy::None)),
    )
}

/// The event stream of a session the hub knows only from its remote proxy's
/// usage records, for the user they are bound to: those records, live, with
/// keep-alives. It ends when that binding goes (the client reconnects and is
/// admitted afresh, or refused), so it never carries another owner's.
fn proxy_usage_only_sse(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    extensions: &axum::http::Extensions,
) -> Sse<SessionSseStream> {
    let user_id = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    Sse::new(proxy_usage_sse_frames(
        state, tenant_ctx, session_id, user_id, true,
    ))
    .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
}

/// Resolve the SSE cursor from the public contract's `from` query, the
/// legacy `after` query, then the standard reconnect header (an explicit
/// query cursor wins over a browser-provided header, including when
/// malformed, so callers never resume from an unexpected position), and the
/// `kinds` filter (HHP-M4, [`super::topic_event_stream`]). An unknown kind is
/// a 400 naming the valid ones.
pub(crate) fn session_event_resume_cursor(
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> ServerResult<super::topic_event_stream::StreamCursor> {
    super::topic_event_stream::parse_stream_cursor(
        query.get("from").map(String::as_str),
        query.get("after").map(String::as_str),
        headers.get("last-event-id").and_then(|value| value.to_str().ok()),
        query.get("kinds").map(String::as_str),
    )
    .map_err(ServerError::BadRequest)
}

/// Build the session-events SSE stream (history replay from the durable cursor
/// then the live tail, or an AHR recording tail after the session ends), with
/// content redaction applied when `redact` is set.
///
/// Extracted from [`stream_session_events`] so the Session-Sharing **M6**
/// permalink route (`/s/<session_id>`) can reuse the exact same M4 viewer
/// streaming path after a capability token forces the grantee's redacted scope.
/// The caller is responsible for authorization (tenant-session membership for
/// the owner path; capability-token resolution for the permalink path).
pub(crate) async fn build_session_event_sse(
    state: &AppState,
    session_id: &str,
    cursor: super::topic_event_stream::StreamCursor,
    redact: RedactionPolicy,
    usage: Option<ProxyUsageFrames>,
) -> ServerResult<Sse<SessionSseStream>> {
    // The remote proxy's usage records (LRC-AREQ1) ride the stream beside the
    // timeline. A stream that follows the session live ends when its timeline
    // does; one serving only a mirrored session's history keeps following the
    // usage records when a remote proxy announced the session.
    let follows_usage = usage.as_ref().is_some_and(|usage| usage.announced);
    let usage: SessionSseStream = match usage {
        Some(usage) => usage.frames,
        None => Box::pin(stream::pending()),
    };
    // The response is answered at once and the timeline is loaded inside it
    // (M2f; LLM-Request-Capture.md LRC-AREQ1, "Remote proxy"): its history
    // read can take long (a producer-numbered topic, and the legacy stream,
    // read the session's whole history), and the usage records and the
    // cache-warmth updates, which do not come from that history, flow while
    // it loads.
    //
    // HHP-M4: a session with a topic is served from it (ids on every frame,
    // the ring for recent history, one history read for the rest); the
    // legacy stream serves the rest, and a topic that turns out unable to
    // serve this follower.
    if let Some(topic) = state.session_store.follower_topic(session_id).await {
        let warmth = super::topic_event_stream::topic_warmth(&topic);
        let deliveries = prompt_delivery_sse_stream(state, session_id);
        let state = state.clone();
        let session_id = session_id.to_string();
        let timeline: LazyTimeline = Box::pin(async move {
            // `specs/Prevented-Halts-Metric.md` PHM-AREQ1: the follow also
            // publishes the session's prevented-halts level, which it takes
            // from the topic (`topic_event_stream::FollowHalts`), so a
            // follower resuming after a cursor reads no history for it
            // (HHP-M4: a reconnect is served from the ring).
            match super::topic_event_stream::follow_session_topic(
                &state,
                topic,
                cursor.clone(),
                redact,
            )
            .await
            {
                Some(frames) => (frames, TimelineEnd::Close),
                None => {
                    let live_receiver =
                        state.session_store.subscribe_session_events(&session_id).await;
                    legacy_session_timeline(
                        &state,
                        &session_id,
                        cursor,
                        redact,
                        live_receiver,
                        follows_usage,
                    )
                    .await
                }
            }
        });
        return Ok(sse_with_keep_alive(merge_lazy_timeline(
            timeline,
            Box::pin(stream::select(
                Box::pin(stream::select(warmth, deliveries)) as SessionSseStream,
                usage,
            )),
        )));
    }
    // IMPORTANT: Subscribe to the live broadcaster BEFORE fetching history.
    // This closes the race where events are broadcast after we fetch history
    // but before we subscribe — which would cause those events to be lost.
    // With subscribe-first, any events broadcast during the history fetch
    // are captured by the subscription.
    let live_receiver = state.session_store.subscribe_session_events(session_id).await;
    // The session's `cache_warmth` updates ride a live stream as their own
    // SSE event type (module `crate::cache_warmth`).
    let side: SessionSseStream = if live_receiver.is_some() {
        Box::pin(stream::select(
            Box::pin(stream::select(
                cache_warmth_sse_stream(state, session_id),
                prompt_delivery_sse_stream(state, session_id),
            )) as SessionSseStream,
            usage,
        ))
    } else {
        usage
    };
    let timeline: LazyTimeline = {
        let state = state.clone();
        let session_id = session_id.to_string();
        Box::pin(async move {
            legacy_session_timeline(
                &state,
                &session_id,
                cursor,
                redact,
                live_receiver,
                follows_usage,
            )
            .await
        })
    };
    Ok(sse_with_keep_alive(merge_lazy_timeline(timeline, side)))
}

/// How a merged session stream ends once its timeline has ([`merge_lazy_timeline`]).
pub(crate) enum TimelineEnd {
    /// The stream ends with the timeline.
    Close,
    /// The stream keeps following the usage records after the timeline ends
    /// (a mirrored session's history; LRC-AREQ1).
    FollowUsage,
}

/// A session's timeline, loaded when the stream is first polled.
pub(crate) type LazyTimeline =
    Pin<Box<dyn std::future::Future<Output = (SessionSseStream, TimelineEnd)> + Send>>;

/// The session stream: `side` (usage records, cache-warmth updates) from the
/// first poll, merged with `timeline` once it has loaded. The stream ends as
/// the timeline's [`TimelineEnd`] says.
pub(crate) fn merge_lazy_timeline(
    timeline: LazyTimeline,
    side: SessionSseStream,
) -> SessionSseStream {
    enum Item {
        Frame(Result<Event, Infallible>),
        End(TimelineEnd),
    }
    let timeline = stream::once(timeline).flat_map(|(frames, end)| {
        frames.map(Item::Frame).chain(stream::once(async move { Item::End(end) }))
    });
    Box::pin(
        stream::select(timeline, side.map(Item::Frame))
            .scan((), |(), item| {
                futures::future::ready(match item {
                    Item::Frame(frame) => Some(Some(frame)),
                    Item::End(TimelineEnd::Close) => None,
                    Item::End(TimelineEnd::FollowUsage) => Some(None),
                })
            })
            .filter_map(|item| async move { item }),
    )
}

fn sse_with_keep_alive(stream: SessionSseStream) -> Sse<SessionSseStream> {
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
}

/// The legacy session timeline (a session with no topic, or one its topic
/// cannot serve): the stored history, SQL and the session's AHR file, then
/// the live events (`live_receiver`, subscribed before the history read) or,
/// with no live broadcaster, the recording's tail. Usage records and
/// cache-warmth updates are merged by the caller.
async fn legacy_session_timeline(
    state: &AppState,
    session_id: &str,
    cursor: super::topic_event_stream::StreamCursor,
    redact: RedactionPolicy,
    live_receiver: Option<tokio::sync::broadcast::Receiver<SessionEvent>>,
    follows_usage: bool,
) -> (SessionSseStream, TimelineEnd) {
    let after = cursor.after.map_or(0, |id| usize::try_from(id.seq).unwrap_or(usize::MAX));
    let keep = cursor.clone();
    let keep_live = cursor.clone();
    // Fetch historical events from both SQL and the per-session AHR file.
    // Remote VM/devcontainer sessions keep status rows in SQL while native
    // agent activity is uploaded to AHR, so these sources are complementary.
    let LoadedSessionEvents {
        events: history,
        ahr_event_count,
        ahr_events_path,
        ..
    } = load_session_events_with_ahr(state, session_id, "session_event_sse").await;

    let session_id = session_id.to_string();
    let replay_filter = live_receiver.as_ref().map(|_| history_replay_filter(&history));
    let history_is_terminal = history_has_terminal_status(&history);

    // `specs/Prevented-Halts-Metric.md` PHM-AREQ1: the per-session
    // prevented-halts count is computed **once**, here in the daemon, by
    // `ah_analytics::SessionPreventedHalts` (which defers to
    // `PreventedHaltsDerivation` for the selection and the per-episode dedup),
    // and published on the session channel every surface already consumes.
    //
    // The session's stored history is folded first, so a surface that opens a
    // running or an already-recorded session is told the count instead of
    // starting at zero; each live event is then folded and a fresh publication
    // follows it whenever the count changed. The publication frames carry no
    // SSE id (as the `cache_warmth` frames do not): the count is derived
    // state, it is never appended to the durable timeline, and a client's
    // `Last-Event-ID` keeps naming the timeline cursor.
    let mut prevented_halts = ah_analytics::SessionPreventedHalts::new(session_id.clone());
    let prevented_halts_initial = prevented_halts.publish_history(&history);
    // Live timeline events continue the history's numbering, so every one
    // carries its ordinal as its id, the same the replay of the session gives
    // it (`specs/REST-Service/API.md`, "Late joiners"). An event suppressed
    // as already replayed takes no number; one the subscription does not
    // select still takes its number, as replay counts it.
    let mut next_cursor = history.len();

    let history_stream = stream::iter(history.into_iter().enumerate().filter_map(
        move |(idx, event)| {
            let cursor = idx + 1;
            (cursor > after && keep.keeps(&event))
                .then_some(session_event_to_sse_with_id(cursor, event, redact))
        },
    ))
    .chain(stream::once(async move {
        session_event_to_sse(prevented_halts_initial, redact)
    }));

    let (timeline, end): (SessionSseStream, TimelineEnd) = if let Some(receiver) = live_receiver {
        let mut replay_filter = replay_filter.unwrap_or_default();
        tracing::info!(
            session_id = %session_id,
            "SSE: subscribed successfully, sending historical + live events"
        );
        let live_stream = BroadcastStream::new(receiver).flat_map(move |result| {
            let frames = match result {
                Ok(event) => {
                    // The count is folded over every live event, including one
                    // suppressed as a history replay below: the fold's dedup
                    // (not the frame filter) is what keeps an episode counted
                    // once, and a suppressed event was already folded into
                    // `prevented_halts_initial`, so folding it again changes
                    // nothing.
                    let publication = prevented_halts.publish_after(&event);
                    let mut frames = Vec::new();
                    if consume_history_replay(&mut replay_filter, &event) {
                        tracing::debug!(
                            "SSE: suppressing live replay already sent in history: {:?}",
                            event
                        );
                    } else {
                        next_cursor += 1;
                        if next_cursor > after && keep_live.keeps(&event) {
                            tracing::debug!("SSE: broadcasting live event: {:?}", event);
                            frames.push(session_event_to_sse_with_id(next_cursor, event, redact));
                        }
                    }
                    // The publication is not gated by `keep_live`: it is derived state of
                    // the session, not one of the timeline events the subscription selects,
                    // and the history publication bypasses `keep` the same way. A client
                    // that filters the source events out still needs the count, or its
                    // indicator would freeze at whatever it last saw.
                    if let Some(publication) = publication {
                        frames.push(session_event_to_sse(publication, redact));
                    }
                    frames
                }
                Err(_) => Vec::new(),
            };
            stream::iter(frames)
        });
        (
            Box::pin(history_stream.chain(live_stream)),
            TimelineEnd::Close,
        )
    } else if !history_is_terminal {
        if let Some(ahr_events_path) = ahr_events_path {
            tracing::info!(
                session_id = %session_id,
                "SSE: no live broadcaster, tailing recording-backed AHR events"
            );
            let tail_stream = legacy_ahr_tail_stream_kept(
                ahr_events_path,
                session_id.clone(),
                ahr_event_count,
                redact,
                cursor.clone(),
                // The session's topic tells the tail when the store recorded
                // an event, so it need not wait for its poll (HHP-M4).
                state
                    .session_store
                    .active_sessions()
                    .and_then(|topics| topics.get(&session_id))
                    .map(|topic| topic.watch_recorded()),
            );
            (
                Box::pin(history_stream.chain(tail_stream)),
                TimelineEnd::Close,
            )
        } else {
            tracing::info!(
                session_id = %session_id,
                "SSE: no live broadcaster or recordings directory, serving historical events only"
            );
            // A running session this hub only mirrors (a direct session whose
            // events it has not been sent) may still have the remote proxy's
            // usage records (LRC-AREQ1): the owner's stream follows them when
            // a remote proxy announced the session. Any other such stream ends
            // with its history, as it always has: following a record that can
            // never come would hold the connection (and a graceful shutdown)
            // open for good.
            let end = if follows_usage {
                TimelineEnd::FollowUsage
            } else {
                TimelineEnd::Close
            };
            (Box::pin(history_stream), end)
        }
    } else {
        tracing::info!(
            session_id = %session_id,
            "SSE: no live broadcaster, serving historical events only"
        );
        (Box::pin(history_stream), TimelineEnd::Close)
    };
    (timeline, end)
}

/// The `cache_warmth` SSE frames of `session_id`: every later change of the
/// session's warmth estimate's state or deadline
/// ([`ah_rest_api_contract::SessionCacheWarmthEvent`]). Frames carry no id,
/// so a client's `Last-Event-ID` keeps naming the timeline cursor; the
/// estimate is derived state and is never replayed.
fn cache_warmth_sse_stream(state: &AppState, session_id: &str) -> SessionSseStream {
    let session_id = session_id.to_string();
    let updates = BroadcastStream::new(state.cache_warmth.subscribe());
    Box::pin(updates.filter_map(move |update| {
        let frame = match update {
            Ok(update) if update.session_id == session_id => match serde_json::to_string(&update) {
                Ok(payload) => Some(Ok(Event::default()
                    .event(ah_rest_api_contract::CACHE_WARMTH_SSE_EVENT)
                    .data(payload))),
                Err(error) => {
                    tracing::warn!(%error, "SSE: could not encode a cache_warmth update");
                    None
                }
            },
            // Another session's, or a lagged receiver's gap: the next read
            // of the session has the estimate.
            Ok(_) | Err(_) => None,
        };
        async move { frame }
    }))
}

/// The session's relayed prompts' outcomes, as their own SSE event type
/// ([`ah_rest_api_contract::PROMPT_DELIVERY_SSE_EVENT`]): what a direct
/// session's machine answered for a prompt this server answered `202
/// relayed` for. Like `cache_warmth` they carry no id and are never
/// replayed: a client that missed one retries the prompt under the same
/// operation id and is answered with the recorded answer.
pub(crate) fn prompt_delivery_sse_stream(state: &AppState, session_id: &str) -> SessionSseStream {
    let session_id = session_id.to_string();
    let deliveries = BroadcastStream::new(state.daemon_channels.subscribe_prompt_deliveries());
    Box::pin(deliveries.filter_map(move |published| {
        let frame = match published {
            Ok(published) if published.delivery.session_id == session_id => {
                match serde_json::to_string(&published.delivery) {
                    Ok(payload) => Some(Ok(Event::default()
                        .event(ah_rest_api_contract::PROMPT_DELIVERY_SSE_EVENT)
                        .data(payload))),
                    Err(error) => {
                        tracing::warn!(%error, "SSE: could not encode a prompt_delivery");
                        None
                    }
                }
            }
            Ok(_) | Err(_) => None,
        };
        async move { frame }
    }))
}

fn history_replay_filter(history: &[SessionEvent]) -> HashMap<Vec<u8>, usize> {
    let mut counts = HashMap::new();
    for event in history {
        let key = history_replay_key(event);
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

fn consume_history_replay(
    replay_filter: &mut HashMap<Vec<u8>, usize>,
    event: &SessionEvent,
) -> bool {
    let key = history_replay_key(event);
    if let Some(count) = replay_filter.get_mut(&key) {
        if *count > 0 {
            *count -= 1;
            if *count == 0 {
                replay_filter.remove(&key);
            }
            return true;
        }
    }
    false
}

fn history_replay_key(event: &SessionEvent) -> Vec<u8> {
    serde_json::to_vec(event).unwrap_or_default()
}

/// Stream PTY output for a session (backlog + live) via SSE.
///
/// API.md § "Stream Session PTY": "Streams PTY backlog followed by live
/// terminal output". The backlog has two sources: the in-memory one this server
/// keeps while it relays the session, which is bounded and starts wherever the
/// relay started (a daemon that restarted mid-session, a cap that evicted the
/// oldest frames), and the session's own `recording.ahr`, which has everything
/// the recorder has flushed. [`crate::pty_stream::PtyStream`] stitches them by
/// PTY byte offset.
///
/// A session that has ended has no live output: its recording is the whole
/// stream, and the stream ends after it instead of idling on keep-alives.
pub async fn stream_session_pty(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Sse<SessionSseStream>> {
    let session = match require_tenant_session(&state, &tenant_ctx, &session_id).await {
        Ok(session) => session,
        // Self-Hosted-Fleet M15: a fleet session's PTY stream, relayed from
        // its server with the session raised to its full stream (how the
        // terminal panel plays an ended fleet session).
        Err(ServerError::SessionNotFound(missing)) => {
            return match fleet_session_of(&state, &session_id) {
                Some((upstream, entry)) => {
                    crate::handlers::fleet_sessions::fleet_session_pty(upstream.as_ref(), &entry)
                }
                None => Err(ServerError::SessionNotFound(missing)),
            };
        }
        Err(error) => return Err(error),
    };
    let controller = state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("PTY streaming not available".into()))?;

    let recording = session_recording_path(&state, &session_id)?;

    let stream = crate::pty_stream::PtyStream::open(
        Arc::clone(controller),
        session_id,
        recording,
        session_has_ended(&session.session.status),
    )
    .await
    .map_err(|_| {
        ServerError::NotImplemented("PTY streaming not available for this session".into())
    })?;

    let combined: SessionSseStream = Box::pin(stream.into_frames().map(pty_to_sse));
    Ok(Sse::new(combined)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

/// Query parameters for the live-terminal WebSocket.
#[derive(Debug, Default, Deserialize)]
pub struct TerminalWsQuery {
    /// When set to a truthy value (`1`, `true`, `observer`, `readonly`), the
    /// connection is a **read-only observer**: it receives PTY output but any
    /// input frame it sends is dropped, never reaching the agent. Interactive
    /// input is otherwise gated by session ownership (the tenant must own the
    /// session, enforced by `require_tenant_session` before the upgrade).
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub observer: Option<String>,
    #[serde(default)]
    pub readonly: Option<String>,
    /// Fleet-Connect M10: `framing=binary` selects the follower protocol
    /// verbatim — length-prefixed SSZ frames as binary WebSocket messages,
    /// forwarded without inspection.
    ///
    /// Absent means the xterm.js JSON envelope, which is what the WebUI
    /// terminal panel has always spoken. The two cannot be merged: the JSON
    /// path deliberately renders only the frames a terminal draws, while the
    /// binary path must carry every frame including ones this build does not
    /// recognise.
    #[serde(default)]
    pub framing: Option<String>,
    /// Fleet-Connect M10: how much of the current screen to replay before the
    /// first live frame — `screen` (the default), a byte count, or `none`.
    /// Only the remote path forwards this; a local attachment's backlog comes
    /// from the recorder's own subscription.
    #[serde(default)]
    pub backlog: Option<String>,
    /// The attaching viewport, which participates in the smallest-viewport
    /// negotiation on the executor. Absent means "do not constrain the PTY",
    /// expressed as the conventional 80x24 rather than zero — a zero-sized
    /// viewport would win the negotiation and collapse the PTY for everyone.
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

impl TerminalWsQuery {
    /// Whether the client asked for the raw follower protocol.
    pub fn is_binary_framing(&self) -> bool {
        matches!(
            self.framing.as_deref(),
            Some("binary") | Some("passthrough")
        )
    }

    /// The attach mode as the executor names it.
    fn attach_mode(&self) -> &'static str {
        if self.is_observer() { "ro" } else { "rw" }
    }

    /// The viewport to advertise, defaulting to the conventional terminal size.
    pub(crate) fn viewport(&self) -> (u16, u16) {
        (
            self.cols.unwrap_or(80).max(1),
            self.rows.unwrap_or(24).max(1),
        )
    }

    pub(crate) fn is_observer(&self) -> bool {
        let truthy = |v: &Option<String>| {
            matches!(
                v.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
                Some("1") | Some("true") | Some("yes") | Some("observer") | Some("readonly")
            )
        };
        let mode_is_read_only = match self.mode.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
            None => false,
            // `auto` is resolved to one of the others before anything asks
            // (`resolve_auto_mode`); an unresolved one must not grant input.
            Some(mode) => !matches!(mode.as_str(), "" | "rw" | "readwrite" | "read-write"),
        };
        mode_is_read_only || truthy(&self.observer) || truthy(&self.readonly)
    }

    /// Whether the client asked for `mode=auto`: read-write if the caller may
    /// type, else read-only (API.md § "Attach Session Terminal").
    pub(crate) fn is_auto(&self) -> bool {
        self.mode
            .as_deref()
            .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("auto"))
    }

    /// Settle `mode=auto` to the mode it resolved to.
    pub(crate) fn settle_mode(&mut self, mode: ah_passthrough_protocol::attach::AttachMode) {
        use ah_passthrough_protocol::attach::AttachMode;
        self.mode = Some(
            match mode {
                AttachMode::ReadWrite => "rw",
                AttachMode::ReadOnly => "observer",
            }
            .to_string(),
        );
    }

    /// The backlog the client asked for, as far as the local path serves it:
    /// the screen snapshot unless it asked for none or for a byte count.
    fn wants_screen_snapshot(&self) -> bool {
        match self.backlog.as_deref().map(str::trim) {
            None | Some("") | Some("screen") => true,
            Some(_) => false,
        }
    }

    /// Whether a follower in `binary_framing` is painted from a screen
    /// snapshot. The JSON framing is by default ([`Self::wants_screen_snapshot`]).
    /// The binary framing is only when it names `backlog=screen`: its default
    /// stays the retained frames, which `ah session attach` writes to the
    /// user's own terminal, until Live-Upgrades LU-M3 settles how that
    /// terminal is repainted. A follower that draws into a terminal model of
    /// its own (`ah session view`) asks for the snapshot; given the retained
    /// frames instead, it starts drawing mid-stream, from a byte tail that
    /// assumes a screen, a cursor and modes it never saw.
    fn paints_from_screen_snapshot(&self, binary_framing: bool) -> bool {
        if binary_framing {
            self.backlog.as_deref().map(str::trim) == Some("screen")
        } else {
            self.wants_screen_snapshot()
        }
    }

    fn wants_no_backlog(&self) -> bool {
        self.backlog.as_deref().map(str::trim) == Some("none")
    }
}

/// The reason a `mode=auto` attachment of a caller without
/// `executor.attach_terminal` is read-only, shown by the terminal panel.
pub const AUTO_READ_ONLY_REASON: &str = "You can watch this session; typing into it requires the executor.attach_terminal \
     permission.";

/// Resolve `mode=auto` for a caller with `grants`: read-write when it may
/// type, else read-only, with the reason to show. A caller that may not even
/// watch is resolved to read-only too, and the ordinary gate then refuses it.
pub(crate) fn resolve_auto_mode(
    grants: &ah_passthrough_protocol::attach_authz::AttachGrants,
) -> (
    ah_passthrough_protocol::attach::AttachMode,
    Option<&'static str>,
) {
    use ah_passthrough_protocol::attach::AttachMode;
    if grants.attach_terminal {
        (AttachMode::ReadWrite, None)
    } else {
        (AttachMode::ReadOnly, Some(AUTO_READ_ONLY_REASON))
    }
}

/// Test hook for [`resolve_auto_mode`] composed with a membership role, the
/// composition the handler performs.
pub fn resolve_auto_mode_for_role_for_test(
    role: Option<&str>,
) -> (
    ah_passthrough_protocol::attach::AttachMode,
    Option<&'static str>,
) {
    resolve_auto_mode(&attach_grants_for_role_for_test(role))
}

/// The `hello` frame of the JSON framing: the mode the attachment was
/// granted, and why it is read-only when it is.
pub(crate) fn terminal_hello(read_only: bool, reason: Option<&str>) -> WsMessage {
    let mut hello = json!({ "type": "hello", "mode": if read_only { "ro" } else { "rw" } });
    if let Some(reason) = reason.filter(|_| read_only) {
        hello["reason"] = json!(reason);
    }
    WsMessage::Text(hello.to_string())
}

/// Send `hello` (JSON framing only) on a freshly upgraded socket; `false` when
/// the client is already gone.
pub(crate) async fn greet(socket: &mut WebSocket, hello: &Option<WsMessage>) -> bool {
    match hello {
        Some(hello) => socket.send(hello.clone()).await.is_ok(),
        None => true,
    }
}

/// `GET /api/v1/sessions/{id}/terminal` — the bidirectional live-terminal
/// WebSocket that backs the WebUI xterm.js panel (M8).
///
/// This is the single genuinely-new endpoint for M8. It is modelled on the
/// noVNC reverse-proxy relay ([`crate::handlers::novnc_proxy`]): after the
/// upgrade it runs two concurrent directions:
///
/// - **Outbound** (agent → browser): the existing [`TaskSocketHub`] backlog +
///   live PTY broadcast (via `TaskController::subscribe_pty`, the same source
///   the `/pty` SSE uses) is serialized to text JSON frames — `{"type":"pty",
///   "data":<base64>}` for [`TaskManagerMessage::PtyData`] and `{"type":
///   "resize","cols":c,"rows":r}` for [`TaskManagerMessage::PtyResize`] — so
///   the browser can `term.write()` bytes and size its grid. Backlog frames are
///   flushed first, then live frames follow, so a late viewer catches up.
/// - **Inbound** (browser → agent): keystrokes arrive as binary frames (raw
///   bytes) or `{"type":"input","data":<base64>}` text frames and are forwarded
///   via [`TaskController::inject_bytes`]; an explicit `{"type":"resize",...}`
///   forwards via [`TaskController::inject_resize`] (the opt-in "resize agent to
///   fit"). No new fan-out or persistence is introduced.
///
/// Authorization: `require_tenant_session` gates *access* (the tenant must own
/// the session) before the upgrade — an unauthorized tenant gets a REST error
/// and never opens the socket. A connection that opts into observer mode
/// (`?mode=observer`) is **output-only**: its input frames are dropped and
/// never reach the agent, supporting multiple concurrent viewers where only the
/// owner drives the terminal.
pub async fn stream_session_terminal(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<crate::middleware::tenant::AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(mut query): Query<TerminalWsQuery>,
    upgrade_activity: Option<Extension<crate::request_activity::UpgradeActivity>>,
    ws: WebSocketUpgrade,
) -> ServerResult<Response> {
    // The upgraded terminal socket is activity of the daemon hosting this
    // server for as long as it is open (`crate::request_activity`).
    let held = crate::request_activity::hold_upgraded(upgrade_activity);
    let auto = query.is_auto();
    let session = match require_tenant_session(&state, &tenant_ctx, &session_id).await {
        Ok(session) => session,
        // Self-Hosted-Fleet M15: a session of one of the daemon's connected
        // servers is attached through the daemon's connection to it, with the
        // catalog entry's credential; that server decides who may type.
        Err(ServerError::SessionNotFound(missing)) => {
            return match fleet_session_of(&state, &session_id) {
                Some((upstream, entry)) => {
                    // `auto` asks that server to type (explicit read-only
                    // flags still apply); see `fleet_terminal_response`.
                    if auto {
                        query.settle_mode(ah_passthrough_protocol::attach::AttachMode::ReadWrite);
                    }
                    crate::handlers::fleet_sessions::fleet_terminal_response(
                        upstream.as_ref(),
                        &entry,
                        &query,
                        auto,
                        ws,
                        held,
                    )
                    .await
                }
                None => Err(ServerError::SessionNotFound(missing)),
            };
        }
        Err(error) => return Err(error),
    };

    // `mode=auto` (the WebUI panel): type if this caller may, else watch. It
    // is settled here, before the gate, so everything after sees an ordinary
    // `rw` or `observer` request.
    let mut read_only_reason = None;
    if auto {
        let (mode, reason) = resolve_auto_mode(&attach_grants_for_role(principal.role.as_deref()));
        query.settle_mode(mode);
        read_only_reason = reason;
    }

    // Fleet-Connect M10: watching is not controlling.
    //
    // `require_tenant_session` answers "is this your session?"; this answers
    // "may you type into it?". They are different questions, and a build that
    // asked only the first would let anyone who can audit an agent also steer
    // it.
    gate_attach_permission(&state, &tenant_ctx, &principal, &session, &query).await?;

    let can_inject = !query.is_observer();
    let binary_framing = query.is_binary_framing();
    // The JSON framing opens with the granted mode (API.md § "Attach Session
    // Terminal"); the binary framing carries the follower protocol only.
    let hello = (!binary_framing).then(|| terminal_hello(!can_inject, read_only_reason));

    // Self-Hosted-Fleet M20: a direct session runs on the machine that
    // registered it, and is attached over that machine's reverse stream
    // (Auto-Daemonization.md § Daemon as local proxy, item 6).
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        let (cols, rows) = query.viewport();
        let request = ah_connectivity::control_messages::AttachSessionTerminal {
            session_id: session_id.clone(),
            execution_id: None,
            mode: query.attach_mode().to_string(),
            backlog: query.backlog.clone(),
            cols,
            rows,
            connection_epoch: None,
        };
        let attached = match state
            .daemon_channels
            .open_attach(
                tenant_ctx.org_id().as_str(),
                &direct.origin_device_id,
                &session_id,
                request,
            )
            .await
        {
            Ok(attached) => attached,
            Err(crate::daemon_channel::AttachRefusal::Refused(err)) => {
                return Ok(attach_refusal_response(&err));
            }
            Err(crate::daemon_channel::AttachRefusal::Channel(err)) => {
                return Ok(crate::handlers::direct_sessions::origin_unreachable_response(&err));
            }
        };
        let relay_session = session_id.clone();
        return Ok(ws.on_upgrade(move |mut socket| async move {
            let _held = held;
            if greet(&mut socket, &hello).await {
                relay_terminal_ws_direct(
                    socket,
                    attached,
                    &relay_session,
                    can_inject,
                    binary_framing,
                )
                .await;
            }
        }));
    }

    // Fleet-Connect M10: route BEFORE reaching for the local recorder.
    //
    // A session on an enrolled executor is attached over that executor's own
    // enrollment channel; only a server-resident session uses
    // `task_controller`. The order matters: asking the local controller first
    // would answer "terminal streaming not available for this session" for
    // every remote session, which is both wrong and indistinguishable from the
    // genuine local failure.
    match open_remote_attach(&state, &tenant_ctx, &session_id, &query).await {
        // A refusal is already a full response — a structured 404/409/503 that
        // the error enum cannot carry — so it is returned as-is.
        Err(refusal) => return Ok(refusal),
        Ok(None) => {}
        Ok(Some(attached)) => {
            let relay_session = session_id.clone();
            return Ok(ws.on_upgrade(move |mut socket| async move {
                let _held = held;
                if greet(&mut socket, &hello).await {
                    relay_terminal_ws_remote(
                        socket,
                        attached,
                        &relay_session,
                        can_inject,
                        binary_framing,
                    )
                    .await;
                }
            }));
        }
    }

    let controller = state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("terminal streaming not available".into()))?
        .clone();

    // The backlog. The JSON framing (the browser panel) is painted from a
    // screen snapshot unless it asked for none or for a byte count (which
    // only the remote path slices). The binary framing keeps the retained
    // frames unless it asks for `backlog=screen`
    // (`TerminalWsQuery::paints_from_screen_snapshot`).
    let not_available =
        |_| ServerError::NotImplemented("terminal streaming not available for this session".into());
    let resync = if query.paints_from_screen_snapshot(binary_framing) {
        Some(ScreenResync {
            recording: session_recording_path(&state, &session_id)?,
        })
    } else {
        None
    };
    let start = match &resync {
        Some(resync) => crate::terminal_snapshot::subscribe_screen(
            controller.as_ref(),
            &session_id,
            resync.recording.clone(),
        )
        .await
        .map_err(not_available)?,
        None => {
            let (backlog, receiver) =
                controller.subscribe_pty(&session_id).await.map_err(not_available)?;
            crate::terminal_snapshot::ScreenBacklog {
                backlog: if query.wants_no_backlog() {
                    Vec::new()
                } else {
                    backlog
                },
                painted: false,
                offset: None,
                skip: 0,
                receiver,
            }
        }
    };

    // Listed among the session's attachments for as long as the socket lives.
    let presence = state.session_presence.attach(
        &session_id,
        if can_inject {
            AttachmentRole::Driver
        } else {
            AttachmentRole::Viewer
        },
        false,
    );

    Ok(ws.on_upgrade(move |mut socket| async move {
        let _presence = presence;
        let _held = held;
        if !greet(&mut socket, &hello).await {
            return;
        }
        if binary_framing {
            relay_terminal_ws_binary(socket, controller, session_id, start, can_inject, resync)
                .await;
        } else {
            relay_terminal_ws(socket, controller, session_id, start, can_inject, resync).await;
        }
    }))
}

/// The session's `recording.ahr` on this server, if any — the source of what
/// precedes the in-memory backlog (`/pty`, the screen snapshot): one it holds
/// in its `recordings_dir`, or one its own session's recorder wrote
/// ([`crate::handlers::recording_rpc::session_recording_ahr`]).
fn session_recording_path(state: &AppState, session_id: &str) -> ServerResult<Option<PathBuf>> {
    crate::handlers::recording_rpc::session_recording_on(state, session_id)
}

/// How a follower painted from a screen snapshot that fell behind the live
/// stream is brought back: a fresh screen snapshot, painted over what it
/// shows, instead of a gap.
struct ScreenResync {
    recording: Option<PathBuf>,
}

/// Send a binary follower the frames it starts (or starts over) from. A
/// snapshot standing at a known PTY offset is preceded by a `BacklogFloor`
/// at that offset: the follower's terminal holds no output from before it,
/// so a viewer scrubbing to an older moment fetches it (`recording/seek`)
/// instead of looking for it in its own buffer. Returns `false` when the
/// client is gone.
async fn send_binary_start(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, WsMessage>,
    backlog: Vec<TaskManagerMessage>,
    painted: bool,
    offset: Option<u64>,
) -> bool {
    let floor = offset.filter(|_| painted).map(TaskManagerMessage::BacklogFloor);
    for msg in floor.into_iter().chain(backlog) {
        if ws_tx.send(WsMessage::Binary(framed_bytes(&msg))).await.is_err() {
            return false;
        }
    }
    true
}

/// Serialize a PTY frame to the text JSON envelope the xterm.js client consumes.
/// Returns `None` for frames the terminal panel does not render.
pub(crate) fn pty_to_ws_message(msg: &TaskManagerMessage) -> Option<WsMessage> {
    let payload = match msg {
        TaskManagerMessage::PtyData(bytes) => {
            json!({ "type": "pty", "encoding": "base64", "data": B64.encode(bytes) })
        }
        TaskManagerMessage::PtyResize((cols, rows)) => {
            json!({ "type": "resize", "cols": cols, "rows": rows })
        }
        TaskManagerMessage::CommandChunk(chunk) => {
            json!({
                "type": "pty",
                "encoding": "base64",
                "data": B64.encode(&chunk.data),
                "stream": if chunk.stream == 1 { "stderr" } else { "stdout" },
            })
        }
        TaskManagerMessage::PtyExit(code) => {
            json!({ "type": "exit", "code": code })
        }
        _ => return None,
    };
    Some(WsMessage::Text(payload.to_string()))
}

/// Fleet-Connect M10: the follower protocol, byte-pumped.
///
/// Every frame crosses as a binary WebSocket message carrying the same
/// length-prefixed SSZ bytes the recorder produced. Nothing here inspects a
/// frame body, and nothing filters by variant — which is the difference that
/// matters from [`relay_terminal_ws`], whose JSON envelope renders only the
/// frames a terminal draws and silently drops the rest.
///
/// That distinction is the whole point of this path. A future frame type must
/// reach a client that understands it without a server change, and a frame
/// this build has never heard of must arrive unaltered rather than vanish.
///
/// The one exception is the start of a follower that asked for
/// `backlog=screen` (`resync` is `Some`): it is painted from a screen
/// snapshot, preceded by a `BacklogFloor` at the PTY offset the snapshot
/// stands at when known, and output the snapshot already holds is not sent
/// again. Such a follower is repainted from a fresh snapshot, as the JSON one
/// is, when it lags or the recorder's stream moves, instead of drawing on
/// from a screen it never received.
async fn relay_terminal_ws_binary(
    socket: WebSocket,
    controller: Arc<dyn crate::dependencies::TaskController>,
    session_id: String,
    start: crate::terminal_snapshot::ScreenBacklog,
    can_inject: bool,
    resync: Option<ScreenResync>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let outbound_session = session_id.clone();
    let outbound_controller = Arc::clone(&controller);
    let outbound = async move {
        let crate::terminal_snapshot::ScreenBacklog {
            backlog,
            painted,
            offset,
            skip,
            mut receiver,
        } = start;
        // Backlog first, so the attaching terminal paints the current screen
        // rather than starting blank — as ordinary frames, not a special kind.
        if !send_binary_start(&mut ws_tx, backlog, painted, offset).await {
            return;
        }
        let mut resent = crate::task_socket::ResentFilter::new(skip);
        loop {
            let repaint_reason = match receiver.recv().await {
                Ok(TaskManagerMessage::BacklogFloor(_)) if resync.is_some() => "the stream moved",
                Ok(msg) => {
                    let Some(msg) = resent.admit(msg) else {
                        continue;
                    };
                    if ws_tx.send(WsMessage::Binary(framed_bytes(&msg))).await.is_err() {
                        return;
                    }
                    continue;
                }
                // Without a snapshot to repaint from, a lagging client misses
                // frames rather than stalling the broadcast for everyone else;
                // it keeps following from here.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) if resync.is_none() => {
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => "the follower lagged",
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(resync) = resync.as_ref() else {
                continue;
            };
            let Ok(painted) = crate::terminal_snapshot::subscribe_screen(
                outbound_controller.as_ref(),
                &outbound_session,
                resync.recording.clone(),
            )
            .await
            else {
                return;
            };
            tracing::debug!(
                session_id = %outbound_session,
                reason = repaint_reason,
                "repainting a binary terminal follower from a snapshot"
            );
            receiver = painted.receiver;
            resent = crate::task_socket::ResentFilter::new(painted.skip);
            if !send_binary_start(&mut ws_tx, painted.backlog, painted.painted, painted.offset)
                .await
            {
                return;
            }
        }
    };

    let inbound_session = session_id.clone();
    let inbound = async move {
        while let Some(Ok(message)) = ws_rx.next().await {
            let bytes = match message {
                WsMessage::Binary(bytes) => bytes,
                WsMessage::Close(_) => return,
                // The binary path ignores text: a client speaking JSON here
                // has the wrong framing, and guessing would corrupt the pipe.
                _ => continue,
            };
            let Some(msg) = decode_framed(&bytes) else {
                continue;
            };

            // Read-only is enforced here as well as at the edge, for the same
            // reason the executor enforces it again: a filter that exists in
            // only one place is one bypass away from being absent.
            match msg {
                TaskManagerMessage::InjectInput(input) => {
                    if !can_inject {
                        continue;
                    }
                    let _ = controller.inject_bytes(&inbound_session, &input).await;
                }
                // A resize describes the viewer's own window, so a read-only
                // attachment may send one: refusing would show it a truncated
                // screen while changing nothing for anyone else.
                TaskManagerMessage::PtyResize((cols, rows)) => {
                    let _ = controller.inject_resize(&inbound_session, cols, rows).await;
                }
                // Anything else is not input. It is forwarded nowhere rather
                // than guessed at — this direction carries exactly two things.
                _ => continue,
            }
        }
    };

    tokio::select! {
        _ = outbound => {}
        _ = inbound => {}
    }
}

/// Decide whether this principal may attach in the requested mode, and record
/// the decision either way.
///
/// The decision itself is [`ah_passthrough_protocol::attach_authz::decide`],
/// which is where the check ORDER lives — tenancy before permission, so a
/// cross-tenant probe is answered as a missing session rather than as a
/// forbidden one and cannot be used to enumerate ids. This function supplies
/// that decision with grants and then writes the evidence.
///
/// Every outcome appends a `policy_decision_log` row, allows included. A log
/// that recorded only denials would answer "who was refused" while leaving
/// "who attached to this agent, and when" unanswerable — which is the question
/// an incident actually starts from.
pub(crate) async fn gate_attach_permission(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &crate::middleware::tenant::AuthenticatedTenantPrincipal,
    session: &InternalSession,
    query: &TerminalWsQuery,
) -> ServerResult<()> {
    use ah_passthrough_protocol::attach::AttachMode;
    use ah_passthrough_protocol::attach_authz::{
        AttachDecision, AttachDenial, AttachGrants, AttachTarget, TargetExecutor,
    };

    let org_id = tenant_ctx.org_id().to_string();
    let session_id = session.session.id.as_str();
    let requested = if query.is_observer() {
        AttachMode::ReadOnly
    } else {
        AttachMode::ReadWrite
    };

    let grants: AttachGrants = attach_grants_for_role(principal.role.as_deref());

    // The session reached here through `require_tenant_session`, so it is this
    // tenant's and it is live as far as this server knows. Reachability is
    // settled later, by the route and presence check, because an executor can
    // go away between here and there.
    // A finished session has nothing to attach TO. Answering that as `409
    // no_live_execution` rather than "terminal streaming not available" is the
    // difference between "come back never" and "its recording is over there":
    // the id was right, the moment has passed.
    let target = AttachTarget {
        org_id: org_id.clone(),
        has_live_execution: !session_has_ended(&session.session.status),
        executor: Some(TargetExecutor {
            reachable: true,
            device_name: String::new(),
            last_seen_ms: None,
        }),
    };

    let decision = decide_attach(requested, &org_id, &target, &grants);

    let (allowed, outcome, detail) = match &decision {
        AttachDecision::Allow { .. } => (true, "allow", String::new()),
        AttachDecision::Deny(denial) => (
            false,
            denial_code(denial),
            format!("attach denied for session {session_id}"),
        ),
    };
    record_attach_decision(state, &org_id, principal, session_id, allowed, outcome).await;

    match decision {
        AttachDecision::Allow { .. } => Ok(()),
        // A cross-tenant probe must look exactly like a missing session, or the
        // refusal itself confirms the id exists.
        AttachDecision::Deny(AttachDenial::SessionNotFound) => {
            Err(ServerError::SessionNotFound(session_id.to_string()))
        }
        AttachDecision::Deny(AttachDenial::AttachForbidden { .. }) => Err(ServerError::Forbidden(
            "attaching read-write to a live terminal requires executor.attach_terminal; \
             attach with ?mode=observer to watch"
                .to_string(),
        )),
        AttachDecision::Deny(_) => Err(ServerError::Conflict(detail)),
    }
}

/// Whether a session has reached a state no terminal can be attached to.
///
/// `Pausing`/`Paused` are deliberately NOT terminal: a paused agent still has
/// a PTY, and attaching to watch a paused session is a normal thing to do.
fn session_has_ended(status: &ah_rest_api_contract::SessionStatus) -> bool {
    status.is_terminal()
}

/// Thin wrapper so the decision function has one call site in this file.
fn decide_attach(
    requested: ah_passthrough_protocol::attach::AttachMode,
    org_id: &str,
    target: &ah_passthrough_protocol::attach_authz::AttachTarget,
    grants: &ah_passthrough_protocol::attach_authz::AttachGrants,
) -> ah_passthrough_protocol::attach_authz::AttachDecision {
    ah_passthrough_protocol::attach_authz::decide(requested, org_id, target, grants)
}

/// A stable slug for the decision record.
fn denial_code(denial: &ah_passthrough_protocol::attach_authz::AttachDenial) -> &'static str {
    use ah_passthrough_protocol::attach_authz::AttachDenial;
    match denial {
        AttachDenial::SessionNotFound => "session_not_found",
        AttachDenial::AttachForbidden { .. } => "attach_forbidden",
        AttachDenial::NoLiveExecution => "no_live_execution",
        AttachDenial::ExecutorUnreachable { .. } => "executor_unreachable",
    }
}

/// Whether a role grants a permission.
///
/// An absent role grants nothing. A single-user deployment is assigned an
/// explicit owner role upstream, so "no role" here means an SDK or upstream
/// context that never established one — and such a context must not acquire
/// the ability to type into somebody's agent by default.
fn role_grants_permission(
    role: Option<&str>,
    permission: ah_platform_api::middleware::Permission,
) -> bool {
    role.is_some_and(|role| ah_platform_api::middleware::role_grants(role, permission))
}

/// Test hook: the grants a membership role carries for attachment.
///
/// Exposed because the property that matters is the COMPOSITION — role →
/// grants → decision — and a test that built its own `AttachGrants` would
/// assert its own copy of the matrix rather than the one the handler reads.
pub fn attach_grants_for_role_for_test(
    role: Option<&str>,
) -> ah_passthrough_protocol::attach_authz::AttachGrants {
    attach_grants_for_role(role)
}

/// The grants a membership role carries for attachment.
pub(crate) fn attach_grants_for_role(
    role: Option<&str>,
) -> ah_passthrough_protocol::attach_authz::AttachGrants {
    ah_passthrough_protocol::attach_authz::AttachGrants {
        read_logs: role_grants_permission(
            role,
            ah_platform_api::middleware::Permission::ReadSessionLogs,
        ),
        attach_terminal: role_grants_permission(
            role,
            ah_platform_api::middleware::Permission::AttachTerminal,
        ),
    }
}

/// Append the decision to `policy_decision_log`, best effort.
///
/// Best effort because refusing an otherwise-permitted attach because the
/// audit write failed would take the terminal away over a bookkeeping error;
/// the failure is logged loudly instead.
async fn record_attach_decision(
    state: &AppState,
    org_id: &str,
    principal: &crate::middleware::tenant::AuthenticatedTenantPrincipal,
    session_id: &str,
    allowed: bool,
    outcome: &str,
) {
    let actor_id_hash = match principal.user_id.as_deref() {
        Some(user_id) => ah_local_db::hash_actor(org_id, user_id),
        None => ah_local_db::hash_unauthenticated_actor(org_id),
    };
    // The policy only stamps the record; the attach decision above was made
    // without it. A failed read still records the decision, but under the
    // default policy's version and epoch, so say so rather than let the
    // stamp pass for the policy in force.
    let policy =
        match ah_local_db::OrgExecutorPolicyStore::new(&state.db).get_or_default(org_id).await {
            Ok(policy) => policy,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "failed to read the org executor policy; the attach decision is recorded under \
                     the default policy version and access epoch"
                );
                ah_local_db::OrgExecutorPolicy::defaults_for(org_id)
            }
        };

    let decision = ah_local_db::PolicyDecision {
        org_id: org_id.to_string(),
        decision_id: uuid::Uuid::new_v4().to_string(),
        request_id: String::new(),
        actor_id_hash,
        // The session, not a machine: an attach is a decision about which
        // agent's terminal was opened, and the executor it happens to be on
        // may change between attachments.
        executor_id: Some(session_id.to_string()),
        verb: ah_passthrough_protocol::attach_authz::VERB_ATTACH_TERMINAL.to_string(),
        decision: if allowed {
            ah_local_db::PolicyDecisionOutcome::Allow
        } else {
            ah_local_db::PolicyDecisionOutcome::Deny
        },
        reason_code: outcome.to_string(),
        policy_version: policy.policy_version,
        access_epoch: policy.access_epoch,
        trace_id: String::new(),
        decided_at: chrono::Utc::now().timestamp(),
        detail: None,
    };
    if let Err(error) = ah_local_db::PolicyDecisionLogStore::new(&state.db).append(&decision).await
    {
        tracing::warn!(error = %error, "failed to record an attach decision");
    }
}

/// Fleet-Connect M10: the largest frame we will buffer from an executor.
///
/// The length prefix is attacker-influenced in the sense that a desynced or
/// hostile executor controls it, and a 4-byte prefix can ask for 4 GiB. A PTY
/// frame is kilobytes; this bound is three orders of magnitude of headroom and
/// still refuses the pathological case instead of allocating it.
const MAX_REMOTE_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Resolve `session_id` to a remote executor and complete the attach handshake.
///
/// Returns `Ok(None)` when the session is server-resident, so the caller falls
/// through to the local recorder path. The handshake happens BEFORE the
/// WebSocket upgrade on purpose: a refusal has to reach the client as an HTTP
/// status, and after the upgrade the only thing left to say is a close frame,
/// which cannot carry `404 session_not_found` versus `409 no_live_execution`.
///
/// The `Err` arm is a ready-made [`Response`] rather than a [`ServerError`]
/// because the unreachable-executor refusal is a structured body naming the
/// machine and its last-seen time — see [`executor_unreachable_response`] —
/// which the error enum has no shape for.
async fn open_remote_attach(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    query: &TerminalWsQuery,
) -> Result<Option<ah_connectivity::attach_client::AttachedStream>, Response> {
    use crate::executor_routing::{ExecutorRoute, current_presence, ensure_executor_available};

    // The executor the request router routes the session to; else, for a
    // session placed on an enrolled executor (hosted placement, and placement
    // on a single-user hub's daemon-enrolled executors, Self-Hosted-Fleet M4),
    // the executor its placement assigned it to, which knows the session by
    // the same id (Self-Hosted-Fleet M14: the enrollment daemon serves the
    // attach stream on its fleet connection).
    let (executor_id, executor_session_id) =
        match route_verified_session(state, tenant_ctx, session_id).await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => (executor_id, executor_session_id),
            Some(_) => return Ok(None),
            None => match placed_executor_id(state, tenant_ctx, session_id).await {
                Some(executor_id) => (executor_id, session_id.to_string()),
                None => return Ok(None),
            },
        };

    // Same activation-then-presence gate the pull-RPC handlers use, so an
    // executor that is enrolled but asleep is woken rather than reported
    // unreachable. Attaching is the most latency-visible thing a user does;
    // diverging here would make the terminal the one surface that cannot
    // start a dormant machine.
    // This org's executor: another organization's executor connected under the
    // same id is never attached to.
    let scope = crate::executor_presence::PresenceScope::for_request(
        state.config.deployment_mode,
        tenant_ctx.org_id().as_str(),
    );
    let presence = current_presence(state.executor_presence.as_ref(), &executor_id, &scope).await;
    let live = matches!(
        presence,
        Some(
            crate::executor_presence::ExecutorPresence::Available
                | crate::executor_presence::ExecutorPresence::Degraded
        )
    );
    if !live {
        if let Err(tag) = ensure_executor_available(
            state.executor_presence.as_ref(),
            state.executor_activator.as_ref(),
            &executor_id,
            &scope,
            state.executor_activation_wait,
        )
        .await
        {
            return Err(executor_unreachable_response(&executor_id, tag));
        }
    }

    let Some((connection, _)) = state.executor_presence.connection_in(&executor_id, &scope).await
    else {
        // Registered but with no live connection: the peer went away between
        // the presence check and here, which is the same situation as `Lost`
        // from the caller's point of view and is reported as such.
        return Err(executor_unreachable_response(&executor_id, "lost"));
    };

    let (cols, rows) = query.viewport();
    let request = ah_connectivity::control_messages::AttachSessionTerminal {
        session_id: executor_session_id,
        execution_id: None,
        mode: query.attach_mode().to_string(),
        backlog: query.backlog.clone(),
        cols,
        rows,
        connection_epoch: None,
    };

    match ah_connectivity::attach_client::open_attach_stream(&connection, request).await {
        Ok(Ok(attached)) => Ok(Some(attached)),
        Ok(Err(err)) => Err(attach_refusal_response(&err)),
        // The transport failed after presence said the executor was live. That
        // is a reachability problem, not a missing session, and it names the
        // machine so the user knows which one to look at.
        Err(_) => Err(executor_unreachable_response(&executor_id, "lost")),
    }
}

/// Split one whole length-prefixed frame off the front of `carried`.
///
/// Only the 4-byte prefix is read; the body crosses untouched. This is what
/// makes one WebSocket message carry exactly one frame, so a client needs the
/// same reassembly for a remote session as for a local one.
pub(crate) fn take_leading_frame(carried: &mut Vec<u8>) -> Option<Vec<u8>> {
    if carried.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(carried[0..4].try_into().ok()?) as usize;
    if len > MAX_REMOTE_FRAME_BYTES {
        // A length this large means the stream is desynchronized; forwarding
        // from here would hand the client garbage framed as a frame.
        carried.clear();
        return None;
    }
    if carried.len() < 4 + len {
        return None;
    }
    Some(carried.drain(..4 + len).collect())
}

/// Translate an executor's [`AttachErr`] into the status the client expects.
///
/// The codes are not interchangeable: "there is no such session" and "the
/// session exists but nothing is running in it" lead to different next steps,
/// and an attach UI that showed one for the other would send the user looking
/// for a typo that is not there.
fn attach_refusal_response(err: &ah_connectivity::control_messages::AttachErr) -> Response {
    let (status, code) = match err.code.as_str() {
        "session_not_found" => (StatusCode::NOT_FOUND, "session_not_found"),
        "no_live_execution" => (StatusCode::CONFLICT, "no_live_execution"),
        "already_terminal" => (StatusCode::CONFLICT, "already_terminal"),
        "attach_forbidden" => (StatusCode::FORBIDDEN, "attach_forbidden"),
        // An unrecognized refusal is still a refusal. Reporting it as a 409
        // with the executor's own code preserves the information rather than
        // flattening it into a 500 that blames this server.
        _ => (StatusCode::CONFLICT, err.code.as_str()),
    };
    let mut body = json!({ "code": code });
    if let Some(message) = &err.message {
        body["message"] = json!(message);
    }
    (status, axum::Json(body)).into_response()
}

/// Fleet-Connect M10: pump an attached WebSocket to an executor's QUIC stream.
///
/// Both directions carry the follower protocol's own bytes. Nothing here
/// decodes a frame body, and nothing filters by variant — the only thing read
/// is the 4-byte length prefix, and only so that each WebSocket message
/// carries exactly one whole frame.
///
/// That re-chunking is what makes local and remote attachment the same thing
/// to a client. [`relay_terminal_ws_binary`] sends one frame per message
/// because it starts from decoded frames; a QUIC stream is a byte stream that
/// would otherwise split and coalesce frames arbitrarily, and a client would
/// need two different reassembly disciplines depending on where the session
/// happens to live — which is exactly the divergence this endpoint exists to
/// prevent.
async fn relay_terminal_ws_remote(
    socket: WebSocket,
    attached: ah_connectivity::attach_client::AttachedStream,
    session_id: &str,
    can_inject: bool,
    binary: bool,
) {
    let ah_connectivity::attach_client::AttachedStream {
        mut send,
        mut recv,
        ok: _,
        leading,
    } = attached;
    let (mut ws_tx, mut ws_rx) = socket.split();
    // This connection is one of the session's viewers here (TSIZE-AREQ6).
    let (viewer, mut resize_orders) =
        crate::terminal_viewers::shared().join(session_id, can_inject);
    let down_viewer = Arc::clone(&viewer);

    let downstream = async move {
        // Session bytes that shared a read with the handshake answer come
        // first: they ARE the front of the stream, and skipping them would
        // silently clip the first backlog frame.
        let mut carried = leading;
        loop {
            while let Some(frame) = take_leading_frame(&mut carried) {
                if let Some(grid) = frame_grid(&frame) {
                    down_viewer.observe_grid(grid);
                }
                let Some(message) = downstream_message(frame, binary) else {
                    continue;
                };
                if ws_tx.send(message).await.is_err() {
                    return;
                }
            }
            let mut chunk = vec![0u8; 8192];
            match recv.read(&mut chunk).await {
                Ok(Some(0)) | Ok(None) | Err(_) => return,
                Ok(Some(n)) => carried.extend_from_slice(&chunk[..n]),
            }
        }
    };

    let upstream = async move {
        loop {
            let bytes = tokio::select! {
                message = ws_rx.next() => {
                    let Some(Ok(message)) = message else { break };
                    if let Some(report) = viewer_report(&message, can_inject) {
                        viewer.report(report);
                        continue;
                    }
                    // Read-only is enforced here, at the executor, and at the
                    // edge: a read-only viewer has nothing to say that the
                    // session needs to hear. A message of the other framing is
                    // skipped, as guessing would corrupt the stream for every
                    // frame after it.
                    match upstream_step(message, can_inject, binary) {
                        UpstreamStep::Close => break,
                        UpstreamStep::Skip => continue,
                        UpstreamStep::Write(bytes) => bytes,
                    }
                }
                Some(grid) = resize_orders.recv() => {
                    TaskManagerMessage::PtyResize(grid).to_length_prefixed_bytes()
                }
            };
            if send.write_all(&bytes).await.is_err() {
                break;
            }
        }
        // Tell the executor the follower is gone, so it can drop the
        // attachment and recompute the PTY size for whoever is left.
        let _ = send.finish();
    };

    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
    }
}

/// Self-Hosted-Fleet M20: pump an attached WebSocket to a direct session's
/// attachment on the daemon that runs it.
///
/// Downstream is the daemon's streamed answer, re-chunked so each WebSocket
/// message carries one whole frame exactly as [`relay_terminal_ws_remote`]
/// does; upstream goes down the daemon's reverse stream. Read-only is enforced
/// here and again on the daemon.
async fn relay_terminal_ws_direct(
    socket: WebSocket,
    attached: crate::daemon_channel::DirectAttachment,
    session_id: &str,
    can_inject: bool,
    binary: bool,
) {
    let crate::daemon_channel::DirectAttachment {
        ok: _,
        leading,
        mut body,
        done,
        input,
    } = attached;
    let (mut ws_tx, mut ws_rx) = socket.split();
    // This connection is one of the session's viewers here (TSIZE-AREQ6).
    let (viewer, mut resize_orders) =
        crate::terminal_viewers::shared().join(session_id, can_inject);
    let down_viewer = Arc::clone(&viewer);

    let downstream = async move {
        let mut carried = leading;
        loop {
            while let Some(frame) = take_leading_frame(&mut carried) {
                if let Some(grid) = frame_grid(&frame) {
                    down_viewer.observe_grid(grid);
                }
                let Some(message) = downstream_message(frame, binary) else {
                    continue;
                };
                if ws_tx.send(message).await.is_err() {
                    return;
                }
            }
            match body.next().await {
                Some(Ok(chunk)) => carried.extend_from_slice(&chunk),
                Some(Err(_)) | None => {
                    let _ = ws_tx.send(WsMessage::Close(None)).await;
                    return;
                }
            }
        }
    };

    let upstream = async move {
        loop {
            let bytes = tokio::select! {
                message = ws_rx.next() => {
                    let Some(Ok(message)) = message else { break };
                    if let Some(report) = viewer_report(&message, can_inject) {
                        viewer.report(report);
                        continue;
                    }
                    match upstream_step(message, can_inject, binary) {
                        UpstreamStep::Close => break,
                        UpstreamStep::Skip => continue,
                        UpstreamStep::Write(bytes) => bytes,
                    }
                }
                Some(grid) = resize_orders.recv() => {
                    TaskManagerMessage::PtyResize(grid).to_length_prefixed_bytes()
                }
            };
            if !input.send(&bytes) {
                break;
            }
        }
        // Dropping `input` tells the daemon the client went away.
        drop(input);
    };

    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
    }
    // Ends the daemon's POST.
    let _ = done.send(());
}

/// One follower frame (length-prefixed) as the WebSocket message of the
/// client's framing: the frame itself for `framing=binary`, else its JSON
/// envelope, or nothing for a frame the JSON envelope does not render. Shared
/// by every relay that pumps a session socket's frames, so a session reached
/// on another machine reads exactly like a local one in the browser.
pub(crate) fn downstream_message(frame: Vec<u8>, binary: bool) -> Option<WsMessage> {
    if binary {
        Some(WsMessage::Binary(frame))
    } else {
        decode_framed(&frame).as_ref().and_then(pty_to_ws_message)
    }
}

/// The viewer report a client message carries, if it is one: read-only
/// viewers report too (they count when no writer is active).
pub(crate) fn viewer_report(
    message: &WsMessage,
    writable: bool,
) -> Option<ah_recorder::viewer_grid::ViewerReport> {
    let WsMessage::Text(text) = message else {
        return None;
    };
    match parse_terminal_ws_text(text) {
        Some(TerminalWsInput::Viewer { cols, rows, active }) => {
            Some(ah_recorder::viewer_grid::ViewerReport {
                grid: (cols, rows),
                writable,
                active,
            })
        }
        _ => None,
    }
}

/// The grid a session-socket frame announces, if it is a `PtyResize`.
///
/// Every relayed frame passes here, so only a frame short enough to be a
/// resize (a length prefix, a variant selector and two `u16`s) is decoded;
/// output frames are never parsed for it.
pub(crate) fn frame_grid(frame: &[u8]) -> Option<(u16, u16)> {
    const RESIZE_FRAME_MAX: usize = 16;
    if frame.len() > RESIZE_FRAME_MAX {
        return None;
    }
    match decode_framed(frame) {
        Some(TaskManagerMessage::PtyResize(grid)) => Some(grid),
        _ => None,
    }
}

/// What a relay to a session socket does with one WebSocket message from the
/// client.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpstreamStep {
    /// The client closed the socket: end the relay.
    Close,
    /// Nothing reaches the session.
    Skip,
    /// Write these session-socket bytes (one length-prefixed frame).
    Write(Vec<u8>),
}

/// Decide what one client message sends up a session socket.
///
/// A read-only viewer sends nothing at all. With `binary` framing a binary
/// message is a whole frame, passed on; otherwise a text message is the JSON
/// envelope (`input`, `resize`). A message of the other framing is skipped:
/// guessing would corrupt the stream.
pub(crate) fn upstream_step(message: WsMessage, can_inject: bool, binary: bool) -> UpstreamStep {
    match message {
        WsMessage::Close(_) => UpstreamStep::Close,
        _ if !can_inject => UpstreamStep::Skip,
        WsMessage::Binary(bytes) if binary => UpstreamStep::Write(bytes),
        WsMessage::Text(text) if !binary => match parse_terminal_ws_text(&text) {
            Some(TerminalWsInput::Input(bytes)) => UpstreamStep::Write(
                TaskManagerMessage::InjectInput(bytes).to_length_prefixed_bytes(),
            ),
            Some(TerminalWsInput::Resize { cols, rows }) => UpstreamStep::Write(
                TaskManagerMessage::PtyResize((cols, rows)).to_length_prefixed_bytes(),
            ),
            // A viewer report is this server's to count (`viewer_report`).
            Some(TerminalWsInput::Viewer { .. }) | None => UpstreamStep::Skip,
        },
        _ => UpstreamStep::Skip,
    }
}

/// Test hook for [`pty_to_sse`].
///
/// Exposed so a test can assert the SSE envelope directly. The alternative —
/// standing up a server and reading the stream — would assert the same shape
/// through three more layers, any of which could mask a change to this one.
pub fn pty_to_sse_for_test(
    msg: TaskManagerMessage,
) -> Result<axum::response::sse::Event, std::convert::Infallible> {
    pty_to_sse(msg)
}

/// Test hook for [`framed_bytes`].
///
/// Exposed because the property under test is about the WIRE bytes, and a test
/// that re-implemented the framing would be asserting its own copy rather than
/// the server's.
pub fn framed_bytes_for_test(msg: &TaskManagerMessage) -> Vec<u8> {
    framed_bytes(msg)
}

/// Test hook for [`decode_framed`].
pub fn decode_framed_for_test(bytes: &[u8]) -> Option<TaskManagerMessage> {
    decode_framed(bytes)
}

/// The length-prefixed SSZ bytes for one frame, exactly as the socket carries.
pub(crate) fn framed_bytes(msg: &TaskManagerMessage) -> Vec<u8> {
    use ssz::Encode;
    let body = msg.as_ssz_bytes();
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
    framed.extend_from_slice(&body);
    framed
}

/// Decode one length-prefixed frame, or `None` when it is malformed.
pub(crate) fn decode_framed(bytes: &[u8]) -> Option<TaskManagerMessage> {
    use ssz::Decode;
    if bytes.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(bytes[0..4].try_into().ok()?) as usize;
    let body = bytes.get(4..4 + len)?;
    TaskManagerMessage::from_ssz_bytes(body).ok()
}

/// Bridge a browser terminal WebSocket to the session's PTY: backlog + live
/// output outbound, keystrokes/resize inbound. `can_inject` gates the input
/// direction so observers are output-only.
async fn relay_terminal_ws(
    socket: WebSocket,
    controller: Arc<dyn crate::dependencies::TaskController>,
    session_id: String,
    start: crate::terminal_snapshot::ScreenBacklog,
    can_inject: bool,
    resync: Option<ScreenResync>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    // This connection is one of the session's viewers (TSIZE-AREQ2..6).
    let (viewer, mut resize_orders) =
        crate::terminal_viewers::shared().join(&session_id, can_inject);
    let outbound_viewer = Arc::clone(&viewer);

    // Outbound: the backlog (a snapshot, or the retained frames), then the
    // live broadcast.
    let outbound_session = session_id.clone();
    let outbound_controller = Arc::clone(&controller);
    let outbound = async move {
        let crate::terminal_snapshot::ScreenBacklog {
            backlog,
            painted,
            offset,
            skip,
            mut receiver,
        } = start;
        observe_backlog_grid(&outbound_viewer, &backlog);
        if !send_terminal_start(&mut ws_tx, backlog, painted, offset, false).await {
            return;
        }
        let mut resent = crate::task_socket::ResentFilter::new(skip);
        loop {
            let repaint_reason = match receiver.recv().await {
                // A recorder that reconnected resends output, or skipped some;
                // either way a terminal that drew on from here would draw a
                // duplicate or a hole. With a snapshot to hand, repaint.
                Ok(TaskManagerMessage::BacklogFloor(_)) if resync.is_some() => "the stream moved",
                Ok(msg) => {
                    let Some(msg) = resent.admit(msg) else {
                        continue;
                    };
                    if let TaskManagerMessage::PtyResize(grid) = &msg {
                        outbound_viewer.observe_grid(*grid);
                    }
                    if let Some(frame) = pty_to_ws_message(&msg) {
                        if ws_tx.send(frame).await.is_err() {
                            return;
                        }
                    }
                    continue;
                }
                // The frames skipped are gone; repaint instead of going on
                // from a screen the terminal never received.
                Err(RecvError::Lagged(skipped)) => {
                    if resync.is_none() {
                        warn!(
                            session_id = %outbound_session,
                            skipped,
                            "Terminal WS subscriber lagged; continuing"
                        );
                        continue;
                    }
                    "the follower lagged"
                }
                Err(RecvError::Closed) => return,
            };
            let Some(resync) = resync.as_ref() else {
                continue;
            };
            let Ok(painted) = crate::terminal_snapshot::subscribe_screen(
                outbound_controller.as_ref(),
                &outbound_session,
                resync.recording.clone(),
            )
            .await
            else {
                return;
            };
            tracing::debug!(
                session_id = %outbound_session,
                reason = repaint_reason,
                "repainting a terminal follower from a snapshot"
            );
            receiver = painted.receiver;
            resent = crate::task_socket::ResentFilter::new(painted.skip);
            observe_backlog_grid(&outbound_viewer, &painted.backlog);
            if !send_terminal_start(
                &mut ws_tx,
                painted.backlog,
                painted.painted,
                painted.offset,
                true,
            )
            .await
            {
                return;
            }
        }
    };

    // Inbound: forward keystrokes/resize (only when authorized to inject).
    let inbound_controller = Arc::clone(&controller);
    let inbound_session = session_id.clone();
    let inbound = async move {
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                WsMessage::Binary(bytes) => {
                    if can_inject && !bytes.is_empty() {
                        let _ = inbound_controller.inject_bytes(&inbound_session, &bytes).await;
                    }
                }
                WsMessage::Text(text) => {
                    handle_terminal_ws_text(
                        inbound_controller.as_ref(),
                        &inbound_session,
                        &text,
                        can_inject,
                        &viewer,
                    )
                    .await;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
    };

    // The grid the session's viewers settled on, applied through this
    // connection when it is the one asked to.
    let resizer_controller = Arc::clone(&controller);
    let resizer_session = session_id.clone();
    let resizer = async move {
        while let Some((cols, rows)) = resize_orders.recv().await {
            let _ = resizer_controller.inject_resize(&resizer_session, cols, rows).await;
        }
        std::future::pending::<()>().await;
    };

    tokio::select! {
        _ = outbound => {}
        _ = inbound => {}
        _ = resizer => {}
    }
}

/// Tell `viewer` the last grid a backlog announces.
fn observe_backlog_grid(
    viewer: &crate::terminal_viewers::ViewerHandle,
    backlog: &[TaskManagerMessage],
) {
    if let Some(grid) = backlog.iter().rev().find_map(|msg| match msg {
        TaskManagerMessage::PtyResize(grid) => Some(*grid),
        _ => None,
    }) {
        viewer.observe_grid(grid);
    }
}

/// Send a JSON follower the frames it starts (or starts over) from.
///
/// A snapshot's `PtyData` is marked `"snapshot": true`, with the PTY offset
/// the snapshot stands at when known, so the panel can rebase what it knows
/// about PTY offsets (the executor's link spans are anchored by them) instead
/// of counting the snapshot's bytes as output. A repaint (`reset_first`)
/// that is not a snapshot is preceded by a terminal reset, so the retained
/// frames are not drawn over what the terminal already shows. Returns
/// `false` when the client is gone.
async fn send_terminal_start(
    ws_tx: &mut futures::stream::SplitSink<WebSocket, WsMessage>,
    backlog: Vec<TaskManagerMessage>,
    painted: bool,
    offset: Option<u64>,
    reset_first: bool,
) -> bool {
    if reset_first && !painted {
        let reset = TaskManagerMessage::PtyData(b"\x1bc".to_vec());
        if let Some(frame) = pty_to_ws_message(&reset) {
            if ws_tx.send(frame).await.is_err() {
                return false;
            }
        }
    }
    for msg in backlog {
        let frame = match (&msg, painted) {
            (TaskManagerMessage::PtyData(bytes), true) => {
                let mut payload = json!({
                    "type": "pty",
                    "encoding": "base64",
                    "data": B64.encode(bytes),
                    "snapshot": true,
                });
                if let Some(offset) = offset {
                    payload["offset"] = json!(offset);
                }
                Some(WsMessage::Text(payload.to_string()))
            }
            _ => pty_to_ws_message(&msg),
        };
        if let Some(frame) = frame {
            if ws_tx.send(frame).await.is_err() {
                return false;
            }
        }
    }
    true
}

/// Decode and dispatch a text control frame from the terminal WS. Observer
/// connections (`can_inject == false`) silently drop every input/resize frame.
async fn handle_terminal_ws_text(
    controller: &dyn crate::dependencies::TaskController,
    session_id: &str,
    text: &str,
    can_inject: bool,
    viewer: &crate::terminal_viewers::ViewerHandle,
) {
    let parsed = parse_terminal_ws_text(text);
    // Every viewer reports its grid; only a read-write one types.
    if let Some(TerminalWsInput::Viewer { cols, rows, active }) = parsed {
        viewer.report(ah_recorder::viewer_grid::ViewerReport {
            grid: (cols, rows),
            writable: can_inject,
            active,
        });
        return;
    }
    if !can_inject {
        return;
    }
    match parsed {
        Some(TerminalWsInput::Input(bytes)) => {
            let _ = controller.inject_bytes(session_id, &bytes).await;
        }
        Some(TerminalWsInput::Resize { cols, rows }) => {
            let _ = controller.inject_resize(session_id, cols, rows).await;
        }
        Some(TerminalWsInput::Viewer { .. }) | None => {}
    }
}

/// What a text frame of the terminal WebSocket's JSON envelope asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalWsInput {
    /// Keystrokes (`{"type":"input","data":..}`, `encoding: "base64"` or
    /// plain text); never empty.
    Input(Vec<u8>),
    /// `{"type":"resize","cols":c,"rows":r}`.
    Resize { cols: u16, rows: u16 },
    /// `{"type":"viewer","cols":c,"rows":r,"active":bool}`: the grid the
    /// viewer's panel holds at its fixed font, and whether it counts
    /// (`specs/WebUI-Terminal-Size.md`, TSIZE-AREQ2).
    Viewer { cols: u16, rows: u16, active: bool },
}

/// Decode a text frame of the terminal WebSocket's JSON envelope; `None` for
/// anything that is not input or a resize (or is malformed, or empty).
/// Shared by the local relay and the fleet relay
/// ([`crate::handlers::fleet_sessions`]), so both read the WebUI's frames
/// the same way.
pub(crate) fn parse_terminal_ws_text(text: &str) -> Option<TerminalWsInput> {
    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
    match value.get("type").and_then(|v| v.as_str()) {
        Some("input") => {
            let bytes = match value.get("encoding").and_then(|v| v.as_str()) {
                Some("base64") => {
                    value.get("data").and_then(|v| v.as_str()).and_then(|s| B64.decode(s).ok())
                }
                _ => value.get("data").and_then(|v| v.as_str()).map(|s| s.as_bytes().to_vec()),
            }?;
            (!bytes.is_empty()).then_some(TerminalWsInput::Input(bytes))
        }
        Some("resize") => {
            let cols = value.get("cols").and_then(|v| v.as_u64())?;
            let rows = value.get("rows").and_then(|v| v.as_u64())?;
            Some(TerminalWsInput::Resize {
                cols: u16::try_from(cols).unwrap_or(u16::MAX),
                rows: u16::try_from(rows).unwrap_or(u16::MAX),
            })
        }
        Some("viewer") => {
            let cols = value.get("cols").and_then(|v| v.as_u64())?;
            let rows = value.get("rows").and_then(|v| v.as_u64())?;
            let active = value.get("active").and_then(|v| v.as_bool())?;
            // A report no terminal window could make is not counted.
            let (max_cols, max_rows) = ah_recorder::viewer_grid::MAX_GRID;
            let fits = (1..=u64::from(max_cols)).contains(&cols)
                && (1..=u64::from(max_rows)).contains(&rows);
            fits.then_some(TerminalWsInput::Viewer {
                cols: cols as u16,
                rows: rows as u16,
                active,
            })
        }
        _ => None,
    }
}

/// How often [`legacy_ahr_tail_stream`] looks for appended events.
const LEGACY_AHR_TAIL_POLL: Duration = Duration::from_millis(500);

/// The SSE frames of the events appended to a session's `events.ahr` from
/// the AHR event index `next_cursor` on, for a session the hub has no live
/// broadcaster for. The stream ends after a terminal status event.
#[cfg(test)]
fn legacy_ahr_tail_stream(
    events_path: PathBuf,
    session_id: String,
    next_cursor: usize,
    redact: RedactionPolicy,
) -> SessionSseStream {
    legacy_ahr_tail_stream_kept(
        events_path,
        session_id,
        next_cursor,
        redact,
        super::topic_event_stream::StreamCursor::default(),
        None,
    )
}

/// [`legacy_ahr_tail_stream`] keeping only the events `keep` passes
/// (`?kinds=`); the skipped ones still advance the cursor.
fn legacy_ahr_tail_stream_kept(
    events_path: PathBuf,
    session_id: String,
    next_cursor: usize,
    redact: RedactionPolicy,
    keep: super::topic_event_stream::StreamCursor,
    wake: Option<tokio::sync::watch::Receiver<u64>>,
) -> SessionSseStream {
    legacy_ahr_tail_stream_filtered(
        ahr_events::SessionEventsTail::new(events_path),
        session_id,
        next_cursor,
        redact,
        LEGACY_AHR_TAIL_POLL,
        keep,
        wake,
    )
}

/// [`legacy_ahr_tail_stream`] over `tail`, polling every `poll`.
///
/// Each poll decodes only what was appended since the last one
/// ([`ahr_events::SessionEventsTail`]), on the blocking pool so that a large
/// recording never holds an async worker, and emits every new event it found
/// (agent-harbor#667).
#[cfg(test)]
fn legacy_ahr_tail_stream_from(
    tail: ahr_events::SessionEventsTail,
    session_id: String,
    next_cursor: usize,
    redact: RedactionPolicy,
    poll: Duration,
) -> SessionSseStream {
    legacy_ahr_tail_stream_filtered(
        tail,
        session_id,
        next_cursor,
        redact,
        poll,
        super::topic_event_stream::StreamCursor::default(),
        None,
    )
}

/// [`legacy_ahr_tail_stream_from`] keeping only the events `keep` passes.
fn legacy_ahr_tail_stream_filtered(
    tail: ahr_events::SessionEventsTail,
    session_id: String,
    next_cursor: usize,
    redact: RedactionPolicy,
    poll: Duration,
    keep: super::topic_event_stream::StreamCursor,
    wake: Option<tokio::sync::watch::Receiver<u64>>,
) -> SessionSseStream {
    let batches = stream::unfold(Some((tail, session_id, next_cursor, wake)), move |state| {
        let keep = keep.clone();
        async move {
            let (mut tail, session_id, mut next_cursor, mut wake) = state?;
            loop {
                // HHP-M4: read as soon as the store says an event reached the
                // recording; the poll is the fallback (a writer outside the
                // store, a session with no topic).
                match wake.as_mut() {
                    Some(recorded) => tokio::select! {
                        changed = recorded.changed() => {
                            if changed.is_err() {
                                // The topic is gone (evicted): poll from now on.
                                wake = None;
                            }
                        }
                        () = tokio::time::sleep(poll) => {}
                    },
                    None => tokio::time::sleep(poll).await,
                }
                let read = match tokio::task::spawn_blocking(move || {
                    let read = tail.read_new();
                    (tail, read)
                })
                .await
                {
                    Ok((returned, read)) => {
                        tail = returned;
                        read
                    }
                    Err(err) => {
                        tracing::warn!(
                            session_id = %session_id,
                            error = %err,
                            "SSE: recording-backed AHR tail read failed; ending the stream"
                        );
                        return None;
                    }
                };
                match read {
                    Ok(read) => {
                        let mut frames = Vec::new();
                        let mut terminal_seen = false;
                        for (index, event) in (read.first_index..).zip(read.events) {
                            if index < next_cursor {
                                continue;
                            }
                            next_cursor = index + 1;
                            terminal_seen = session_event_is_terminal(&event);
                            if keep.keeps(&event) {
                                frames.push(session_event_to_sse_with_id(
                                    next_cursor,
                                    event,
                                    redact,
                                ));
                            }
                            if terminal_seen {
                                break;
                            }
                        }
                        // A terminal event ends the stream even when the filter
                        // kept none of the batch's events.
                        if !frames.is_empty() || terminal_seen {
                            let next =
                                (!terminal_seen).then_some((tail, session_id, next_cursor, wake));
                            return Some((stream::iter(frames), next));
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            session_id = %session_id,
                            error = %err,
                            "SSE: waiting for readable recording-backed AHR events"
                        );
                    }
                }
            }
        }
    });
    Box::pin(batches.flatten())
}

/// Check if the history contains a terminal status event (completed, failed, cancelled, stopped).
pub(crate) fn history_has_terminal_status(history: &[SessionEvent]) -> bool {
    history.iter().any(session_event_is_terminal)
}

fn session_event_is_terminal(event: &SessionEvent) -> bool {
    if let SessionEvent::Status(ref status_event) = event {
        status_event.status.is_terminal()
    } else {
        false
    }
}

fn session_event_to_sse(event: SessionEvent, redact: RedactionPolicy) -> Result<Event, Infallible> {
    session_event_to_sse_inner(None, event, redact)
}

pub(crate) fn session_event_to_sse_with_id(
    cursor: usize,
    event: SessionEvent,
    redact: RedactionPolicy,
) -> Result<Event, Infallible> {
    session_event_to_sse_inner(Some(cursor), event, redact)
}

fn session_event_to_sse_inner(
    cursor: Option<usize>,
    event: SessionEvent,
    redact: RedactionPolicy,
) -> Result<Event, Infallible> {
    let payload = public_session_event_json_scoped(&event, redact).to_string();
    let event = Event::default().event(ah_rest_api_contract::SESSION_SSE_EVENT).data(payload);
    Ok(match cursor {
        Some(cursor) => event.id(cursor.to_string()),
        None => event,
    })
}

/// Session-Sharing M4: decide whether a session-events request is a shared
/// (grantee) view whose content must be redaction-filtered. A request opts into
/// the shared scope with `?view=shared` (or the explicit `?redact=secrets`);
/// the owner's own timeline sends neither and sees the unredacted stream. The
/// M6 capability-token resolution will set this scope server-side for a grantee
/// so it can never be downgraded by the client.
pub(crate) fn viewer_scope_redacts(query: &HashMap<String, String>) -> RedactionPolicy {
    let view_shared = query.get("view").is_some_and(|v| v.eq_ignore_ascii_case("shared"));
    let redact_secrets = query
        .get("redact")
        .is_some_and(|v| v.eq_ignore_ascii_case("secrets") || v.eq_ignore_ascii_case("true"));
    if view_shared || redact_secrets {
        RedactionPolicy::SecretsOnly
    } else {
        RedactionPolicy::None
    }
}

/// Session-Sharing M4: render the public event JSON for a viewer scope. When
/// `redact` is set (a shared/grantee view), secrets and credential values are
/// scrubbed from every string leaf via the shared content-redaction filter so
/// the grantee stream omits them; the owner's view (`redact = false`) is
/// untouched. See `ah_rest_api_contract::redaction`.
pub(crate) fn public_session_event_json_scoped(
    event: &SessionEvent,
    redact: RedactionPolicy,
) -> serde_json::Value {
    let mut value = public_session_event_json(event);
    redact_value(&mut value, redact);
    value
}

pub(crate) fn public_session_event_json(event: &SessionEvent) -> serde_json::Value {
    let mut value = serde_json::to_value(event).unwrap_or_else(|_| json!({}));
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    object.insert(
        "timestamp".to_string(),
        json!(session_event_timestamp_ms(event)),
    );
    match event {
        SessionEvent::Log(log) => {
            object.insert(
                "message".to_string(),
                json!(String::from_utf8_lossy(&log.message).into_owned()),
            );
            if let Some(tool_execution_id) = &log.tool_execution_id {
                object.insert(
                    "tool_execution_id".to_string(),
                    json!(String::from_utf8_lossy(tool_execution_id).into_owned()),
                );
            }
        }
        SessionEvent::Error(err) => {
            object.insert(
                "message".to_string(),
                json!(String::from_utf8_lossy(&err.message).into_owned()),
            );
        }
        _ => {}
    }
    value
}

fn pty_to_sse(msg: TaskManagerMessage) -> Result<Event, Infallible> {
    match msg {
        TaskManagerMessage::PtyData(bytes) => {
            let payload = json!({
                "type": "terminal",
                "encoding": "base64",
                "data": B64.encode(bytes),
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        TaskManagerMessage::PtyResize((cols, rows)) => {
            let payload = json!({
                "type": "terminal_resize",
                "cols": cols,
                "rows": rows,
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        TaskManagerMessage::CommandChunk(chunk) => {
            let payload = json!({
                "type": "terminal",
                "executionId": String::from_utf8_lossy(&chunk.execution_id),
                "stream": if chunk.stream == 1 { "stderr" } else { "stdout" },
                "encoding": "base64",
                "data": B64.encode(&chunk.data),
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        _ => Ok(Event::default().event("pty").data("{}")),
    }
}

#[derive(Deserialize)]
pub struct EventHistoryQuery {
    /// Maximum number of events to return (default 50, max 200)
    #[serde(default = "default_history_limit")]
    pub limit: usize,
    /// Only return events before this timestamp (milliseconds since epoch)
    pub before: Option<u64>,
    /// Session-Sharing M4: viewer scope. `Some("shared")` applies the
    /// content-redaction filter to a grantee's paginated history; the owner's
    /// view omits it. Mirrors the `?view=` param on the SSE stream.
    #[serde(default)]
    pub view: Option<String>,
    /// Session-Sharing M4: explicit `redact=secrets` alias for the shared scope.
    #[serde(default)]
    pub redact: Option<String>,
}

fn default_history_limit() -> usize {
    50
}

/// Get paginated session event history.
///
/// GET /api/v1/sessions/:id/events/history?limit=50&before=<timestamp_ms>
///
/// Returns the most recent events in reverse chronological order (newest first).
/// Use the `before` cursor to paginate backwards through older events.
pub async fn get_session_events_history(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventHistoryQuery>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> ServerResult<Json<serde_json::Value>> {
    match require_tenant_session_row(&state, &tenant_ctx, &session_id).await {
        Ok(()) => {}
        // FES-AREQ9 (the daemon federation issue, item 7): on the daemon, a
        // session of one of its connected servers has its recordings on that
        // server; its history page is that server's own, relayed.
        Err(ServerError::SessionNotFound(missing)) => {
            if let Some((upstream, entry)) = fleet_session_of(&state, &session_id) {
                let page = upstream
                    .session_history_page(&entry.server, &entry.session_id, raw_query.as_deref())
                    .await?;
                return Ok(Json(page));
            }
            return Err(ServerError::SessionNotFound(missing));
        }
        Err(error) => return Err(error),
    }
    let limit = query.limit.min(200);

    let all_events = load_session_events(&state, &session_id, "events_history").await;

    let total_count = all_events.len();

    let HistoryPage {
        page,
        has_more,
        oldest_timestamp,
    } = session_history_page(all_events, query.before, limit);

    // Session-Sharing M4: a shared/grantee history view is redaction-filtered.
    let redact = if query.view.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("shared"))
        || query
            .redact
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("secrets") || v.eq_ignore_ascii_case("true"))
    {
        RedactionPolicy::SecretsOnly
    } else {
        RedactionPolicy::None
    };

    // Serialize events in reverse chronological order (newest first)
    let events_json: Vec<serde_json::Value> =
        page.iter().rev().map(|e| public_session_event_json_scoped(e, redact)).collect();

    Ok(Json(json!({
        "events": events_json,
        "has_more": has_more,
        "oldest_timestamp": oldest_timestamp,
        "total_count": total_count,
    })))
}

/// One page of a session's history, oldest first.
struct HistoryPage {
    page: Vec<SessionEvent>,
    has_more: bool,
    /// The `before` cursor of the next (older) page, in milliseconds.
    oldest_timestamp: u64,
}

/// The newest `limit` events of a session's history that are older than
/// `before` (milliseconds), in the time order of [`chronological_keys`].
///
/// The cursor is compared with the time the history is sorted by
/// ([`chronological_keys`], in milliseconds), not with each event's
/// served `timestamp`: a budget event recorded in whole seconds before M5
/// round E is sorted at its millisecond time, and a cursor taken from the
/// start of its second would skip the events sorted between that and it.
///
/// A page never ends inside a run of events of one time, since the next
/// page's `before` would skip the rest of the run: it stops short of the
/// run (so it may hold fewer than `limit` events), or, when the run fills the
/// whole page, takes all of it (more than `limit`). Such runs are ordinary:
/// a seconds-era approval is ordered at its resume's millisecond, and events
/// of one millisecond happen.
fn session_history_page(
    events: Vec<SessionEvent>,
    before: Option<u64>,
    limit: usize,
) -> HistoryPage {
    // The keys are milliseconds already ([`chronological_keys`]).
    let cursor_ms: Vec<u64> = chronological_keys(&events);
    let mut keyed: Vec<(SessionEvent, u64)> = events.into_iter().zip(cursor_ms).collect();
    // A history drawn from one source alone keeps that store's order
    // ([`merge_session_event_sources`]), which need not be time order;
    // paged in it, the cursor skips events. The sort is stable, so events of
    // one key keep their stored order, and a history already interleaved
    // ([`interleaved_by_store_keys`]) is left as it is.
    keyed.sort_by_key(|(_, at)| *at);
    let filtered: Vec<(SessionEvent, u64)> = keyed
        .into_iter()
        .filter(|(_, at)| before.is_none_or(|before| *at < before))
        .collect();
    let at = |index: usize| filtered[index].1;
    let mut page_start = filtered.len().saturating_sub(limit);
    if page_start > 0 && page_start < filtered.len() && at(page_start - 1) == at(page_start) {
        let run = at(page_start);
        let mut after_run = page_start;
        while after_run < filtered.len() && at(after_run) == run {
            after_run += 1;
        }
        if after_run < filtered.len() {
            page_start = after_run;
        } else {
            while page_start > 0 && at(page_start - 1) == run {
                page_start -= 1;
            }
        }
    }
    let oldest_timestamp = filtered.get(page_start).map(|(_, at)| *at).unwrap_or(0);
    HistoryPage {
        page: filtered.into_iter().skip(page_start).map(|(event, _)| event).collect(),
        has_more: page_start > 0,
        oldest_timestamp,
    }
}

async fn current_context_chars(
    state: &AppState,
    session_id: &str,
    session: &Session,
) -> ServerResult<usize> {
    crate::session_delivery::current_context_chars(&state.session_store, session_id, session).await
}

/// Get session info (fleet membership, health, endpoints).
///
/// Returns a `SessionInfoResponse` summarising the session's identity,
/// status, fleet leader/followers (with per-host OS + health), and the
/// canonical endpoints clients use to follow the session (SSE events).
///
/// Fleet membership is populated from the `InternalSession.fleet_assignment`
/// recorded at task-creation time (M28). Single-host sessions return the
/// session's own host as leader with no followers.
pub async fn get_session_info(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionInfoResponse>> {
    use ah_rest_api_contract::FollowerInfo;

    let internal_session = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let session = &internal_session.session;

    // Derive fleet info from the stored assignment (when present) or fall
    // back to a single-host descriptor anchored on the session's workspace
    // host (or "localhost" when none is recorded).
    let fleet = match internal_session.fleet_assignment.as_ref() {
        Some(assignment) => FleetInfo {
            leader: assignment.leader.name.clone(),
            followers: assignment
                .followers
                .iter()
                .map(|f| FollowerInfo {
                    name: f.name.clone(),
                    os: format!("{:?}", f.os).to_ascii_lowercase(),
                    // Health is reported as "unknown" until the leader pushes
                    // host_started/host_complete events on the SSE stream —
                    // those are the source of truth for liveness.
                    health: "unknown".to_string(),
                })
                .collect(),
        },
        None => FleetInfo {
            leader: session.workspace.host.clone().unwrap_or_else(|| "localhost".to_string()),
            followers: vec![],
        },
    };

    let response = SessionInfoResponse {
        id: session.id.clone(),
        status: session.status.clone(),
        workspace_path: if session.workspace.mount_path.is_empty() {
            None
        } else {
            Some(session.workspace.mount_path.clone())
        },
        working_copy_mode: if session.workspace.snapshot_provider.is_empty() {
            None
        } else {
            Some(session.workspace.snapshot_provider.clone())
        },
        fleet,
        endpoints: SessionEndpoints {
            events: format!("/api/v1/sessions/{}/events", session_id),
        },
        // The routing decision the terminal attach and every pull-RPC
        // handler make, else the executor placement assigned the session to.
        executor_id: session_executor_id(&state, &tenant_ctx, &session_id).await,
    };
    Ok(Json(response))
}

/// Export a session's conversation as markdown, HTML, or PDF.
///
/// GET /api/v1/sessions/:id/conversation?format=markdown
///
/// Markdown preserves the legacy JSON envelope. HTML and PDF are returned as
/// raw document bodies with export metadata in headers.
pub async fn export_conversation(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<ConversationExportQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: external `?st=` ⇒ redacted export under the grant's tenant; owner ⇒ None.
    let (eff_tenant, policy) = crate::handlers::sharing::resolve_share_view_scope(
        &state,
        &session_id,
        share.st.as_deref(),
        &tenant_ctx,
    )
    .await?;
    export_conversation_scoped(&eff_tenant, &state, session_id, query, policy).await
}

/// Apply `policy` to a rendered conversation-export string. Under
/// [`RedactionPolicy::None`] the input is returned untouched (owner path);
/// otherwise secrets are scrubbed from the rendered output.
///
/// S4 note: this scrubs the *rendered* export (the coarser fallback documented
/// for the conversation builder) rather than per-event JSON. The renderer
/// consumes typed [`SessionEvent`] fields (not the public JSON the SSE path
/// redacts), so output-level scrubbing is the pragmatic S2 seam and also covers
/// the session header/prompt; moving to per-event parity is an S4 follow-up.
fn redact_rendered_export(rendered: String, policy: RedactionPolicy) -> String {
    match ah_rest_api_contract::redaction::redact_text(&rendered, policy) {
        std::borrow::Cow::Borrowed(_) => rendered,
        std::borrow::Cow::Owned(scrubbed) => scrubbed,
    }
}

/// A session's events as a JSON array, each in the public form the event
/// streams serve.
fn render_events_json(events: &[SessionEvent], policy: RedactionPolicy) -> String {
    serde_json::Value::Array(
        events
            .iter()
            .map(|event| public_session_event_json_scoped(event, policy))
            .collect(),
    )
    .to_string()
}

/// Redaction milestone **S2**: policy-aware conversation-export builder. The
/// public handler passes [`RedactionPolicy::None`] (behavior unchanged this
/// stage); a later stage wires an external viewer scope to a redacting policy.
async fn export_conversation_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    session_id: String,
    query: ConversationExportQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let format = query.format.unwrap_or_else(|| "markdown".to_string()).to_ascii_lowercase();
    let internal_session = require_tenant_session(state, tenant_ctx, &session_id).await?;

    let session = &internal_session.session;
    let events = load_conversation_export_events(state, &session_id).await;

    match format.as_str() {
        "markdown" => {
            let content = redact_rendered_export(
                conversation_export::render_markdown(session, &events),
                policy,
            );
            Ok(Json(ConversationExportResponse {
                format,
                content,
                session_id,
            })
            .into_response())
        }
        // The raw event stream (specs/REST-Service/API.md, "Conversation
        // Export"): what a client keeps as the record of what the agent did.
        "json" => {
            // Scoped per event, as the event streams are: a text scrub of the
            // rendered output narrows a content-category policy to secrets
            // only, and would hand a shared viewer the tool output it hides.
            let content = render_events_json(&events, policy);
            Ok(Json(ConversationExportResponse {
                format,
                content,
                session_id,
            })
            .into_response())
        }
        "html" => {
            let html =
                redact_rendered_export(conversation_export::render_html(session, &events), policy);
            Ok(raw_export_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                "html",
                &session_id,
                conversation_export::export_filename(&session_id, "html"),
                Body::from(html),
            )?)
        }
        "pdf" => {
            let Some(renderer) = state.pdf_renderer.as_ref() else {
                return Err(ServerError::NotImplemented(
                    "conversation PDF export renderer is not configured".to_string(),
                ));
            };
            let html =
                redact_rendered_export(conversation_export::render_html(session, &events), policy);
            let pdf = renderer
                .render_pdf(&html)
                .await
                .map_err(|err| ServerError::Internal(format!("PDF render failed: {err}")))?;
            Ok(raw_export_response(
                StatusCode::OK,
                "application/pdf",
                "pdf",
                &session_id,
                conversation_export::export_filename(&session_id, "pdf"),
                Body::from(pdf),
            )?)
        }
        other => Err(ServerError::BadRequest(format!(
            "Unsupported export format: '{}'. Supported formats: markdown, json, html, pdf.",
            other
        ))),
    }
}

async fn load_conversation_export_events(state: &AppState, session_id: &str) -> Vec<SessionEvent> {
    let Ok(mut events) = state.session_store.get_session_events(session_id).await else {
        return Vec::new();
    };

    if events.is_empty() {
        if let Some(ref recordings_dir) = state.config.recordings_dir {
            let events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
            if let Ok(ahr_events) = ahr_events::reconstruct_session_events(&events_path) {
                events = ahr_events;
            }
        }
    }

    events
}

fn raw_export_response(
    status: StatusCode,
    content_type: &'static str,
    format: &'static str,
    session_id: &str,
    filename: String,
    body: Body,
) -> Result<Response, ServerError> {
    let disposition = format!("attachment; filename=\"{}\"", filename);
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
        .header("X-Ah-Session-Id", header_value(session_id)?)
        .header("X-Ah-Export-Format", HeaderValue::from_static(format))
        .header(CONTENT_DISPOSITION, header_value(&disposition)?)
        .body(body)
        .map_err(|err| ServerError::Internal(format!("failed to build export response: {err}")))
}

fn header_value(value: &str) -> Result<HeaderValue, ServerError> {
    HeaderValue::from_str(value)
        .map_err(|err| ServerError::Internal(format!("invalid export header value: {err}")))
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;

#[cfg(test)]
mod agent_record_ps_tests {
    use super::*;

    /// The `ps` listing used where there is no /proc inherits none of the
    /// server's secrets; built on every platform so this runs on Linux too.
    #[test]
    fn the_process_listing_inherits_no_server_secret() {
        assert!(ah_core::server_secrets::command_is_scrubbed(
            &agent_record_ps_command()
        ));
    }
}

/// HHP-M2 X1 (`milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`):
/// authorizing a request against a session is a row check, not a rebuild of
/// the session's history.
#[cfg(test)]
mod authorization_history_tests {
    use super::*;
    use ah_rest_api_contract::SessionStatus;

    async fn two_org_state() -> (AppState, TenantContext, TenantContext) {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        let org_a = TenantContext::new(
            ah_local_db::TenantId::new("11111111-1111-4111-8111-111111111111").unwrap(),
        );
        let org_b = TenantContext::new(
            ah_local_db::TenantId::new("22222222-2222-4222-8222-222222222222").unwrap(),
        );
        for (org, slug) in [(&org_a, "org-a"), (&org_b, "org-b")] {
            sqlx::query(
                "INSERT INTO orgs (id, name, slug, status) VALUES (?, ?, ?, 'active') \
                 ON CONFLICT(id) DO NOTHING",
            )
            .bind(org.org_id().as_str())
            .bind(slug)
            .bind(slug)
            .execute(state.db.pool())
            .await
            .unwrap();
        }
        (state, org_a, org_b)
    }

    /// The session ids converted callers authorize: [`require_tenant_session_row`]
    /// itself, and the usage-summary `authorize` that every list row
    /// (`attach_list_costs`) and every `/watch` card open goes through.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag security
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn authorizing_a_session_request_loads_no_history() {
        let (state, org_a, org_b) = two_org_state().await;
        let session_id = "hhp-m2-x1-authorized-session";
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            session_id,
            org_a.org_id().as_str(),
        )
        .await
        .unwrap();
        for at in 1..=3 {
            state
                .session_store
                .add_session_event(session_id, SessionEvent::status(SessionStatus::Running, at))
                .await
                .expect("an event");
        }

        let before = history_loads_of(session_id);
        require_tenant_session_row(&state, &org_a, session_id)
            .await
            .expect("org A's own session is authorized");
        crate::handlers::usage_summary::authorize(
            &state,
            &org_a,
            session_id,
            &HashMap::new(),
            &axum::http::Extensions::new(),
        )
        .await
        .expect("org A may read its session's usage");
        assert_eq!(
            history_loads_of(session_id),
            before,
            "authorizing read no history of the session"
        );

        // Still a boundary: another organization does not find the session.
        let refused = require_tenant_session_row(&state, &org_b, session_id)
            .await
            .expect_err("org B must not be authorized for org A's session");
        assert!(
            matches!(&refused, ServerError::SessionNotFound(id) if id == session_id),
            "refused as not found: {refused:?}"
        );
        let refused = crate::handlers::usage_summary::authorize(
            &state,
            &org_b,
            session_id,
            &HashMap::new(),
            &axum::http::Extensions::new(),
        )
        .await
        .err()
        .expect("org B may not read org A's usage");
        assert!(
            matches!(&refused, ServerError::SessionNotFound(_)),
            "refused as not found: {refused:?}"
        );
        assert_eq!(history_loads_of(session_id), before, "nor did refusing");

        // The counter sees a load: the full reconstruction still reads it.
        require_tenant_session(&state, &org_a, session_id).await.expect("the session");
        assert_eq!(
            history_loads_of(session_id),
            before + 1,
            "require_tenant_session rebuilds the history, which is what the row check avoids"
        );
    }
}

/// HHP-M2 X2 (`milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`):
/// one table of the running recorders, walked on the blocking pool at most
/// every [`RECORDER_TABLE_MAX_AGE`], read in memory by every reader.
#[cfg(test)]
mod recorder_table_tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    /// The table answers the readers' three questions from the argv it holds.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[test]
    fn the_recorder_table_answers_from_its_argv() {
        let table = RecorderProcesses {
            taken_at: Some(std::time::Instant::now()),
            recorders: vec![
                (
                    41,
                    args("ah agent record --session-id s-live --out-file /r/s-live.ahr -- claude"),
                ),
                (
                    42,
                    args("/usr/bin/ah agent record --session-id=s-other -- codex"),
                ),
            ],
            recorded: Recorded::default(),
        };
        assert!(table.is_fresh());
        assert!(table.has_live("s-live"));
        assert!(!table.has_live("s-gone"));
        assert!(!table.has_live(""), "an empty id names no recorder");
        assert_eq!(table.pid_of("s-other"), Some(42));
        assert_eq!(
            table.out_file("s-live"),
            Some(PathBuf::from("/r/s-live.ahr"))
        );
        assert_eq!(table.out_file("s-other"), None, "no --out-file");
        assert_eq!(
            table.session_ids(),
            HashSet::from(["s-live".to_string(), "s-other".to_string()])
        );
        let stale = RecorderProcesses {
            taken_at: std::time::Instant::now().checked_sub(RECORDER_TABLE_MAX_AGE * 2),
            recorders: Vec::new(),
            recorded: Recorded::default(),
        };
        assert!(!stale.is_fresh());
        assert!(!RecorderProcesses::default().is_fresh(), "never walked");
        assert!(cmdline_runs_agent_record(&args(
            "ah agent record --session-id x"
        )));
        assert!(!cmdline_runs_agent_record(&args("ah agent list")));
    }

    /// Get, list and history loads, many at once on a multi-threaded
    /// runtime, never walk the process table on a Tokio worker: every walk is
    /// made on the blocking pool, and they share one walk per
    /// [`RECORDER_TABLE_MAX_AGE`] instead of making one each.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn no_process_walk_on_async_workers() {
        let temp = tempfile::TempDir::new().expect("recordings tempdir");
        let recordings_dir = temp.path().join("recordings");
        let writer = crate::ahr_events::AhrEventWriterRegistry::new(
            recordings_dir.clone(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let ids: Vec<String> = (0..8).map(|index| format!("hhp-m2-x2-{index}")).collect();
        for id in &ids {
            writer
                .write_event(
                    id,
                    &SessionEvent::status(SessionStatus::Completed, 1_786_000_000_000),
                    0,
                )
                .expect("write recording event");
            writer.flush_session(id);
        }
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir),
            deployment_mode: DeploymentMode::SingleUser,
            ..Default::default()
        };
        let state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        let tenant = TenantContext::default();

        let walks_before = RECORDER_TABLE_WALKS.load(SeqCst);
        let off_pool_before = RECORDER_TABLE_WALKS_OFF_BLOCKING_POOL.load(SeqCst);
        let started = std::time::Instant::now();
        let mut readers = tokio::task::JoinSet::new();
        for round in 0..5 {
            for id in &ids {
                let state = state.clone();
                let tenant = tenant.clone();
                let id = id.clone();
                readers.spawn(async move {
                    match round % 3 {
                        // A history load (cache warmth, inbox, budget, SSE).
                        0 => drop(load_session_events(&state, &id, "test").await),
                        // GET /sessions/{id}: the history and the sync
                        // reconcile with the recorder after it.
                        1 => drop(require_tenant_session(&state, &tenant, &id).await),
                        // GET /sessions: the live recorders of the page.
                        _ => drop(recorder_processes().await.session_ids()),
                    }
                });
            }
        }
        while let Some(joined) = readers.join_next().await {
            joined.expect("a reader");
        }
        let batch = load_session_events_batch(&state, &ids).await.expect("a batch");
        assert_eq!(batch.len(), ids.len());
        let elapsed = started.elapsed();

        assert_eq!(
            RECORDER_TABLE_WALKS_OFF_BLOCKING_POOL.load(SeqCst) - off_pool_before,
            0,
            "a walk of the process table ran off the blocking pool"
        );
        let walks = RECORDER_TABLE_WALKS.load(SeqCst) - walks_before;
        // One walk per window at most, process-wide (other tests' readers
        // share the table), plus the window in progress at either end.
        let windows = elapsed.as_millis() / RECORDER_TABLE_MAX_AGE.as_millis() + 2;
        assert!(
            u128::from(walks) <= windows,
            "{walks} walks in {elapsed:?} for 41 readers: they must share one per window"
        );
    }
}

#[cfg(test)]
mod list_off_worker_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    /// Production 0.6.18 (2026-12-01): the session list's synchronous work
    /// over a whole store page (the per-row reconciles, the legacy append,
    /// the recording-reconciled filters and the sort) ran on the async
    /// worker, so two lists in flight stalled a 2-3 worker hub. It now runs on
    /// the blocking pool ([`off_worker`]).
    ///
    /// The premise is measured first: the list's filter and sort over the
    /// page, inline, take at least 30 ms, else the page is too small to tell.
    /// Then, on a 1-worker runtime, the same work runs spawned beside a probe
    /// that sleeps 5 ms at a time, and the probe is never late by a third of
    /// the work.
    ///
    /// Revert check: run [`off_worker`]'s work inline (on the worker), and the
    /// probe is late by about the whole work.
    #[test]
    #[serial_test::parallel(env)]
    fn the_lists_whole_page_work_runs_off_the_async_worker() {
        const SESSIONS: usize = 120_000;
        let now = Utc::now();
        let sessions = (0..SESSIONS)
            .map(|index| {
                let status = if index % 3 == 0 {
                    SessionStatus::Completed
                } else {
                    SessionStatus::Running
                };
                let started = now - chrono::Duration::seconds(i64::try_from(index).expect("index"));
                super::tests::test_session(&format!("off-worker-{index:06}"), status, started)
            })
            .collect::<Vec<_>>();
        let filters = FilterQuery {
            status: Some("running".to_string()),
            ..FilterQuery::default()
        };

        let mut inline = sessions.clone();
        let started = Instant::now();
        apply_recording_reconciled_filters(&mut inline, &filters);
        sort_sessions_newest_first(&mut inline);
        let work = started.elapsed();
        assert!(
            work >= Duration::from_millis(30),
            "premise: the filter and sort of {SESSIONS} sessions took {work:?}; too small to tell"
        );

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        let (worst, listed) = runtime.block_on(async move {
            let stop = Arc::new(AtomicBool::new(false));
            let probe = tokio::spawn({
                let stop = Arc::clone(&stop);
                async move {
                    let mut worst = Duration::ZERO;
                    while !stop.load(Ordering::Relaxed) {
                        let asleep = Instant::now();
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        worst =
                            worst.max(asleep.elapsed().saturating_sub(Duration::from_millis(5)));
                    }
                    worst
                }
            });
            // Let the probe take its first tick before the work starts.
            tokio::time::sleep(Duration::from_millis(20)).await;
            let listed = tokio::spawn(async move {
                let mut sessions = sessions;
                filter_listed_off_worker(&mut sessions, &filters).await.expect("filter");
                sort_listed_off_worker(&mut sessions).await.expect("sort");
                sessions
            })
            .await
            .expect("the list's work");
            stop.store(true, Ordering::Relaxed);
            (probe.await.expect("the probe"), listed)
        });
        assert_eq!(listed, inline, "the same list, filtered and sorted");
        assert!(
            worst < work / 3,
            "the async worker was held {worst:?} while the list's work ({work:?} inline) ran"
        );
    }
}

#[cfg(test)]
mod hf6_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::models::SessionStore as _;

    /// How long `work`, spawned on this 1-worker runtime beside a probe that
    /// sleeps 5 ms at a time, took, and how long it held the worker (the
    /// probe's worst lateness).
    async fn took_and_held<F, T>(work: F) -> (Duration, Duration, T)
    where
        F: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let probe = tokio::spawn({
            let stop = Arc::clone(&stop);
            async move {
                let mut worst = Duration::ZERO;
                while !stop.load(Ordering::Relaxed) {
                    let asleep = Instant::now();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    worst = worst.max(asleep.elapsed().saturating_sub(Duration::from_millis(5)));
                }
                worst
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let started = Instant::now();
        let value = tokio::spawn(work).await.expect("the work");
        let took = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        (took, probe.await.expect("the probe"), value)
    }

    /// How long the probe's idle lateness is measured for.
    const IDLE_LATENESS_SPAN: Duration = Duration::from_millis(300);

    /// The most a step may hold the worker, absolute: it separates the
    /// off-worker list from the inline one on a shared CI host. Measured on
    /// gpu-server-002 (2026-12-02): the inline store list held it 533-722 ms;
    /// with `list_filtered_prefix` and the task and handle lookups off the
    /// worker (HF-list-prefix) it holds 54-65 ms alone and up to 177 ms on a
    /// loaded host (load ~40), its idle lateness 1.3-12 ms. The remaining
    /// hold is the worker off CPU (preempted or waiting on a lock), not work
    /// on it (perf, issue #722), so it grows with the host's load. A
    /// DEVIATION from the 50 ms target (hub-perf-lead): the tight bound is
    /// deferred to Build H with #722. The hold and the idle lateness are
    /// always printed.
    const HELD_BOUND: Duration = Duration::from_millis(400);

    /// The store list runs this many times; its LEAST hold is bounded
    /// ([`LIST_HELD_MIN_BOUND`]), which filters out a run the host preempted.
    const LIST_RUNS: usize = 3;

    /// The bound on the store list's least hold over [`LIST_RUNS`] runs
    /// (hub-perf-lead, 2026-12-02). Measured on gpu-server-002: patched
    /// 54-177 ms per run (the most at load ~40); with only the store read
    /// (`list_filtered_prefix`) back on the worker, as the revert check
    /// restores it, 357-729 ms at load ~23 (the 533-722 ms before
    /// HF-list-prefix had its task and handle lookups inline too). A single
    /// run's 400 ms bound did not separate them; the least of three does.
    const LIST_HELD_MIN_BOUND: Duration = Duration::from_millis(250);

    /// Production 0.6.18 HF6: a status-filtered list over the whole store
    /// (20,000 rows here), and the serialization of such a page, run their
    /// per-row work on the blocking pool. Measured on a 1-worker runtime beside
    /// a 5 ms probe (the HF6 harness, made an assertion): each takes at least
    /// 60 ms (the premise). The store list runs [`LIST_RUNS`] times and its
    /// least hold stays under [`LIST_HELD_MIN_BOUND`] (250 ms); the
    /// serialization holds the worker under [`HELD_BOUND`] (400 ms). Every
    /// hold is printed with the probe's own lateness on this runtime and
    /// host, measured first while the worker only awaits
    /// ([`IDLE_LATENESS_SPAN`]).
    ///
    /// HF-list-prefix: the bound is absolute, not a share of the list's time.
    /// The store's read decoded every row (`list_filtered_prefix`) on the
    /// worker, about a third of the list's time (0.5-0.7 s here), which the
    /// relative bound let through; it now runs on the blocking pool too.
    ///
    /// Revert checks, each alone: run `list_filtered_prefix` on the worker
    /// again (`models.rs`), and the store list holds it for hundreds of
    /// milliseconds; run `off_worker`'s work inline, and the store list holds
    /// the worker for about its whole time (the harness measured 1.2 s of
    /// 2.4 s), and the serialization for all of it.
    #[test]
    #[serial_test::parallel(env)]
    // Every hold is printed (stderr; nextest shows it on failure, or with
    // --no-capture): the measurement series behind the bounds.
    #[allow(clippy::disallowed_methods)]
    fn the_store_list_and_its_serialization_run_off_the_async_worker() {
        const SESSIONS: usize = 30_000;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let db = Arc::new(
                ah_local_db::Database::open_sqlite_path(
                    &dir.path().join("daemon.sqlite"),
                    &Default::default(),
                )
                .await
                .expect("a database"),
            );
            let now = Utc::now();
            let sample = super::tests::test_session("sample", SessionStatus::Running, now);
            let agent_config = serde_json::to_string(&sample.agent).expect("agent config");
            let mut tx = db.pool().begin().await.expect("tx");
            for index in 0..SESSIONS {
                let status = if index % 3 == 0 { "completed" } else { "running" };
                sqlx::query(
                    "INSERT INTO sessions (id, org_id, status, started_at, agent_config) \
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(format!("hf6-{index:06}"))
                .bind(ah_local_db::DEFAULT_TENANT_ID)
                .bind(status)
                .bind(
                    (now - chrono::Duration::seconds(i64::try_from(index).expect("index")))
                        .to_rfc3339(),
                )
                .bind(&agent_config)
                .execute(&mut *tx)
                .await
                .expect("insert a session");
            }
            tx.commit().await.expect("commit");
            let store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(&db)));

            let filters = FilterQuery {
                status: Some("running".to_string()),
                ..FilterQuery::default()
            };
            let (_, idle, ()) =
                took_and_held(async { tokio::time::sleep(IDLE_LATENESS_SPAN).await }).await;
            let mut holds = Vec::with_capacity(LIST_RUNS);
            let mut snapshot = None;
            for run in 1..=LIST_RUNS {
                let (took, held, listed) = took_and_held({
                    let store = Arc::clone(&store);
                    let filters = filters.clone();
                    async move {
                        store
                            .list_session_prefix_for_team(
                                &filters,
                                ah_local_db::DEFAULT_TENANT_ID,
                                None,
                                true,
                                None,
                            )
                            .await
                            .expect("the list")
                    }
                })
                .await;
                assert_eq!(
                    listed.sessions.len(),
                    SESSIONS - SESSIONS.div_ceil(3),
                    "every running row"
                );
                assert!(took >= Duration::from_millis(60), "premise: the store list took {took:?}");
                eprintln!(
                    "store list run {run}: held the async worker {held:?} of its {took:?} (idle lateness {idle:?})"
                );
                holds.push(held);
                snapshot = Some(listed);
            }
            let snapshot = snapshot.expect("the store list ran");
            let least = holds.iter().min().copied().unwrap_or_default();
            assert!(
                least < LIST_HELD_MIN_BOUND,
                "the store list held the async worker at least {least:?} over {LIST_RUNS} runs \
                 {holds:?} (the probe's idle lateness {idle:?})"
            );

            let response = SessionListResponse {
                items: snapshot.sessions,
                next_page: None,
                total: Some(u32::try_from(snapshot.total).expect("total")),
                offset: None,
            };
            let expected = serde_json::to_vec(&response).expect("the inline bytes");
            let (took, held, bytes) =
                took_and_held(async move { serialize_off_worker(response).await.expect("bytes") })
                    .await;
            assert_eq!(bytes, expected, "the same bytes as inline");
            assert!(took >= Duration::from_millis(60), "premise: serializing took {took:?}");
            eprintln!("serializing held the async worker {held:?} of its {took:?} (idle lateness {idle:?})");
            assert!(
                held < HELD_BOUND,
                "serializing held the async worker {held:?} of its {took:?} \
                 (the probe's idle lateness {idle:?})"
            );
        });
    }
}

#[cfg(test)]
mod off_worker_cancel_tests {
    use super::*;

    /// Production 0.6.18 (lane2, a stop at 03:55Z): a blocking task the
    /// shutting-down runtime cancelled made `off_worker` panic its worker
    /// ("the session list's blocking section did not run: ... cancelled"),
    /// and the stop then hung. A cancelled task is now a `503` error, so the
    /// request ends.
    ///
    /// The cancelled `JoinError` is made certain by aborting a task that
    /// never finishes: the same error a shutdown gives a blocking task's
    /// handle, which [`joined`] maps (a shutdown's own timing is the
    /// runtime's).
    ///
    /// Revert check: map a cancelled task to a panic again (as before), and
    /// the test panics.
    #[test]
    #[serial_test::parallel(env)]
    fn a_task_the_runtime_cancelled_is_an_error_not_a_panic() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let result = runtime.block_on(async {
            let handle = tokio::spawn(std::future::pending::<u32>());
            handle.abort();
            joined(handle).await
        });
        assert!(
            matches!(result, Err(ServerError::ServiceUnavailable(_))),
            "a cancelled task is a 503, got {result:?}"
        );
    }
}
