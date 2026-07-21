// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `webhook` + `poll`: unsigned webhook payloads are rejected; a restarted poll
//! resumes from its durable cursor without duplicate alerts (Plugin-Framework.md
//! §"Host Capabilities").

mod common;

use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, TenantId};
use ah_plugin_protocol::poll::{InMemoryCursorStore, PollItem, PollScheduler};
use ah_plugin_protocol::webhook::{WebhookError, compute_signature, verify_webhook};
use serde_json::json;

#[test]
fn test_webhook_signature_verified_and_scheduler_cursor_resumes() {
    let tenant = TenantId::new("t1");
    let mut broker = CapabilityBroker::new();
    broker.install_from_manifest(
        tenant.clone(),
        "github",
        &json!({ "webhook": true, "poll": true }),
    );
    // A plugin WITHOUT the webhook/poll grants.
    broker.install_from_manifest(tenant.clone(), "nogrant", &json!({ "data": ["read"] }));

    let ctx = CallContext::new(tenant.clone(), "github");
    let secret = b"webhook-secret";
    let body = br#"{"action":"opened","number":7}"#;
    let good_sig = compute_signature(secret, body);

    // --- Webhook signature verification. ---
    // Valid signature + granted capability → accepted.
    assert!(verify_webhook(&broker, &ctx, secret, body, Some(&good_sig)).is_ok());
    // Missing signature → rejected.
    assert_eq!(
        verify_webhook(&broker, &ctx, secret, body, None),
        Err(WebhookError::MissingSignature)
    );
    // Tampered body → mismatch.
    assert_eq!(
        verify_webhook(
            &broker,
            &ctx,
            secret,
            br#"{"action":"closed"}"#,
            Some(&good_sig)
        ),
        Err(WebhookError::Mismatch)
    );
    // Wrong secret → mismatch.
    let forged = compute_signature(b"attacker-secret", body);
    assert_eq!(
        verify_webhook(&broker, &ctx, secret, body, Some(&forged)),
        Err(WebhookError::Mismatch)
    );
    // A plugin without the webhook grant is denied even with a valid signature.
    let nogrant_ctx = CallContext::new(tenant.clone(), "nogrant");
    assert!(matches!(
        verify_webhook(&broker, &nogrant_ctx, secret, body, Some(&good_sig)),
        Err(WebhookError::Denied(_))
    ));

    // --- Poll scheduler with durable cursor resume. ---
    let items = vec![
        PollItem {
            id: "a".into(),
            ts: 100,
            payload: "pr#1".into(),
        },
        PollItem {
            id: "b".into(),
            ts: 200,
            payload: "pr#2".into(),
        },
        PollItem {
            id: "c".into(),
            ts: 300,
            payload: "pr#3".into(),
        },
    ];
    let durable = InMemoryCursorStore::new();

    // First scheduler instance: a fresh cursor → alerts on all three items.
    let sched = PollScheduler::new(durable.clone());
    let first = sched.poll_once(&broker, &ctx, "prs", &items).expect("first poll");
    assert_eq!(
        first.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert_eq!(sched.watermark(&ctx, "prs"), 300);

    // Simulate a HOST RESTART: build a brand-new scheduler over the SAME durable
    // store, then re-run the SAME source. The watermark persists → NO duplicate
    // alerts.
    let sched_after_restart = PollScheduler::new(durable.clone());
    let after = sched_after_restart
        .poll_once(&broker, &ctx, "prs", &items)
        .expect("resumed poll");
    assert!(
        after.is_empty(),
        "restart must not re-alert already-seen items: {after:?}"
    );
    assert_eq!(sched_after_restart.watermark(&ctx, "prs"), 300);

    // A genuinely new item (ts beyond the watermark) DOES alert, exactly once.
    let mut more = items.clone();
    more.push(PollItem {
        id: "d".into(),
        ts: 400,
        payload: "pr#4".into(),
    });
    let fresh = sched_after_restart
        .poll_once(&broker, &ctx, "prs", &more)
        .expect("new item poll");
    assert_eq!(
        fresh.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["d"]
    );
    // Polling again yields nothing new.
    let again = sched_after_restart
        .poll_once(&broker, &ctx, "prs", &more)
        .expect("idempotent poll");
    assert!(again.is_empty());

    // A plugin without the poll grant cannot schedule.
    assert!(sched.poll_once(&broker, &nogrant_ctx, "prs", &items).is_err());
}
