// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A webhook receiver for the webhook-signing tests: a real HTTP listener on
//! loopback that records every request it is sent, plus the receiver-side
//! verifier the spec's scheme implies.
//!
//! The scheme (specs/Notification-Routing.md § "Per-Sink Configuration
//! Reference" → Webhook, and the sink table's "HMAC-SHA256-signed POST"): the
//! body is the JSON-encoded `Notification`, and the `X-AH-Signature` header is
//! the hex-encoded HMAC-SHA256 of that body under the route's secret. A
//! receiver holding the secret recomputes the tag and compares it in constant
//! time. The verifier here is written from that description with `hmac`
//! directly, not with the crate's `compute_signature`, so a fault in the
//! sink's signing cannot also hide in the check.
//!
//! A real listener rather than a mocked client: "nothing is sent" is a claim
//! about the wire, and only a listener that counts requests can confirm it.

#![allow(dead_code)]

use ah_notification_routing::model::{
    ContentFormat, Delivery, DeliveryState, Notification, NotificationKind, NotificationPayload,
    NotificationRecipient, NotificationSource, NotificationState, Trust, Urgency,
};
use ah_notification_routing::{SIGNATURE_HEADER, WEBHOOK_SINK_ID};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::{Arc, Mutex};

/// One request the receiver was sent.
#[derive(Debug, Clone)]
pub struct Received {
    /// The `X-AH-Signature` header, when present.
    pub signature: Option<String>,
    /// The raw request body.
    pub body: Vec<u8>,
}

/// A loopback HTTP receiver that answers `200` with an empty body and records
/// every request.
pub struct Receiver {
    /// The URL to configure as the route's `url`.
    pub url: String,
    received: Arc<Mutex<Vec<Received>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Receiver {
    /// Bind `127.0.0.1:0` and start serving.
    pub async fn start() -> Self {
        let received: Arc<Mutex<Vec<Received>>> = Arc::default();
        let app = Router::new().route("/hook", post(record)).with_state(received.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind webhook receiver");
        let addr = listener.local_addr().expect("receiver address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve webhook receiver");
        });
        Self {
            url: format!("http://{addr}/hook"),
            received,
            server,
        }
    }

    /// Everything received so far.
    pub fn received(&self) -> Vec<Received> {
        self.received.lock().expect("receiver lock").clone()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn record(
    State(received): State<Arc<Mutex<Vec<Received>>>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let signature = headers.get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok()).map(str::to_string);
    received.lock().expect("receiver lock").push(Received {
        signature,
        body: body.to_vec(),
    });
    StatusCode::OK
}

/// The receiver's check: does `signature_hex` authenticate `body` under
/// `secret`? Constant-time, as a receiver should compare a MAC.
pub fn verify_signature(secret: &[u8], body: &[u8], signature_hex: &str) -> bool {
    let Ok(tag) = hex::decode(signature_hex) else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(body);
    mac.verify_slice(&tag).is_ok()
}

/// What anyone can compute without knowing a secret: the tag under the empty
/// key. A forger sends this.
pub fn empty_key_forgery(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"").expect("HMAC takes any key length");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// A reqwest client that reaches the loopback receiver directly, whatever
/// proxy the environment configures.
pub fn direct_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().expect("build reqwest client")
}

/// A notification of tenant `org_id`, and a delivery of it to the webhook
/// sink.
pub fn notification(org_id: &str) -> (Notification, Delivery) {
    let id = uuid::Uuid::now_v7();
    let notif = Notification {
        id,
        org_id: org_id.to_string(),
        recipient: NotificationRecipient::User("u".to_string()),
        kind: NotificationKind::General,
        urgency: Urgency::Low,
        source: NotificationSource::Infrastructure {
            component: "webhook-signing-tests".to_string(),
        },
        trust: Trust::Substrate,
        payload: NotificationPayload {
            title: "deploy finished".to_string(),
            body: None,
            body_format: ContentFormat::Text,
            attachments: vec![],
            extras: serde_json::Value::Null,
        },
        expect_response: false,
        response_schema: None,
        state: NotificationState::Delivering,
        created_at: chrono::Utc::now(),
        expires_at: None,
        completed_at: None,
        correlation_id: None,
        idempotency_key: None,
    };
    let delivery = Delivery {
        id: uuid::Uuid::now_v7(),
        notification_id: id,
        sink_id: WEBHOOK_SINK_ID.to_string(),
        state: DeliveryState::Delivering,
        attempts: 1,
        last_attempt_at: None,
        last_error: None,
        external_ref: None,
        delivered_at: None,
        responded_at: None,
        response_payload: None,
    };
    (notif, delivery)
}

/// A route config for `url` that names `secret_id`, with no retries so a
/// failure shows at once.
pub fn secret_id_config(url: &str, secret_id: &str) -> serde_json::Value {
    serde_json::json!({
        "url": url,
        "secret_id": secret_id,
        "signature_scheme": "hmac_sha256",
        "timeout_secs": 5,
        "retry_policy": { "max_attempts": 1, "backoff": "none" },
    })
}
