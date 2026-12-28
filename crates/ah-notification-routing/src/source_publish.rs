// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publishing from outside the substrate (`specs/Notification-Routing.md`
//! § Publish from outside the substrate): a process that runs outside every
//! Agent Harbor session (a systemd timer, a monitoring script, a CI job)
//! publishes to one agent session with a **source token** the operator
//! issued.
//!
//! This module holds the two halves of that, both mounted on the routes of
//! [`crate::handlers::notifications_router`]:
//!
//! * **The tokens** (`/api/v1/notification-source-tokens`): issued, listed
//!   and revoked by the operator only ([`OperatorCredential`]); stored hashed
//!   ([`crate::store::SourceToken`]); the secret shown once.
//! * **The publish** (`POST /api/v1/notifications` with a session recipient,
//!   or with a token): [`publish_from_outside`], in this order, writing
//!   nothing until every check passed:
//!   1. the token authenticates in the request's organization (`401`
//!      without one, even on a single-user hub's open tenant zero);
//!   2. it names the kind and the recipient reference (`403`, naming which);
//!   3. an `AlertsDigest` is addressed to a `responsibility:<label>` (`422`);
//!   4. an `idempotency_key` is present (`400`), and a key already used by
//!      the same token returns the first notification (`200`) and publishes
//!      nothing new;
//!   5. `expires_at` gets the kind's default and is refused past it (`400`);
//!   6. the reference resolves once, in the token's organization, to one
//!      session whose record is that organization's ([`SessionRecipientResolver`]:
//!      `404`/`409`/`410`/`422` from Session-Handles.md SH-AREQ9, `403` for
//!      another organization's session);
//!   7. the notification is stored with `trust: external`, `source:
//!      external_service { token_name }` and the resolved session id.
//!
//! The stored notification stays `pending`: the router gives a session
//! recipient no delivery at all, so it can never fall through to a person
//! (`crate::router::BasicNotificationRouter::publish_inner`). Its holder is
//! told through [`crate::agent_session_duties::HolderFeed`]: the hub sends
//! the holder's daemon the responsibility's standing entry
//! (Agent-Notification-Channel.md ANC-AREQ3), which that daemon writes into
//! the session's queue.

use crate::handlers::{CodedRefusal, HandlerError, NotificationApiState, TenantId, build_router};
use crate::model::{
    NewNotification, Notification, NotificationRecipient, NotificationSource, Trust,
};
use crate::router::{NotificationRouter, RouterError};
use crate::store::{NewSourceToken, SourceToken, SourceTokenCreation, StoreError};
use async_trait::async_trait;
use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use chrono::Utc;
use serde::Deserialize;

/// The header a publisher may carry its source token in. The token is also
/// accepted as `Authorization: Bearer ahsrc_…`, which a hub without REST
/// authentication passes through untouched; on a hub that authenticates
/// REST requests, `Authorization` carries the caller's REST credential and
/// the token travels in this header.
pub const SOURCE_TOKEN_HEADER: &str = "x-ah-source-token";

/// The prefix of a reference that names a responsibility
/// (`specs/Session-Handles.md` SH-AREQ9).
const RESPONSIBILITY_PREFIX: &str = "responsibility:";

/// The longest `idempotency_key` accepted.
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 256;

/// Marks a request made by the hub's operator, which alone may issue, list
/// and revoke source tokens. The REST server inserts it for a request that
/// carries the person's UI credential, or that its REST authentication
/// validated; never on a single-user hub's open tenant-zero path, since a
/// token issued there would let anyone who can reach the port write into an
/// agent's context.
#[derive(Debug, Clone, Copy)]
pub struct OperatorCredential;

/// Why a session reference names no session a publisher may address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRefusal {
    /// The HTTP status the route answers with: `404`, `403`, `409`, `410`,
    /// `422`, or `503` when the hub cannot resolve references at all.
    pub status: u16,
    /// The machine-readable code (SH-AREQ9's codes for a responsibility).
    pub code: String,
    /// A message for the producer.
    pub detail: String,
    /// The resolver's own body (a `ResponsibilityRefusal`, the candidates of
    /// an ambiguous reference), passed on as `refusal`.
    pub body: Option<serde_json::Value>,
}

/// Resolves a session recipient's reference, once, at publish. The REST
/// server implements it over Session-Handles' resolver
/// (`ah_rest_server::session_handles::resolve_reference_with`): this crate
/// does not depend on the session store.
#[async_trait]
pub trait SessionRecipientResolver: Send + Sync {
    /// The id of the one session `reference` names in `org_id` now, whose
    /// record belongs to `org_id`; or why there is none.
    async fn resolve(&self, org_id: &str, reference: &str) -> Result<String, SessionRefusal>;
}

impl From<SessionRefusal> for HandlerError {
    fn from(refusal: SessionRefusal) -> Self {
        let coded = CodedRefusal {
            code: refusal.code,
            detail: refusal.detail,
            refusal: refusal.body,
        };
        match refusal.status {
            403 => HandlerError::CodedForbidden(coded),
            404 => HandlerError::CodedNotFound(coded),
            409 => HandlerError::Conflict(coded),
            410 => HandlerError::Gone(coded),
            422 => HandlerError::Unprocessable(coded),
            503 => HandlerError::ServiceUnavailable(coded.detail),
            _ => HandlerError::Internal(format!("{}: {}", coded.code, coded.detail)),
        }
    }
}

/// The source token the request presents, if any: [`SOURCE_TOKEN_HEADER`],
/// else `Authorization: Bearer ahsrc_…`. A bearer credential of another
/// shape is not a source token (it is the hub's REST credential, which its
/// middleware validated).
fn presented_secret(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get(SOURCE_TOKEN_HEADER) {
        return Some(value.to_str().unwrap_or_default().trim().to_string());
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_credential)
        .filter(|token| token.starts_with(crate::store::SOURCE_TOKEN_PREFIX))
        .map(str::to_string)
}

/// The credential of an `Authorization: Bearer` header, by the hub's one
/// rule for it (`ah_rest_server::auth::scheme_credential`, which this crate
/// does not depend on): the scheme word `Bearer` in any case, exactly one
/// space, and a credential that is not empty and holds no whitespace.
/// Anything else (a repeated scheme word, two spaces, a space after the
/// credential) presents no source token.
fn bearer_credential(authorization: &str) -> Option<&str> {
    let (word, credential) = authorization.split_once(' ')?;
    if !word.eq_ignore_ascii_case("Bearer")
        || credential.is_empty()
        || credential.contains(char::is_whitespace)
    {
        return None;
    }
    Some(credential)
}

/// The token the request presents, authenticated in `org_id`. `Ok(None)`
/// when it presents none; `401` when it presents one that authenticates
/// nothing here (unknown, revoked, or issued in another organization).
pub(crate) async fn authenticate_presented(
    state: &NotificationApiState,
    org_id: &str,
    headers: &HeaderMap,
) -> Result<Option<SourceToken>, HandlerError> {
    let Some(secret) = presented_secret(headers) else {
        return Ok(None);
    };
    match state.store.authenticate_source_token(org_id, &secret).await? {
        Some(token) => Ok(Some(token)),
        None => Err(HandlerError::Unauthorized(CodedRefusal::new(
            "source_token_invalid",
            "the source token is unknown, revoked, or issued in another organization",
        ))),
    }
}

/// Publish `body` for a process outside the substrate. See the module docs
/// for the order of the checks; nothing is written before the last one.
pub(crate) async fn publish_from_outside(
    state: &NotificationApiState,
    org_id: &str,
    token: Option<SourceToken>,
    mut body: NewNotification,
) -> Result<(StatusCode, Json<Notification>), HandlerError> {
    // 1. A token, always: tenant zero's open path does not extend here.
    let Some(token) = token else {
        return Err(HandlerError::Unauthorized(CodedRefusal::new(
            "source_token_required",
            "publishing to an agent session needs a source token \
             (`ah notify source-token create`), sent as `X-AH-Source-Token: <token>` or \
             `Authorization: Bearer <token>`",
        )));
    };

    // 2. The token's scope: its recipients are session references, so any
    //    other recipient is one it does not name.
    let reference = match &body.recipient {
        NotificationRecipient::Session {
            reference,
            session_id,
        } => {
            if session_id.is_some() {
                return Err(HandlerError::BadRequest(
                    "recipient.id.session_id is set by the hub when it resolves the reference; \
                     send only the reference"
                        .to_string(),
                ));
            }
            reference.clone()
        }
        other => {
            return Err(HandlerError::CodedForbidden(CodedRefusal::new(
                "source_token_recipient_not_allowed",
                format!(
                    "source token `{}` addresses session references only, not a {} recipient",
                    token.name,
                    other.kind_str()
                ),
            )));
        }
    };
    let kind_name = crate::store::notification_kind_as_str(body.kind);
    if !token.allows_kind(body.kind) {
        return Err(HandlerError::CodedForbidden(CodedRefusal::new(
            "source_token_kind_not_allowed",
            format!(
                "source token `{}` may not publish kind `{kind_name}`",
                token.name
            ),
        )));
    }
    if !token.allows_recipient(&reference) {
        return Err(HandlerError::CodedForbidden(CodedRefusal::new(
            "source_token_recipient_not_allowed",
            format!(
                "source token `{}` may not address recipient `{reference}`",
                token.name
            ),
        )));
    }

    // 3. A digest is for the holder of a responsibility and no one else
    //    (Agent-Notification-Channel.md ANC-AREQ3): never a session id or a
    //    handle, which would outlive the duty.
    if body.kind == crate::model::NotificationKind::AlertsDigest
        && !reference.starts_with(RESPONSIBILITY_PREFIX)
    {
        return Err(HandlerError::Unprocessable(CodedRefusal::new(
            "digest_needs_a_responsibility",
            format!(
                "an `AlertsDigest` is addressed to `responsibility:<label>`, not `{reference}`"
            ),
        )));
    }

    // 4. Idempotency: required, and a replay publishes nothing new.
    let key = match body.idempotency_key.as_deref().map(str::trim) {
        Some(key) if !key.is_empty() && key.chars().count() <= MAX_IDEMPOTENCY_KEY_CHARS => {
            key.to_string()
        }
        Some(key) if !key.is_empty() => {
            return Err(HandlerError::BadRequest(format!(
                "idempotency_key has at most {MAX_IDEMPOTENCY_KEY_CHARS} characters"
            )));
        }
        _ => {
            return Err(HandlerError::BadRequest(
                "idempotency_key is required when publishing with a source token: a retried \
                 POST with the same key returns the first notification"
                    .to_string(),
            ));
        }
    };
    body.idempotency_key = Some(key.clone());
    if let Some(first) = replayed(state, org_id, &token, &key).await? {
        return Ok((StatusCode::OK, Json(first)));
    }

    // 5. Expiry: the kind's default, and nothing later.
    let now = Utc::now();
    if let Some(limit) = body.kind.default_expiry() {
        let latest = now + limit;
        match body.expires_at {
            None => body.expires_at = Some(latest),
            Some(at) if at > latest => {
                return Err(HandlerError::BadRequest(format!(
                    "expires_at {at} is later than `{kind_name}` allows: at most {} hours after \
                     publishing ({latest})",
                    limit.num_hours()
                )));
            }
            Some(_) => {}
        }
    }
    if body.expires_at.is_some_and(|at| at <= now) {
        return Err(HandlerError::BadRequest(
            "expires_at is in the past".to_string(),
        ));
    }

    // 6. Resolve once, in the token's organization; the resolver refuses a
    //    session whose record is another organization's.
    let Some(resolver) = state.session_resolver.as_ref() else {
        return Err(HandlerError::ServiceUnavailable(
            "this hub cannot resolve session references".to_string(),
        ));
    };
    let session_id = resolver.resolve(&token.org_id, &reference).await?;
    tracing::info!(
        target: "ah_audit",
        event = "external_publish_resolved",
        token = %token.name,
        reference = %reference,
        session_id = %session_id,
        "a source token's session recipient resolved",
    );

    // 7. Store it: the source is the token's, never the body's.
    body.recipient = NotificationRecipient::Session {
        reference,
        session_id: Some(session_id),
    };
    body.source = NotificationSource::ExternalService {
        token_name: token.name.clone(),
    };
    body.trust = Trust::External;
    // Nothing answers a notification published from outside: the holder
    // acknowledges it (`ah notify ack`), which completes it.
    body.expect_response = false;
    body.response_schema = None;
    let router = build_router(state, &token.org_id);
    match router.publish(body).await {
        Ok(notification) => {
            // Its responsibility's count changed: the holder's daemon is sent
            // the standing entry's new condition (Agent-Notification-Channel.md
            // ANC-AREQ3). A replay above restates nothing.
            if let (Some(feed), Some(reference)) = (
                state.holder_feed.as_ref(),
                crate::agent_session_duties::digest_reference(&notification),
            ) {
                feed.restate(&token.org_id, reference);
            }
            Ok((StatusCode::CREATED, Json(notification)))
        }
        // A concurrent publish with the same key won the unique index
        // (`notifications_idempotency`): this one is its replay.
        Err(RouterError::Store(StoreError::Db(sqlx::Error::Database(db))))
            if db.is_unique_violation() =>
        {
            match replayed(state, org_id, &token, &key).await? {
                Some(first) => Ok((StatusCode::OK, Json(first))),
                None => Err(HandlerError::Internal(
                    "idempotency_key collided with a notification that is gone".to_string(),
                )),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// The notification `token` already published under `key`, if any. A key
/// another publisher used is a `409`: returning that notification would show
/// it to this token's holder.
async fn replayed(
    state: &NotificationApiState,
    org_id: &str,
    token: &SourceToken,
    key: &str,
) -> Result<Option<Notification>, HandlerError> {
    let Some(first) = state.store.find_by_idempotency_key(org_id, key).await? else {
        return Ok(None);
    };
    match &first.source {
        NotificationSource::ExternalService { token_name } if *token_name == token.name => {
            Ok(Some(first))
        }
        _ => Err(HandlerError::Conflict(CodedRefusal::new(
            "idempotency_key_in_use",
            "idempotency_key is already used by another publisher; choose another key",
        ))),
    }
}

// ============================================================================
// /api/v1/notification-source-tokens
// ============================================================================

/// Body of `POST /api/v1/notification-source-tokens`.
#[derive(Debug, Deserialize)]
pub struct CreateSourceTokenBody {
    #[serde(flatten)]
    pub token: NewSourceToken,
    /// The organization to issue it in (default: the caller's). Only the
    /// caller's own is accepted: an operator issues a tenant's tokens from
    /// that tenant.
    #[serde(default)]
    pub tenant: Option<String>,
}

fn require_operator(operator: Option<Extension<OperatorCredential>>) -> Result<(), HandlerError> {
    if operator.is_some() {
        return Ok(());
    }
    Err(HandlerError::CodedForbidden(CodedRefusal::new(
        "operator_credential_required",
        "source tokens are issued, listed and revoked by the hub's operator: run `ah notify \
         source-token` on the hub, which signs in over the daemon's control socket, or \
         authenticate to the hub's REST API",
    )))
}

pub(crate) async fn create_source_token(
    Extension(tenant): Extension<TenantId>,
    operator: Option<Extension<OperatorCredential>>,
    State(state): State<NotificationApiState>,
    Json(body): Json<CreateSourceTokenBody>,
) -> Result<(StatusCode, Json<SourceTokenCreation>), HandlerError> {
    require_operator(operator)?;
    if let Some(requested) = body.tenant.as_deref() {
        if requested != tenant.0 {
            return Err(HandlerError::CodedForbidden(CodedRefusal::new(
                "source_token_tenant_not_allowed",
                format!(
                    "a token is issued in the caller's own tenant; issue it for `{requested}` \
                     from that tenant"
                ),
            )));
        }
    }
    body.token.validate().map_err(HandlerError::BadRequest)?;
    let created = match state.store.create_source_token(&tenant.0, &body.token).await {
        Ok(created) => created,
        Err(StoreError::SourceTokenNameTaken(name)) => {
            return Err(HandlerError::Conflict(CodedRefusal::new(
                "source_token_name_taken",
                format!(
                    "a source token named `{name}` is already issued; revoke it first \
                     (`ah notify source-token revoke {name}`)"
                ),
            )));
        }
        Err(error) => return Err(error.into()),
    };
    tracing::info!(
        target: "ah_audit",
        event = "source_token_issued",
        org_id = %tenant.0,
        token = %created.token.name,
        "issued a notification source token",
    );
    Ok((StatusCode::CREATED, Json(created)))
}

pub(crate) async fn list_source_tokens(
    Extension(tenant): Extension<TenantId>,
    operator: Option<Extension<OperatorCredential>>,
    State(state): State<NotificationApiState>,
) -> Result<Json<Vec<SourceToken>>, HandlerError> {
    require_operator(operator)?;
    Ok(Json(state.store.list_source_tokens(&tenant.0).await?))
}

pub(crate) async fn revoke_source_token(
    Extension(tenant): Extension<TenantId>,
    operator: Option<Extension<OperatorCredential>>,
    State(state): State<NotificationApiState>,
    Path(name): Path<String>,
) -> Result<StatusCode, HandlerError> {
    require_operator(operator)?;
    if state.store.revoke_source_token(&tenant.0, &name).await? {
        tracing::info!(
            target: "ah_audit",
            event = "source_token_revoked",
            org_id = %tenant.0,
            token = %name,
            "revoked a notification source token",
        );
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(HandlerError::NotFound(format!(
            "no source token named `{name}`"
        )))
    }
}

#[cfg(test)]
mod bearer_credential_tests {
    use super::*;

    fn presented(authorization: &str) -> Option<String> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            authorization.parse().expect("a header value"),
        );
        presented_secret(&headers)
    }

    /// A source token in `Authorization` is read by the hub's one Bearer
    /// rule: the scheme word in any case, exactly one space, a credential
    /// holding no whitespace.
    ///
    /// Mutation: strip `Bearer ` and trim, as before, and the two-space and
    /// lower-case rows go red.
    #[test]
    fn a_source_token_is_read_by_the_hubs_bearer_rule() {
        let token = format!("{}abc", crate::store::SOURCE_TOKEN_PREFIX);
        for scheme in ["Bearer", "bearer", "BEARER"] {
            assert_eq!(
                presented(&format!("{scheme} {token}")),
                Some(token.clone()),
                "vacuity: {scheme}"
            );
        }
        for header in [
            format!("Bearer Bearer {token}"),
            format!("Bearer  {token}"),
            format!("Bearer {token} x"),
        ] {
            assert_eq!(presented(&header), None, "no source token: {header:?}");
        }
        assert_eq!(bearer_credential(&format!("Bearer {token} ")), None);
        assert_eq!(bearer_credential("Bearer "), None);
    }
}
