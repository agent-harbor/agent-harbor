// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hosted person credential (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`, operator 2026-11-17; milestone AQ10
//! of `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! On a hosted (multi-tenant) deployment there is no operating system of the
//! person's for the server to ask (`crate::person_credential` asks it on a
//! single-user daemon). There the person confirms that it is them with a
//! WebAuthn passkey assertion with user verification
//! (<https://www.w3.org/TR/webauthn-3/>): Touch ID, Face ID, Windows Hello or
//! the authenticator's PIN, which the authenticator checks before it signs and
//! reports in the UV flag of the authenticator data
//! (<https://www.w3.org/TR/webauthn-3/#authdata-flags-uv>). An agent holds no
//! passkey of the person's and cannot answer that check.
//!
//! # Routes
//!
//! - `POST /api/v1/person-passkeys/registration/options` and
//!   `POST /api/v1/person-passkeys/registration`: register a passkey of the
//!   caller. Only the person's signed-in browser session may register one (a
//!   bearer credential, which automation can hold, is refused), and once the
//!   person has a passkey, another one is registered only with an assertion
//!   of an existing one ([`PersonPasskeyPurpose::PasskeyRegistration`]): a
//!   credential that reaches the person's session cannot add a passkey of its
//!   own and answer the checks with it.
//! - `POST /api/v1/person-passkeys/assertion/options` and
//!   `POST /api/v1/person-passkeys/assertion`: confirm one act with an
//!   assertion. For an approval request the challenge carries the request id,
//!   and the server then holds a confirmation for that request, bound to the
//!   caller's credential, for [`crate::person_credential::CONFIRMATION_TTL`]
//!   or until the request ends; the decision, the surface routes and the
//!   request-scoped noVNC proxy accept it (`handlers::approvals::
//!   require_person_credential`, `handlers::novnc_proxy`). Granting the
//!   payment capability, or making it a default, takes an assertion of its
//!   own each time (`crate::person_credential::require_person_for_payment`).
//!
//! # Verification
//!
//! Registration and assertion are verified by the relying-party checks of
//! [`crate::webui_passkey`] (`verify_registration`, `verify_assertion`), the
//! same code the single-user hub's WebUI passkey sign-in uses: the
//! `clientDataJSON` type and origin, the challenge, the RP ID hash, the User
//! Present and User Verified flags, the ES256 signature over
//! `authenticatorData || SHA-256(clientDataJSON)` (RustCrypto's `p256`), and
//! a signature counter that must increase. Here the challenge is also single
//! use (removed when it is redeemed, whatever the outcome), issued to one
//! caller's credential for one purpose, and the counter is recorded with a
//! compare-and-set, so of two assertions verified at once only one is
//! accepted. A counter that goes backwards disables the passkey (a cloned
//! authenticator, <https://www.w3.org/TR/webauthn-3/#sctn-sign-counter>).
//! Attestation statements are not verified: the server needs the key the
//! same authenticator signs with later, not a manufacturer's trust chain;
//! user verification is what the requirement asks of the authenticator.
//!
//! The relying party is the deployment's canonical front-door origin
//! (`platform.canonical_origin`, default
//! `ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN`): its host is the
//! RP ID and the origin a browser must report. A deployment without an
//! `https` origin (no port, a domain name) has no passkeys, does not meet
//! APR-AREQ6, and cannot grant the payment capability.
//!
//! # State
//!
//! Passkeys (public material only) are stored per organization and person in
//! `person_passkeys` (`ah_local_db::PersonPasskeys`, forced tenant RLS on
//! PostgreSQL, `ah-migrate`'s `REQUEST_SIGNED_TENANT_TABLES`). Challenges and
//! confirmations live in the memory of the server that issued them
//! ([`PasskeyCeremonies`], held by `crate::person_credential::
//! PersonCredentials`), like the single-user daemon's confirmations: a
//! deployment of several replicas routes a person's ceremony and the act it
//! confirms to one of them (a confirmation another replica does not hold is a
//! refusal, never an admission).
//!
//! Every refusal is audited: on the approval request when the ceremony names
//! one (`Refused`, naming APR-AREQ6), and always in the `ah_audit` log.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_local_db::{LoginRequestRecord, PersonPasskey, PersonPasskeys, Registered, TenantContext};
use ah_rest_api_contract::{
    ApprovalActorKind, PersonPasskeyAssertion, PersonPasskeyAssertionOptionsRequest,
    PersonPasskeyConfirmation, PersonPasskeyOptions, PersonPasskeyPurpose, PersonPasskeyRegistered,
    RegisterPersonPasskey,
};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rand::RngCore as _;
use sha2::{Digest as _, Sha256};

use crate::config::DeploymentMode;
use crate::data_auth::UiCredentialId;
use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{Caller, approval_document, load_request, resolve_caller};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::webui_passkey::{
    PasskeyError, PasskeyRelyingParty, StoredPasskey, VerifiedRegistration,
};

/// `POST`: registration options (a challenge) for a passkey of the caller.
pub const REGISTRATION_OPTIONS_PATH: &str = "/api/v1/person-passkeys/registration/options";
/// `POST`: verify a registration and store the passkey.
pub const REGISTRATION_PATH: &str = "/api/v1/person-passkeys/registration";
/// `POST`: assertion options (a challenge) for one purpose.
pub const ASSERTION_OPTIONS_PATH: &str = "/api/v1/person-passkeys/assertion/options";
/// `POST`: verify an assertion and hold the confirmation it earns.
pub const ASSERTION_PATH: &str = "/api/v1/person-passkeys/assertion";

/// How long an issued challenge may be redeemed.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a confirmation for granting the payment capability or registering
/// another passkey waits for that act. It is taken by the first such act.
pub const ACT_CONFIRMATION_TTL: Duration = Duration::from_secs(5 * 60);
/// Challenges outstanding at once on this server; a new one beyond this is
/// refused (`429`), so a caller cannot grow the server's memory.
const MAX_OUTSTANDING: usize = 1024;
/// Challenges outstanding at once for one person.
const MAX_OUTSTANDING_PER_PERSON: usize = 16;
/// The WebAuthn timeout asked of the browser, in milliseconds.
const CEREMONY_TIMEOUT_MS: u64 = 300_000;
/// The longest approval request id a challenge carries (ids are integers).
const MAX_REQUEST_ID_LEN: usize = 32;
/// The longest passkey name.
const MAX_NICKNAME_CHARS: usize = 64;
/// The domain separation prefix of every challenge this module issues.
const CHALLENGE_PREFIX: &[u8] = b"ah-apr-areq6\0";

/// What a challenge was issued for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ceremony {
    /// Registering a passkey.
    Register,
    /// An assertion confirming `purpose` (for an approval request, the
    /// request id).
    Assert {
        purpose: PersonPasskeyPurpose,
        request_id: Option<String>,
    },
}

impl Ceremony {
    /// The tag the challenge bytes carry, so a challenge says what it is for.
    fn tag(&self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Assert { purpose, .. } => purpose_tag(*purpose),
        }
    }
}

fn purpose_tag(purpose: PersonPasskeyPurpose) -> &'static str {
    match purpose {
        PersonPasskeyPurpose::ApprovalRequest => "approval_request",
        PersonPasskeyPurpose::PaymentCapability => "payment_capability",
        PersonPasskeyPurpose::PasskeyRegistration => "passkey_registration",
    }
}

/// One issued challenge: who it was issued to (organization, person and the
/// digest of the credential the call carried), for what, and until when.
#[derive(Debug, Clone)]
struct PendingChallenge {
    org: String,
    user: String,
    credential: UiCredentialId,
    ceremony: Ceremony,
    expires_at: Instant,
}

/// A confirmation for one act that is not bound to a request: granting the
/// payment capability or registering another passkey.
#[derive(Debug, Clone)]
struct ActConfirmation {
    credential: UiCredentialId,
    expires_at: Instant,
}

/// Who an act confirmation is held for: organization, person and the
/// purpose's tag ([`purpose_tag`]).
type ActKey = (String, String, &'static str);

/// The in-memory ceremony state of the hosted person credential: the issued
/// challenges and the confirmations for acts not bound to a request (see the
/// module documentation, "State").
#[derive(Debug, Default)]
pub struct PasskeyCeremonies {
    challenges: Mutex<HashMap<Vec<u8>, PendingChallenge>>,
    acts: Mutex<HashMap<ActKey, Vec<ActConfirmation>>>,
}

impl PasskeyCeremonies {
    /// Issue a challenge for `ceremony` to `person`. Its bytes carry the
    /// purpose and, for an approval request, the request id, followed by 32
    /// random bytes.
    fn issue(&self, person: &HostedPerson, ceremony: Ceremony) -> ServerResult<Vec<u8>> {
        let now = Instant::now();
        let mut challenges = self
            .challenges
            .lock()
            .map_err(|_| ServerError::Internal("the passkey challenge book is poisoned".into()))?;
        challenges.retain(|_, pending| pending.expires_at > now);
        let mine = challenges
            .values()
            .filter(|pending| pending.org == person.org && pending.user == person.user)
            .count();
        if challenges.len() >= MAX_OUTSTANDING || mine >= MAX_OUTSTANDING_PER_PERSON {
            return Err(ServerError::TooManyRequests(
                "too many passkey ceremonies are outstanding; finish or let one lapse first"
                    .to_string(),
            ));
        }
        let mut challenge = CHALLENGE_PREFIX.to_vec();
        challenge.extend_from_slice(ceremony.tag().as_bytes());
        challenge.push(0);
        if let Ceremony::Assert {
            request_id: Some(request_id),
            ..
        } = &ceremony
        {
            challenge.extend_from_slice(request_id.as_bytes());
        }
        challenge.push(0);
        let mut nonce = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        challenge.extend_from_slice(&nonce);
        challenges.insert(
            challenge.clone(),
            PendingChallenge {
                org: person.org.clone(),
                user: person.user.clone(),
                credential: person.credential,
                ceremony,
                expires_at: now + CHALLENGE_TTL,
            },
        );
        Ok(challenge)
    }

    /// Redeem `challenge`: it is removed whatever happens next (single use).
    /// `Some` only when it was issued to this caller and has not expired.
    fn redeem(&self, challenge: &[u8], person: &HostedPerson) -> Option<PendingChallenge> {
        let now = Instant::now();
        let pending = self.challenges.lock().ok()?.remove(challenge)?;
        (pending.expires_at > now
            && pending.org == person.org
            && pending.user == person.user
            && pending.credential.ct_eq(&person.credential))
        .then_some(pending)
    }

    /// Hold a confirmation of `purpose` for `person`'s credential.
    fn confirm_act(&self, person: &HostedPerson, purpose: PersonPasskeyPurpose) -> Instant {
        let now = Instant::now();
        let expires_at = now + ACT_CONFIRMATION_TTL;
        if let Ok(mut acts) = self.acts.lock() {
            acts.retain(|_, entries| {
                entries.retain(|entry| entry.expires_at > now);
                !entries.is_empty()
            });
            let entries = acts
                .entry((
                    person.org.clone(),
                    person.user.clone(),
                    purpose_tag(purpose),
                ))
                .or_default();
            entries.retain(|entry| !entry.credential.ct_eq(&person.credential));
            entries.push(ActConfirmation {
                credential: person.credential,
                expires_at,
            });
        }
        expires_at
    }

    /// Take the confirmation of `purpose` held for `user` of `org` with
    /// `credential`, if a live one is held. It is used up.
    pub(crate) fn take_act(
        &self,
        org: &str,
        user: &str,
        credential: &UiCredentialId,
        purpose: PersonPasskeyPurpose,
    ) -> bool {
        let now = Instant::now();
        let Ok(mut acts) = self.acts.lock() else {
            return false;
        };
        let key = (org.to_string(), user.to_string(), purpose_tag(purpose));
        let Some(entries) = acts.get_mut(&key) else {
            return false;
        };
        entries.retain(|entry| entry.expires_at > now);
        let mut found = None;
        for (index, entry) in entries.iter().enumerate() {
            if entry.credential.ct_eq(credential) {
                found = Some(index);
            }
        }
        match found {
            Some(index) => {
                entries.remove(index);
                true
            }
            None => false,
        }
    }
}

/// The caller of a person-passkey route on a hosted deployment.
#[derive(Debug, Clone)]
pub(crate) struct HostedPerson {
    /// The organization.
    pub org: String,
    /// The authenticated person.
    pub user: String,
    /// The digest of the credential the call carried
    /// ([`hosted_person_credential`]).
    pub credential: UiCredentialId,
    /// Who, for the audit trail.
    pub caller: Caller,
}

/// The digest of the credential a hosted request carried: its `Authorization`
/// header, or else its browser session cookie (the platform's or the hosted
/// harness's). A confirmation is bound to it, so a confirmation the person
/// earned in their browser does not admit another credential of theirs (an
/// API token handed to automation, say). `None` when the request carried
/// neither. Only the digest is kept.
pub(crate) fn hosted_person_credential(headers: &HeaderMap) -> Option<UiCredentialId> {
    let (kind, value) = if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
    {
        ("authorization", value.to_string())
    } else {
        ("cookie", browser_session_cookie(headers)?)
    };
    let mut digest = Sha256::new();
    digest.update(b"ah-hosted-person-credential\0");
    digest.update(kind.as_bytes());
    digest.update([0]);
    digest.update(value.as_bytes());
    Some(UiCredentialId::from_digest(digest.finalize().into()))
}

/// The browser session cookie of a hosted request: the platform's session
/// cookie, or the hosted harness's (`__Host-ah_hosted_session`).
fn browser_session_cookie(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = ah_platform_api::middleware::session_cookie_value(headers) {
        return Some(value);
    }
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == crate::middleware::tenant::HOSTED_SESSION_COOKIE_NAME && !value.is_empty())
            .then(|| value.to_string())
    })
}

/// Whether the request is the person's signed-in browser session: a session
/// cookie and no `Authorization` header (a bearer credential is one
/// automation can hold).
fn is_browser_session(headers: &HeaderMap) -> bool {
    headers.get(header::AUTHORIZATION).is_none() && browser_session_cookie(headers).is_some()
}

/// The passkey relying party of a hosted deployment: the host of its
/// canonical front-door origin (see the module documentation). `None` on a
/// single-user server, or when that origin is not `https`, names a port or a
/// path, or is an IP address (a WebAuthn RP ID is a domain,
/// <https://www.w3.org/TR/webauthn-3/#rp-id>).
pub fn hosted_relying_party(state: &AppState) -> Option<PasskeyRelyingParty> {
    if !matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return None;
    }
    let origin = state
        .config
        .platform
        .canonical_origin
        .clone()
        .unwrap_or_else(|| ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN.to_string());
    relying_party_for_origin(&origin)
}

fn relying_party_for_origin(origin: &str) -> Option<PasskeyRelyingParty> {
    let url = url::Url::parse(origin).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || !url.username().is_empty()
    {
        return None;
    }
    match url.host()? {
        url::Host::Domain(domain) if !domain.is_empty() => {
            Some(PasskeyRelyingParty::for_host(domain.to_ascii_lowercase()))
        }
        _ => None,
    }
}

/// The caller as a hosted person: a person (not an agent) with an identity
/// and a credential, on a hosted deployment that has passkeys. Anything else
/// is refused (and an agent audited by `require_person`).
fn hosted_person(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    tenant_principal: &AuthenticatedTenantPrincipal,
    sdk: Option<&SdkAuthContext>,
    headers: &HeaderMap,
) -> ServerResult<(HostedPerson, PasskeyRelyingParty)> {
    if !matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return Err(ServerError::NotFound(
            "person passkeys are the hosted person credential; a single-user server confirms \
             the person through the operating system (APR-AREQ6)"
                .to_string(),
        ));
    }
    let caller = resolve_caller(principal, tenant_principal, sdk);
    crate::handlers::approvals::require_person(
        &caller,
        "an agent's credential cannot register or use the person's passkey (APR-AREQ6)",
    )?;
    let user = principal
        .0
        .as_ref()
        .map(|claims| claims.sub.clone())
        .or_else(|| tenant_principal.user_id.clone())
        .filter(|user| !user.is_empty())
        .ok_or_else(|| {
            ServerError::Forbidden(
                "a person passkey belongs to an authenticated person; this credential names \
                 nobody"
                    .to_string(),
            )
        })?;
    let credential = hosted_person_credential(headers).ok_or_else(|| {
        ServerError::Forbidden("this request carried no credential to bind to".to_string())
    })?;
    let rp = hosted_relying_party(state).ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "this deployment has no passkey relying party (an https canonical origin), so it \
             cannot confirm the person with a passkey (APR-AREQ6)"
                .to_string(),
        )
    })?;
    Ok((
        HostedPerson {
            org: tenant.org_id().as_str().to_string(),
            user,
            credential,
            caller: Caller {
                kind: ApprovalActorKind::Person,
                ..caller
            },
        },
        rp,
    ))
}

/// The WebAuthn user handle of a person: a digest of the organization and the
/// person, so the authenticator stores no identifier of ours in the clear and
/// the handle stays within WebAuthn's 64 bytes.
fn user_handle(person: &HostedPerson) -> Vec<u8> {
    let mut digest = Sha256::new();
    digest.update(b"ah-person-passkey-user\0");
    digest.update(person.org.as_bytes());
    digest.update([0]);
    digest.update(person.user.as_bytes());
    digest.finalize().to_vec()
}

fn expires_rfc3339(ttl: Duration) -> String {
    let at = chrono::Utc::now() + chrono::Duration::from_std(ttl).unwrap_or_default();
    crate::handlers::approvals::timestamp(at)
}

fn decode(field: &str, value: &str) -> Result<Vec<u8>, String> {
    B64.decode(value).map_err(|error| format!("{field} is not base64url: {error}"))
}

/// The challenge a `clientDataJSON` carries, to find the ceremony it answers.
/// The full checks of the document are `webui_passkey`'s.
fn client_data_challenge(client_data_json: &[u8]) -> Result<Vec<u8>, String> {
    let value: serde_json::Value = serde_json::from_slice(client_data_json)
        .map_err(|error| format!("clientDataJSON: {error}"))?;
    let challenge = value["challenge"]
        .as_str()
        .ok_or_else(|| "clientDataJSON has no challenge".to_string())?;
    decode("clientDataJSON.challenge", challenge)
}

/// Audit a refused ceremony in the `ah_audit` log, and on `record` when the
/// ceremony names an approval request, and answer `403` naming APR-AREQ6.
/// The response says the passkey step was refused; the audit says why.
async fn refuse(
    state: &AppState,
    tenant: &TenantContext,
    person: &HostedPerson,
    record: Option<&LoginRequestRecord>,
    what: &str,
    reason: &str,
) -> ServerError {
    let detail = format!("{what} was refused (APR-AREQ6): {reason}");
    tracing::warn!(
        target: "ah_audit",
        event = "person_passkey_refused",
        org = %person.org,
        actor = %person.caller.id,
        credential = %person.credential.short(),
        request_id = record.map(|record| record.id.0.to_string()).unwrap_or_default(),
        reason = %detail,
        "a person passkey ceremony was refused"
    );
    if let Some(record) = record {
        let category =
            approval_document(record).map(|document| document.category).unwrap_or_default();
        return crate::handlers::approvals::refuse(
            state,
            tenant,
            record,
            &person.caller,
            &category,
            &detail,
        )
        .await;
    }
    ServerError::Forbidden(detail)
}

/// POST /api/v1/person-passkeys/registration/options
///
/// A challenge for registering a passkey of the caller: the person's signed-in
/// browser session only. The options ask for user verification and list the
/// person's passkeys to exclude.
#[utoipa::path(
    post,
    path = "/api/v1/person-passkeys/registration/options",
    responses(
        (status = 200, description = "The creation options for navigator.credentials.create()", body = PersonPasskeyOptions),
        (status = 403, description = "An agent's credential, or not the person's signed-in browser session", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "Not a hosted deployment (a single-user server confirms the person through the operating system)", body = ah_rest_api_contract::ProblemDetails),
        (status = 503, description = "The deployment has no passkey relying party", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "person-passkeys"
)]
pub async fn registration_options(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<PersonPasskeyOptions>> {
    let (person, rp) = hosted_person(
        &state,
        &tenant,
        &principal,
        &tenant_principal,
        sdk.as_ref().map(|s| &s.0),
        &headers,
    )?;
    if !is_browser_session(&headers) {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            "registering a passkey",
            "only the person's signed-in browser session registers a passkey, and this request \
             carried a bearer credential",
        )
        .await);
    }
    let mut tx = state
        .db
        .begin_tenant_tx(&person.org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let existing = PersonPasskeys::list_for_person(tx.as_mut(), &person.org, &person.user).await?;
    drop(tx);
    let challenge = state.person_credentials.passkeys().issue(&person, Ceremony::Register)?;
    let exclude: Vec<serde_json::Value> = existing
        .iter()
        .map(|passkey| serde_json::json!({ "type": "public-key", "id": passkey.credential_id }))
        .collect();
    Ok(Json(PersonPasskeyOptions {
        public_key: serde_json::json!({
            "challenge": B64.encode(&challenge),
            "rp": { "id": rp.rp_id(), "name": "Agent Harbor" },
            "user": {
                "id": B64.encode(user_handle(&person)),
                "name": person.user,
                "displayName": person.user,
            },
            "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }],
            "timeout": CEREMONY_TIMEOUT_MS,
            "attestation": "none",
            "excludeCredentials": exclude,
            "authenticatorSelection": {
                "residentKey": "preferred",
                "userVerification": "required",
            },
        }),
        expires_at: expires_rfc3339(CHALLENGE_TTL),
    }))
}

/// POST /api/v1/person-passkeys/registration
///
/// Verify a registration against the challenge issued to this caller and
/// store the passkey. A person who already has a passkey registers another
/// only after confirming it with an existing one
/// ([`PersonPasskeyPurpose::PasskeyRegistration`]).
#[utoipa::path(
    post,
    path = "/api/v1/person-passkeys/registration",
    request_body = RegisterPersonPasskey,
    responses(
        (status = 201, description = "The passkey is registered", body = PersonPasskeyRegistered),
        (status = 403, description = "Refused and audited: an agent's credential, not the browser session, a challenge not issued to this caller, a failed check (origin, RP ID, user verification, key), or another passkey without an existing one's confirmation", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The credential is already registered", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "person-passkeys"
)]
pub async fn registration(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegisterPersonPasskey>,
) -> ServerResult<(StatusCode, Json<PersonPasskeyRegistered>)> {
    let (person, rp) = hosted_person(
        &state,
        &tenant,
        &principal,
        &tenant_principal,
        sdk.as_ref().map(|s| &s.0),
        &headers,
    )?;
    const WHAT: &str = "registering a passkey";
    if !is_browser_session(&headers) {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            WHAT,
            "only the person's signed-in browser session registers a passkey, and this request \
             carried a bearer credential",
        )
        .await);
    }
    let nickname = body
        .nickname
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("passkey")
        .chars()
        .take(MAX_NICKNAME_CHARS)
        .collect::<String>();
    let decoded = decode("clientDataJSON", &body.credential.response.client_data_json).and_then(
        |client_data| {
            let attestation = decode(
                "attestationObject",
                &body.credential.response.attestation_object,
            )?;
            Ok((client_data, attestation))
        },
    );
    let (client_data, attestation) = match decoded {
        Ok(decoded) => decoded,
        Err(why) => return Err(refuse(&state, &tenant, &person, None, WHAT, &why).await),
    };
    let challenge = match client_data_challenge(&client_data) {
        Ok(challenge) => challenge,
        Err(why) => return Err(refuse(&state, &tenant, &person, None, WHAT, &why).await),
    };
    let ceremonies = state.person_credentials.passkeys();
    match ceremonies.redeem(&challenge, &person) {
        Some(pending) if pending.ceremony == Ceremony::Register => {}
        _ => {
            return Err(refuse(
                &state,
                &tenant,
                &person,
                None,
                WHAT,
                "the challenge is not one issued to this caller for a registration, or it was \
                 used or expired",
            )
            .await);
        }
    }
    let verified = match crate::webui_passkey::verify_registration(
        &rp,
        &challenge,
        &client_data,
        &attestation,
    ) {
        Ok(verified) => verified,
        Err(error) => {
            return Err(refuse(&state, &tenant, &person, None, WHAT, &error.to_string()).await);
        }
    };
    if verified.credential_id != body.credential.id {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            WHAT,
            "the credential id does not match the attested credential",
        )
        .await);
    }

    let stored = store_registration(
        &state.db,
        &person.org,
        &person.user,
        &verified,
        &nickname,
        || {
            ceremonies.take_act(
                &person.org,
                &person.user,
                &person.credential,
                PersonPasskeyPurpose::PasskeyRegistration,
            )
        },
    )
    .await?;
    let Some(stored) = stored else {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            WHAT,
            "the person already has a passkey, so another one is registered only after an \
             assertion of an existing one confirms it (purpose passkey_registration)",
        )
        .await);
    };
    if stored == Registered::AlreadyRegistered {
        return Err(ServerError::Conflict(
            "that passkey is already registered".to_string(),
        ));
    }
    tracing::info!(
        target: "ah_audit",
        event = "person_passkey_registered",
        org = %person.org,
        actor = %person.caller.id,
        credential_id = %verified.credential_id,
        "a person registered a passkey"
    );
    Ok((
        StatusCode::CREATED,
        Json(PersonPasskeyRegistered {
            credential_id: verified.credential_id,
            nickname,
        }),
    ))
}

/// POST /api/v1/person-passkeys/assertion/options
///
/// A challenge for an assertion confirming `purpose`. For an approval request
/// the challenge carries the request id, and the request must be one the
/// caller can see. The person must have a passkey.
#[utoipa::path(
    post,
    path = "/api/v1/person-passkeys/assertion/options",
    request_body = PersonPasskeyAssertionOptionsRequest,
    responses(
        (status = 200, description = "The request options for navigator.credentials.get()", body = PersonPasskeyOptions),
        (status = 400, description = "A purpose without its request id, or a request id where none belongs", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, or a person with no registered passkey (refused and audited)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, or not a hosted deployment", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "person-passkeys"
)]
pub async fn assertion_options(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PersonPasskeyAssertionOptionsRequest>,
) -> ServerResult<Json<PersonPasskeyOptions>> {
    let (person, rp) = hosted_person(
        &state,
        &tenant,
        &principal,
        &tenant_principal,
        sdk.as_ref().map(|s| &s.0),
        &headers,
    )?;
    let record = match (body.purpose, body.request_id.as_deref()) {
        (PersonPasskeyPurpose::ApprovalRequest, Some(id))
            if !id.is_empty() && id.len() <= MAX_REQUEST_ID_LEN =>
        {
            Some(load_request(&state, &tenant, &person.caller, id).await?)
        }
        (PersonPasskeyPurpose::ApprovalRequest, _) => {
            return Err(ServerError::BadRequest(
                "an approval_request assertion names its requestId".to_string(),
            ));
        }
        (_, Some(_)) => {
            return Err(ServerError::BadRequest(
                "only an approval_request assertion names a requestId".to_string(),
            ));
        }
        (_, None) => None,
    };
    let mut tx = state
        .db
        .begin_tenant_tx(&person.org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let passkeys: Vec<_> = PersonPasskeys::list_for_person(tx.as_mut(), &person.org, &person.user)
        .await?
        .into_iter()
        .filter(|passkey| passkey.is_active())
        .collect();
    drop(tx);
    if passkeys.is_empty() {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            record.as_ref(),
            "a passkey assertion",
            "the person has no registered passkey; register one first (POST \
             /api/v1/person-passkeys/registration)",
        )
        .await);
    }
    let challenge = state.person_credentials.passkeys().issue(
        &person,
        Ceremony::Assert {
            purpose: body.purpose,
            request_id: record.as_ref().map(|record| record.id.0.to_string()),
        },
    )?;
    let allow: Vec<serde_json::Value> = passkeys
        .iter()
        .map(|passkey| serde_json::json!({ "type": "public-key", "id": passkey.credential_id }))
        .collect();
    Ok(Json(PersonPasskeyOptions {
        public_key: serde_json::json!({
            "challenge": B64.encode(&challenge),
            "rpId": rp.rp_id(),
            "allowCredentials": allow,
            "userVerification": "required",
            "timeout": CEREMONY_TIMEOUT_MS,
        }),
        expires_at: expires_rfc3339(CHALLENGE_TTL),
    }))
}

/// POST /api/v1/person-passkeys/assertion
///
/// Verify an assertion against the challenge issued to this caller (single
/// use), under one of the person's registered passkeys, with user
/// verification, and hold the confirmation it earns: for an approval request,
/// bound to that request and to the caller's credential; for the payment
/// capability or another passkey, for the next such act of this credential.
#[utoipa::path(
    post,
    path = "/api/v1/person-passkeys/assertion",
    request_body = PersonPasskeyAssertion,
    responses(
        (status = 200, description = "The confirmation the server now holds", body = PersonPasskeyConfirmation),
        (status = 403, description = "Refused and audited (on the approval request too, when the challenge names one): a challenge not issued to this caller, used or expired, a passkey not the person's, or a failed check (origin, RP ID, user presence and verification, signature, counter)", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "person-passkeys"
)]
pub async fn assertion(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PersonPasskeyAssertion>,
) -> ServerResult<Json<PersonPasskeyConfirmation>> {
    let (person, rp) = hosted_person(
        &state,
        &tenant,
        &principal,
        &tenant_principal,
        sdk.as_ref().map(|s| &s.0),
        &headers,
    )?;
    const WHAT: &str = "a passkey assertion";
    let response = &body.credential.response;
    let decoded = (|| {
        Ok::<_, String>((
            decode("clientDataJSON", &response.client_data_json)?,
            decode("authenticatorData", &response.authenticator_data)?,
            decode("signature", &response.signature)?,
        ))
    })();
    let (client_data, authenticator_data, signature) = match decoded {
        Ok(decoded) => decoded,
        Err(why) => return Err(refuse(&state, &tenant, &person, None, WHAT, &why).await),
    };
    let challenge = match client_data_challenge(&client_data) {
        Ok(challenge) => challenge,
        Err(why) => return Err(refuse(&state, &tenant, &person, None, WHAT, &why).await),
    };
    let ceremonies = state.person_credentials.passkeys();
    let Some(pending) = ceremonies.redeem(&challenge, &person) else {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            WHAT,
            "the challenge is not one issued to this caller, or it was used or expired",
        )
        .await);
    };
    let Ceremony::Assert {
        purpose,
        request_id,
    } = pending.ceremony
    else {
        return Err(refuse(
            &state,
            &tenant,
            &person,
            None,
            WHAT,
            "the challenge was issued for a registration, not an assertion",
        )
        .await);
    };
    // The request the challenge carries, read again: it must still be one the
    // caller can see, and a refusal is audited on it.
    let record = match &request_id {
        Some(id) => Some(load_request(&state, &tenant, &person.caller, id).await?),
        None => None,
    };
    let record = record.as_ref();

    let outcome = check_and_record_assertion(
        state.db.as_ref(),
        &person.org,
        &person.user,
        &body.credential.id,
        |stored| {
            let checked = StoredPasskey {
                credential_id: stored.credential_id.clone(),
                public_key: stored.public_key.clone(),
                sign_count: stored.sign_count,
                nickname: stored.nickname.clone(),
                created_at: 0,
                disabled: false,
            };
            crate::webui_passkey::verify_assertion(
                &rp,
                &challenge,
                &checked,
                &client_data,
                &authenticator_data,
                &signature,
            )
        },
    )
    .await?;
    let refusal = match outcome {
        AssertionOutcome::Accepted => None,
        AssertionOutcome::Unknown => {
            Some("the passkey is not one this person registered, or it is disabled".to_string())
        }
        AssertionOutcome::Refused { error, disabled } => {
            if disabled {
                tracing::warn!(
                    target: "ah_audit",
                    event = "person_passkey_disabled",
                    org = %person.org,
                    actor = %person.caller.id,
                    credential_id = %body.credential.id,
                    "a passkey's signature counter went backwards; it is disabled"
                );
            }
            Some(error.to_string())
        }
        AssertionOutcome::Raced => {
            Some("another assertion of this passkey was accepted at the same time".to_string())
        }
    };
    if let Some(why) = refusal {
        return Err(refuse(&state, &tenant, &person, record, WHAT, &why).await);
    }

    let (request_id, expires_at) = match (purpose, record) {
        (PersonPasskeyPurpose::ApprovalRequest, Some(record)) => {
            let id = record.id.0.to_string();
            state.person_credentials.bind(&person.org, &id, &person.credential);
            (
                Some(id),
                expires_rfc3339(crate::person_credential::CONFIRMATION_TTL),
            )
        }
        (PersonPasskeyPurpose::ApprovalRequest, None) => {
            return Err(ServerError::Internal(
                "an approval_request challenge without its request".to_string(),
            ));
        }
        (purpose, _) => {
            ceremonies.confirm_act(&person, purpose);
            (None, expires_rfc3339(ACT_CONFIRMATION_TTL))
        }
    };
    tracing::info!(
        target: "ah_audit",
        event = "person_confirmed",
        org = %person.org,
        actor = %person.caller.id,
        purpose = purpose_tag(purpose),
        request_id = request_id.as_deref().unwrap_or_default(),
        credential = %person.credential.short(),
        credential_id = %body.credential.id,
        "a passkey assertion with user verification confirmed the person"
    );
    Ok(Json(PersonPasskeyConfirmation {
        purpose,
        request_id,
        expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_relying_party_is_an_https_domain_without_port_or_path() {
        let rp = relying_party_for_origin("https://App.Example.test/").expect("a domain");
        assert_eq!(rp.rp_id(), "app.example.test");
        assert_eq!(rp.origin(), "https://app.example.test");
        for refused in [
            "http://app.example.test",
            "https://app.example.test:8443",
            "https://app.example.test/path",
            "https://127.0.0.1",
            "https://[::1]",
            "https://user@app.example.test",
            "not a url",
        ] {
            assert!(relying_party_for_origin(refused).is_none(), "{refused}");
        }
    }

    fn person(org: &str, user: &str, credential: u8) -> HostedPerson {
        HostedPerson {
            org: org.to_string(),
            user: user.to_string(),
            credential: UiCredentialId::from_digest([credential; 32]),
            caller: Caller {
                id: user.to_string(),
                kind: ApprovalActorKind::Person,
                task_scope: None,
            },
        }
    }

    #[test]
    fn a_challenge_carries_its_purpose_and_request_and_is_redeemed_once_by_its_caller_only() {
        let ceremonies = PasskeyCeremonies::default();
        let alice = person("org", "alice", 1);
        let challenge = ceremonies
            .issue(
                &alice,
                Ceremony::Assert {
                    purpose: PersonPasskeyPurpose::ApprovalRequest,
                    request_id: Some("42".to_string()),
                },
            )
            .unwrap();
        assert!(challenge.starts_with(b"ah-apr-areq6\0approval_request\x0042\0"));
        assert_eq!(
            challenge.len(),
            CHALLENGE_PREFIX.len() + "approval_request".len() + 4 + 32
        );

        // Another credential of the same person, another person, another
        // organization: refused, and the challenge is spent.
        assert!(ceremonies.redeem(&challenge, &person("org", "alice", 2)).is_none());
        assert!(
            ceremonies.redeem(&challenge, &alice).is_none(),
            "spent by the failed redemption"
        );

        let challenge = ceremonies.issue(&alice, Ceremony::Register).unwrap();
        assert!(ceremonies.redeem(&challenge, &person("other", "alice", 1)).is_none());
        let challenge = ceremonies.issue(&alice, Ceremony::Register).unwrap();
        let pending = ceremonies.redeem(&challenge, &alice).expect("its own caller");
        assert_eq!(pending.ceremony, Ceremony::Register);
        assert!(
            ceremonies.redeem(&challenge, &alice).is_none(),
            "single use"
        );
    }

    #[test]
    fn outstanding_challenges_per_person_are_bounded() {
        let ceremonies = PasskeyCeremonies::default();
        let alice = person("org", "alice", 1);
        for _ in 0..MAX_OUTSTANDING_PER_PERSON {
            ceremonies.issue(&alice, Ceremony::Register).unwrap();
        }
        assert!(matches!(
            ceremonies.issue(&alice, Ceremony::Register),
            Err(ServerError::TooManyRequests(_))
        ));
        ceremonies
            .issue(&person("org", "bob", 1), Ceremony::Register)
            .expect("another person");
    }

    #[test]
    fn an_act_confirmation_is_taken_once_by_the_credential_that_earned_it() {
        let ceremonies = PasskeyCeremonies::default();
        let alice = person("org", "alice", 1);
        ceremonies.confirm_act(&alice, PersonPasskeyPurpose::PaymentCapability);
        let other = UiCredentialId::from_digest([2; 32]);
        assert!(!ceremonies.take_act(
            "org",
            "alice",
            &other,
            PersonPasskeyPurpose::PaymentCapability
        ));
        assert!(!ceremonies.take_act(
            "org",
            "alice",
            &alice.credential,
            PersonPasskeyPurpose::PasskeyRegistration
        ));
        assert!(ceremonies.take_act(
            "org",
            "alice",
            &alice.credential,
            PersonPasskeyPurpose::PaymentCapability
        ));
        assert!(
            !ceremonies.take_act(
                "org",
                "alice",
                &alice.credential,
                PersonPasskeyPurpose::PaymentCapability
            ),
            "used up"
        );
    }

    #[test]
    fn the_credential_digest_tells_bearer_and_cookie_credentials_apart() {
        let mut bearer = HeaderMap::new();
        bearer.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        let mut other = HeaderMap::new();
        other.insert(header::AUTHORIZATION, "Bearer abd".parse().unwrap());
        let mut cookie = HeaderMap::new();
        cookie.insert(
            header::COOKIE,
            format!(
                "x=1; {}=abc",
                crate::middleware::tenant::HOSTED_SESSION_COOKIE_NAME
            )
            .parse()
            .unwrap(),
        );
        let a = hosted_person_credential(&bearer).unwrap();
        assert!(a.ct_eq(&hosted_person_credential(&bearer).unwrap()));
        assert!(!a.ct_eq(&hosted_person_credential(&other).unwrap()));
        assert!(!a.ct_eq(&hosted_person_credential(&cookie).unwrap()));
        assert!(hosted_person_credential(&HeaderMap::new()).is_none());
        assert!(is_browser_session(&cookie));
        assert!(!is_browser_session(&bearer));
    }

    /// An assertion recorded while another connection holds SQLite's write
    /// lock waits for it, instead of failing "database is locked": the passkey
    /// is read in its own transaction and the counter written in one that
    /// writes first. Before that split, the hosted relying-party test failed
    /// in about half of its runs.
    #[tokio::test]
    async fn an_assertion_waits_for_a_concurrent_sqlite_writer() {
        let temp = tempfile::tempdir().expect("a database directory");
        let url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = ah_local_db::Database::open(
            &url,
            &ah_local_db::PoolConfig {
                min_connections: 1,
                max_connections: 3,
                ..ah_local_db::PoolConfig::default()
            },
        )
        .await
        .expect("a file-backed SQLite database");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        {
            let mut tx = db.begin_tenant_tx(org).await.expect("tx");
            PersonPasskeys::register(tx.as_mut(), org, "person-1", "cred-1", "key", 3, "laptop")
                .await
                .expect("register the passkey");
            PersonPasskeys::register(tx.as_mut(), org, "person-2", "cred-2", "key", 0, "phone")
                .await
                .expect("register another person's passkey");
            tx.commit().await.expect("commit");
        }

        // Another connection holds the write lock with a write staged, and
        // commits it only after the assertion has read the passkey.
        let mut blocker = db.pool().acquire().await.expect("a writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("take the write lock");
        sqlx::query(
            "UPDATE person_passkeys SET nickname = 'renamed' WHERE credential_id = 'cred-2'",
        )
        .execute(&mut *blocker)
        .await
        .expect("stage a write");
        let (read_tx, read_rx) = tokio::sync::oneshot::channel::<()>();
        let release = async move {
            read_rx.await.expect("the assertion read the passkey");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT").execute(&mut *blocker).await.expect("commit the writer");
        };
        let mut read_tx = Some(read_tx);
        let assertion = check_and_record_assertion(&db, org, "person-1", "cred-1", |stored| {
            if let Some(signal) = read_tx.take() {
                let _ = signal.send(());
            }
            Ok(stored.sign_count + 1)
        });
        let (outcome, ()) = tokio::join!(assertion, release);
        assert_eq!(
            outcome.expect("the assertion waits for the writer instead of failing"),
            AssertionOutcome::Accepted
        );
        let mut tx = db.begin_tenant_tx(org).await.expect("tx");
        let stored = PersonPasskeys::find(tx.as_mut(), org, "person-1", "cred-1")
            .await
            .expect("read")
            .expect("the passkey");
        assert_eq!(
            stored.sign_count, 4,
            "the counter moved to the asserted value"
        );
    }

    /// A first registration stored while another connection holds SQLite's
    /// write lock waits for it, instead of failing "database is locked": its
    /// transaction reads the person's passkeys and then writes, so it must
    /// write first. The hosted passkey integration tests answered `500` from
    /// `POST /api/v1/person-passkeys/registration` in some runs.
    #[tokio::test]
    async fn a_registration_waits_for_a_concurrent_sqlite_writer() {
        let temp = tempfile::tempdir().expect("a database directory");
        let url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = ah_local_db::Database::open(
            &url,
            &ah_local_db::PoolConfig {
                min_connections: 1,
                max_connections: 3,
                ..ah_local_db::PoolConfig::default()
            },
        )
        .await
        .expect("a file-backed SQLite database");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let mut blocker = db.pool().acquire().await.expect("a writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("take the write lock");
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            sqlx::query("COMMIT").execute(&mut *blocker).await.expect("commit the writer");
        };
        let verified = VerifiedRegistration {
            credential_id: "cred-1".to_string(),
            public_key: "key".to_string(),
            sign_count: 0,
        };
        let started = std::time::Instant::now();
        let registration = store_registration(&db, org, "person-1", &verified, "laptop", || false);
        let (stored, ()) = tokio::join!(registration, release);
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(150),
            "the registration answered before the writer lock was released"
        );
        assert_eq!(
            stored.expect("the registration waits for the writer instead of failing"),
            Some(Registered::Stored)
        );
    }
}

/// What an assertion did to the passkey's record.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AssertionOutcome {
    /// Verified, and its counter recorded.
    Accepted,
    /// No active passkey of this person has that credential id.
    Unknown,
    /// The verification refused it; `disabled` when its counter went
    /// backwards and the passkey is now disabled.
    Refused { error: PasskeyError, disabled: bool },
    /// Another assertion against the same counter was recorded first.
    Raced,
}

/// Read person `user`'s active passkey `credential_id` of `org`, check an
/// assertion with `verify` (which answers the new counter), and record it.
///
/// The passkey is read in a transaction of its own, and the counter written in
/// another that writes first. Held across the verification, a read-then-write
/// transaction on SQLite is refused at once ("database is locked") when
/// another connection writes in between, instead of waiting for the lock
/// (SQLite returns `SQLITE_BUSY` at once when a reader's upgrade to writer
/// could deadlock: <https://www.sqlite.org/lang_transaction.html>).
/// The write is a compare-and-swap on the counter read here, so of two
/// assertions verified against the same counter only one is recorded.
pub(crate) async fn check_and_record_assertion(
    db: &ah_local_db::Database,
    org: &str,
    user: &str,
    credential_id: &str,
    verify: impl FnOnce(&PersonPasskey) -> Result<u32, PasskeyError>,
) -> ServerResult<AssertionOutcome> {
    let mut read = db
        .begin_tenant_tx(org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let stored = PersonPasskeys::find(read.as_mut(), org, user, credential_id)
        .await?
        .filter(|passkey| passkey.is_active());
    read.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
    let Some(stored) = stored else {
        return Ok(AssertionOutcome::Unknown);
    };
    match verify(&stored) {
        Ok(count) => {
            let mut tx = begin_passkey_write(db, org, &stored.credential_id).await?;
            let recorded = PersonPasskeys::record_assertion(
                tx.as_mut(),
                org,
                &stored.credential_id,
                stored.sign_count,
                count,
            )
            .await?;
            tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
            Ok(if recorded {
                AssertionOutcome::Accepted
            } else {
                AssertionOutcome::Raced
            })
        }
        Err(error) => {
            let disabled = if error == PasskeyError::CounterRegressed {
                let mut tx = begin_passkey_write(db, org, &stored.credential_id).await?;
                let disabled =
                    PersonPasskeys::disable(tx.as_mut(), org, &stored.credential_id).await?;
                tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
                disabled
            } else {
                false
            };
            Ok(AssertionOutcome::Refused { error, disabled })
        }
    }
}

/// Store a verified registration. `act_confirmed` answers (and consumes) the
/// person's passkey-registration act, which a second passkey needs. `None`
/// when the person has a passkey and no act confirms the new one.
///
/// The transaction writes first (`begin_registration_write`): it reads, then
/// writes, so a deferred SQLite transaction would hold a read snapshot that a
/// concurrent commit invalidates, and the write would fail "database is
/// locked" without waiting.
async fn store_registration(
    db: &ah_local_db::Database,
    org: &str,
    user: &str,
    verified: &VerifiedRegistration,
    nickname: &str,
    act_confirmed: impl FnOnce() -> bool,
) -> ServerResult<Option<Registered>> {
    let mut tx = begin_registration_write(db, org).await?;
    if PersonPasskeys::has_active(tx.as_mut(), org, user).await? && !act_confirmed() {
        return Ok(None);
    }
    let stored = PersonPasskeys::register(
        tx.as_mut(),
        org,
        user,
        &verified.credential_id,
        &verified.public_key,
        verified.sign_count,
        nickname,
    )
    .await?;
    tx.commit().await.map_err(|error| ServerError::Internal(error.to_string()))?;
    Ok(Some(stored))
}

/// A transaction whose first statement is a write that changes nothing, so on
/// SQLite it takes the write lock (waiting for it, within the pool's busy
/// timeout) before anything is read.
async fn begin_registration_write<'a>(
    db: &'a ah_local_db::Database,
    org: &str,
) -> ServerResult<sqlx::Transaction<'a, sqlx::Any>> {
    let mut tx = db
        .begin_tenant_tx(org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let lock = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        "UPDATE person_passkeys SET sign_count = sign_count WHERE 1 = 0",
    );
    sqlx::query(&lock)
        .execute(tx.as_mut())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    Ok(tx)
}

/// A transaction that writes the passkey row `credential_id` first, so on
/// SQLite it takes the write lock (waiting for it, within the pool's busy
/// timeout) before anything is read, and a write that lands between its
/// statements cannot make it fail.
async fn begin_passkey_write<'a>(
    db: &'a ah_local_db::Database,
    org: &str,
    credential_id: &str,
) -> ServerResult<sqlx::Transaction<'a, sqlx::Any>> {
    let mut tx = db
        .begin_tenant_tx(org)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let lock = ah_local_db::dialect::portable_conn(
        tx.as_mut(),
        "UPDATE person_passkeys SET sign_count = sign_count WHERE org_id = ? AND credential_id = ?",
    );
    sqlx::query(&lock)
        .bind(org)
        .bind(credential_id)
        .execute(tx.as_mut())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    Ok(tx)
}
