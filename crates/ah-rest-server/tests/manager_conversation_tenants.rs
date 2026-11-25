// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! Manager conversations are scoped to the caller's tenant (FM22,
//! `specs/Manager-Agent.md` FM-AREQ51, "Any server"): on a multi-tenant hub
//! another tenant's conversation id is a `404` on every conversation route,
//! and a listing holds the caller's tenant's conversations only.
//!
//! The conversation registry works whether or not a Manager is installed
//! (an operator's message is recorded and answered with a `system` turn when
//! no Manager runs), so this test starts the hosted PostgreSQL hub with no
//! Manager configured: what is under test is who may see a conversation, not
//! whether anyone answers it. The hub is `common/hosted_pg_hub.rs`'s.

mod common;
#[path = "common/hosted_pg_hub.rs"]
mod hosted_pg_hub;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use manager_hub::{Findings, run_large};

/// One tenant's conversation is invisible to, and untouchable by, another.
/// The owner's own requests are the negative controls.
#[test]
fn a_tenants_conversations_are_invisible_to_another_tenant() {
    run_large("manager-conversation-tenants", || async {
        let (hub, tenants) = hosted_pg_hub::start(2, false).await;
        let (a, b) = (tenants[0].org_id.clone(), tenants[1].org_id.clone());
        let mut findings = Findings::default();

        let conversation_a = hub.start_conversation(&a, "ALPHA: where is the train?").await;
        let conversation_b = hub.start_conversation(&b, "BRAVO: what blocks the release?").await;
        let base = format!("/manager/conversations/{conversation_a}");

        // The owner reads and changes its own conversation.
        for path in [base.clone(), format!("{base}/turns")] {
            let (status, body) = hub.get(&a, &path).await;
            findings.check(status == 200, || {
                format!("owner GET {path}: {status} {body}")
            });
        }

        // Another tenant gets 404 on every route.
        for path in [
            base.clone(),
            format!("{base}/turns"),
            format!("{base}/feedback"),
        ] {
            let (status, body) = hub.get(&b, &path).await;
            findings.check(status == 404, || {
                format!("B GET {path} is {status}: {body}")
            });
        }
        for (path, body) in [
            (
                format!("{base}/turns"),
                serde_json::json!({ "text": "intrusion" }),
            ),
            (format!("{base}/settle"), serde_json::json!({})),
            (format!("{base}/reopen"), serde_json::json!({})),
            (format!("{base}/read"), serde_json::json!({})),
        ] {
            let (status, answer) = hub.post(&b, &path, &body).await;
            findings.check(status == 404, || {
                format!("B POST {path} is {status}: {answer}")
            });
        }
        let (status, answer) = hub
            .post(
                &b,
                "/manager/conversations",
                &serde_json::json!({
                    "message": "split a conversation of somebody else",
                    "origin": "split",
                    "splitFrom": conversation_a,
                }),
            )
            .await;
        findings.check(status == 400 || status == 404 || status == 403, || {
            format!("B split A's conversation: {status} {answer}")
        });

        // A's conversation is untouched by B's attempts: still active, with
        // only its own turns.
        let (status, own) = hub.get(&a, &base).await;
        findings.check(
            status == 200
                && own["state"] == "active"
                && own["turns"].as_array().is_some_and(|turns| {
                    turns.iter().all(|t| !t["text"].as_str().unwrap_or("").contains("intrusion"))
                }),
            || format!("A's conversation was changed by B: {status} {own}"),
        );

        // Listings hold the caller's tenant's conversations only.
        for (label, org, own, other) in [
            ("A", &a, &conversation_a, &conversation_b),
            ("B", &b, &conversation_b, &conversation_a),
        ] {
            let (status, listing) = hub.get(org, "/manager/conversations?state=all").await;
            let ids: Vec<&str> = listing["items"]
                .as_array()
                .map(|items| items.iter().filter_map(|i| i["id"].as_str()).collect())
                .unwrap_or_default();
            findings.check(status == 200 && ids.contains(&own.as_str()), || {
                format!("{label}'s listing lacks its own conversation: {status} {listing}")
            });
            findings.check(!ids.contains(&other.as_str()), || {
                format!("{label}'s listing shows the other tenant's conversation: {listing}")
            });
        }
        findings.finish();
    });
}
