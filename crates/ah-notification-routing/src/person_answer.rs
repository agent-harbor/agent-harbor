// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Requests only the person may answer: BRW-AREQ2's browser handoffs, and
//! the AMPA and desktop attention requests that carry a handoff URL
//! ([`crate::request_attention`]).
//!
//! A handoff (`ah.requestHumanAttention` of an `ah browser` script) measures
//! the *person's* time and resumes the agent on the person's word, so an
//! answer the agent gives itself must not complete it. The threat model is
//! written down in `specs/Browser-Automation/Browser-Command.md` § "Who can
//! answer"; this module is its store-level half:
//!
//! - The publisher marks the notification **person-answered**
//!   (`payload.extras.answer_by = "person"`, [`ANSWER_BY_EXTRAS_KEY`]) in the
//!   same insert that creates it ([`mark_person_answered`]), so there is no
//!   window in which it can be answered as an ordinary notification.
//! - [`crate::record_response`] and [`crate::record_level_triggered_response`]
//!   — the path every ordinary answer takes (the daemon's `/respond` without
//!   a person's credential, an inline sink response, any other in-process
//!   caller) — refuse such a notification with
//!   [`crate::RouterError::PersonAnswerRequired`].
//! - [`record_person_answer`] is the one way to answer it. Its callers are the
//!   daemon's `/respond` handler once the REST layer has authenticated a
//!   person's UI credential ([`PersonCredential`]), and the `ah browser`
//!   broker relaying the remote view's Done / Decline, which the view accepts
//!   only from a holder of its 256-bit token. It writes an **answer proof**
//!   bound to the handoff's secret (the view URL with its token) into
//!   `payload.extras.person_answer` before recording the response.
//! - The waiter checks that proof ([`verify_person_answer`]) with its own copy
//!   of the secret before it accepts the answer, so a row written into the
//!   store by anything that bypasses this crate and does not know the secret
//!   is not taken for the person's answer.
//! - The daemon's notification reads strip the secret
//!   ([`redact_person_only_extras`]) for every caller that did not present a
//!   person's credential, and the waiter removes it from the store when the
//!   handoff ends ([`scrub_person_answer_secret`]).
//!
//! What this cannot do: a process that can read the daemon's database can
//! read the secret while the handoff is open and forge the proof. Agent
//! sandboxes hide the database (`specs/Sensitive-Data-Sources.md` § "The
//! sandbox removes every other path"); an unsandboxed process of the same OS
//! user is not defended against, as nowhere else in Agent Harbor.

use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::model::Notification;
use crate::router::{ResolvedNotification, RouterError};
use crate::sink::SinkRegistry;
use crate::store::{NotificationStore, StoreError};

/// `payload.extras` key that marks a notification only the person may answer.
pub const ANSWER_BY_EXTRAS_KEY: &str = "answer_by";
/// The value of [`ANSWER_BY_EXTRAS_KEY`] for a person-answered notification.
pub const ANSWER_BY_PERSON: &str = "person";
/// `payload.extras` key holding the handoff's secret: the remote view's URL,
/// whose path carries the view's token. The person's delivery needs it; it is
/// stripped from reads by anyone else and removed when the handoff ends.
pub const VISUAL_HANDOFF_URL_EXTRAS_KEY: &str = "visual_handoff_url";
/// `payload.extras` key holding the proof that the person answered.
pub const PERSON_ANSWER_EXTRAS_KEY: &str = "person_answer";

/// Domain separator of the answer proof, so the digest cannot be confused
/// with any other SHA-256 Agent Harbor computes over a URL.
const PROOF_DOMAIN: &[u8] = b"ah-person-answer-v1\0";

/// A person's credential, as the REST layer authenticated it: the daemon's UI
/// credential (the Electron GUI's `AhUiToken`, or the signed-in WebUI's
/// session cookie, which the daemon mints only for an attested, unsandboxed
/// Agent Harbor process; `specs/Sensitive-Data-Sources.md` § "Daemon
/// authentication as implemented"). Inserted as a request extension; its
/// absence means the caller is not known to be the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonCredential {
    /// Who answered, for the audit trail (`ui:<credential digest prefix>`).
    /// Never the secret itself.
    pub responder: String,
}

/// Through which surface the person answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonAnswerVia {
    /// The inbox (the daemon's `/respond`, from the WebUI or the desktop app).
    Inbox,
    /// The remote view's Done / Decline buttons.
    RemoteView,
}

impl PersonAnswerVia {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::RemoteView => "remote_view",
        }
    }
}

/// Whether only the person may answer `notification`.
pub fn requires_person_answer(notification: &Notification) -> bool {
    notification.payload.extras.get(ANSWER_BY_EXTRAS_KEY).and_then(Value::as_str)
        == Some(ANSWER_BY_PERSON)
}

/// Mark the extras of a notification about to be published person-answered,
/// with `handoff_url`, when there is one, as its secret: in the one slot
/// ([`VISUAL_HANDOFF_URL_EXTRAS_KEY`]) that the person's inbox delivery keeps
/// and every other sink and read gets redacted ([`notification_for_sink`],
/// [`redact_person_only_extras`]).
///
/// A handoff URL is a bearer secret: whoever holds it drives the live session
/// behind it. A publisher writes one only through this function, in the
/// insert that creates the notification, so it is never an ordinary extra,
/// which every sink and every read sees.
pub fn mark_person_answered(
    extras: &mut serde_json::Map<String, Value>,
    handoff_url: Option<&str>,
) {
    extras.insert(
        ANSWER_BY_EXTRAS_KEY.to_string(),
        Value::String(ANSWER_BY_PERSON.to_string()),
    );
    if let Some(url) = handoff_url {
        extras.insert(
            VISUAL_HANDOFF_URL_EXTRAS_KEY.to_string(),
            Value::String(url.to_string()),
        );
    }
}

/// The answer proof for notification `id` whose secret is `secret`: the hex
/// SHA-256 of a domain separator, the id and the secret.
pub fn person_answer_proof(id: uuid::Uuid, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PROOF_DOMAIN);
    hasher.update(id.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

/// Constant-time equality of two strings (the proof is compared against an
/// attacker-chosen value).
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Why an answer was not taken for the person's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PersonAnswerError {
    /// The notification is not marked person-answered.
    #[error("the request is not one only the person answers")]
    NotPersonAnswered,
    /// The notification carries no secret to bind an answer to (it was
    /// published without one, or it was scrubbed because the handoff ended).
    #[error("the request carries no handoff secret to bind the answer to")]
    NoSecret,
    /// The response was recorded without a proof.
    #[error("the answer carries no proof that the person gave it")]
    NoProof,
    /// The recorded proof does not match the handoff's secret.
    #[error("the answer's proof does not match this handoff")]
    WrongProof,
}

/// Check that the answer recorded on `notification` was given by the person:
/// its proof matches `secret` (the waiter's own copy of the handoff secret,
/// not the one in the store).
pub fn verify_person_answer(
    notification: &Notification,
    secret: &str,
) -> Result<(), PersonAnswerError> {
    if !requires_person_answer(notification) {
        return Err(PersonAnswerError::NotPersonAnswered);
    }
    let recorded = notification
        .payload
        .extras
        .get(PERSON_ANSWER_EXTRAS_KEY)
        .and_then(|answer| answer.get("proof"))
        .and_then(Value::as_str)
        .ok_or(PersonAnswerError::NoProof)?;
    if constant_time_eq(recorded, &person_answer_proof(notification.id, secret)) {
        Ok(())
    } else {
        Err(PersonAnswerError::WrongProof)
    }
}

/// Remove what only the person may see from a notification about to be
/// served to a caller that presented no person's credential: the handoff
/// secret, and the proof derived from it. A notification that is not
/// person-answered is left alone.
pub fn redact_person_only_extras(notification: &mut Notification) {
    if !requires_person_answer(notification) {
        return;
    }
    if let Some(extras) = notification.payload.extras.as_object_mut() {
        if extras.remove(VISUAL_HANDOFF_URL_EXTRAS_KEY).is_some() {
            extras.insert(
                VISUAL_HANDOFF_URL_EXTRAS_KEY.to_string(),
                Value::String(REDACTED.to_string()),
            );
        }
        if let Some(answer) = extras.get_mut(PERSON_ANSWER_EXTRAS_KEY) {
            if let Some(answer) = answer.as_object_mut() {
                answer.remove("proof");
            }
        }
        // Rows raised by an older daemon through the retired session raise
        // route carry the digest of that route's broker key: nothing secret,
        // but nobody's business either.
        extras.remove("broker_key_digest");
    }
}

/// What a redacted secret reads as.
pub const REDACTED: &str = "<redacted: sign in to the inbox to open the live page>";

/// The live-page link a sink may render for `notification`: its
/// `visual_handoff_url`, unless that was redacted for the sink
/// ([`notification_for_sink`]); a sink then says where the person opens it
/// ([`INBOX_ONLY_HINT`]) instead of rendering a dead link.
pub fn deliverable_handoff_url(notification: &Notification) -> Option<&str> {
    notification
        .payload
        .extras
        .get(VISUAL_HANDOFF_URL_EXTRAS_KEY)
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty() && *url != REDACTED)
}

/// What a sink renders in place of a person-answered request's live-page link.
pub const INBOX_ONLY_HINT: &str = "Open this request in the signed-in Agent Harbor inbox (the \
     desktop app, or `ah webui --open`) to reach the live page; only you can answer it.";

/// The notification as sink `sink_id` may deliver it. A person-answered
/// notification keeps its secret only for the WebUI inbox sink, whose rows
/// the daemon serves unredacted to the person's credential alone (the
/// handlers redact them for everyone else). Every other sink gets a copy
/// with the secret replaced ([`redact_person_only_extras`]): their recipient
/// is not authenticated as the person. A chat-session sink injects the text
/// into an agent's chat; a webhook posts the whole notification to whatever
/// URL the route names, and routes (like `/reassign`) can be written by a
/// caller who is not the person; email and SMS leave the machine, where the
/// loopback-only view cannot be opened anyway.
pub fn notification_for_sink<'a>(
    notification: &'a Notification,
    sink_id: &str,
) -> std::borrow::Cow<'a, Notification> {
    if sink_id == crate::sinks::WEBUI_INBOX_SINK_ID || !requires_person_answer(notification) {
        return std::borrow::Cow::Borrowed(notification);
    }
    let mut copy = notification.clone();
    redact_person_only_extras(&mut copy);
    std::borrow::Cow::Owned(copy)
}

/// Record the person's answer to person-answered notification `id`: write
/// the answer proof (bound to the secret the store holds), then record the
/// response as [`crate::record_response`] would. The caller must have
/// established that the person gave it: a [`PersonCredential`] the REST
/// layer authenticated, or the remote view's token-authenticated button.
///
/// Returns `Ok(None)` when the notification is already terminal (the caller
/// maps it to HTTP 409), like [`crate::record_response`]. Fails with
/// [`RouterError::PersonAnswerUnavailable`] when the notification is not
/// person-answered or carries no secret.
pub async fn record_person_answer(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    id: uuid::Uuid,
    response: crate::model::ResponsePayload,
    via: PersonAnswerVia,
    responder: &str,
) -> Result<Option<ResolvedNotification>, RouterError> {
    let notification = store
        .get_notification(org_id, id)
        .await?
        .ok_or(RouterError::Store(StoreError::NotificationNotFound(id)))?;
    if notification.state.is_terminal() {
        return Ok(None);
    }
    if !requires_person_answer(&notification) {
        return Err(RouterError::PersonAnswerUnavailable(
            PersonAnswerError::NotPersonAnswered.to_string(),
        ));
    }
    let secret = notification
        .payload
        .extras
        .get(VISUAL_HANDOFF_URL_EXTRAS_KEY)
        .and_then(Value::as_str)
        .filter(|secret| !secret.is_empty() && *secret != REDACTED)
        .ok_or_else(|| {
            RouterError::PersonAnswerUnavailable(PersonAnswerError::NoSecret.to_string())
        })?;
    store
        .set_payload_extra(
            org_id,
            id,
            PERSON_ANSWER_EXTRAS_KEY,
            json!({
                "proof": person_answer_proof(id, secret),
                "via": via.as_str(),
                "responder": responder,
                "at": Utc::now().to_rfc3339(),
            }),
        )
        .await?;
    tracing::info!(
        target: "ah_audit",
        event = "person_answer_recorded",
        notification_id = %id,
        via = via.as_str(),
        responder,
        "recorded the person's answer to a person-answered request"
    );
    crate::router::record_response_unchecked(store, registry, org_id, id, response, None).await
}

/// Remove the handoff secret from the store once the handoff has ended (the
/// view it opens is closed by then). Best effort: a missing notification is
/// not an error.
pub async fn scrub_person_answer_secret(
    store: &NotificationStore,
    org_id: &str,
    id: uuid::Uuid,
) -> Result<(), StoreError> {
    match store.remove_payload_extra(org_id, id, VISUAL_HANDOFF_URL_EXTRAS_KEY).await {
        Ok(()) | Err(StoreError::NotificationNotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_is_bound_to_the_id_and_the_secret() {
        let id = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let proof = person_answer_proof(id, "http://127.0.0.1:1/handoff/aa");
        assert_eq!(proof.len(), 64);
        assert_eq!(
            proof,
            person_answer_proof(id, "http://127.0.0.1:1/handoff/aa")
        );
        assert_ne!(
            proof,
            person_answer_proof(other, "http://127.0.0.1:1/handoff/aa")
        );
        assert_ne!(
            proof,
            person_answer_proof(id, "http://127.0.0.1:1/handoff/ab")
        );
    }

    #[test]
    fn constant_time_eq_compares_whole_strings() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("", "a"));
    }
}
