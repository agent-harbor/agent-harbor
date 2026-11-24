// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mixed versions degrade silently (milestone EWS10 of
//! `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
//! hub", "Bindings (EWS10 …)", and § REST API, "`latest_binding` (EWS10 …)").
//!
//! Four rows, one per pairing of an older and a newer peer:
//!
//! - (a) a new proxy's batch reaches an old hub: the old hub's parse step
//!   (the pre-change batch type) ignores `bindings` and keeps the rest;
//! - (b) an old proxy's batch reaches the new hub: the committed pre-change
//!   batch is stored by the real route and stores no binding;
//! - (c) a new client reads an old hub's answer: the committed pre-change
//!   answers parse into the new `AccountLimits` with no `latest_binding`;
//! - (d) an old client reads the new hub's answer: a real new answer carrying
//!   `latest_binding` parses into the pre-change answer type.
//!
//! # Mocks
//!
//! None of the components is replaced. The old peers are represented by the
//! committed pre-change fixtures, as the milestone's `allowed_mocks` requires
//! ("the old shapes are the committed pre-change fixtures, not rebuilt from
//! the new types"): the verbatim pre-change types
//! (`crates/ah-rest-api-contract/tests/fixtures/ews10-pre-change/old_types.rs`)
//! and the pre-change bodies serialized from them, in the same directory. The
//! new hub is a real `ah-rest-server` (`RestHarness`, real route, credential
//! check, store and migrations). Every account and token is an invented
//! fixture.

#[path = "support/binding_hub.rs"]
mod binding_hub;

/// The pre-change types, copied verbatim (see the module's header).
#[path = "../../ah-rest-api-contract/tests/fixtures/ews10-pre-change/old_types.rs"]
mod old_types;

use std::path::Path;

use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID};
use ah_rest_api_contract::{
    AccountLimitObservationsAck, AccountLimitObservationsBatch, AccountLimits, AccountLimitsList,
};
use binding_hub::{Log, bindings_batch, now_ms, start_hub, upload};
use serde_json::{Value, json};

/// A committed pre-change body.
fn pre_change(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-rest-api-contract/tests/fixtures/ews10-pre-change")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

#[tokio::test]
async fn test_mixed_version_matrix_degrades_silently() {
    let mut log = Log::new("test_mixed_version_matrix_degrades_silently");
    let mut rows_run: Vec<&str> = Vec::new();

    // (a) New proxy -> old hub. The new proxy's batch: the pre-change batch
    // plus `bindings`, as the specs spell the member.
    let old_batch_body = pre_change("batch.json");
    let mut new_batch_body = old_batch_body.clone();
    new_batch_body["bindings"] = json!([
        {"account_id": "claude:account-A", "reason": "policy",
         "reset_ordering_decided": true, "at_ms": 1_800_000_000_500_i64}
    ]);
    log.note(format!("(a) new batch: {new_batch_body}"));
    let at_old_hub: old_types::AccountLimitObservationsBatch =
        serde_json::from_value(new_batch_body.clone())
            .expect("(a) the old hub's batch type ignores the unknown `bindings` member");
    let as_new: AccountLimitObservationsBatch =
        serde_json::from_value(new_batch_body.clone()).expect("(a) the new batch type reads it");
    assert_eq!(
        as_new.bindings.len(),
        1,
        "(a) the fixture carries a binding"
    );
    assert_eq!(
        (at_old_hub.sent_at_ms, &at_old_hub.observations),
        (as_new.sent_at_ms, &as_new.observations),
        "(a) the rest of the batch is intact at the old hub"
    );
    assert_eq!(
        serde_json::to_value(&at_old_hub).expect("encode"),
        old_batch_body,
        "(a) the old hub sees exactly the pre-change batch"
    );
    // The same property one version on: today's batch type, once a newer
    // proxy adds a member, ignores it too (it has no `deny_unknown_fields`).
    let mut newer_batch_body = new_batch_body.clone();
    newer_batch_body["a_member_from_a_newer_proxy"] = json!({"any": "value"});
    let today_at_newer: AccountLimitObservationsBatch = serde_json::from_value(newer_batch_body)
        .expect("(a) today's batch type ignores a member it does not know");
    assert_eq!(today_at_newer, as_new, "(a) nothing else changed");
    rows_run.push("a");

    // (b) Old proxy -> new hub: the committed pre-change batch, posted by a
    // proxy to the real route, is stored and stores no binding.
    let hub = start_hub().await;
    let (proxy, _proxy_device) = hub.proxy_token("account-limits:write").await;
    let history_before = hub.count("account_limit_observations").await;
    let (status, answer) = hub.post_json(&proxy, &old_batch_body).await;
    log.note(format!("(b) {status} {answer}"));
    assert_eq!(
        status, 200,
        "(b) the new hub stores an old proxy's batch: {answer}"
    );
    let ack: AccountLimitObservationsAck = serde_json::from_str(&answer).expect("(b) an ack");
    assert_eq!(
        ack.acked_through_seq, 42,
        "(b) every observation acknowledged"
    );
    assert!(
        ack.accepted.is_empty(),
        "(b) no optional member claimed: {answer}"
    );
    assert_eq!(
        hub.count("account_limit_observations").await - history_before,
        2,
        "(b) the batch's two observations are stored"
    );
    assert!(
        AccountLimitStore::new(hub.db().pool())
            .latest_bindings(DEFAULT_TENANT_ID, None)
            .await
            .expect("(b) read the bindings")
            .is_empty(),
        "(b) an old proxy's batch stores no binding"
    );
    assert_eq!(hub.count("account_limit_latest_bindings").await, 0);
    rows_run.push("b");

    // (c) New client (the WebUI's view model reads the same contract) on an
    // old hub's answer: the pre-change answers parse into the new types with
    // no `latest_binding`, so nothing is shown. The TypeScript half of this
    // row (the view model over a body without the field) is the WebUI
    // slice's test, `test_webui_shows_the_ordering_decision_beside_the_weekly_reset`.
    let old_list_body = pre_change("account_limits_list.json");
    let old_list: AccountLimitsList =
        serde_json::from_value(old_list_body).expect("(c) the new client reads an old list");
    assert!(
        !old_list.accounts.is_empty(),
        "(c) the fixture lists accounts"
    );
    assert!(
        old_list.accounts.iter().all(|account| account.latest_binding.is_none()),
        "(c) an old list carries no binding"
    );
    let old_single: AccountLimits =
        serde_json::from_value(pre_change("account_limits_single.json"))
            .expect("(c) the new client reads an old single-account answer");
    assert_eq!(
        old_single.latest_binding, None,
        "(c) an old answer carries no binding"
    );
    rows_run.push("c");

    // (d) Old client on the new hub's answer: the proxy binds account A, and
    // the real single-account answer, carrying `latest_binding`, parses into
    // the pre-change type with the member ignored and the rest intact.
    let account = "claude:account-A";
    let bound_at = now_ms() - 1_000;
    let (status, answer) = hub
        .post(
            &proxy,
            &bindings_batch(now_ms(), vec![upload(account, "policy", true, bound_at)]),
        )
        .await;
    log.note(format!("(d) bind: {status} {answer}"));
    assert_eq!(status, 200, "(d) {answer}");
    let new_answer = hub.get("/claude%3Aaccount-A").await;
    log.note(format!("(d) new answer: {new_answer}"));
    assert_eq!(
        new_answer["latest_binding"],
        json!({"reason": "policy", "reset_ordering_decided": true, "at_ms": bound_at}),
        "(d) the new hub's answer carries the binding"
    );
    let at_old_client: old_types::AccountLimits = serde_json::from_value(new_answer.clone())
        .expect("(d) the old client's type ignores `latest_binding`");
    assert_eq!(at_old_client.account_id, account);
    let mut without = new_answer.clone();
    without.as_object_mut().expect("an object").remove("latest_binding");
    assert_eq!(
        serde_json::to_value(&at_old_client).expect("encode"),
        without,
        "(d) the old client keeps every other member as served"
    );
    rows_run.push("d");

    // Vacuity guard: all four rows ran.
    assert_eq!(rows_run, ["a", "b", "c", "d"]);
}
