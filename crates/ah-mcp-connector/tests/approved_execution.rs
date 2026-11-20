// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When the built `ah-mcp-connector` binary runs a write tool (Department
//! SaaS Connectors M4/M5, "Execute an approved write-gated call through the
//! write functions"; `specs/Department-SaaS-Connectors.md` § Finance connector
//! handlers, "Approved execution"): only in a process started with
//! `AH_CONNECTOR_APPROVED_CALL` (which only the approved-call executor sets,
//! from its plan), only for the call carrying the same key in
//! `params._meta["agent-harbor.com/idempotency-key"]`, only once, and then
//! with that key as the provider's idempotency key.
//!
//! The session side is the process a session's launch starts: the same
//! binary and mode with no such variable (`connector_broker_launch.rs` in
//! ah-cli shows a brokered session's connector never has it). A process there
//! that sends the executor's `_meta` key itself still runs nothing.
//!
//! What is a stand-in, and why: as in `finance_connectors.rs`, **the Stripe
//! API is a fixture replay inside an `InterceptingProxy`** standing in for the
//! egress broker (hand-authored answers, `tests/fixtures/finance/`, each
//! citing its page): what must be shown is which request reaches the provider
//! and with which idempotency key, which only a recorder at the receiving end
//! can show. The binary, its pipes and its HTTP client are the production
//! ones.

mod common;

use common::{Session, finance_fixtures};
use serde_json::{Value, json};

const SUITE: &str = "approved_execution";
const STRIPE_TOKEN: &str = "ah_broker_ref:stripe:stripe-write-key";
const KEY: &str = "prop_01JE0000000000000000000001";
const ARGS: &[&str] = &["stripe", "--mode", "write-gated"];

fn refund() -> Value {
    json!({"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150.25, "reason": "requested_by_customer"})
}

/// A tool result reporting a write that was not executed.
fn assert_not_executed(answer: &Value) {
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"]["details"]["executed"], false,
        "{answer}"
    );
}

/// The process a session's launch starts carries no approved call: a write
/// there is refused and sends nothing, even when the call carries an
/// idempotency key in `params._meta` as the executor's does.
#[tokio::test]
async fn a_session_side_write_with_a_forged_key_is_not_executed() {
    let mut session = Session::start(
        SUITE,
        "session",
        ARGS,
        finance_fixtures("stripe-writes.json"),
        &[("STRIPE_API_KEY", STRIPE_TOKEN)],
    )
    .await;
    let forged = session.call_keyed("stripe.refunds.create", refund(), KEY).await;
    assert_not_executed(&forged);
    let unkeyed = session.call("stripe.refunds.create", refund()).await;
    assert_not_executed(&unkeyed);
    let requests = session.finish().await;
    assert!(requests.is_empty(), "nothing reached Stripe: {requests:#?}");
}

/// In the process the executor started for `KEY`, a call carrying another
/// key or none is refused; the call carrying `KEY` runs the refund once, the
/// charge read first and the refund posted with `KEY` as Stripe's
/// `Idempotency-Key`; a second call carrying `KEY` is refused.
#[tokio::test]
async fn only_the_executors_keyed_call_runs_the_write_once() {
    let mut session = Session::start(
        SUITE,
        "executor",
        ARGS,
        finance_fixtures("stripe-writes.json"),
        &[
            ("STRIPE_API_KEY", STRIPE_TOKEN),
            (ah_mcp_connector::APPROVED_CALL_ENV, KEY),
        ],
    )
    .await;
    assert_not_executed(
        &session
            .call_keyed(
                "stripe.refunds.create",
                refund(),
                "prop_01JE0000000000000000000002",
            )
            .await,
    );
    assert_not_executed(&session.call("stripe.refunds.create", refund()).await);

    let executed = session.call_keyed("stripe.refunds.create", refund(), KEY).await;
    assert_eq!(executed["result"]["isError"], false, "{executed}");
    let output = &executed["result"]["structuredContent"];
    assert_eq!(output["record"]["source_id"], "re_1Nispe2eZvKYlo2Cd31jOCgZ");

    let again = session.call_keyed("stripe.refunds.create", refund(), KEY).await;
    assert_not_executed(&again);

    let requests = session.finish().await;
    assert_eq!(
        requests.len(),
        2,
        "the charge read and one refund: {requests:#?}"
    );
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/v1/charges/ch_3MmlLrLkdIwHu7ix0snN0B15")
    );
    let post = &requests[1];
    assert_eq!(
        (post.method.as_str(), post.path.as_str()),
        ("POST", "/v1/refunds")
    );
    assert_eq!(post.header("idempotency-key"), Some(KEY));
    assert_eq!(
        post.header("authorization"),
        Some(format!("Bearer {STRIPE_TOKEN}").as_str())
    );
    assert_eq!(post.tunnel.as_deref(), Some("api.stripe.com:443"));
}

/// A malformed approved call refuses to start: nothing is served.
#[tokio::test]
async fn a_malformed_approved_call_refuses_startup() {
    let mut log = common::TestLog::new(SUITE, "malformed");
    let connector = common::Connector::start(
        ARGS,
        &[(ah_mcp_connector::APPROVED_CALL_ENV, "prop:not a key")],
    );
    let (code, rest, stderr) = connector.finish(&mut log).await;
    assert_eq!(code, Some(1), "{stderr}");
    assert!(rest.is_empty(), "nothing on stdout: {rest}");
    assert!(
        stderr.contains(ah_mcp_connector::APPROVED_CALL_ENV),
        "{stderr}"
    );
}

/// The executor and the connector agree on the variable and the `_meta` key
/// (ah-extensions defines them for the executor; this crate does not depend
/// on it).
#[test]
fn the_executor_and_the_connector_name_the_approved_call_alike() {
    assert_eq!(
        ah_mcp_connector::APPROVED_CALL_ENV,
        ah_extensions::approved_call::APPROVED_CALL_ENV
    );
    assert_eq!(
        ah_mcp_connector::IDEMPOTENCY_META_KEY,
        ah_extensions::approved_call::IDEMPOTENCY_META_KEY
    );
}
