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
//! QuickBooks' read tools are served the same way (operator option 4,
//! 2026-11-21; § Finance connector handlers, "QuickBooks: every call is an
//! approved call"): the session holds no QuickBooks credential, so a read
//! runs only as the executor's approved call, with the executor's credential.
//! So is `cms-social`'s WordPress.com read, the posts and the scheduled queue
//! (operator option 2, 2026-11-23; § Marketing and CRM connector handlers,
//! "WordPress.com: every call is an approved call"), while its Webflow, X and
//! LinkedIn reads keep running unattended.
//!
//! The session side is the process a session's launch starts: the same
//! binary and mode with no such variable (`connector_broker_launch.rs` in
//! ah-cli shows a brokered session's connector never has it). A process there
//! that sends the executor's `_meta` key itself still runs nothing.
//!
//! What is a stand-in, and why: as in `finance_connectors.rs` and
//! `marketing_connectors.rs`, **the Stripe, QuickBooks Online, WordPress.com
//! and X APIs are fixture replays inside an `InterceptingProxy`** standing in for the
//! egress broker (hand-authored answers, `tests/fixtures/finance/` and
//! `tests/fixtures/marketing/`, each citing its page): what must be shown is which request reaches the provider
//! and with which idempotency key, which only a recorder at the receiving end
//! can show. The binary, its pipes and its HTTP client are the production
//! ones.

mod common;

use common::{Session, finance_fixtures, marketing_fixtures};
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

/// An empty `AH_CONNECTOR_APPROVED_CALL` names no approved call ("an empty
/// value is none", `ApprovedCall::from_env`): the process starts and serves
/// as a session's does, so a write carrying a key there is refused and
/// sends nothing, instead of the empty value refusing startup as a
/// malformed key would.
#[tokio::test]
async fn an_empty_approved_call_variable_names_no_approved_call() {
    let mut session = Session::start(
        SUITE,
        "empty-variable",
        ARGS,
        finance_fixtures("stripe-writes.json"),
        &[
            ("STRIPE_API_KEY", STRIPE_TOKEN),
            (ah_mcp_connector::APPROVED_CALL_ENV, ""),
        ],
    )
    .await;
    assert_not_executed(&session.call_keyed("stripe.refunds.create", refund(), KEY).await);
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

const QBO_EXECUTOR_TOKEN: &str = "ah_broker_ref:quickbooks:qbo-write-oauth";
const QBO_ARGS: &[&str] = &["quickbooks", "--mode", "write-gated"];
const REALM: &str = "9130357766900456";

fn chart_of_accounts() -> Value {
    json!({"realm_id": REALM, "max_results": 2})
}

/// Option 4: the process a session's launch starts runs no QuickBooks read,
/// whether or not the call carries the executor's `_meta` key, and even with
/// a token in the variable (a process that obtained one some other way):
/// each is the not-executed tool error and nothing reaches Intuit.
#[tokio::test]
async fn a_session_side_quickbooks_read_is_not_executed() {
    let mut session = Session::start(
        SUITE,
        "quickbooks-session",
        QBO_ARGS,
        finance_fixtures("quickbooks-reads.json"),
        &[("QUICKBOOKS_ACCESS_TOKEN", QBO_EXECUTOR_TOKEN)],
    )
    .await;
    let forged = session.call_keyed("quickbooks.accounts.list", chart_of_accounts(), KEY).await;
    assert_not_executed(&forged);
    let unkeyed = session.call("quickbooks.accounts.list", chart_of_accounts()).await;
    assert_not_executed(&unkeyed);
    let report = session
        .call(
            "quickbooks.reports.balance_sheet",
            json!({"realm_id": REALM, "end_date": "2026-10-31"}),
        )
        .await;
    assert_not_executed(&report);
    let requests = session.finish().await;
    assert!(requests.is_empty(), "nothing reached Intuit: {requests:#?}");
}

/// Option 4: in the process the executor started for `KEY`, the read carrying
/// `KEY` runs once, as one GET of the query endpoint with the executor's
/// token, and returns the normalised records; a second read carrying `KEY`
/// is refused. A read sends no idempotency key to Intuit.
#[tokio::test]
async fn the_executors_keyed_quickbooks_read_runs_once() {
    let mut session = Session::start(
        SUITE,
        "quickbooks-executor",
        QBO_ARGS,
        finance_fixtures("quickbooks-reads.json"),
        &[
            ("QUICKBOOKS_ACCESS_TOKEN", QBO_EXECUTOR_TOKEN),
            (ah_mcp_connector::APPROVED_CALL_ENV, KEY),
        ],
    )
    .await;
    assert_not_executed(&session.call("quickbooks.accounts.list", chart_of_accounts()).await);
    let executed = session.call_keyed("quickbooks.accounts.list", chart_of_accounts(), KEY).await;
    assert_eq!(executed["result"]["isError"], false, "{executed}");
    assert_eq!(
        executed["result"]["structuredContent"]["records"][0]["source_id"],
        "35"
    );
    assert_not_executed(
        &session.call_keyed("quickbooks.accounts.list", chart_of_accounts(), KEY).await,
    );

    let requests = session.finish().await;
    let targets = common::assert_reads(&requests, "quickbooks.api.intuit.com", QBO_EXECUTOR_TOKEN);
    assert_eq!(
        targets,
        [format!(
            "/v3/company/{REALM}/query?query=select%20%2A%20from%20Account%20STARTPOSITION%201%20MAXRESULTS%202&minorversion=75"
        )]
    );
}

const WORDPRESS_EXECUTOR_TOKEN: &str = "ah_broker_ref:wordpress-com:wordpress-com-write-oauth";
const X_SESSION_TOKEN: &str = "ah_broker_ref:x:x-oauth";
const CMS_ARGS: &[&str] = &["cms-social", "--mode", "write-gated"];
const WORDPRESS_QUEUE_PATH: &str =
    "/wp/v2/sites/example.wordpress.com/posts?per_page=2&page=1&status=future";

/// The scheduled queue: `wordpress.posts.list` with `status: future`.
fn scheduled_queue() -> Value {
    json!({"site": "example.wordpress.com", "status": "future", "per_page": 2})
}

/// Option 2: the process a session's launch starts runs no WordPress.com
/// read (the queue or the posts), whether or not the call carries the
/// executor's `_meta` key, and even with a token in the variable (a process
/// that obtained one some other way): each is the not-executed tool error and
/// nothing reaches WordPress.com. The X read beside it runs unattended with
/// the session's own X credential.
#[tokio::test]
async fn a_session_side_wordpress_read_is_not_executed() {
    let mut session = Session::start(
        SUITE,
        "wordpress-session",
        CMS_ARGS,
        marketing_fixtures("cms-social-reads.json"),
        &[
            ("WORDPRESS_COM_ACCESS_TOKEN", WORDPRESS_EXECUTOR_TOKEN),
            ("X_ACCESS_TOKEN", X_SESSION_TOKEN),
        ],
    )
    .await;
    let forged = session.call_keyed("wordpress.posts.list", scheduled_queue(), KEY).await;
    assert_not_executed(&forged);
    assert_not_executed(&session.call("wordpress.posts.list", scheduled_queue()).await);
    assert_not_executed(
        &session
            .call(
                "wordpress.posts.list",
                json!({"site": "example.wordpress.com"}),
            )
            .await,
    );
    let x = session
        .call(
            "x.posts.list",
            json!({"user_id": "2244994945", "max_results": 5}),
        )
        .await;
    assert_eq!(x["result"]["isError"], false, "{x}");
    let requests = session.finish().await;
    assert_eq!(
        requests.len(),
        1,
        "only the X read was sent, nothing reached WordPress.com: {requests:#?}"
    );
    assert_eq!(
        common::assert_reads(&requests, "api.x.com", X_SESSION_TOKEN),
        ["/2/users/2244994945/tweets?max_results=5&tweet.fields=created_at%2Cpublic_metrics"]
    );
}

/// Option 2: in the process the executor started for `KEY`, the
/// scheduled-queue read carrying `KEY` runs once, as one GET of the site's
/// posts with `status=future` and the executor's token, and returns the
/// normalised posts; a second read carrying `KEY` is refused. A read sends
/// no idempotency key.
#[tokio::test]
async fn the_executors_keyed_wordpress_read_runs_once() {
    let mut session = Session::start(
        SUITE,
        "wordpress-executor",
        CMS_ARGS,
        marketing_fixtures("cms-social-reads.json"),
        &[
            ("WORDPRESS_COM_ACCESS_TOKEN", WORDPRESS_EXECUTOR_TOKEN),
            (ah_mcp_connector::APPROVED_CALL_ENV, KEY),
        ],
    )
    .await;
    assert_not_executed(&session.call("wordpress.posts.list", scheduled_queue()).await);
    let executed = session.call_keyed("wordpress.posts.list", scheduled_queue(), KEY).await;
    assert_eq!(executed["result"]["isError"], false, "{executed}");
    let output = &executed["result"]["structuredContent"];
    assert_eq!(output["records"][0]["source_id"], 4127);
    assert_eq!(output["records"][0]["status"], "future");
    assert_not_executed(&session.call_keyed("wordpress.posts.list", scheduled_queue(), KEY).await);

    let requests = session.finish().await;
    assert_eq!(
        common::assert_reads(
            &requests,
            "public-api.wordpress.com",
            WORDPRESS_EXECUTOR_TOKEN
        ),
        [WORDPRESS_QUEUE_PATH]
    );
    assert_eq!(requests[0].header("idempotency-key"), None);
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
