// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A webhook route configured with `secret_id` is signed with the secret that
//! id resolves to, and with nothing else
//! (issues/2026-12-10-a-notification-webhook-configured-with-secret-id-is-signed-with-an-empty-hmac-key.org).
//!
//! The scheme is the spec's (specs/Notification-Routing.md § "Per-Sink
//! Configuration Reference" → Webhook): `X-AH-Signature` is the hex
//! HMAC-SHA256 of the JSON body under the route's secret, and `secret_id`
//! names that secret in the deployment's store. The receiver below verifies
//! with its own implementation of the scheme (`support/webhook_receiver.rs`).
//!
//! The sink resolves the id through the `WebhookSecretResolver` it is built
//! with. The resolver here is a throwaway in-memory store scoped per tenant,
//! holding made-up secrets only.

#[path = "support/agent_queue_harness.rs"]
mod harness;
#[path = "support/webhook_receiver.rs"]
mod receiver;

use ah_notification_routing::{Sink, SinkError, WebhookSecretResolver, WebhookSink};
use async_trait::async_trait;
use harness::TestLog;
use receiver::{
    Receiver, direct_client, empty_key_forgery, notification, secret_id_config, verify_signature,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const TENANT: &str = "org-acme";
const SECRET_ID: &str = "webhook-secret-marketing-bot";
/// The secret `SECRET_ID` resolves to for `TENANT`. Throwaway test material.
const SECRET: &[u8] = b"throwaway-test-secret-6f1c";

/// What [`StubStore::resolve`] answers.
#[derive(Clone)]
enum Answer {
    /// Look the id up in the map.
    Lookup,
    /// The store is down.
    Fail(&'static str),
}

/// An in-memory secret store keyed by (tenant, secret id), recording every
/// lookup.
struct StubStore {
    secrets: HashMap<(String, String), Vec<u8>>,
    answer: Answer,
    lookups: Mutex<Vec<(String, String)>>,
}

impl StubStore {
    fn holding(entries: &[(&str, &str, &[u8])]) -> Arc<Self> {
        Arc::new(Self {
            secrets: entries
                .iter()
                .map(|(org, id, key)| ((org.to_string(), id.to_string()), key.to_vec()))
                .collect(),
            answer: Answer::Lookup,
            lookups: Mutex::default(),
        })
    }

    fn failing(reason: &'static str) -> Arc<Self> {
        Arc::new(Self {
            secrets: HashMap::new(),
            answer: Answer::Fail(reason),
            lookups: Mutex::default(),
        })
    }

    fn lookups(&self) -> Vec<(String, String)> {
        self.lookups.lock().expect("lookup log").clone()
    }
}

#[async_trait]
impl WebhookSecretResolver for StubStore {
    async fn resolve(&self, org_id: &str, secret_id: &str) -> Result<Option<Vec<u8>>, String> {
        self.lookups
            .lock()
            .expect("lookup log")
            .push((org_id.to_string(), secret_id.to_string()));
        match &self.answer {
            Answer::Lookup => {
                Ok(self.secrets.get(&(org_id.to_string(), secret_id.to_string())).cloned())
            }
            Answer::Fail(reason) => Err(reason.to_string()),
        }
    }
}

fn sink_with(store: Arc<StubStore>) -> WebhookSink {
    WebhookSink::new().with_client(direct_client()).with_secret_resolver(store)
}

#[tokio::test]
async fn test_secret_id_delivery_verifies_with_the_resolved_secret_and_not_with_the_empty_key() {
    let mut log = TestLog::new("webhook_secret_id_signed_with_resolved_secret");
    let receiver = Receiver::start().await;
    let store = StubStore::holding(&[(TENANT, SECRET_ID, SECRET)]);
    let (notif, delivery) = notification(TENANT);

    let outcome = sink_with(store.clone())
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, SECRET_ID),
        )
        .await;
    log.record(format!("deliver outcome: {outcome:?}"));
    outcome.expect("a resolvable secret_id delivers");

    assert_eq!(
        store.lookups(),
        vec![(TENANT.to_string(), SECRET_ID.to_string())],
        "the id is resolved once, for the notification's tenant"
    );
    let received = receiver.received();
    assert_eq!(received.len(), 1, "exactly one POST");
    let request = &received[0];
    let signature = request.signature.as_deref().expect("X-AH-Signature present");
    log.record(format!("signature: {signature}"));

    assert!(
        verify_signature(SECRET, &request.body, signature),
        "the receiver holding the secret accepts the delivery"
    );
    assert!(
        !verify_signature(b"", &request.body, signature),
        "the delivery is not signed with the empty key"
    );
    assert_ne!(
        signature,
        empty_key_forgery(&request.body),
        "the delivered signature is not one anyone can compute"
    );
}

#[tokio::test]
async fn test_the_receiver_rejects_a_signature_made_with_the_empty_key() {
    let mut log = TestLog::new("webhook_empty_key_forgery_rejected");
    let receiver = Receiver::start().await;
    let store = StubStore::holding(&[(TENANT, SECRET_ID, SECRET)]);
    let (notif, delivery) = notification(TENANT);
    sink_with(store)
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, SECRET_ID),
        )
        .await
        .expect("a resolvable secret_id delivers");
    let genuine = receiver.received().remove(0);

    // A forger who does not hold the secret signs the genuine body (or any
    // body) with the only key it has: the empty one.
    let forged = empty_key_forgery(&genuine.body);
    log.record(format!("forged signature: {forged}"));
    assert!(
        !verify_signature(SECRET, &genuine.body, &forged),
        "a receiver verifying with the route's secret rejects an empty-key signature"
    );
    // ...and accepts the genuine one, so the rejection is not a broken check.
    assert!(verify_signature(
        SECRET,
        &genuine.body,
        genuine.signature.as_deref().expect("X-AH-Signature present")
    ));
}

#[tokio::test]
async fn test_unknown_secret_id_sends_nothing_and_fails_clearly() {
    let mut log = TestLog::new("webhook_secret_id_unknown");
    let receiver = Receiver::start().await;
    let store = StubStore::holding(&[(TENANT, SECRET_ID, SECRET)]);
    let (notif, delivery) = notification(TENANT);

    let outcome = sink_with(store)
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, "no-such-secret"),
        )
        .await;
    log.record(format!("deliver outcome: {outcome:?}"));

    assert!(receiver.received().is_empty(), "nothing is sent");
    let err = outcome.expect_err("an unknown secret_id fails the delivery");
    assert!(
        matches!(err, SinkError::Rejected(_)),
        "a permanent refusal, got {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains("no-such-secret") && message.contains("cannot be resolved"),
        "the error names the secret_id and why: {message}"
    );
}

#[tokio::test]
async fn test_another_tenants_secret_id_is_not_resolved() {
    let mut log = TestLog::new("webhook_secret_id_other_tenant");
    let receiver = Receiver::start().await;
    // The id exists, but only for another tenant.
    let store = StubStore::holding(&[("org-other", SECRET_ID, SECRET)]);
    let (notif, delivery) = notification(TENANT);

    let outcome = sink_with(store.clone())
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, SECRET_ID),
        )
        .await;
    log.record(format!("deliver outcome: {outcome:?}"));

    assert_eq!(
        store.lookups(),
        vec![(TENANT.to_string(), SECRET_ID.to_string())]
    );
    assert!(receiver.received().is_empty(), "nothing is sent");
    assert!(
        matches!(outcome, Err(SinkError::Rejected(_))),
        "got {outcome:?}"
    );
}

#[tokio::test]
async fn test_secret_id_resolving_to_an_empty_secret_sends_nothing() {
    let mut log = TestLog::new("webhook_secret_id_empty_value");
    let receiver = Receiver::start().await;
    let store = StubStore::holding(&[(TENANT, SECRET_ID, b"")]);
    let (notif, delivery) = notification(TENANT);

    let outcome = sink_with(store)
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, SECRET_ID),
        )
        .await;
    log.record(format!("deliver outcome: {outcome:?}"));

    assert!(
        receiver.received().is_empty(),
        "an empty secret is no key: nothing is sent"
    );
    let err = outcome.expect_err("an empty resolved secret fails the delivery");
    assert!(matches!(err, SinkError::Rejected(_)), "got {err:?}");
    assert!(err.to_string().contains(SECRET_ID), "{err}");
}

#[tokio::test]
async fn test_secret_store_failure_sends_nothing() {
    let mut log = TestLog::new("webhook_secret_id_store_down");
    let receiver = Receiver::start().await;
    let (notif, delivery) = notification(TENANT);

    let outcome = sink_with(StubStore::failing("secret store unreachable"))
        .deliver(
            &notif,
            &delivery,
            &secret_id_config(&receiver.url, SECRET_ID),
        )
        .await;
    log.record(format!("deliver outcome: {outcome:?}"));

    assert!(receiver.received().is_empty(), "nothing is sent");
    let err = outcome.expect_err("a store failure fails the delivery");
    assert!(
        matches!(err, SinkError::Unavailable(_)),
        "a store that cannot answer is unavailable, not a permanent refusal: {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains(SECRET_ID) && message.contains("secret store unreachable"),
        "{message}"
    );
}

#[tokio::test]
async fn test_inline_secret_value_still_signs_without_consulting_the_store() {
    let mut log = TestLog::new("webhook_secret_value_inline");
    let receiver = Receiver::start().await;
    let store = StubStore::holding(&[]);
    let (notif, delivery) = notification(TENANT);
    let config = serde_json::json!({
        "url": receiver.url,
        "secret_value": "inline-throwaway-secret",
        "retry_policy": { "max_attempts": 1, "backoff": "none" },
    });

    let outcome = sink_with(store.clone()).deliver(&notif, &delivery, &config).await;
    log.record(format!("deliver outcome: {outcome:?}"));
    outcome.expect("an inline secret delivers");

    assert!(
        store.lookups().is_empty(),
        "an inline secret needs no lookup"
    );
    let received = receiver.received();
    assert_eq!(received.len(), 1);
    assert!(verify_signature(
        b"inline-throwaway-secret",
        &received[0].body,
        received[0].signature.as_deref().expect("X-AH-Signature present"),
    ));
}
