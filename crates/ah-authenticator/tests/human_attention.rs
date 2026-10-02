// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 verification: the human-attention provider escalates a 2FA challenge via
//! the (fake) `requestHumanAttention` bridge and returns the supplied response.
//! Asserts the forwarded notification's kind / source / structured
//! `response_schema`.

use ah_authenticator::{
    AuthenticatorService, FactorChallenge, FactorKind, HumanAttentionAuthenticator,
};
use ah_notification_routing::router::NotificationRouter;
use ah_notification_routing::{
    NewNotification, Notification, NotificationKind, NotificationRecipient, NotificationSource,
    NotificationState, ResolvedNotification, ResponsePayload, RouterError,
};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// A fake router that records the published `NewNotification` and resolves the
/// await with a caller-supplied response — standing in for a human who typed a
/// 2FA code into the inbox.
#[derive(Clone)]
struct FakeBridge {
    recorded: Arc<Mutex<Vec<NewNotification>>>,
    canned: ResponsePayload,
}

impl FakeBridge {
    fn new(canned: ResponsePayload) -> Self {
        Self {
            recorded: Arc::new(Mutex::new(Vec::new())),
            canned,
        }
    }

    fn recorded(&self) -> Vec<NewNotification> {
        self.recorded.lock().unwrap().clone()
    }

    fn into_notification(body: &NewNotification) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "tenant-A".to_string(),
            recipient: body.recipient.clone(),
            kind: body.kind,
            urgency: body.urgency,
            source: body.source.clone(),
            trust: body.trust,
            payload: body.payload.clone(),
            expect_response: body.expect_response,
            response_schema: body.response_schema.clone(),
            state: NotificationState::Completed,
            created_at: chrono::Utc::now(),
            expires_at: body.expires_at,
            completed_at: Some(chrono::Utc::now()),
            correlation_id: body.correlation_id.clone(),
            idempotency_key: body.idempotency_key.clone(),
        }
    }
}

#[async_trait]
impl NotificationRouter for FakeBridge {
    async fn publish(&self, body: NewNotification) -> Result<Notification, RouterError> {
        let snap = body.clone();
        self.recorded.lock().unwrap().push(body);
        Ok(Self::into_notification(&snap))
    }

    async fn publish_and_await(
        &self,
        body: NewNotification,
    ) -> Result<ResolvedNotification, RouterError> {
        let snap = body.clone();
        self.recorded.lock().unwrap().push(body);
        Ok(ResolvedNotification {
            notification: Self::into_notification(&snap),
            response: self.canned.clone(),
            responded_via_sink: "test-inbox".to_string(),
            responded_at: chrono::Utc::now(),
        })
    }
}

#[tokio::test]
async fn test_human_authenticator_routes_to_attention_bridge() {
    // The "human" responds with the 2FA code.
    let bridge = FakeBridge::new(ResponsePayload::Text {
        value: "246810".to_string(),
    });
    let auth = HumanAttentionAuthenticator::new(
        bridge.clone(),
        NotificationRecipient::User("user-1".to_string()),
        "tenant-A",
        "ah-browser:run-42",
        "scripts/login.js",
    );

    let challenge = FactorChallenge::totp("acme/login");
    let resp = auth.satisfy(&challenge).await.expect("human satisfies 2FA");

    // The supplied response value is returned verbatim, single-use.
    assert_eq!(resp.take_value().as_deref(), Some("246810"));
    assert!(resp.take_value().is_none(), "single-use");
    assert_eq!(resp.provenance().provider, "human-attention");
    // The human satisfied a TOTP challenge; provenance preserves the kind.
    assert_eq!(resp.provenance().kind, FactorKind::Totp);

    // Exactly one notification escalated through the bridge, with the right
    // kind / source / structured schema forwarded.
    let recorded = bridge.recorded();
    assert_eq!(recorded.len(), 1, "exactly one escalation");
    let body = &recorded[0];
    assert_eq!(body.kind, NotificationKind::AutomationTwoFactor);
    assert!(body.expect_response, "bridge awaits a response");
    match &body.source {
        NotificationSource::Automation { session_id, script } => {
            assert_eq!(session_id, "ah-browser:run-42");
            assert_eq!(script, "scripts/login.js");
        }
        other => panic!("expected Automation source, got {other:?}"),
    }
    // The structured response schema is forwarded so the inbox renders a code
    // field.
    let schema = body.response_schema.as_ref().expect("response_schema forwarded");
    assert_eq!(schema["type"], "object");
    assert!(
        schema["properties"]["code"].is_object(),
        "schema asks for a `code` field: {schema}",
    );
    assert_eq!(schema["required"][0], "code");
    // The attention_kind discriminator is the two_factor marker.
    assert_eq!(
        body.payload.extras.get("attention_kind").and_then(|v| v.as_str()),
        Some("two_factor"),
    );
}

#[tokio::test]
async fn human_authenticator_maps_structured_and_boolean_responses() {
    // Structured { code } maps through.
    let bridge = FakeBridge::new(ResponsePayload::Structured {
        value: serde_json::json!({ "code": "135790" }),
    });
    let auth = HumanAttentionAuthenticator::new(
        bridge,
        NotificationRecipient::User("u".to_string()),
        "t",
        "s",
        "script",
    );
    let resp = auth.satisfy(&FactorChallenge::human(FactorKind::Sms, "acct")).await.unwrap();
    assert_eq!(resp.take_value().as_deref(), Some("135790"));

    // Boolean approval maps to "approve"/"deny".
    let bridge = FakeBridge::new(ResponsePayload::Boolean { value: true });
    let auth = HumanAttentionAuthenticator::new(
        bridge,
        NotificationRecipient::User("u".to_string()),
        "t",
        "s",
        "script",
    );
    let resp = auth
        .satisfy(&FactorChallenge::human(FactorKind::PushApproval, "acct"))
        .await
        .unwrap();
    assert_eq!(resp.take_value().as_deref(), Some("approve"));
}
