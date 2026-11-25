// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The person credential of an approval request (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`; milestone AQ9 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! Deciding an approval request, opening its surface, sending that surface's
//! heartbeat and connecting to its remote view (`/novnc/{id}/…`) need, on a
//! single-user daemon, with or without REST authentication:
//!
//! 1. **The person's UI credential**
//!    ([`crate::data_auth::person_ui_credential`]): the desktop app's
//!    `AhUiToken` or the signed-in WebUI's `ah_ui_session` cookie. Both are 256
//!    random bits, minted only over the daemon's control socket for attested,
//!    unsandboxed Agent Harbor processes or by a WebUI sign-in, and kept by the
//!    daemon only as SHA-256 digests. An agent's session reaches the daemon
//!    only through the token-only session listener, which admits session and
//!    SDK tokens and nothing else, so an agent in its sandbox can neither
//!    present nor read one.
//! 2. **An operating-system confirmation bound to that request and to that UI
//!    credential**: Touch ID or the login password through LocalAuthentication
//!    on macOS, Windows Hello on Windows, the user's own password through
//!    polkit on Linux (`ah_user_presence::person_presence`). The prompt is the
//!    operating system's, so no other process of the user can answer it.
//!    Deciding or opening the surface asks for it when the credential holds no
//!    confirmation for the request yet; the heartbeat and the remote view only
//!    accept one that was given.
//!
//! A confirmation is a [`PersonCredentials`] entry: the digest of the UI
//! credential that earned it, for one request of one organization, until
//! [`CONFIRMATION_TTL`] has passed or the request is decided or its surface
//! retired. It lives in the daemon's memory only, never on disk and never in a
//! response, so nothing a sandbox can read holds it, and it ends with the
//! daemon. The digest is compared in constant time.
//!
//! Where the secrets are, per platform, and why an agent's sandbox cannot read
//! them:
//!
//! - The confirmation and the UI credential digests: the daemon's heap, on
//!   every platform. The daemon runs outside every agent sandbox and is
//!   reached from one only through the session listener
//!   ([`crate::data_auth::session_listener_gate`]); no route returns either.
//! - The UI credential itself: the desktop app's memory, and the WebUI's
//!   `HttpOnly` cookie in the person's browser, which page scripts cannot read
//!   (<https://httpwg.org/specs/rfc6265.html#sane-set-cookie>) and which is
//!   stored under the browser's profile directory (Linux `~/.config/<browser>`,
//!   macOS `~/Library/Application Support/<browser>`, Windows
//!   `%LOCALAPPDATA%\<browser>`), outside what a sandbox exposes to an agent
//!   (`specs/Sensitive-Data-Sources.md` § "Delivery to agents").
//!
//! An agent process that runs unsandboxed as the same user is not contained by
//! any of this: it can read the user's files and may be able to read other
//! processes' memory. What
//! still stands between it and a decision is the operating system's prompt,
//! which it can raise but not answer (on macOS and Windows it names the
//! request; polkit's dialog shows the action's fixed message).
//!
//! On a multi-tenant (hosted) deployment there is no person's operating system
//! to ask and no UI credential (`person_ui_credential` answers `None` there).
//! There the person credential is a WebAuthn passkey assertion with user
//! verification, bound to the request (APR-AREQ6, operator 2026-11-17;
//! [`crate::person_passkey`]): an assertion whose challenge carries the
//! request id earns a confirmation of that request, kept here like the OS
//! confirmation and bound to the digest of the credential the caller
//! presented ([`crate::person_passkey::hosted_person_credential`]), which the
//! same routes require. Such a deployment meets APR-AREQ6 when it has a
//! passkey relying party ([`apr_areq6_status`]), and the payment capability is
//! granted there only by a person with a registered passkey, confirmed by an
//! assertion each time ([`require_person_for_payment`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_user_presence::{Availability, PresenceOutcome, UserPresence};

use crate::config::DeploymentMode;
use crate::data_auth::UiCredentialId;
use crate::state::AppState;

/// How long one confirmation lasts: long enough to open a surface, complete the
/// step on it and decide, short enough that a credential left signed in does
/// not stand in for the person for long.
pub const CONFIRMATION_TTL: Duration = Duration::from_secs(10 * 60);

/// Confirmations kept at most per request (one per UI credential that earned
/// one; more than a few is a person signed in on many devices).
const MAX_PER_REQUEST: usize = 16;

/// One confirmation.
struct Confirmation {
    credential: UiCredentialId,
    expires_at: Instant,
}

/// Why the person credential was not accepted. The text names APR-AREQ6 and
/// carries no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

/// The daemon's confirmations, and the operating system's confirmation
/// service that grants them (see the module documentation).
pub struct PersonCredentials {
    presence: Arc<dyn UserPresence>,
    confirmations: Mutex<HashMap<(String, String), Vec<Confirmation>>>,
    /// The hosted person credential's challenges and act confirmations
    /// ([`crate::person_passkey`]).
    passkeys: crate::person_passkey::PasskeyCeremonies,
}

impl std::fmt::Debug for PersonCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersonCredentials")
            .field("presence", &self.presence)
            .finish_non_exhaustive()
    }
}

impl Default for PersonCredentials {
    /// The host's own confirmation service.
    fn default() -> Self {
        Self::new(ah_user_presence::person_presence())
    }
}

impl PersonCredentials {
    /// Confirm with `presence`. A deployment passes
    /// `ah_user_presence::person_presence()` ([`Default`]); a test builds the
    /// server state with a double.
    pub fn new(presence: Arc<dyn UserPresence>) -> Self {
        Self {
            presence,
            confirmations: Mutex::new(HashMap::new()),
            passkeys: Default::default(),
        }
    }

    /// The hosted person credential's ceremonies ([`crate::person_passkey`]).
    pub(crate) fn passkeys(&self) -> &crate::person_passkey::PasskeyCeremonies {
        &self.passkeys
    }

    /// Whether this host can confirm the person.
    pub fn availability(&self) -> Availability {
        self.presence.availability()
    }

    fn key(org: &str, request_id: &str) -> (String, String) {
        (org.to_string(), request_id.to_string())
    }

    /// Whether `credential` holds a live confirmation for `request_id` of
    /// `org`. Every live entry of the request is compared, in constant time.
    pub fn holds(&self, org: &str, request_id: &str, credential: &UiCredentialId) -> bool {
        let now = Instant::now();
        let Ok(mut confirmations) = self.confirmations.lock() else {
            return false;
        };
        let Some(entries) = confirmations.get_mut(&Self::key(org, request_id)) else {
            return false;
        };
        entries.retain(|entry| entry.expires_at > now);
        let mut found = false;
        for entry in entries.iter() {
            found |= entry.credential.ct_eq(credential);
        }
        found
    }

    /// Ask the operating system to confirm the person, showing `reason`, and
    /// on their confirmation bind a confirmation for `request_id` of `org` to
    /// `credential`.
    pub async fn confirm(
        &self,
        org: &str,
        request_id: &str,
        credential: &UiCredentialId,
        reason: &str,
    ) -> Result<(), Refusal> {
        self.confirm_now(reason).await?;
        self.record(org, request_id, credential)
    }

    /// Bind a confirmation for `request_id` of `org` to `credential` that the
    /// person gave another way than through this host's operating system: a
    /// passkey assertion with user verification on a hosted deployment
    /// ([`crate::person_passkey`]), already verified by the caller.
    pub(crate) fn bind(&self, org: &str, request_id: &str, credential: &UiCredentialId) {
        if let Err(refusal) = self.record(org, request_id, credential) {
            tracing::warn!(request_id, reason = %refusal.0, "a passkey confirmation could not be kept");
        }
    }

    fn record(
        &self,
        org: &str,
        request_id: &str,
        credential: &UiCredentialId,
    ) -> Result<(), Refusal> {
        let now = Instant::now();
        let mut confirmations = self
            .confirmations
            .lock()
            .map_err(|_| Refusal("the confirmation store is poisoned".to_string()))?;
        confirmations.retain(|_, entries| {
            entries.retain(|entry| entry.expires_at > now);
            !entries.is_empty()
        });
        let entries = confirmations.entry(Self::key(org, request_id)).or_default();
        entries.retain(|entry| !entry.credential.ct_eq(credential));
        if entries.len() >= MAX_PER_REQUEST {
            entries.remove(0);
        }
        entries.push(Confirmation {
            credential: *credential,
            expires_at: now + CONFIRMATION_TTL,
        });
        Ok(())
    }

    /// Ask the operating system to confirm the person now, showing `reason`,
    /// and keep nothing: for an act that is confirmed each time it is done
    /// rather than bound to a request (granting the payment capability,
    /// [`require_person_for_payment`]).
    pub async fn confirm_now(&self, reason: &str) -> Result<(), Refusal> {
        if let Availability::Unavailable(why) = self.presence.availability() {
            return Err(Refusal(format!(
                "this host cannot confirm the person, which APR-AREQ6 requires: {why}"
            )));
        }
        match self.presence.confirm(reason).await {
            Ok(PresenceOutcome::Confirmed) => {}
            Ok(PresenceOutcome::Declined(why)) => {
                return Err(Refusal(format!(
                    "the operating system did not confirm the person (APR-AREQ6): {why}"
                )));
            }
            Err(error) => {
                return Err(Refusal(format!(
                    "the operating system could not confirm the person (APR-AREQ6): {error}"
                )));
            }
        }
        Ok(())
    }

    /// Forget every confirmation of `request_id` of `org` (it was decided, or
    /// its surface retired).
    pub fn revoke(&self, org: &str, request_id: &str) {
        if let Ok(mut confirmations) = self.confirmations.lock() {
            confirmations.remove(&Self::key(org, request_id));
        }
    }
}

/// Whether this deployment meets APR-AREQ6: a single-user daemon (whose person
/// holds a UI credential no agent sandbox can read) on a host that can confirm
/// the person. `Err` says what is missing; a payment capability is refused
/// with it (APR-AREQ6: "Until a deployment meets this requirement, the payment
/// capability (APR-AREQ5) cannot be granted there").
///
/// A multi-tenant deployment confirms the person with a passkey: it meets
/// APR-AREQ6 when it has a passkey relying party (an `https` canonical
/// origin, [`crate::person_passkey::hosted_relying_party`]); each person then
/// needs a registered passkey and an assertion to grant the payment capability
/// ([`require_person_for_payment`]).
pub fn apr_areq6_status(state: &AppState) -> Result<(), String> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return match crate::person_passkey::hosted_relying_party(state) {
            Some(_) => Ok(()),
            None => Err(
                "a multi-tenant deployment confirms the person with a passkey, and this one has \
                 no passkey relying party (an https canonical origin)"
                    .to_string(),
            ),
        };
    }
    match state.person_credentials.availability() {
        Availability::Available => Ok(()),
        Availability::Unavailable(why) => Err(format!(
            "this host cannot confirm the person through the operating system: {why}"
        )),
    }
}

/// The refusal text for a payment capability on a deployment that does not
/// meet APR-AREQ6.
pub fn payment_refusal(why: &str) -> String {
    format!(
        "the payment capability cannot be granted on this deployment: it does not meet APR-AREQ6 \
         (only the person can decide a request or drive its surface, even on the agent's own \
         host): {why}"
    )
}

/// Require the person's UI credential for a standing approval: granting a
/// session a capability, or changing a capability policy (`what` names it in
/// the refusal). A capability grant lets a session take steps of its kind with
/// nobody deciding each one, so on a single-user daemon it is the person's,
/// like a decision: without this, any process of the user that reaches a local
/// daemon whose REST authentication is off is taken for the person and could
/// grant its own session what it would otherwise have to ask for. A
/// multi-tenant deployment keeps the credential the tenant middleware
/// validated (see the module documentation). `Err` is the refusal, naming
/// APR-AREQ6; the caller audits it. The payment capability needs the
/// operating system's confirmation as well ([`require_person_for_payment`]).
pub fn require_person_ui_credential(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    method: &axum::http::Method,
    what: &str,
) -> Result<(), String> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        || crate::data_auth::person_ui_credential(state, headers, method).is_some()
    {
        return Ok(());
    }
    Err(format!(
        "{what} needs the person credential (APR-AREQ6): a signed-in Agent Harbor UI; this \
         request carried no UI credential"
    ))
}

/// Require the person, confirmed now, for granting the payment capability
/// (`what` names the grant in the prompt). A session holding a payment grant
/// pays a covered request without anyone deciding it, so granting one is a
/// decision only the person may take (APR-AREQ6): the deployment must meet
/// APR-AREQ6 ([`apr_areq6_status`]), the call must carry the person's UI
/// credential, and the operating system must confirm the person, every time.
/// Without this, any process of the user that reaches a local daemon whose
/// REST authentication is off could grant its own session the payment
/// capability and skip every decision the person credential guards. `Err` is
/// the refusal, naming APR-AREQ6; the caller audits it.
///
/// On a hosted deployment `person` of `org` must have a registered passkey
/// and the call must carry the credential that a passkey assertion with user
/// verification for [`ah_rest_api_contract::PersonPasskeyPurpose::PaymentCapability`]
/// was given with; that confirmation is used up by this grant
/// ([`crate::person_passkey`]).
pub async fn require_person_for_payment(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    method: &axum::http::Method,
    org: &str,
    person: &str,
    what: &str,
) -> Result<(), String> {
    require_person_confirmation(state, headers, method, org, person, what, payment_refusal).await
}

/// The refusal of a policy change that would make a capability of class
/// `spend` or `binding` unattended where the person's confirmation of
/// APR-AREQ6 is not given (APR-AREQ10).
pub fn unattended_spend_refusal(why: &str) -> String {
    format!(
        "making a spend or binding capability unattended needs the person's confirmation of          APR-AREQ6 (only the person can decide a request or drive its surface, even on the          agent's own host): {why}"
    )
}

/// The person, confirmed now by the operating system (or, hosted, by a
/// passkey assertion with user verification), for a standing decision that
/// lets money move or the organization be bound with nobody deciding each step:
/// granting the payment capability ([`require_person_for_payment`]) or making a
/// `spend` or `binding` capability `unattended` (APR-AREQ10). `refusal` words
/// the refusal for the decision at hand.
pub async fn require_person_confirmation(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    method: &axum::http::Method,
    org: &str,
    person: &str,
    what: &str,
    refusal: fn(&str) -> String,
) -> Result<(), String> {
    apr_areq6_status(state).map_err(|why| refusal(&why))?;
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return require_hosted_person_confirmation(state, headers, org, person, refusal).await;
    }
    if crate::data_auth::person_ui_credential(state, headers, method).is_none() {
        return Err(refusal(
            "it needs the person credential, a signed-in Agent Harbor UI confirmed by the \
             operating system, and this request carried no UI credential",
        ));
    }
    state
        .person_credentials
        .confirm_now(&format!("confirm it is you {what}"))
        .await
        .map_err(|denied| refusal(&denied.0))
}

/// [`require_person_confirmation`] on a hosted deployment: a registered
/// passkey, and an assertion confirming this decision, taken now. The
/// assertion's purpose is `payment_capability`, the one a paying workspace
/// default asks for too (APR-AREQ10: "as making `pay` a workspace default does
/// today").
async fn require_hosted_person_confirmation(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    org: &str,
    person: &str,
    refusal: fn(&str) -> String,
) -> Result<(), String> {
    let has_passkey = async {
        let mut tx = state.db.begin_tenant_tx(org).await?;
        ah_local_db::PersonPasskeys::has_active(tx.as_mut(), org, person).await
    }
    .await
    .map_err(|error| refusal(&format!("the person's passkeys cannot be read: {error}")))?;
    if !has_passkey {
        return Err(refusal(
            "on a hosted deployment it is given only by a person with a registered passkey, \
             and this person has none (register one: POST /api/v1/person-passkeys/registration)",
        ));
    }
    let confirmed =
        crate::person_passkey::hosted_person_credential(headers).is_some_and(|credential| {
            state.person_credentials.passkeys().take_act(
                org,
                person,
                &credential,
                ah_rest_api_contract::PersonPasskeyPurpose::PaymentCapability,
            )
        });
    if !confirmed {
        return Err(refusal(
            "it needs a passkey assertion with user verification for it, given with this \
             credential (POST /api/v1/person-passkeys/assertion/options with purpose \
             payment_capability, then POST /api/v1/person-passkeys/assertion)",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_user_presence::PresenceError;

    #[derive(Debug)]
    struct Answers(Mutex<Vec<Result<PresenceOutcome, PresenceError>>>, bool);

    #[async_trait::async_trait]
    impl UserPresence for Answers {
        fn availability(&self) -> Availability {
            if self.1 {
                Availability::Available
            } else {
                Availability::Unavailable("none here".into())
            }
        }
        async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
            self.0.lock().unwrap().pop().expect("an answer")
        }
    }

    fn credential(byte: u8) -> UiCredentialId {
        UiCredentialId::from_digest([byte; 32])
    }

    fn store(answers: Vec<Result<PresenceOutcome, PresenceError>>) -> PersonCredentials {
        PersonCredentials::new(Arc::new(Answers(Mutex::new(answers), true)))
    }

    #[tokio::test]
    async fn a_confirmation_binds_one_request_one_organization_and_one_credential() {
        let credentials = store(vec![Ok(PresenceOutcome::Confirmed)]);
        assert!(!credentials.holds("org", "7", &credential(1)));
        credentials.confirm("org", "7", &credential(1), "why").await.unwrap();
        assert!(credentials.holds("org", "7", &credential(1)));
        assert!(
            !credentials.holds("org", "8", &credential(1)),
            "another request"
        );
        assert!(
            !credentials.holds("other", "7", &credential(1)),
            "another organization"
        );
        assert!(
            !credentials.holds("org", "7", &credential(2)),
            "another UI credential"
        );
        credentials.revoke("org", "7");
        assert!(!credentials.holds("org", "7", &credential(1)));
    }

    #[tokio::test]
    async fn a_declined_failed_or_unavailable_prompt_grants_nothing_and_names_apr_areq6() {
        let credentials = store(vec![
            Err(PresenceError::Failed("broken".into())),
            Ok(PresenceOutcome::Declined("cancelled".into())),
        ]);
        for _ in 0..2 {
            let refusal = credentials.confirm("org", "7", &credential(1), "why").await.unwrap_err();
            assert!(refusal.0.contains("APR-AREQ6"), "{refusal:?}");
            assert!(!credentials.holds("org", "7", &credential(1)));
        }
        let unavailable = PersonCredentials::new(Arc::new(Answers(Mutex::new(Vec::new()), false)));
        let refusal = unavailable.confirm("org", "7", &credential(1), "why").await.unwrap_err();
        assert!(refusal.0.contains("APR-AREQ6") && refusal.0.contains("none here"));
    }
}
