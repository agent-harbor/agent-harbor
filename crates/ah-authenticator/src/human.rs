// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human-attention authenticator: escalates a 2FA challenge to a person via the
//! existing `requestHumanAttention` bridge.
//!
//! This is the highest-assurance, lowest-automation provider. It does not hold
//! any 2FA secret itself — a human supplies the code / approval out of band —
//! so it emits no decryption audit event. It forwards the challenge to the
//! [`NotificationRouter`] as a `two_factor` attention request carrying a
//! structured `response_schema`, then maps the returned [`ResponsePayload`]
//! into a [`FactorResponse`].

use crate::error::AuthenticatorError;
use crate::factor::{
    AuthenticatorService, FactorChallenge, FactorKind, FactorProvenance, FactorResponse,
};
use ah_notification_routing::request_attention::{
    AttentionKind, RequestHumanAttentionOpts, request_human_attention,
};
use ah_notification_routing::{
    ContentFormat, NotificationRecipient, NotificationRouter, ResponsePayload, RouterError, Urgency,
};
use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

const PROVIDER_ID: &str = "human-attention";

/// Authenticator that routes a challenge to a human through the
/// `requestHumanAttention` bridge.
///
/// Generic over the [`NotificationRouter`] so production wires in the
/// `BasicNotificationRouter` and tests inject a fake router.
pub struct HumanAttentionAuthenticator<R: NotificationRouter> {
    router: R,
    recipient: NotificationRecipient,
    org_id: String,
    session_id: String,
    script: String,
    /// How long to wait for the human to respond, in seconds.
    expires_in_secs: u32,
    /// All factor kinds may be satisfied by a human — they are simply prompted.
    capabilities: Vec<FactorKind>,
}

impl<R: NotificationRouter> HumanAttentionAuthenticator<R> {
    /// Build a human-attention authenticator that publishes to `router` for
    /// `recipient` within `org_id`, attributing requests to the given
    /// automation `session_id` / `script` audit fields.
    pub fn new(
        router: R,
        recipient: NotificationRecipient,
        org_id: impl Into<String>,
        session_id: impl Into<String>,
        script: impl Into<String>,
    ) -> Self {
        Self {
            router,
            recipient,
            org_id: org_id.into(),
            session_id: session_id.into(),
            script: script.into(),
            expires_in_secs: 300,
            // A human can satisfy any factor: they read a code, tap a key, or
            // approve a push regardless of the underlying kind.
            capabilities: vec![
                FactorKind::Totp,
                FactorKind::WebAuthn,
                FactorKind::PushApproval,
                FactorKind::RecoveryCode,
                FactorKind::Sms,
            ],
        }
    }

    /// Override the human-response wait window (default 300s).
    pub fn with_timeout_secs(mut self, secs: u32) -> Self {
        self.expires_in_secs = secs;
        self
    }

    /// The JSON Schema the human response must validate against. Carried on the
    /// notification so the inbox renders a single text field for the 2FA code /
    /// approval. Pulled out so tests can assert the exact forwarded schema.
    pub fn response_schema(kind: FactorKind) -> serde_json::Value {
        let title = match kind {
            FactorKind::PushApproval => "Approve the sign-in?",
            FactorKind::WebAuthn => "Confirm with your security key",
            _ => "Enter the verification code",
        };
        serde_json::json!({
            "type": "object",
            "title": title,
            "properties": {
                "code": {
                    "type": "string",
                    "title": "Code or approval",
                    "description": "The second-factor code, or 'approve' to confirm."
                }
            },
            "required": ["code"]
        })
    }

    /// Map the bridge's [`ResponsePayload`] into the opaque factor value.
    fn value_from_payload(payload: &ResponsePayload) -> Result<String, AuthenticatorError> {
        match payload {
            ResponsePayload::Text { value } => Ok(value.clone()),
            ResponsePayload::Structured { value } => value
                .get("code")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .ok_or(AuthenticatorError::HumanResponse),
            ResponsePayload::Boolean { value } => {
                Ok(if *value { "approve" } else { "deny" }.to_string())
            }
            ResponsePayload::Acknowledge => Ok("approve".to_string()),
            _ => Err(AuthenticatorError::HumanResponse),
        }
    }
}

#[async_trait]
impl<R: NotificationRouter> AuthenticatorService for HumanAttentionAuthenticator<R> {
    fn provider_id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self) -> &[FactorKind] {
        &self.capabilities
    }

    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError> {
        if challenge.account.is_empty() {
            return Err(AuthenticatorError::InvalidChallenge("empty account"));
        }

        let body = match &challenge.provider_hint {
            Some(hint) => Some(format!(
                "Second factor required for {} ({hint})",
                challenge.account
            )),
            None => Some(format!("Second factor required for {}", challenge.account)),
        };

        let opts = RequestHumanAttentionOpts {
            session_id: self.session_id.clone(),
            script: self.script.clone(),
            kind: AttentionKind::TwoFactor,
            title: "Enter the 2FA code".to_string(),
            body,
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: true,
            response_schema: Some(Self::response_schema(challenge.kind)),
            expires_in_secs: Some(self.expires_in_secs),
            visual_handoff_url: None,
            answer_by_person: false,
        };

        let resp = request_human_attention(
            &self.router,
            self.recipient.clone(),
            self.org_id.clone(),
            opts,
            None,
        )
        .await
        .map_err(map_router_error)?;

        let payload = resp.ok_or(AuthenticatorError::HumanResponse)?;
        let value = Self::value_from_payload(&payload)?;

        let provenance = FactorProvenance {
            provider: PROVIDER_ID.to_string(),
            // Preserve the challenged kind so a consumer knows what the human
            // satisfied (a human can answer any kind).
            kind: challenge.kind,
            response_id: Uuid::now_v7(),
            issued_at: Utc::now(),
            // A human-supplied code has no machine-known validity window.
            valid_until: None,
        };
        Ok(FactorResponse::new(value, provenance))
    }
}

fn map_router_error(err: RouterError) -> AuthenticatorError {
    AuthenticatorError::Bridge(err.to_string())
}
