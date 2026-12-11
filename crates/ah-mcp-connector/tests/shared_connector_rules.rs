// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What every built-in connector shares (`connectors::support`): the argument
//! rules of `specs/Department-SaaS-Connectors.md` § Finance connector
//! handlers, "Arguments" and "Write functions", which the marketing and the
//! legal handlers follow too. Each tool's `inputSchema` rejects unknown keys
//! and the handler checks the same rules: an id placed in a request is ASCII
//! letters, digits, `_` and `-`; a date is `YYYY-MM-DD`; a page size and a
//! list of entries are bounded as the schema advertises; a USD amount is a
//! plain positive decimal; an opaque page token is printable ASCII of bounded
//! length. A violation is `-32602` and sends nothing. Then the public
//! credential and JSON API types. Each rule is shown through one connector
//! whose handler or write function uses the shared helper, driven in process.
//!
//! What is a stand-in, and why: **the SaaS APIs are the framework's
//! fixture-replay server** (`ReplayServer`), reached through the test-only API
//! base override, answering in-test exchanges hand-written from the providers'
//! public API references (each cited where it is built). What must be shown is
//! the request a call sends, and that a refused call sends none, which only a
//! recorder at the receiving end can show. The handlers, the write functions,
//! the HTTP client and the sockets are real.

mod common;

use ah_mcp_connector::connectors::{BearerCredential, JsonApi, google_workspace, stripe, xero};
use ah_mcp_connector::test_support::{FixtureSet, ReplayServer};
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall, ToolError,
    ToolOutput,
};
use common::TestLog;
use serde_json::{Map, Value, json};

const SUITE: &str = "shared_connector_rules";

/// A placeholder bearer token (no provider issued it).
const TOKEN: &str = "placeholder-token";

/// The idempotency key of an approved write: the proposal id.
const KEY: &str = "prop_01JE0000000000000000000001";

fn client(server: &ReplayServer, prefix: &str) -> SaasHttpClient {
    let base = server.base_url().join(prefix).expect("a base URL");
    SaasHttpClient::new(ApiBase::test_override(base), &HttpClientConfig::default())
        .expect("a client")
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().expect("arguments are an object").clone()
}

fn call(tool: &str, arguments: Value) -> ToolCall {
    ToolCall::new(tool, args(arguments))
}

/// In-test exchanges, as a fixture file holds them.
fn exchanges(value: Value) -> FixtureSet {
    FixtureSet::from_json(&value.to_string()).expect("the exchanges are fixtures")
}

/// The reason of an argument refusal (`ToolError::InvalidArguments`, which the
/// server answers with JSON-RPC `-32602`); any other result fails the test.
fn refusal(result: &Result<ToolOutput, ToolError>) -> String {
    match result {
        Err(ToolError::InvalidArguments(reason)) => reason.clone(),
        other => panic!("expected an argument refusal (-32602), got {other:?}"),
    }
}

/// The request targets (path and query) the server received, in order.
fn targets(server: &ReplayServer) -> Vec<String> {
    server.requests().into_iter().map(|request| request.path).collect()
}

/// The `stripe` handler over the replay server.
fn stripe_handler(server: &ReplayServer) -> stripe::StripeConnector {
    stripe::StripeConnector::new(
        AccessMode::ReadOnly,
        stripe::StripeApi::new(
            client(server, "/"),
            BearerCredential::new(stripe::CREDENTIAL_ENV, Some(TOKEN.into())),
        ),
    )
}

/// An empty page of Stripe's balance transactions
/// (<https://docs.stripe.com/api/balance_transactions/list>).
fn stripe_empty_page() -> Value {
    json!({"object": "list", "url": "/v1/balance_transactions", "has_more": false, "data": []})
}

/// A page size is bounded, and a list tool's input schema advertises exactly
/// the bound its handler enforces (§ Finance connector handlers, "Arguments":
/// the `inputSchema` rejects unknown keys and the handler checks the same
/// rules; page sizes are bounded; a violation is `-32602` and sends nothing).
/// `stripe.balance_transactions.list` stands for every list tool: its `limit`
/// is an integer from 1 to 100, and 25 when absent.
#[tokio::test]
async fn a_page_size_outside_the_range_its_schema_advertises_is_refused_unsent() {
    let mut log = TestLog::new(SUITE, "page_size_range");
    let tool = "stripe.balance_transactions.list";
    let server = ReplayServer::start(exchanges(json!([
        {"method": "GET", "path": "/v1/balance_transactions?limit=25", "body": stripe_empty_page()},
        {"method": "GET", "path": "/v1/balance_transactions?limit=1", "body": stripe_empty_page()},
        {"method": "GET", "path": "/v1/balance_transactions?limit=100", "body": stripe_empty_page()},
    ])))
    .await
    .expect("start the replay server");
    let handler = stripe_handler(&server);

    let definition = handler
        .tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .expect("the tool is listed");
    log.note(&format!("input schema: {:#}", definition.input_schema));
    assert_eq!(definition.input_schema["type"], "object");
    assert_eq!(
        definition.input_schema["additionalProperties"], false,
        "the schema refuses unknown keys, as the handler does"
    );
    assert_eq!(
        definition.input_schema["properties"]["limit"],
        json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 25})
    );

    for limit in [json!(0), json!(101), json!(-1), json!(2.5), json!("10")] {
        let result = handler.call_tool(call(tool, json!({"limit": limit}))).await;
        log.note(&format!("limit {limit}: {result:?}"));
        assert_eq!(
            refusal(&result),
            "`limit` must be an integer from 1 to 100",
            "limit {limit}"
        );
    }
    let unknown = handler.call_tool(call(tool, json!({"limt": 5}))).await;
    log.note(&format!("unknown key: {unknown:?}"));
    assert_eq!(
        refusal(&unknown),
        "unknown argument `limt` (accepted: limit, starting_after, created_from, payout)"
    );
    assert!(
        server.requests().is_empty(),
        "a refused call sends nothing: {:#?}",
        server.requests()
    );

    for arguments in [json!({}), json!({"limit": 1}), json!({"limit": 100})] {
        let output = handler.call_tool(call(tool, arguments.clone())).await;
        log.note(&format!("{arguments}: {output:?}"));
        let output = output.unwrap_or_else(|error| panic!("{arguments} is accepted: {error}"));
        assert_eq!(output.structured["count"], 0, "{arguments}");
    }
    assert_eq!(
        targets(&server),
        [
            "/v1/balance_transactions?limit=25",
            "/v1/balance_transactions?limit=1",
            "/v1/balance_transactions?limit=100",
        ]
    );
}

/// An id that goes into a request is 1 to 255 ASCII letters, digits, `_` and
/// `-`, and a date is exactly `YYYY-MM-DD`; anything else is refused
/// (`-32602`) and nothing is sent (§ Finance connector handlers,
/// "Arguments"). Accepted, both reach the provider as given: the date as the
/// Unix time Stripe's `created[gte]` takes, the start of that UTC day
/// (<https://docs.stripe.com/api/balance_transactions/list>).
#[tokio::test]
async fn ids_and_dates_outside_the_shared_forms_are_refused_unsent() {
    let mut log = TestLog::new(SUITE, "ids_and_dates");
    let tool = "stripe.balance_transactions.list";
    let longest_id = "p".repeat(255);
    let accepted = format!(
        "/v1/balance_transactions?limit=3&starting_after=txn_1MiN3gLkdIwHu7ixxapQrznl\
         &created%5Bgte%5D=1790985600&payout={longest_id}"
    );
    let server = ReplayServer::start(exchanges(json!([
        {"method": "GET", "path": accepted, "body": stripe_empty_page()},
    ])))
    .await
    .expect("start the replay server");
    let handler = stripe_handler(&server);

    let not_an_id = |key: &str| {
        format!(
            "`{key}` must be a provider id (letters, digits, `_` and `-`, at most 255 characters)"
        )
    };
    let not_a_date = "`created_from` must be a date in the form YYYY-MM-DD".to_string();
    for (arguments, reason) in [
        (
            json!({"starting_after": "txn_1/../../v1/charges"}),
            not_an_id("starting_after"),
        ),
        (
            json!({"starting_after": "txn_1?expand[]=source"}),
            not_an_id("starting_after"),
        ),
        (json!({"payout": "po 1"}), not_an_id("payout")),
        (json!({"payout": ""}), not_an_id("payout")),
        (json!({"payout": "p".repeat(256)}), not_an_id("payout")),
        (json!({"created_from": "2026-10-3"}), not_a_date.clone()),
        (json!({"created_from": "2026-1-03"}), not_a_date.clone()),
        (json!({"created_from": "02026-10-03"}), not_a_date.clone()),
        (json!({"created_from": "2026/10/03"}), not_a_date.clone()),
        (json!({"created_from": "2026-02-30"}), not_a_date.clone()),
        (
            json!({"created_from": "2026-10-03T00:00:00Z"}),
            not_a_date.clone(),
        ),
    ] {
        let result = handler.call_tool(call(tool, arguments.clone())).await;
        log.note(&format!("{arguments}: {result:?}"));
        assert_eq!(refusal(&result), reason, "{arguments}");
    }
    assert!(
        server.requests().is_empty(),
        "a refused call sends nothing: {:#?}",
        server.requests()
    );

    let output = handler
        .call_tool(call(
            tool,
            json!({"limit": 3, "starting_after": "txn_1MiN3gLkdIwHu7ixxapQrznl",
                   "created_from": "2026-10-03", "payout": longest_id}),
        ))
        .await;
    log.note(&format!("accepted: {output:?}"));
    output.expect("well-formed ids and dates are accepted");
    assert_eq!(targets(&server), [accepted]);
}

/// A write's USD amount is a plain positive decimal, with no sign (§ Finance
/// connector handlers, "Write functions": amounts are positive with at most
/// two decimals and are sent without rounding), and a list of entries holds
/// from 1 to the maximum the tool's schema advertises (`maxItems`): Xero's
/// draft bill takes 100 line items. A refused call sends nothing; the longest
/// list is sent whole, each line as given.
#[tokio::test]
async fn amounts_take_no_sign_and_entry_lists_hold_up_to_their_schema_maximum() {
    let mut log = TestLog::new(SUITE, "amounts_and_entry_lists");
    let tenant = "70784a63-d24b-46a9-a4db-0e70a274b056";
    let contact = "9b9ba9e5-e907-4b4e-8210-54d82b0aa479";
    // <https://developer.xero.com/documentation/api/accounting/invoices#put-invoices>
    let server = ReplayServer::start(exchanges(json!([{
        "method": "PUT", "path": "/api.xro/2.0/Invoices",
        "body": {"Invoices": [{"InvoiceID": "0e64a623-c2a1-446a-93ed-eb897f118cbc", "Type": "ACCPAY",
                               "Status": "DRAFT", "CurrencyCode": "USD", "Total": 150.00}]},
    }])))
    .await
    .expect("start the replay server");
    let api = xero::XeroApi::new(
        client(&server, "/"),
        BearerCredential::new(xero::CREDENTIAL_ENV, Some(TOKEN.into())),
    );

    let handler = xero::XeroConnector::new(AccessMode::WriteGated, api.clone());
    let definition = handler
        .tools()
        .into_iter()
        .find(|definition| definition.name == "xero.bills.create_draft")
        .expect("the write tool is listed in write-gated mode");
    assert_eq!(
        definition.input_schema["properties"]["line_items"]["maxItems"], 100,
        "{:#}",
        definition.input_schema
    );

    let line = json!({"description": "Office chairs", "amount_usd": "1.50", "account_code": "429"});
    let bill = |total: Value, lines: usize| {
        let lines = Value::Array(vec![line.clone(); lines]);
        args(
            json!({"tenant_id": tenant, "contact_id": contact, "total_usd": total,
                    "line_items": lines}),
        )
    };
    let not_plain = "`total_usd` must be a plain decimal amount (digits, an optional point and two \
                     decimals)";
    let not_one_to_100 = "`line_items` must hold from 1 to 100 entries";
    for (label, arguments, reason) in [
        ("a plus sign", bill(json!("+150"), 100), not_plain),
        (
            "a plus sign with cents",
            bill(json!("+150.00"), 100),
            not_plain,
        ),
        ("a minus sign", bill(json!("-150"), 100), not_plain),
        ("101 lines", bill(json!("151.50"), 101), not_one_to_100),
        ("no line", bill(json!("1.50"), 0), not_one_to_100),
    ] {
        let result = xero::create_draft_bill(&api, &arguments, KEY).await;
        log.note(&format!("{label}: {result:?}"));
        assert_eq!(refusal(&result), reason, "{label}");
    }
    assert!(
        server.requests().is_empty(),
        "a refused call sends nothing: {:#?}",
        server.requests()
    );

    let output = xero::create_draft_bill(&api, &bill(json!("150"), 100), KEY).await;
    log.note(&format!(
        "100 lines: {output:?}\nrequests: {:#?}",
        server.requests()
    ));
    let output = output.expect("the longest list the schema allows is accepted");
    assert_eq!(
        output.structured["record"]["source_id"],
        "0e64a623-c2a1-446a-93ed-eb897f118cbc"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("PUT", "/api.xro/2.0/Invoices")
    );
    let mut body: Value = serde_json::from_slice(&requests[0].body).expect("a JSON body");
    let items = body["Invoices"][0]
        .as_object_mut()
        .and_then(|document| document.remove("LineItems"))
        .expect("the document has its lines");
    assert_eq!(
        items,
        Value::Array(vec![
            json!({"Description": "Office chairs", "Quantity": 1, "UnitAmount": 1.5, "AccountCode": "429"});
            100
        ]),
        "each of the 100 lines is sent as given"
    );
    assert_eq!(
        body,
        json!({"Invoices": [{"Type": "ACCPAY", "Status": "DRAFT", "Contact": {"ContactID": contact},
                             "CurrencyCode": "USD", "LineAmountTypes": "Inclusive"}]}),
        "nothing absent from the call is added (no date, due date or reference)"
    );
}

/// The Drive client of the `google-workspace` handler over the replay server.
fn google_workspace_handler(server: &ReplayServer) -> google_workspace::GoogleWorkspaceConnector {
    google_workspace::GoogleWorkspaceConnector::new(
        AccessMode::ReadOnly,
        google_workspace::GoogleWorkspaceApis::new(
            client(server, "/drive/v3"),
            client(server, "/docs"),
            client(server, "/sheets"),
            BearerCredential::new(google_workspace::CREDENTIAL_ENV, Some(TOKEN.into())),
        ),
    )
}

/// An opaque page token (Drive's `nextPageToken`, passed back as
/// `page_token`) is 1 to 4096 printable ASCII characters other than a space,
/// as the tool's input schema says. An empty or a longer one is refused
/// (`-32602`) and nothing is sent; the longest is sent whole as the
/// `pageToken` query parameter, and a call without one sends none
/// (<https://developers.google.com/drive/api/reference/rest/v3/files/list>).
#[tokio::test]
async fn a_page_token_is_one_to_4096_printable_characters() {
    let mut log = TestLog::new(SUITE, "page_token");
    let tool = "gdrive.files.list";
    let first_page = "/drive/v3/files?q=%27fold-1%27%20in%20parents%20and%20trashed%20%3D%20false\
                      &fields=nextPageToken%2Cfiles%28id%2Cname%2CmimeType%2CmodifiedTime%2CwebViewLink%29\
                      &pageSize=50&orderBy=modifiedTime%20desc&supportsAllDrives=true\
                      &includeItemsFromAllDrives=true";
    let longest = "~".repeat(4096);
    let next_page = format!("{first_page}&pageToken={longest}");
    let server = ReplayServer::start(exchanges(json!([
        {"method": "GET", "path": first_page, "body": {"files": []}},
        {"method": "GET", "path": next_page, "body": {"files": []}},
    ])))
    .await
    .expect("start the replay server");
    let handler = google_workspace_handler(&server);

    let definition = handler
        .tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .expect("the tool is listed");
    let schema = &definition.input_schema["properties"]["page_token"];
    assert_eq!(
        (
            &schema["type"],
            &schema["minLength"],
            &schema["maxLength"],
            &schema["pattern"]
        ),
        (
            &json!("string"),
            &json!(1),
            &json!(4096),
            &json!("^[!-~]+$")
        ),
        "{schema:#}"
    );

    for (label, token) in [
        ("empty", String::new()),
        ("4097 characters", "~".repeat(4097)),
        ("a space", "page two".to_string()),
        ("a tab", "page\ttwo".to_string()),
    ] {
        let result = handler
            .call_tool(call(
                tool,
                json!({"folder_id": "fold-1", "page_token": token}),
            ))
            .await;
        log.note(&format!("{label}: {result:?}"));
        assert_eq!(
            refusal(&result),
            "`page_token` must be the page token a previous call returned",
            "{label}"
        );
    }
    assert!(
        server.requests().is_empty(),
        "a refused call sends nothing: {:#?}",
        server.requests()
    );

    for arguments in [
        json!({"folder_id": "fold-1"}),
        json!({"folder_id": "fold-1", "page_token": longest}),
    ] {
        let output = handler.call_tool(call(tool, arguments)).await;
        log.note(&format!("accepted: {output:?}"));
        assert_eq!(output.expect("accepted").structured["count"], 0);
    }
    assert_eq!(targets(&server), [first_page.to_string(), next_page]);
}

/// The public credential and JSON API types report what they hold, never the
/// value itself: whether a credential is present (an explicit `None` is not,
/// nor a variable the environment does not set), the variable it is read from,
/// and the provider an API names in its errors.
#[tokio::test]
async fn a_credential_reports_its_presence_and_an_api_its_provider() {
    let mut log = TestLog::new(SUITE, "public_types");
    let present = BearerCredential::new("HUBSPOT_ACCESS_TOKEN", Some(TOKEN.into()));
    let absent = BearerCredential::new("HUBSPOT_ACCESS_TOKEN", None);
    let unset = BearerCredential::from_env("AH_MCP_CONNECTOR_TEST_CREDENTIAL_NEVER_SET");
    log.note(&format!("{present:?} {absent:?} {unset:?}"));
    assert!(present.is_present());
    assert!(!absent.is_present());
    assert!(!unset.is_present());
    assert_eq!(present.var(), "HUBSPOT_ACCESS_TOKEN");
    assert!(
        !format!("{present:?}").contains(TOKEN),
        "Debug never shows the value"
    );

    let server = ReplayServer::start(FixtureSet::default())
        .await
        .expect("start the replay server");
    let api = JsonApi::new("HubSpot", client(&server, "/"), present);
    assert_eq!(api.provider(), "HubSpot");
}
