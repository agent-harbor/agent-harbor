// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST routes for step-up and the data-source audit view (SDS6).
//!
//! Every route here is human-UI-only (`crate::data_auth::is_human_ui_route`):
//! the data-auth layer admits a GUI token or the WebUI's cookie (with
//! `Sec-Fetch-Site: same-origin` on state-changing requests) and hands the
//! handler the caller's [`DataPrincipal`].
//!
//! | Route | |
//! | --- | --- |
//! | `GET /api/v1/auth/step-up` | methods, the caller's grant, budget usage |
//! | `POST /api/v1/auth/step-up` | step up with a method |
//! | `DELETE /api/v1/auth/step-up` | end the caller's grant |
//! | `PUT /api/v1/auth/step-up/passphrase` | set or replace the history passphrase |
//! | `DELETE /api/v1/auth/step-up/passphrase` | remove it |
//! | `POST /api/v1/auth/step-up/passkey/challenge` | a WebAuthn challenge (register or step up) |
//! | `POST /api/v1/auth/step-up/passkey` | register a step-up passkey |
//! | `GET /api/v1/audit/data-sources` | recent reads, step-ups and factor changes |

use std::sync::Arc;
use std::time::Instant;

use ah_config_types::data_sources::{HumanAccess, StepUpMethod};
use ah_local_db::{PolicyDecisionLogStore, PolicyDecisionOutcome, TenantContext};
use ah_user_presence::PresenceOutcome;
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::audit::{self, StepUpDetail};
use super::budget::{STEP_UP_BUDGET_FACTOR, elevated};
use super::step_up::{
    Enrollment, FactorError, PasskeyAssertion, PasskeyPurpose, PasskeyRegistration, StepUpGrant,
    passkey_relying_party, verify_assertion, verify_registration,
};
use super::{DataAccess, DataAccessAlert, identify};
use crate::data_auth::{DataPrincipal, UiCredentialId};
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The reason the OS prompt shows (macOS prefixes the application's name).
const PRESENCE_REASON: &str = "confirm access to your Agent Harbor history";

/// The UI credential of a human principal, or `401`.
fn human_credential(principal: &DataPrincipal) -> Result<UiCredentialId, ServerError> {
    match principal {
        DataPrincipal::HumanUi { credential } => Ok(*credential),
        _ => Err(ServerError::DataAuthRequired(
            "only a signed-in UI can step up".to_string(),
        )),
    }
}

fn org_of(tenant: &TenantContext) -> String {
    tenant.org_id().as_str().to_string()
}

fn factor_error(error: FactorError) -> ServerError {
    match error {
        FactorError::Invalid(reason) => ServerError::BadRequest(reason),
        FactorError::Corrupt(_) => ServerError::ServiceUnavailable(error.to_string()),
        FactorError::EnrolledMeanwhile => ServerError::Forbidden(error.to_string()),
        FactorError::Io(reason) => ServerError::Internal(reason),
    }
}

/// One method in the step-up status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepUpMethodStatus {
    pub method: String,
    /// Allowed by `[step-up] methods`.
    pub configured: bool,
    /// Usable on this host now (OS presence available, a factor enrolled).
    pub usable: bool,
}

/// A live grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantView {
    pub method: String,
    /// RFC 3339.
    pub expires_at: String,
}

impl From<&StepUpGrant> for GrantView {
    fn from(grant: &StepUpGrant) -> Self {
        Self {
            method: grant.method.as_str().to_string(),
            expires_at: chrono::DateTime::<chrono::Utc>::from(grant.expires_at_wall).to_rfc3339(),
        }
    }
}

/// Counts of a budget or of its usage.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetView {
    pub sessions: u64,
    pub snippets: u64,
    pub bytes: u64,
}

/// `GET /api/v1/auth/step-up`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepUpStatus {
    pub methods: Vec<StepUpMethodStatus>,
    pub grant: Option<GrantView>,
    /// The strictest `human-access` of the history sources.
    pub human_access: String,
    /// Reads in the last hour, shared by every UI credential.
    pub usage: BudgetView,
    pub budget: BudgetView,
    /// The budget while a step-up grant is live.
    pub step_up_budget: BudgetView,
    /// Grant lifetime in seconds.
    pub lifetime_seconds: u64,
    /// Whether a factor can be enrolled now without a step-up (the first one,
    /// on a host without OS user presence).
    pub first_factor_enrollment_open: bool,
}

fn history_sources() -> &'static [&'static str] {
    crate::data_auth::data_endpoint_sources(&axum::http::Method::GET, "/api/v1/chat-history")
        .unwrap_or(&[])
}

pub async fn step_up_status(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
) -> ServerResult<Json<StepUpStatus>> {
    let credential = human_credential(&principal)?;
    let access = &state.data_access;
    let policy = access.policy().combined(history_sources());
    let usable = access.usable_methods(policy.human_access);
    let methods = StepUpMethod::ALL
        .iter()
        .map(|method| StepUpMethodStatus {
            method: method.as_str().to_string(),
            configured: access.policy().step_up().methods.contains(method),
            usable: usable.contains(method),
        })
        .collect();
    let usage = access.usage(&principal);
    let step_up_budget = elevated(policy.read_budget, STEP_UP_BUDGET_FACTOR);
    Ok(Json(StepUpStatus {
        methods,
        grant: access.live_grant(&credential).as_ref().map(GrantView::from),
        human_access: policy.human_access.as_str().to_string(),
        usage: BudgetView {
            sessions: usage.sessions,
            snippets: usage.snippets,
            bytes: usage.bytes,
        },
        budget: BudgetView {
            sessions: policy.read_budget.sessions_per_hour,
            snippets: policy.read_budget.snippets_per_hour,
            bytes: policy.read_budget.bytes_per_hour,
        },
        step_up_budget: BudgetView {
            sessions: step_up_budget.sessions_per_hour,
            snippets: step_up_budget.snippets_per_hour,
            bytes: step_up_budget.bytes_per_hour,
        },
        lifetime_seconds: access.policy().step_up().lifetime.as_secs(),
        first_factor_enrollment_open: access.first_factor_enrollment_open(),
    }))
}

/// `POST /api/v1/auth/step-up`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StepUpRequest {
    pub method: String,
    /// For `history-passphrase`.
    #[serde(default)]
    pub passphrase: Option<String>,
    /// For `passkey`: the challenge from `…/passkey/challenge`.
    #[serde(default)]
    pub challenge_id: Option<String>,
    #[serde(default)]
    pub assertion: Option<PasskeyAssertion>,
}

impl std::fmt::Debug for StepUpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepUpRequest")
            .field("method", &self.method)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("challenge_id", &self.challenge_id)
            .finish_non_exhaustive()
    }
}

/// A granted step-up.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepUpGranted {
    pub grant: GrantView,
}

impl DataAccess {
    /// Whether the first factor can be enrolled without a step-up: no factor
    /// is enrolled (and the store is readable), and the OS cannot confirm
    /// presence. On macOS and Windows the OS prompt is always the first
    /// factor.
    pub fn first_factor_enrollment_open(&self) -> bool {
        !self.factors.any_enrolled() && !self.presence.availability().is_available()
    }

    /// On what basis `credential` may enroll or change a factor, or the
    /// step-up it needs first. A [`Enrollment::FirstFactor`] basis is checked
    /// again, atomically, when the factor is written.
    fn enrollment_basis(&self, credential: &UiCredentialId) -> Result<Enrollment, ServerError> {
        if self.grants.live(credential, Instant::now()).is_some() {
            return Ok(Enrollment::Authorized);
        }
        if self.first_factor_enrollment_open() {
            return Ok(Enrollment::FirstFactor);
        }
        Err(self.enrollment_needs_step_up())
    }

    fn enrollment_needs_step_up(&self) -> ServerError {
        self.step_up_required(
            HumanAccess::StepUp,
            "changing step-up factors needs a step-up first".to_string(),
        )
    }

    /// The error for a failed factor write: a first-factor enrollment that
    /// lost a race asks for a step-up like any other change.
    fn factor_write_error(&self, error: FactorError) -> ServerError {
        match error {
            FactorError::EnrolledMeanwhile => self.enrollment_needs_step_up(),
            other => factor_error(other),
        }
    }

    async fn audit_step_up(
        &self,
        db: &ah_local_db::Database,
        org_id: &str,
        entry: audit::AuditEntry<'_>,
        detail: &StepUpDetail,
    ) -> Result<(), ServerError> {
        audit::append(db, org_id, &detail.principal, entry, detail)
            .await
            .map_err(|error| {
                tracing::error!(error = %error, "could not audit a step-up event");
                ServerError::ServiceUnavailable(
                    "the step-up could not be recorded in the audit log".to_string(),
                )
            })
    }

    /// Verify a step-up proof for `credential` and grant it. Every attempt is
    /// audited; failures count toward the shared lockout.
    pub async fn step_up(
        self: &Arc<Self>,
        db: &ah_local_db::Database,
        org_id: &str,
        principal: &DataPrincipal,
        request: StepUpRequest,
    ) -> Result<StepUpGrant, ServerError> {
        let credential = human_credential(principal)?;
        let (_, audit_principal, _) = identify(principal);
        let method = StepUpMethod::parse(&request.method).ok_or_else(|| {
            ServerError::BadRequest(format!("unknown step-up method {:?}", request.method))
        })?;
        if !self.policy.step_up().methods.contains(&method) {
            return Err(ServerError::Forbidden(format!(
                "the step-up method {} is not allowed by [step-up] methods",
                method.as_str()
            )));
        }
        // A malformed request proves nothing; refuse it before it takes an
        // attempt slot.
        let passphrase = match method {
            StepUpMethod::HistoryPassphrase => {
                Some(request.passphrase.map(Zeroizing::new).ok_or_else(|| {
                    ServerError::BadRequest(
                        "a history-passphrase step-up needs `passphrase`".into(),
                    )
                })?)
            }
            _ => None,
        };
        if method == StepUpMethod::Passkey
            && (request.challenge_id.is_none() || request.assertion.is_none())
        {
            return Err(ServerError::BadRequest(
                "a passkey step-up needs `challengeId` and `assertion`".into(),
            ));
        }
        let now = Instant::now();
        // The attempt counts toward the lockout from here until it succeeds,
        // so parallel guesses cannot all start before one is counted.
        let attempt =
            self.attempts.begin(now).map_err(|retry_after| ServerError::StepUpLockedOut {
                retry_after_secs: retry_after.as_secs().max(1),
            })?;

        let verified: Result<(), String> = match method {
            StepUpMethod::HistoryPassphrase => {
                let passphrase = passphrase.ok_or_else(|| {
                    ServerError::Internal("the passphrase was checked above".into())
                })?;
                let access = Arc::clone(self);
                // Argon2id is deliberately slow; keep it off the async workers.
                let matched = tokio::task::spawn_blocking(move || {
                    access.factors.verify_passphrase(&passphrase)
                })
                .await
                .map_err(|error| {
                    ServerError::Internal(format!("passphrase check failed: {error}"))
                })?
                .map_err(factor_error)?;
                if matched {
                    Ok(())
                } else if !self.factors.has_passphrase() {
                    Err("no history passphrase is set".to_string())
                } else {
                    Err("the passphrase is wrong".to_string())
                }
            }
            StepUpMethod::OsUserPresence => match self.presence.confirm(PRESENCE_REASON).await {
                Ok(PresenceOutcome::Confirmed) => Ok(()),
                Ok(PresenceOutcome::Declined(why)) => Err(why),
                Err(error) => Err(error.to_string()),
            },
            StepUpMethod::Passkey => {
                let (Some(challenge_id), Some(assertion)) =
                    (request.challenge_id.as_deref(), request.assertion.as_ref())
                else {
                    return Err(ServerError::Internal(
                        "the passkey fields were checked above".into(),
                    ));
                };
                match verify_assertion(
                    &self.challenges,
                    challenge_id,
                    &credential,
                    assertion,
                    &self.factors.passkeys(),
                    now,
                ) {
                    Ok((id, sign_count)) => {
                        self.factors.update_sign_count(&id, sign_count).map_err(factor_error)?;
                        Ok(())
                    }
                    Err(why) => Err(why),
                }
            }
        };

        match verified {
            Ok(()) => {
                attempt.succeeded();
                let now = Instant::now();
                let grant = StepUpGrant::new(method, self.policy.step_up().lifetime, now);
                // The record first: a grant whose step-up cannot be recorded
                // never becomes live.
                self.audit_step_up(
                    db,
                    org_id,
                    audit::AuditEntry {
                        verb: audit::VERB_STEP_UP,
                        resource: None,
                        outcome: PolicyDecisionOutcome::Allow,
                        reason_code: "granted",
                    },
                    &StepUpDetail {
                        principal: audit_principal.clone(),
                        method: method.as_str(),
                        expires_at: Some(grant.expires_at_unix()),
                        basis: None,
                    },
                )
                .await?;
                self.grants.insert(credential, grant.clone(), now);
                Ok(grant)
            }
            Err(why) => {
                if attempt.failed(Instant::now()) {
                    self.fire(DataAccessAlert::StepUpLockedOut);
                }
                self.audit_step_up(
                    db,
                    org_id,
                    audit::AuditEntry {
                        verb: audit::VERB_STEP_UP,
                        resource: None,
                        outcome: PolicyDecisionOutcome::Deny,
                        reason_code: "verification-failed",
                    },
                    &StepUpDetail {
                        principal: audit_principal.clone(),
                        method: method.as_str(),
                        expires_at: None,
                        basis: None,
                    },
                )
                .await?;
                Err(ServerError::StepUpFailed(format!(
                    "the {} step-up failed: {why}",
                    method.as_str()
                )))
            }
        }
    }

    /// Record the decision to change a factor in the audit log. Called
    /// **before** the change is written, so no factor change happens without
    /// its record; a write that then fails returns its error to the caller.
    async fn record_factor_change(
        &self,
        db: &ah_local_db::Database,
        org_id: &str,
        principal: &DataPrincipal,
        method: StepUpMethod,
        reason: &str,
        basis: Enrollment,
    ) -> Result<(), ServerError> {
        let (_, audit_principal, _) = identify(principal);
        self.audit_step_up(
            db,
            org_id,
            audit::AuditEntry {
                verb: audit::VERB_FACTOR,
                resource: None,
                outcome: PolicyDecisionOutcome::Allow,
                reason_code: reason,
            },
            &StepUpDetail {
                principal: audit_principal.clone(),
                method: method.as_str(),
                expires_at: None,
                basis: Some(basis.as_str()),
            },
        )
        .await
    }

    /// Tell the user a factor was enrolled without a step-up (trust on first
    /// use), once it is written.
    fn factor_written(&self, method: StepUpMethod, basis: Enrollment) {
        if basis == Enrollment::FirstFactor {
            self.fire(DataAccessAlert::FirstFactorEnrolled {
                method: match method {
                    StepUpMethod::HistoryPassphrase => "history passphrase",
                    StepUpMethod::Passkey => "passkey",
                    StepUpMethod::OsUserPresence => "OS confirmation",
                },
            });
        }
    }
}

pub async fn step_up(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
    Json(request): Json<StepUpRequest>,
) -> ServerResult<Json<StepUpGranted>> {
    let grant = state
        .data_access
        .step_up(&state.db, &org_of(&tenant), &principal, request)
        .await?;
    Ok(Json(StepUpGranted {
        grant: GrantView::from(&grant),
    }))
}

pub async fn end_step_up(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
) -> ServerResult<StatusCode> {
    let credential = human_credential(&principal)?;
    state.data_access.grants.revoke(&credential, Instant::now());
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/auth/step-up/clipboard-copy` body (SDS27). The UI reports
/// **what** it copied — the conversation, the field, the byte length — never
/// the value, which the daemon has no need to see.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClipboardCopyRequest {
    /// The conversation the revealed value came from.
    pub conversation_id: String,
    /// Which field was copied (`message`, `source-url`, `title`, …).
    pub field: String,
    /// The length in bytes of the copied value.
    pub bytes: u64,
}

/// `POST /api/v1/auth/step-up/clipboard-copy` response: whether and when the
/// clipboard will be cleared on this host.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardCopyAck {
    /// Seconds until the daemon clears the clipboard, or `null` when this host
    /// has no programmatic clear (the UI clears it itself).
    pub clear_after_seconds: Option<u64>,
}

impl DataAccess {
    /// Audit a revealed value copied to the clipboard and arm a
    /// clear-after-timeout (SDS27). A copy is only possible while a step-up
    /// grant lifts masking, so a caller without a live grant is refused: there
    /// is no revealed value to copy. The audit record names the conversation,
    /// the field and the byte count, never the value.
    pub async fn clipboard_copy(
        self: &Arc<Self>,
        db: &ah_local_db::Database,
        org_id: &str,
        principal: &DataPrincipal,
        request: ClipboardCopyRequest,
    ) -> Result<ClipboardCopyAck, ServerError> {
        let credential = human_credential(principal)?;
        let (_, audit_principal, _) = identify(principal);
        let now = Instant::now();
        // The value is visible only while a grant lifts masking; without one
        // there is nothing revealed to copy.
        let grant = self.live_grant(&credential).ok_or_else(|| {
            self.step_up_required(
                HumanAccess::StepUp,
                "copying a revealed value needs a live step-up grant".to_string(),
            )
        })?;
        let scheduled = self.clipboard.arm(now);
        let clear_scheduled = matches!(scheduled, super::clipboard::Scheduled::Clear { .. });
        // The record first: a copy that cannot be audited is not acknowledged,
        // like a read that cannot be audited is not served.
        audit::append(
            db,
            org_id,
            &audit_principal,
            audit::AuditEntry {
                verb: audit::VERB_CLIPBOARD,
                resource: Some("clipboard-copy"),
                outcome: PolicyDecisionOutcome::Allow,
                reason_code: "clipboard-copy",
            },
            &audit::ClipboardDetail {
                principal: audit_principal.clone(),
                conversation: request.conversation_id,
                field: request.field,
                bytes: request.bytes,
                clear_scheduled,
                grant: Some(audit::AuditGrant {
                    method: grant.method.as_str(),
                    expires_at: grant.expires_at_unix(),
                }),
            },
        )
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "could not audit a clipboard copy");
            ServerError::ServiceUnavailable(
                "the clipboard copy could not be recorded in the audit log".to_string(),
            )
        })?;
        // Arm the clear in the background. A newer copy supersedes this one, so
        // only the most recent revealed value is ever cleared.
        if let super::clipboard::Scheduled::Clear { generation, due_at } = scheduled {
            let access = Arc::clone(self);
            tokio::spawn(async move {
                let wait = due_at.saturating_duration_since(Instant::now());
                tokio::time::sleep(wait).await;
                access.clipboard.clear_if_due(generation, Instant::now());
            });
        }
        Ok(ClipboardCopyAck {
            clear_after_seconds: clear_scheduled.then(|| self.clipboard.timeout().as_secs().max(1)),
        })
    }
}

pub async fn clipboard_copy(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
    Json(request): Json<ClipboardCopyRequest>,
) -> ServerResult<Json<ClipboardCopyAck>> {
    let ack = state
        .data_access
        .clipboard_copy(&state.db, &org_of(&tenant), &principal, request)
        .await?;
    Ok(Json(ack))
}

/// `PUT /api/v1/auth/step-up/passphrase`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPassphraseRequest {
    pub passphrase: String,
}

pub async fn set_passphrase(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
    Json(request): Json<SetPassphraseRequest>,
) -> ServerResult<StatusCode> {
    let credential = human_credential(&principal)?;
    let passphrase = Zeroizing::new(request.passphrase);
    let access = Arc::clone(&state.data_access);
    let basis = access.enrollment_basis(&credential)?;
    super::step_up::validate_passphrase(&passphrase).map_err(factor_error)?;
    let replacing = access.factors.has_passphrase();
    access
        .record_factor_change(
            &state.db,
            &org_of(&tenant),
            &principal,
            StepUpMethod::HistoryPassphrase,
            if replacing {
                "passphrase-replaced"
            } else {
                "passphrase-set"
            },
            basis,
        )
        .await?;
    let hashing = Arc::clone(&access);
    tokio::task::spawn_blocking(move || hashing.factors.set_passphrase_as(&passphrase, basis))
        .await
        .map_err(|error| ServerError::Internal(format!("setting the passphrase failed: {error}")))?
        .map_err(|error| access.factor_write_error(error))?;
    access.factor_written(StepUpMethod::HistoryPassphrase, basis);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn clear_passphrase(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
) -> ServerResult<StatusCode> {
    let credential = human_credential(&principal)?;
    let access = &state.data_access;
    if access.grants.live(&credential, Instant::now()).is_none() {
        return Err(access.step_up_required(
            HumanAccess::StepUp,
            "removing the history passphrase needs a step-up first".to_string(),
        ));
    }
    if !access.factors.has_passphrase() {
        return Ok(StatusCode::NO_CONTENT);
    }
    access
        .record_factor_change(
            &state.db,
            &org_of(&tenant),
            &principal,
            StepUpMethod::HistoryPassphrase,
            "passphrase-removed",
            Enrollment::Authorized,
        )
        .await?;
    access.factors.clear_passphrase().map_err(factor_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/auth/step-up/passkey/challenge`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PasskeyChallengeRequest {
    pub purpose: PasskeyPurpose,
}

/// A WebAuthn challenge for the UI's `navigator.credentials` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasskeyChallengeResponse {
    pub challenge_id: String,
    /// Base64url.
    pub challenge: String,
    pub rp_id: String,
    /// For a step-up: the registered credential ids (base64url).
    pub allow_credentials: Vec<String>,
    /// For a registration: a stable, opaque user handle (base64url).
    pub user_id: String,
}

fn request_host(headers: &HeaderMap) -> Result<String, ServerError> {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| ServerError::BadRequest("the request has no Host header".to_string()))
}

pub async fn passkey_challenge(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    headers: HeaderMap,
    Json(request): Json<PasskeyChallengeRequest>,
) -> ServerResult<Json<PasskeyChallengeResponse>> {
    let credential = human_credential(&principal)?;
    let access = &state.data_access;
    if !access.policy.step_up().methods.contains(&StepUpMethod::Passkey) {
        return Err(ServerError::Forbidden(
            "passkey step-up is not allowed by [step-up] methods".to_string(),
        ));
    }
    if request.purpose == PasskeyPurpose::Register {
        access.enrollment_basis(&credential)?;
    }
    let (rp_id, origin) =
        passkey_relying_party(&request_host(&headers)?).map_err(ServerError::BadRequest)?;
    let issued = access
        .challenges
        .issue(credential, request.purpose, &rp_id, &origin, Instant::now())
        .map_err(factor_error)?;
    let allow_credentials = match request.purpose {
        PasskeyPurpose::StepUp => access
            .factors
            .passkeys()
            .into_iter()
            .filter(|passkey| passkey.rp_id == rp_id)
            .map(|passkey| passkey.credential_id)
            .collect(),
        PasskeyPurpose::Register => Vec::new(),
    };
    // The user handle names the single local user; it must be stable so a
    // second registration does not create a second account on the
    // authenticator, and it carries no personal data.
    let user_id = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"agent-harbor-local-user")
    };
    Ok(Json(PasskeyChallengeResponse {
        challenge_id: issued.challenge_id,
        challenge: issued.challenge,
        rp_id: issued.rp_id,
        allow_credentials,
        user_id,
    }))
}

/// `POST /api/v1/auth/step-up/passkey`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisterPasskeyRequest {
    pub challenge_id: String,
    pub registration: PasskeyRegistration,
}

pub async fn register_passkey(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
    Json(request): Json<RegisterPasskeyRequest>,
) -> ServerResult<StatusCode> {
    let credential = human_credential(&principal)?;
    let access = &state.data_access;
    let basis = access.enrollment_basis(&credential)?;
    let stored = verify_registration(
        &access.challenges,
        &request.challenge_id,
        &credential,
        &request.registration,
        Instant::now(),
    )
    .map_err(ServerError::BadRequest)?;
    access
        .record_factor_change(
            &state.db,
            &org_of(&tenant),
            &principal,
            StepUpMethod::Passkey,
            "passkey-registered",
            basis,
        )
        .await?;
    access
        .factors
        .add_passkey_as(stored, basis)
        .map_err(|error| access.factor_write_error(error))?;
    access.factor_written(StepUpMethod::Passkey, basis);
    Ok(StatusCode::CREATED)
}

/// `GET /api/v1/audit/data-sources` query.
#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    /// At most this many records (1–1000, default 100).
    pub limit: Option<i64>,
    /// Only records decided at or after this RFC 3339 instant.
    pub since: Option<String>,
    /// Also verify the hash chain of the whole log.
    #[serde(default)]
    pub verify: bool,
}

/// One audit record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditRecordView {
    pub seq: i64,
    /// RFC 3339.
    pub decided_at: String,
    pub verb: String,
    pub decision: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub detail: serde_json::Value,
}

/// The result of verifying the chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainView {
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken_at: Option<String>,
}

/// `GET /api/v1/audit/data-sources`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditListing {
    pub records: Vec<AuditRecordView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<ChainView>,
}

pub async fn list_audit(
    State(state): State<AppState>,
    Extension(principal): Extension<DataPrincipal>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<AuditQuery>,
) -> ServerResult<Json<AuditListing>> {
    human_credential(&principal)?;
    let org_id = org_of(&tenant);
    let since = match query.since.as_deref() {
        None | Some("") => None,
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(raw)
                .map_err(|_| {
                    ServerError::BadRequest(format!(
                        "invalid value for parameter `since`: {raw:?} is not an RFC 3339 instant"
                    ))
                })?
                .timestamp(),
        ),
    };
    let store = PolicyDecisionLogStore::new(&state.db);
    let rows = store
        .list_recent_for_verbs(
            &org_id,
            audit::AUDIT_VERBS,
            since,
            query.limit.unwrap_or(100),
        )
        .await?;
    let records = rows
        .into_iter()
        .map(|row| AuditRecordView {
            seq: row.seq,
            decided_at: chrono::DateTime::from_timestamp(row.decided_at, 0)
                .map(|at| at.to_rfc3339())
                .unwrap_or_default(),
            verb: row.verb,
            decision: row.decision.as_str().to_string(),
            reason: row.reason_code,
            resource: row.executor_id,
            detail: row
                .detail
                .as_deref()
                .and_then(|detail| serde_json::from_str(detail).ok())
                .unwrap_or(serde_json::Value::Null),
        })
        .collect();
    let chain = if query.verify {
        Some(match store.verify_chain(&org_id).await? {
            Ok(()) => ChainView {
                verified: true,
                broken_at: None,
            },
            Err(chain_break) => ChainView {
                verified: false,
                broken_at: Some(chain_break.to_string()),
            },
        })
    } else {
        None
    };
    Ok(Json(AuditListing { records, chain }))
}
