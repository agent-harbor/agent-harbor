// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operator-trusted front-end decides approval requests itself
//! (`specs/Interactive-Login-Requests.md` APR-AREQ12, proposed 2026-12-02;
//! OPERATOR DIRECTION 2026-12-01).
//!
//! The person enrols a front-end once, with the APR-AREQ6 confirmation
//! (`POST /api/v1/approval-front-ends`): the server keeps the public half of a
//! P-256 decision key that the front-end's platform holds and uses only after
//! confirming the person (a Secure Enclave, Windows Hello or TPM key). To
//! decide a request, the front-end asks for a single-use **decision challenge**
//! bound to the request and the decision
//! (`POST /api/v1/approval-requests/{id}/decision-challenge`), has the platform
//! sign the bytes the server gave, and sends the ordinary decision with its
//! name, the challenge and the signature in the `Ah-Front-End`,
//! `Ah-Decision-Challenge` and `Ah-Decision-Signature` headers. The decision
//! route ([`verify_decision`]) accepts that in place of the person credential
//! only when every check holds; anything else is refused with `403` and
//! audited, and the request stays pending.
//!
//! A passkey (WebAuthn) front-end signs a different message (its
//! authenticator data and client data); it is not accepted here yet.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_local_db::{ApprovalFrontEnds, FrontEndEnrolled, LoginRequestRecord, TenantContext};
use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalFrontEnd, ApprovalFrontEndList, DecisionChallenge,
    EnrolApprovalFrontEnd,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, Method},
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};

use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{Caller, load_request, refuse, resolve_caller, timestamp};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// How long a decision challenge is accepted.
pub const DECISION_CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);

/// The first line of every signed decision: what the bytes are, and their
/// version.
const SIGNED_MESSAGE_PREFIX: &str = "ah-approval-decision-v1";

/// The header naming the front-end that signed a decision.
pub const FRONT_END_HEADER: &str = "ah-front-end";
/// The header carrying the decision challenge.
pub const CHALLENGE_HEADER: &str = "ah-decision-challenge";
/// The header carrying the platform's signature.
pub const SIGNATURE_HEADER: &str = "ah-decision-signature";

/// One issued decision challenge.
#[derive(Debug, Clone)]
struct Issued {
    org: String,
    request_id: String,
    decision_digest: String,
    expires: Instant,
}

/// The decision challenges this server issued and has not seen used. Each is
/// taken out when it is first presented, whatever comes of it, so a challenge
/// decides at most one request once.
#[derive(Debug, Default)]
pub struct DecisionChallenges {
    issued: Mutex<HashMap<String, Issued>>,
}

impl DecisionChallenges {
    /// Issue a challenge for `decision_digest` on `request_id` of `org`.
    fn issue(&self, org: &str, request_id: &str, decision_digest: &str) -> (String, Instant) {
        let mut bytes = [0u8; 32];
        rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
        let challenge = URL_SAFE_NO_PAD.encode(bytes);
        let now = Instant::now();
        let expires = now + DECISION_CHALLENGE_TTL;
        if let Ok(mut issued) = self.issued.lock() {
            issued.retain(|_, entry| entry.expires > now);
            issued.insert(
                challenge.clone(),
                Issued {
                    org: org.to_string(),
                    request_id: request_id.to_string(),
                    decision_digest: decision_digest.to_string(),
                    expires,
                },
            );
        }
        (challenge, expires)
    }

    /// Take `challenge` out, if it was issued and has not expired.
    fn take(&self, challenge: &str) -> Option<Issued> {
        let mut issued = self.issued.lock().ok()?;
        let entry = issued.remove(challenge)?;
        (entry.expires > Instant::now()).then_some(entry)
    }
}

/// The SHA-256 (hex) of what a decision says: the verdict, the edited text
/// and the reason, as the decision route reads them. A challenge asked for one
/// decision does not sign another.
pub fn decision_digest(decision: &ApprovalDecisionRequest) -> String {
    let canonical = serde_json::json!({
        "decision": decision.decision,
        "editedText": decision.edited_text,
        "reason": decision.reason,
    });
    hex::encode(Sha256::digest(canonical.to_string().as_bytes()))
}

/// The bytes a front-end's platform signs for `challenge` on `request_id`.
pub fn signed_message(request_id: &str, challenge: &str, decision_digest: &str) -> Vec<u8> {
    format!("{SIGNED_MESSAGE_PREFIX}\n{request_id}\n{challenge}\n{decision_digest}").into_bytes()
}

/// Whether `signature` (base64url; DER, or the fixed 64-byte `r || s`) is an
/// ECDSA P-256 / SHA-256 signature of `message` by `public_key` (base64url,
/// an uncompressed or compressed SEC1 point).
pub fn signature_verifies(public_key: &str, message: &[u8], signature: &str) -> bool {
    use p256::ecdsa::signature::Verifier as _;
    use p256::ecdsa::{Signature, VerifyingKey};
    let Ok(key_bytes) = URL_SAFE_NO_PAD.decode(public_key.trim_end_matches('=')) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_sec1_bytes(&key_bytes) else {
        return false;
    };
    let Ok(signature_bytes) = URL_SAFE_NO_PAD.decode(signature.trim_end_matches('=')) else {
        return false;
    };
    let parsed =
        Signature::from_der(&signature_bytes).or_else(|_| Signature::from_slice(&signature_bytes));
    match parsed {
        Ok(signature) => key.verify(message, &signature).is_ok(),
        Err(_) => false,
    }
}

/// The front-end signature a decision carries, when its headers name one.
pub struct FrontEndSignature {
    name: String,
    challenge: String,
    signature: String,
}

impl FrontEndSignature {
    /// The signature in `headers`: `None` when they name no front-end, an
    /// error when they name one without the challenge or the signature.
    pub fn from_headers(headers: &HeaderMap) -> ServerResult<Option<Self>> {
        let value = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let Some(name) = value(FRONT_END_HEADER) else {
            return Ok(None);
        };
        match (value(CHALLENGE_HEADER), value(SIGNATURE_HEADER)) {
            (Some(challenge), Some(signature)) => Ok(Some(Self {
                name,
                challenge,
                signature,
            })),
            _ => Err(ServerError::BadRequest(
                "a decision naming a front-end (Ah-Front-End) needs its Ah-Decision-Challenge and \
                 Ah-Decision-Signature"
                    .to_string(),
            )),
        }
    }
}

/// Check a front-end's signed decision on `record` in place of the person
/// credential (APR-AREQ12): the challenge was issued for this request and this
/// decision and is used now for the first time, the front-end is enrolled in
/// the organization and not revoked, and its key signed the challenge's bytes.
/// Returns the front-end's name and the person who enrolled it. A failed
/// check is refused with `403` and audited on the request.
pub(crate) async fn verify_decision(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    caller: &Caller,
    category: &str,
    decision: &ApprovalDecisionRequest,
    signed: &FrontEndSignature,
) -> ServerResult<(String, String)> {
    let org = tenant.org_id().as_str().to_string();
    let request_id = record.id.0.to_string();
    let digest = decision_digest(decision);
    let refusal = |reason: String| async move {
        refuse(
            state,
            tenant,
            record,
            caller,
            category,
            &format!("front-end {}: {reason} (APR-AREQ12)", signed.name),
        )
        .await
    };
    let Some(issued) = state.approval_front_end_challenges.take(&signed.challenge) else {
        return Err(refusal("the decision challenge is unknown, used or expired".into()).await);
    };
    if issued.org != org || issued.request_id != request_id {
        return Err(refusal("the decision challenge is for another request".into()).await);
    }
    if issued.decision_digest != digest {
        return Err(refusal("the decision challenge is for another decision".into()).await);
    }
    let mut tx = state
        .db
        .begin_tenant_tx(&org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let front_end = ApprovalFrontEnds::find(tx.as_mut(), &org, &signed.name)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let Some(front_end) = front_end else {
        drop(tx);
        return Err(refusal("not enrolled".into()).await);
    };
    if !front_end.is_active() {
        drop(tx);
        return Err(refusal("revoked".into()).await);
    }
    let message = signed_message(&request_id, &signed.challenge, &digest);
    if !signature_verifies(&front_end.public_key, &message, &signed.signature) {
        drop(tx);
        return Err(refusal("the signature does not verify with its decision key".into()).await);
    }
    ApprovalFrontEnds::record_use(tx.as_mut(), &org, &front_end.name)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
    tracing::info!(
        target: "ah_audit",
        event = "front_end_decision_verified",
        request_id = %request_id,
        front_end = %front_end.name,
        enrolled_by = %front_end.enrolled_by,
        "an enrolled front-end's signed decision was verified"
    );
    Ok((front_end.name, front_end.enrolled_by))
}

/// POST /api/v1/approval-requests/{id}/decision-challenge
///
/// A single-use challenge for the decision in the body, bound to this request,
/// for an enrolled front-end to have its platform sign (APR-AREQ12). It grants
/// nothing by itself.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/decision-challenge",
    params(("id" = String, Path, description = "The approval request id")),
    request_body = ApprovalDecisionRequest,
    responses(
        (status = 200, description = "A decision challenge and the bytes to sign", body = DecisionChallenge),
        (status = 404, description = "No such approval request", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The request is no longer pending", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn decision_challenge(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ApprovalDecisionRequest>,
) -> ServerResult<Json<DecisionChallenge>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    if !record.is_pending() {
        return Err(ServerError::Conflict(format!(
            "Cannot decide approval request in '{}' status",
            record.status
        )));
    }
    let org = tenant.org_id().as_str().to_string();
    let request_id = record.id.0.to_string();
    let digest = decision_digest(&body);
    let (challenge, expires) =
        state.approval_front_end_challenges.issue(&org, &request_id, &digest);
    let expires_at = chrono::Utc::now()
        + chrono::Duration::from_std(expires.saturating_duration_since(Instant::now()))
            .unwrap_or_default();
    Ok(Json(DecisionChallenge {
        signed_message: URL_SAFE_NO_PAD.encode(signed_message(&request_id, &challenge, &digest)),
        challenge,
        expires_at: timestamp(expires_at),
    }))
}

/// The person's operating-system confirmation for acting on front-end `name`
/// (APR-AREQ6): enrolling and revoking a front-end need it, as deciding a
/// request does. Only a single-user server can ask the person's operating
/// system; a hosted server's front-ends are passkeys, which are not enrolled
/// here yet.
async fn confirm_person(
    state: &AppState,
    tenant: &TenantContext,
    headers: &HeaderMap,
    method: &Method,
    name: &str,
    purpose: &str,
) -> ServerResult<()> {
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        return Err(ServerError::Forbidden(
            "a hosted server's front-ends decide with a passkey (APR-AREQ12), which is not \
             enrolled through this route yet"
                .to_string(),
        ));
    }
    let Some(credential) = crate::data_auth::person_ui_credential(state, headers, method) else {
        return Err(ServerError::Forbidden(format!(
            "{purpose} approval front-end {name} needs the person credential (APR-AREQ6): a \
             signed-in Agent Harbor UI confirmed by the operating system; this request carried \
             no UI credential"
        )));
    };
    let org = tenant.org_id().as_str().to_string();
    let reason = format!("confirm it is you {purpose} the approval front-end {name}");
    state
        .person_credentials
        .confirm(
            &org,
            &format!("approval-front-end:{name}"),
            &credential,
            &reason,
        )
        .await
        .map_err(|refusal| ServerError::Forbidden(refusal.0))
}

/// POST /api/v1/approval-front-ends
///
/// Enrol a front-end to decide approval requests itself (APR-AREQ12): its
/// name and the public half of its platform-held decision key. Needs the
/// person credential.
#[utoipa::path(
    post,
    path = "/api/v1/approval-front-ends",
    request_body = EnrolApprovalFrontEnd,
    responses(
        (status = 201, description = "Enrolled", body = ApprovalFrontEnd),
        (status = 400, description = "A malformed name or key", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "No person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The name is taken (revoked front-ends included)", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn enrol_front_end(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<EnrolApprovalFrontEnd>,
) -> ServerResult<(axum::http::StatusCode, Json<ApprovalFrontEnd>)> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    if caller.kind != ah_rest_api_contract::ApprovalActorKind::Person {
        return Err(ServerError::Forbidden(
            "an agent's credential cannot enrol an approval front-end".to_string(),
        ));
    }
    let key_ok = URL_SAFE_NO_PAD
        .decode(body.public_key.trim_end_matches('='))
        .ok()
        .is_some_and(|bytes| p256::ecdsa::VerifyingKey::from_sec1_bytes(&bytes).is_ok());
    if !key_ok {
        return Err(ServerError::BadRequest(
            "publicKey must be a P-256 public key: a SEC1 point, base64url".to_string(),
        ));
    }
    confirm_person(
        &state,
        &tenant,
        &headers,
        &Method::POST,
        &body.name,
        "enrolling",
    )
    .await?;
    let org = tenant.org_id().as_str().to_string();
    let mut tx = state
        .db
        .begin_tenant_tx(&org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let enrolled =
        ApprovalFrontEnds::enrol(tx.as_mut(), &org, &body.name, &body.public_key, &caller.id)
            .await
            .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    if enrolled == FrontEndEnrolled::NameTaken {
        return Err(ServerError::Conflict(format!(
            "the approval front-end name {} is taken (revoked front-ends keep their names)",
            body.name
        )));
    }
    let stored = ApprovalFrontEnds::find(tx.as_mut(), &org, &body.name)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::Internal("the enrolled front-end vanished".to_string()))?;
    tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
    tracing::info!(
        target: "ah_audit",
        event = "approval_front_end_enrolled",
        front_end = %stored.name,
        enrolled_by = %stored.enrolled_by,
        "an approval front-end was enrolled"
    );
    Ok((axum::http::StatusCode::CREATED, Json(view(stored))))
}

fn view(front_end: ah_local_db::ApprovalFrontEnd) -> ApprovalFrontEnd {
    ApprovalFrontEnd {
        name: front_end.name,
        enrolled_by: front_end.enrolled_by,
        enrolled_at: front_end.enrolled_at,
        last_used_at: front_end.last_used_at,
        revoked_at: front_end.revoked_at,
    }
}

/// GET /api/v1/approval-front-ends
///
/// The organization's enrolled front-ends, revoked ones included (APR-AREQ12).
#[utoipa::path(
    get,
    path = "/api/v1/approval-front-ends",
    responses((status = 200, description = "The front-ends, by name", body = ApprovalFrontEndList)),
    tag = "approval-requests"
)]
pub async fn list_front_ends(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<ApprovalFrontEndList>> {
    let org = tenant.org_id().as_str().to_string();
    let mut tx = state
        .db
        .begin_tenant_tx(&org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let front_ends = ApprovalFrontEnds::list(tx.as_mut(), &org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    Ok(Json(ApprovalFrontEndList {
        front_ends: front_ends.into_iter().map(view).collect(),
    }))
}

/// DELETE /api/v1/approval-front-ends/{name}
///
/// Revoke a front-end: its decisions are refused from then on (APR-AREQ12).
/// Needs the person credential.
#[utoipa::path(
    delete,
    path = "/api/v1/approval-front-ends/{name}",
    params(("name" = String, Path, description = "The front-end's name")),
    responses(
        (status = 204, description = "Revoked"),
        (status = 403, description = "No person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such front-end, or it was revoked before", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn revoke_front_end(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> ServerResult<axum::http::StatusCode> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    if caller.kind != ah_rest_api_contract::ApprovalActorKind::Person {
        return Err(ServerError::Forbidden(
            "an agent's credential cannot revoke an approval front-end".to_string(),
        ));
    }
    confirm_person(
        &state,
        &tenant,
        &headers,
        &Method::DELETE,
        &name,
        "revoking",
    )
    .await?;
    let org = tenant.org_id().as_str().to_string();
    let mut tx = state
        .db
        .begin_tenant_tx(&org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let revoked = ApprovalFrontEnds::revoke(tx.as_mut(), &org, &name)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
    if !revoked {
        return Err(ServerError::NotFound(format!(
            "no active approval front-end named {name}"
        )));
    }
    tracing::info!(
        target: "ah_audit",
        event = "approval_front_end_revoked",
        front_end = %name,
        actor = %caller.id,
        "an approval front-end was revoked"
    );
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Signer as _;
    use p256::ecdsa::{Signature, SigningKey};

    /// A signature verifies only with its own key, over its own bytes; DER and
    /// the fixed `r || s` form both verify; a malformed key or signature does
    /// not.
    ///
    /// @tag approval-requests
    /// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
    #[test]
    fn a_signature_verifies_only_with_its_key_and_its_bytes() {
        let key = SigningKey::from_slice(&[3; 32]).expect("key");
        let other = SigningKey::from_slice(&[4; 32]).expect("key");
        let public = URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        let message = signed_message("req-1", "challenge", "digest");
        let signature: Signature = key.sign(&message);
        let der = URL_SAFE_NO_PAD.encode(signature.to_der().as_bytes());
        let raw = URL_SAFE_NO_PAD.encode(signature.to_bytes());
        assert!(signature_verifies(&public, &message, &der));
        assert!(signature_verifies(&public, &message, &raw));
        let forged: Signature = other.sign(&message);
        assert!(!signature_verifies(
            &public,
            &message,
            &URL_SAFE_NO_PAD.encode(forged.to_der().as_bytes())
        ));
        assert!(!signature_verifies(
            &public,
            &signed_message("req-2", "challenge", "digest"),
            &der
        ));
        assert!(!signature_verifies("not a key", &message, &der));
        assert!(!signature_verifies(&public, &message, "not a signature"));
    }

    /// A challenge is taken out once: a second presentation finds nothing.
    /// It keeps the organization, request and decision it was issued for.
    ///
    /// @tag approval-requests
    /// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
    #[test]
    fn a_challenge_is_taken_once() {
        let challenges = DecisionChallenges::default();
        let (challenge, _) = challenges.issue("org", "req-1", "digest");
        let issued = challenges.take(&challenge).expect("issued");
        assert_eq!(
            (
                issued.org.as_str(),
                issued.request_id.as_str(),
                issued.decision_digest.as_str()
            ),
            ("org", "req-1", "digest")
        );
        assert!(challenges.take(&challenge).is_none(), "used once");
        assert!(challenges.take("never-issued").is_none());
    }
}
