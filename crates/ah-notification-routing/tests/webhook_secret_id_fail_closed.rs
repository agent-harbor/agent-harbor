// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A webhook route that names a `secret_id` the sink cannot resolve sends
//! nothing (issues/2026-12-10-a-notification-webhook-configured-with-secret-id-is-signed-with-an-empty-hmac-key.org).
//!
//! The spec configures a webhook's key as `secret_id`, a reference into the
//! deployment's secret store (specs/Notification-Routing.md § "Per-Sink
//! Configuration Reference" → Webhook). These tests drive the sink exactly as
//! production registers it — `WebhookSink::new()`, with no secret store — and
//! check the wire: a route whose key cannot be had must fail its delivery
//! with a clear error and must not reach the receiver at all, least of all
//! signed with the empty key, which anyone can compute.
//!
//! They use only the sink's long-standing public API, so they also run
//! against the code before the fix, where they fail: it sent the request,
//! signed with the empty key.

#[path = "support/agent_queue_harness.rs"]
mod harness;
#[path = "support/webhook_receiver.rs"]
mod receiver;

use ah_notification_routing::{Sink, SinkError, WebhookSink};
use harness::TestLog;
use receiver::{Receiver, direct_client, empty_key_forgery, notification, secret_id_config};

/// The sink as production registers it (`ah-rest-server` registers
/// `WebhookSink::new()`), with a client that reaches the loopback receiver.
fn production_sink() -> WebhookSink {
    WebhookSink::new().with_client(direct_client())
}

/// Record what the receiver got, and fail if it got anything.
fn assert_nothing_sent(log: &mut TestLog, receiver: &Receiver) {
    let received = receiver.received();
    for r in &received {
        log.record(format!(
            "received: signature={:?} empty-key-forgery={} body_len={}",
            r.signature,
            r.signature.as_deref() == Some(empty_key_forgery(&r.body).as_str()),
            r.body.len()
        ));
    }
    assert!(
        received.is_empty(),
        "nothing may be sent when the signing key cannot be resolved; the receiver got {} \
         request(s), signed with the empty key: {}",
        received.len(),
        received
            .iter()
            .all(|r| r.signature.as_deref() == Some(empty_key_forgery(&r.body).as_str()))
    );
}

#[tokio::test]
async fn test_secret_id_without_a_secret_store_sends_nothing_and_fails_clearly() {
    let mut log = TestLog::new("webhook_secret_id_without_store");
    let receiver = Receiver::start().await;
    let (notif, delivery) = notification("org-acme");
    let config = secret_id_config(&receiver.url, "webhook-secret-marketing-bot");

    let outcome = production_sink().deliver(&notif, &delivery, &config).await;
    log.record(format!("deliver outcome: {outcome:?}"));

    assert_nothing_sent(&mut log, &receiver);
    let err = outcome.expect_err("an unresolvable secret_id must fail the delivery");
    assert!(
        matches!(err, SinkError::Rejected(_)),
        "a permanent refusal, got {err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains("webhook-secret-marketing-bot") && message.contains("cannot be resolved"),
        "the error names the secret_id and why: {message}"
    );
}

#[tokio::test]
async fn test_secret_id_that_is_not_a_string_sends_nothing() {
    let mut log = TestLog::new("webhook_secret_id_not_a_string");
    let receiver = Receiver::start().await;
    let (notif, delivery) = notification("org-acme");

    for bad in [
        serde_json::json!(42),
        serde_json::json!(""),
        serde_json::Value::Null,
    ] {
        let mut config = secret_id_config(&receiver.url, "placeholder");
        config["secret_id"] = bad.clone();
        let outcome = production_sink().deliver(&notif, &delivery, &config).await;
        log.record(format!("secret_id={bad}: deliver outcome: {outcome:?}"));
        let err = outcome.expect_err("a malformed secret_id must fail the delivery");
        assert!(
            matches!(err, SinkError::Rejected(_)),
            "secret_id={bad}: got {err:?}"
        );
    }

    assert_nothing_sent(&mut log, &receiver);
}
