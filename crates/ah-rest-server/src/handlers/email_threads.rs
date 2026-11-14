// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST routes for the record of each external email thread an agent conducts
//! (`specs/Communication-Channels.md` EML-AREQ3). The behavior lives in
//! [`crate::email_correspondence`]; these handlers tell a person from an agent
//! by the validated credential ([`resolve_caller`]) and scope everything to the
//! caller's organization. A person sees every thread of the organization; an
//! agent only the threads it owns, and an unowned one is "not found".
//!
//! Routes:
//! - GET    /api/v1/email/threads                                  - the threads, those on our turn first
//! - GET    /api/v1/email/threads/{id}                             - one thread with its replies
//! - PATCH  /api/v1/email/threads/{id}                             - set what was asked
//! - PUT    /api/v1/email/threads/{id}/follow-up                   - set the follow-up (a one-shot scheduled task)
//! - DELETE /api/v1/email/threads/{id}/follow-up                   - cancel it
//! - POST   /api/v1/email/threads/{id}/replies/{messageId}/record  - record what a reply says
//! - POST   /api/v1/email/threads/{id}/close                       - close the thread with its outcome

use crate::email_correspondence;
use crate::error::ServerResult;
use crate::handlers::approvals::resolve_caller;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    CloseThreadRequest, EmailThreadList, EmailThreadQuery, EmailThreadView, RecordReplyRequest,
    ScheduleFollowUpRequest, UpdateThreadRequest,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};

/// GET /api/v1/email/threads
///
/// The threads the caller may see, those on our turn (a reply to act on) first;
/// each says whose turn it is, when the last message went out, the next
/// follow-up and how many replies are still new. `?turn=`, `?needsAttention=`
/// and `?limit=` narrow it.
pub async fn list_email_threads(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Query(query): Query<EmailThreadQuery>,
) -> ServerResult<Json<EmailThreadList>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::list_threads(&state, &tenant, &caller, &query)
        .await
        .map(Json)
}

/// GET /api/v1/email/threads/{id}
///
/// One thread with its replies, each `new` until its summary is recorded.
pub async fn get_email_thread(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::get_thread(&state, &tenant, &caller, &id).await.map(Json)
}

/// PATCH /api/v1/email/threads/{id}
///
/// Set what was asked (the thread's subject until someone records better).
pub async fn update_email_thread(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateThreadRequest>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::update_thread(&state, &tenant, &caller, &id, body)
        .await
        .map(Json)
}

/// PUT /api/v1/email/threads/{id}/follow-up
///
/// Set the follow-up of a thread that waits on its counterparty: a one-shot
/// Scheduled Task (`at` trigger) that, when it passes with no reply, prepares a
/// reminder which waits on an approval request unless a capability grant of the
/// owning session covers it. Replaces the pending follow-up; a reply deletes it.
pub async fn put_email_thread_follow_up(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ScheduleFollowUpRequest>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::schedule_follow_up(&state, &tenant, &caller, &id, body)
        .await
        .map(Json)
}

/// DELETE /api/v1/email/threads/{id}/follow-up
///
/// Cancel the pending follow-up (its scheduled task is deleted). Cancelling
/// when none is pending is not an error.
pub async fn delete_email_thread_follow_up(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::cancel_follow_up(&state, &tenant, &caller, &id)
        .await
        .map(Json)
}

/// POST /api/v1/email/threads/{id}/replies/{messageId}/record
///
/// Record what a reply says: the reply is `recorded` from then on and shown
/// with the summary.
pub async fn record_email_thread_reply(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path((id, message_id)): Path<(String, String)>,
    Json(body): Json<RecordReplyRequest>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::record_reply_summary(&state, &tenant, &caller, &id, &message_id, body)
        .await
        .map(Json)
}

/// POST /api/v1/email/threads/{id}/close
///
/// Close the thread with its outcome (a quote, an order, a refusal, no answer,
/// other). Its pending follow-up is cancelled.
pub async fn close_email_thread(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<CloseThreadRequest>,
) -> ServerResult<Json<EmailThreadView>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_correspondence::close_thread(&state, &tenant, &caller, &id, body)
        .await
        .map(Json)
}
