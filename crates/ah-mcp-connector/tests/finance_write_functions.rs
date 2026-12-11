// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The finance connectors' write functions (milestone M4): refunds, credit
//! notes and dispute evidence (Stripe), journal entries, bill categorization
//! and invoices (QuickBooks Online), draft bills and draft credit notes
//! (Xero). They are transport-independent functions taking the proposal id as
//! the idempotency key. Each handler runs one only for a call the server
//! marked as an approved execution (`ToolCall::approved_execution`, set only
//! in the process the approved-call executor started, for its one call:
//! `ah_mcp_connector::approved`), passing that key; the last test drives the
//! handlers that way, and `approved_execution.rs` drives the binary.
//!
//! What is a stand-in, and why: **the SaaS APIs are the framework's
//! fixture-replay server** (`ReplayServer`), reached through the test-only
//! API base override. A test cannot refund a real charge; what must be shown
//! is the exact request each function sends (method, path, idempotency key,
//! body, credential) and that it sends nothing when it refuses, which only a
//! recorder at the receiving end can show. The answers are hand-authored from
//! the providers' public API references (`tests/fixtures/finance/*-writes.json`,
//! each citing its page), not captured traffic. The functions, the HTTP
//! client and the sockets are real.

mod common;

use ah_mcp_connector::connectors::{BearerCredential, quickbooks, stripe, xero};
use ah_mcp_connector::test_support::{RecordedRequest, ReplayServer};
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall, ToolError,
    ToolOutput,
};
use common::{TestLog, finance_fixtures};
use serde_json::{Map, Value, json};

const SUITE: &str = "finance_write_functions";
const REALM: &str = "9130357766900456";
const TENANT: &str = "70784a63-d24b-46a9-a4db-0e70a274b056";

fn client(server: &ReplayServer, prefix: &str) -> SaasHttpClient {
    let base = server.base_url().join(prefix).expect("a base URL");
    SaasHttpClient::new(ApiBase::test_override(base), &HttpClientConfig::default())
        .expect("a client")
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().expect("arguments are an object").clone()
}

fn note(
    log: &mut TestLog,
    label: &str,
    result: &Result<ToolOutput, ToolError>,
    server: &ReplayServer,
) {
    log.note(&format!(
        "{label}: {result:#?}\nrequests: {:#?}",
        server.requests()
    ));
}

fn body_text(request: &RecordedRequest) -> String {
    String::from_utf8(request.body.clone()).expect("a UTF-8 body")
}

fn body_json(request: &RecordedRequest) -> Value {
    serde_json::from_slice(&request.body).expect("a JSON body")
}

fn invalid(result: &Result<ToolOutput, ToolError>) -> bool {
    matches!(result, Err(ToolError::InvalidArguments(_)))
}

#[tokio::test]
async fn stripe_refunds_credit_notes_and_evidence_send_exactly_the_approved_request() {
    let mut log = TestLog::new(SUITE, "stripe");
    let server = ReplayServer::start(finance_fixtures("stripe-writes.json")).await.unwrap();
    let api = stripe::StripeApi::new(
        client(&server, "/"),
        BearerCredential::new(stripe::CREDENTIAL_ENV, Some("rk_test_placeholder".into())),
    );

    // A refund: the charge's currency is read, then the refund is posted
    // form-encoded with the proposal id as Stripe's Idempotency-Key.
    let refund = stripe::create_refund(
        &api,
        &args(json!({"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150.25, "reason": "requested_by_customer"})),
        "prop_01JE0000000000000000000001",
    )
    .await;
    note(&mut log, "refund", &refund, &server);
    let refund = refund.expect("the refund is sent");
    assert_eq!(
        refund.structured["record"]["source_id"],
        "re_1Nispe2eZvKYlo2Cd31jOCgZ"
    );
    assert_eq!(refund.structured["record"]["amount"], "150.25");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:#?}");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/v1/charges/ch_3MmlLrLkdIwHu7ix0snN0B15")
    );
    let post = &requests[1];
    assert_eq!(
        (post.method.as_str(), post.path.as_str()),
        ("POST", "/v1/refunds")
    );
    assert_eq!(
        body_text(post),
        "charge=ch_3MmlLrLkdIwHu7ix0snN0B15&amount=15025&reason=requested_by_customer"
    );
    assert_eq!(
        post.header("idempotency-key"),
        Some("prop_01JE0000000000000000000001")
    );
    assert_eq!(
        post.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        post.header("authorization"),
        Some("Bearer rk_test_placeholder")
    );

    // A refund of a charge that is not in USD is refused after the currency
    // check: no refund request is sent.
    let euro = stripe::create_refund(
        &api,
        &args(json!({"charge": "ch_3EurChargeLkdIwHu7ix0snN", "amount_usd": 99})),
        "prop_01JE0000000000000000000002",
    )
    .await;
    note(&mut log, "euro refund", &euro, &server);
    match &euro {
        Err(ToolError::Failed { message, .. }) => {
            assert!(message.contains("not in USD"), "{message}")
        }
        other => panic!("a EUR refund must be refused: {other:?}"),
    }
    assert_eq!(
        server.requests().len(),
        3,
        "only the currency check was sent"
    );
    assert_eq!(server.requests()[2].method, "GET");

    // Malformed calls are refused before anything is sent.
    let before = server.requests().len();
    for (arguments, key) in [
        (
            json!({"charge": "ch_1", "payment_intent": "pi_1", "amount_usd": 1}),
            "prop_ok",
        ),
        (json!({"amount_usd": 1}), "prop_ok"),
        (json!({"charge": "ch_1", "amount_usd": 0}), "prop_ok"),
        (json!({"charge": "ch_1", "amount_usd": "1.005"}), "prop_ok"),
        (
            json!({"charge": "ch_1", "amount_usd": 1, "reason": "because"}),
            "prop_ok",
        ),
        (
            json!({"charge": "ch_1", "amount_usd": 1, "metadata": {}}),
            "prop_ok",
        ),
        (json!({"charge": "ch_1", "amount_usd": 1}), "not a key"),
    ] {
        let result = stripe::create_refund(&api, &args(arguments.clone()), key).await;
        assert!(invalid(&result), "{arguments} / {key:?}: {result:?}");
    }
    assert_eq!(
        server.requests().len(),
        before,
        "a refused call sends nothing"
    );

    // A credit note against a USD invoice.
    let credit = stripe::create_credit_note(
        &api,
        &args(json!({"invoice": "in_1MtHbELkdIwHu7ixl4OzzPMv", "amount_usd": "50", "reason": "product_unsatisfactory", "memo": "Service outage credit"})),
        "prop_01JE0000000000000000000003",
    )
    .await;
    note(&mut log, "credit note", &credit, &server);
    assert_eq!(
        credit.expect("the credit note is sent").structured["record"]["total"],
        "50.00"
    );
    let post = server.requests().last().cloned().unwrap();
    assert_eq!(post.path, "/v1/credit_notes");
    assert_eq!(
        body_text(&post),
        "invoice=in_1MtHbELkdIwHu7ixl4OzzPMv&amount=5000&reason=product_unsatisfactory&memo=Service%20outage%20credit"
    );
    assert_eq!(
        post.header("idempotency-key"),
        Some("prop_01JE0000000000000000000003")
    );

    // Dispute evidence: only Stripe's evidence fields, and submitted.
    let evidence = stripe::submit_dispute_evidence(
        &api,
        &args(json!({"dispute": "dp_1MtJUT2eZvKYlo2CNaw2HvEv", "evidence": {"uncategorized_text": "Delivered 2026-10-02 & signed for."}})),
        "prop_01JE0000000000000000000004",
    )
    .await;
    note(&mut log, "evidence", &evidence, &server);
    assert_eq!(
        evidence.expect("the evidence is sent").structured["record"]["status"],
        "under_review"
    );
    let post = server.requests().last().cloned().unwrap();
    assert_eq!(
        (post.method.as_str(), post.path.as_str()),
        ("POST", "/v1/disputes/dp_1MtJUT2eZvKYlo2CNaw2HvEv")
    );
    assert_eq!(
        body_text(&post),
        "evidence%5Buncategorized_text%5D=Delivered%202026-10-02%20%26%20signed%20for.&submit=true"
    );
    let before = server.requests().len();
    let unknown = stripe::submit_dispute_evidence(
        &api,
        &args(json!({"dispute": "dp_1", "evidence": {"bank_account": "x"}})),
        "prop_ok",
    )
    .await;
    assert!(invalid(&unknown), "{unknown:?}");
    assert_eq!(server.requests().len(), before);
}

#[tokio::test]
async fn quickbooks_journal_entries_categorizations_and_invoices_are_balanced_usd_requests() {
    let mut log = TestLog::new(SUITE, "quickbooks");
    let server = ReplayServer::start(finance_fixtures("quickbooks-writes.json")).await.unwrap();
    let api = quickbooks::QuickBooksApi::new(
        client(&server, "/v3"),
        BearerCredential::new(quickbooks::CREDENTIAL_ENV, Some("qbo-placeholder".into())),
    );

    let entry = quickbooks::create_journal_entry(
        &api,
        &args(json!({
            "realm_id": REALM, "txn_date": "2026-10-31", "private_note": "Accrue October consulting",
            "total_usd": 150.25,
            "lines": [
                {"posting_type": "Debit", "account_id": "39", "amount_usd": "150.25", "description": "Consulting"},
                {"posting_type": "Credit", "account_id": "44", "amount_usd": 150.25}
            ]
        })),
        "prop_01JE0000000000000000000001",
    )
    .await;
    note(&mut log, "journal entry", &entry, &server);
    let entry = entry.expect("the entry is posted");
    assert_eq!(entry.structured["record"]["source_id"], "227");
    assert_eq!(entry.structured["record"]["total"], "150.25");
    let post = server.requests().last().cloned().unwrap();
    assert_eq!(post.method, "POST");
    assert_eq!(
        post.path,
        format!(
            "/v3/company/{REALM}/journalentry?minorversion=75&requestid=prop_01JE0000000000000000000001"
        )
    );
    assert_eq!(post.header("content-type"), Some("application/json"));
    assert_eq!(post.header("authorization"), Some("Bearer qbo-placeholder"));
    assert_eq!(
        body_json(&post),
        json!({
            "Line": [
                {"Amount": 150.25, "DetailType": "JournalEntryLineDetail", "Description": "Consulting",
                 "JournalEntryLineDetail": {"PostingType": "Debit", "AccountRef": {"value": "39"}}},
                {"Amount": 150.25, "DetailType": "JournalEntryLineDetail",
                 "JournalEntryLineDetail": {"PostingType": "Credit", "AccountRef": {"value": "44"}}}
            ],
            "CurrencyRef": {"value": "USD"},
            "TxnDate": "2026-10-31",
            "PrivateNote": "Accrue October consulting"
        })
    );

    // Unbalanced, or balanced at another total than the approved one: refused
    // before anything is sent.
    let before = server.requests().len();
    for lines in [
        json!([{"posting_type": "Debit", "account_id": "39", "amount_usd": 150.25}, {"posting_type": "Credit", "account_id": "44", "amount_usd": 150}]),
        json!([{"posting_type": "Debit", "account_id": "39", "amount_usd": 100}, {"posting_type": "Credit", "account_id": "44", "amount_usd": 100}]),
        json!([{"posting_type": "Sideways", "account_id": "39", "amount_usd": 150.25}]),
        json!([]),
    ] {
        let result = quickbooks::create_journal_entry(
            &api,
            &args(json!({"realm_id": REALM, "total_usd": 150.25, "lines": lines.clone()})),
            "prop_01JE0000000000000000000008",
        )
        .await;
        assert!(invalid(&result), "{lines}: {result:?}");
    }
    assert_eq!(server.requests().len(), before);

    // Intuit's validation fault is a tool error with its status and body.
    let fault = quickbooks::create_journal_entry(
        &api,
        &args(json!({"realm_id": REALM, "total_usd": 10, "lines": [
            {"posting_type": "Debit", "account_id": "999", "amount_usd": 10},
            {"posting_type": "Credit", "account_id": "44", "amount_usd": 10}]})),
        "prop_01JE0000000000000000000009",
    )
    .await;
    note(&mut log, "fault", &fault, &server);
    match fault {
        Err(ToolError::Failed {
            details: Some(details),
            ..
        }) => {
            assert_eq!(details["status"], 400);
            assert_eq!(details["body"]["Fault"]["type"], "ValidationFault");
        }
        other => panic!("a fault is a tool error: {other:?}"),
    }

    // Categorization reads the bill and sends it back whole with the line
    // re-pointed and the SyncToken it read.
    let categorized = quickbooks::categorize_bill(
        &api,
        &args(json!({"realm_id": REALM, "bill_id": "146", "lines": [{"line_id": "1", "account_id": "13"}]})),
        "prop_01JE0000000000000000000002",
    )
    .await;
    note(&mut log, "categorize", &categorized, &server);
    let categorized = categorized.expect("the bill is updated");
    assert_eq!(
        categorized.structured["record"]["lines"][0]["account"]["id"],
        "13"
    );
    let requests = server.requests();
    let (read, update) = (&requests[requests.len() - 2], &requests[requests.len() - 1]);
    assert_eq!(
        (read.method.as_str(), read.path.as_str()),
        (
            "GET",
            format!("/v3/company/{REALM}/bill/146?minorversion=75").as_str()
        )
    );
    assert_eq!(
        update.path,
        format!(
            "/v3/company/{REALM}/bill?operation=update&minorversion=75&requestid=prop_01JE0000000000000000000002"
        )
    );
    let sent = body_json(update);
    assert_eq!(sent["SyncToken"], "2");
    assert_eq!(
        sent["Line"][0]["AccountBasedExpenseLineDetail"]["AccountRef"],
        json!({"value": "13"})
    );
    assert_eq!(
        sent["Line"][1]["AccountBasedExpenseLineDetail"]["AccountRef"],
        json!({"value": "30", "name": "Shipping"}),
        "an unnamed line is sent back unchanged"
    );
    let before = server.requests().len();
    let missing = quickbooks::categorize_bill(
        &api,
        &args(json!({"realm_id": REALM, "bill_id": "146", "lines": [{"line_id": "7", "account_id": "13"}]})),
        "prop_01JE0000000000000000000002",
    )
    .await;
    assert!(invalid(&missing), "{missing:?}");
    assert_eq!(
        server.requests().len(),
        before + 1,
        "only the read was sent"
    );

    let invoice = quickbooks::create_invoice(
        &api,
        &args(json!({"realm_id": REALM, "customer_id": "1", "txn_date": "2026-11-01", "due_date": "2026-12-01",
                     "lines": [{"item_id": "1", "amount_usd": 450}]})),
        "prop_01JE0000000000000000000003",
    )
    .await;
    note(&mut log, "invoice", &invoice, &server);
    assert_eq!(
        invoice.expect("the invoice is created").structured["record"]["number"],
        "1037"
    );
    let post = server.requests().last().cloned().unwrap();
    assert_eq!(
        body_json(&post),
        json!({"CustomerRef": {"value": "1"}, "CurrencyRef": {"value": "USD"}, "EmailStatus": "NotSet",
               "Line": [{"Amount": 450.0, "DetailType": "SalesItemLineDetail", "SalesItemLineDetail": {"ItemRef": {"value": "1"}}}],
               "TxnDate": "2026-11-01", "DueDate": "2026-12-01"})
    );
}

#[tokio::test]
async fn xero_drafts_are_usd_tax_inclusive_and_total_what_was_approved() {
    let mut log = TestLog::new(SUITE, "xero");
    let server = ReplayServer::start(finance_fixtures("xero-writes.json")).await.unwrap();
    let api = xero::XeroApi::new(
        client(&server, "/"),
        BearerCredential::new(xero::CREDENTIAL_ENV, Some("xero-placeholder".into())),
    );

    let bill = xero::create_draft_bill(
        &api,
        &args(json!({
            "tenant_id": TENANT, "contact_id": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9",
            "date": "2026-10-15", "due_date": "2026-10-29", "reference": "RPT445-1", "total_usd": 1250,
            "line_items": [
                {"description": "October retainer", "amount_usd": 1000, "account_code": "400", "tax_type": "INPUT"},
                {"description": "Media buy", "amount_usd": "250.00", "account_code": "400"}
            ]
        })),
        "prop_01JE0000000000000000000005",
    )
    .await;
    note(&mut log, "bill", &bill, &server);
    let bill = bill.expect("the draft bill is created");
    assert_eq!(bill.structured["record"]["status"], "DRAFT");
    assert_eq!(bill.structured["record"]["total"], "1250");
    let put = server.requests().last().cloned().unwrap();
    assert_eq!(
        (put.method.as_str(), put.path.as_str()),
        ("PUT", "/api.xro/2.0/Invoices")
    );
    assert_eq!(put.header("xero-tenant-id"), Some(TENANT));
    assert_eq!(
        put.header("idempotency-key"),
        Some("prop_01JE0000000000000000000005")
    );
    assert_eq!(put.header("authorization"), Some("Bearer xero-placeholder"));
    assert_eq!(
        body_json(&put),
        json!({"Invoices": [{
            "Type": "ACCPAY", "Status": "DRAFT", "Contact": {"ContactID": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9"},
            "CurrencyCode": "USD", "LineAmountTypes": "Inclusive",
            "LineItems": [
                {"Description": "October retainer", "Quantity": 1, "UnitAmount": 1000.0, "AccountCode": "400", "TaxType": "INPUT"},
                {"Description": "Media buy", "Quantity": 1, "UnitAmount": 250.0, "AccountCode": "400"}
            ],
            "Date": "2026-10-15", "DueDate": "2026-10-29", "Reference": "RPT445-1"
        }]})
    );

    let before = server.requests().len();
    for arguments in [
        // Lines that do not sum to the approved total.
        json!({"tenant_id": TENANT, "contact_id": "c1", "total_usd": 1250, "line_items": [{"description": "x", "amount_usd": 1000, "account_code": "400"}]}),
        // A tax type or account code that could reshape the document.
        json!({"tenant_id": TENANT, "contact_id": "c1", "total_usd": 1, "line_items": [{"description": "x", "amount_usd": 1, "account_code": "400", "tax_type": "input\""}]}),
        json!({"tenant_id": TENANT, "contact_id": "c1", "total_usd": 1, "line_items": [{"description": "x", "amount_usd": 1, "account_code": "4 0 0"}]}),
        json!({"tenant_id": TENANT, "contact_id": "c1", "total_usd": 1, "line_items": [{"description": " ", "amount_usd": 1, "account_code": "400"}]}),
        json!({"tenant_id": "a/b", "contact_id": "c1", "total_usd": 1, "line_items": [{"description": "x", "amount_usd": 1, "account_code": "400"}]}),
    ] {
        let result = xero::create_draft_bill(
            &api,
            &args(arguments.clone()),
            "prop_01JE0000000000000000000006",
        )
        .await;
        assert!(invalid(&result), "{arguments}: {result:?}");
    }
    assert_eq!(server.requests().len(), before);

    let credit = xero::create_draft_credit_note(
        &api,
        &args(json!({"tenant_id": TENANT, "contact_id": "565acaa9-e7f3-4fbf-80c3-16b081ddae10", "total_usd": 99.5,
                     "line_items": [{"description": "Overpayment credit", "amount_usd": 99.5, "account_code": "200"}]})),
        "prop_01JE0000000000000000000007",
    )
    .await;
    note(&mut log, "credit note", &credit, &server);
    assert_eq!(
        credit.expect("the draft credit note is created").structured["record"]["source_id"],
        "aea95d78-ea48-456b-9b08-6bc012600072"
    );
    let put = server.requests().last().cloned().unwrap();
    assert_eq!(put.path, "/api.xro/2.0/CreditNotes");
    assert_eq!(body_json(&put)["CreditNotes"][0]["Type"], "ACCRECCREDIT");
    assert_eq!(
        body_json(&put)["CreditNotes"][0]["LineItems"][0]["UnitAmount"],
        json!(99.5)
    );
    let before = server.requests().len();
    let due = xero::create_draft_credit_note(
        &api,
        &args(json!({"tenant_id": TENANT, "contact_id": "c1", "due_date": "2026-11-30", "total_usd": 1,
                     "line_items": [{"description": "x", "amount_usd": 1, "account_code": "200"}]})),
        "prop_01JE0000000000000000000007",
    )
    .await;
    assert!(invalid(&due), "{due:?}");
    assert_eq!(server.requests().len(), before);
}

/// A handler's write tool as the server hands it over: `approved` is the
/// approved execution's key, or `None` for any other call.
fn write_call(tool: &str, arguments: Value, approved: Option<&str>) -> ToolCall {
    ToolCall {
        approved_execution: approved.map(str::to_string),
        ..ToolCall::new(tool, args(arguments))
    }
}

/// The tool error of a write that was not executed.
fn not_executed(result: &Result<ToolOutput, ToolError>) -> bool {
    matches!(result, Err(ToolError::Failed { details: Some(details), .. }) if details["executed"] == false)
}

/// Department SaaS Connectors M4 (approved execution): each finance handler
/// runs a write tool only for a call marked as an approved execution, and
/// then through its write function with that call's key as the provider's
/// idempotency key (Stripe's and Xero's `Idempotency-Key`, QuickBooks'
/// `requestid`, matched exactly by the fixtures' paths and headers). The same
/// call unmarked is the tool error of a write that was not executed, and
/// sends nothing.
#[tokio::test]
async fn each_finance_handler_runs_a_write_only_as_an_approved_execution() {
    let mut log = TestLog::new(SUITE, "approved_execution");

    // Stripe: a refund.
    let server = ReplayServer::start(finance_fixtures("stripe-writes.json")).await.unwrap();
    let handler = stripe::StripeConnector::new(
        AccessMode::WriteGated,
        stripe::StripeApi::new(
            client(&server, "/"),
            BearerCredential::new(stripe::CREDENTIAL_ENV, Some("rk_test_placeholder".into())),
        ),
    );
    let refund = json!({"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150.25, "reason": "requested_by_customer"});
    let key = "prop_01JE0000000000000000000001";
    let refused = handler
        .call_tool(write_call("stripe.refunds.create", refund.clone(), None))
        .await;
    note(&mut log, "stripe unmarked", &refused, &server);
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler.call_tool(write_call("stripe.refunds.create", refund, Some(key))).await;
    note(&mut log, "stripe approved", &done, &server);
    let done = done.expect("the approved refund is sent");
    assert_eq!(
        done.structured["record"]["source_id"],
        "re_1Nispe2eZvKYlo2Cd31jOCgZ"
    );
    let requests = server.requests();
    assert_eq!(
        requests.len(),
        2,
        "the currency check and the refund: {requests:#?}"
    );
    assert_eq!(requests[1].path, "/v1/refunds");
    assert_eq!(requests[1].header("idempotency-key"), Some(key));

    // QuickBooks: a journal entry, its key in `requestid`.
    let server = ReplayServer::start(finance_fixtures("quickbooks-writes.json")).await.unwrap();
    let handler = quickbooks::QuickBooksConnector::new(
        AccessMode::WriteGated,
        quickbooks::QuickBooksApi::new(
            client(&server, "/v3"),
            BearerCredential::new(quickbooks::CREDENTIAL_ENV, Some("qbo-placeholder".into())),
        ),
    );
    let entry = json!({
        "realm_id": REALM, "txn_date": "2026-10-31", "private_note": "Accrue October consulting",
        "total_usd": 150.25,
        "lines": [
            {"posting_type": "Debit", "account_id": "39", "amount_usd": "150.25", "description": "Consulting"},
            {"posting_type": "Credit", "account_id": "44", "amount_usd": 150.25}
        ]
    });
    let refused = handler
        .call_tool(write_call(
            "quickbooks.journal_entries.create",
            entry.clone(),
            None,
        ))
        .await;
    note(&mut log, "quickbooks unmarked", &refused, &server);
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler
        .call_tool(write_call(
            "quickbooks.journal_entries.create",
            entry,
            Some(key),
        ))
        .await;
    note(&mut log, "quickbooks approved", &done, &server);
    assert_eq!(
        done.expect("the approved entry is posted").structured["record"]["source_id"],
        "227"
    );
    assert_eq!(
        server.requests().last().map(|request| request.path.clone()),
        Some(format!(
            "/v3/company/{REALM}/journalentry?minorversion=75&requestid={key}"
        ))
    );

    // Xero: a draft bill.
    let server = ReplayServer::start(finance_fixtures("xero-writes.json")).await.unwrap();
    let handler = xero::XeroConnector::new(
        AccessMode::WriteGated,
        xero::XeroApi::new(
            client(&server, "/"),
            BearerCredential::new(xero::CREDENTIAL_ENV, Some("xero-placeholder".into())),
        ),
    );
    let bill = json!({
        "tenant_id": TENANT, "contact_id": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9",
        "date": "2026-10-15", "due_date": "2026-10-29", "reference": "RPT445-1", "total_usd": 1250,
        "line_items": [
            {"description": "October retainer", "amount_usd": 1000, "account_code": "400", "tax_type": "INPUT"},
            {"description": "Media buy", "amount_usd": "250.00", "account_code": "400"}
        ]
    });
    let xero_key = "prop_01JE0000000000000000000005";
    let refused = handler
        .call_tool(write_call("xero.bills.create_draft", bill.clone(), None))
        .await;
    note(&mut log, "xero unmarked", &refused, &server);
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler
        .call_tool(write_call("xero.bills.create_draft", bill, Some(xero_key)))
        .await;
    note(&mut log, "xero approved", &done, &server);
    assert_eq!(
        done.expect("the approved draft is created").structured["record"]["status"],
        "DRAFT"
    );
    assert_eq!(
        server
            .requests()
            .last()
            .and_then(|request| request.header("idempotency-key").map(str::to_string)),
        Some(xero_key.to_string())
    );
}

/// A Xero account code is 1 to 10 letters, digits, `_`, `.` or `-` (the
/// draft tools' `account_code` schema: `maxLength` 10): a code of 10 such
/// characters is sent as given, one of 11 is refused before anything is sent
/// (§ Finance connector handlers, "Arguments").
#[tokio::test]
async fn xero_account_codes_of_up_to_ten_characters_are_sent_and_longer_ones_refused() {
    let mut log = TestLog::new(SUITE, "xero_account_code");
    let server = ReplayServer::start(finance_fixtures("xero-writes.json")).await.unwrap();
    let api = xero::XeroApi::new(
        client(&server, "/"),
        BearerCredential::new(xero::CREDENTIAL_ENV, Some("xero-placeholder".into())),
    );
    let bill = |code: &str| {
        args(json!({
            "tenant_id": TENANT, "contact_id": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9", "total_usd": "12.50",
            "line_items": [{"description": "Courier", "amount_usd": 12.5, "account_code": code}]
        }))
    };
    let key = "prop_01JE0000000000000000000010";

    let long = xero::create_draft_bill(&api, &bill("6-100.A_99X"), key).await;
    note(&mut log, "11-character code", &long, &server);
    assert!(invalid(&long), "{long:?}");
    assert!(
        server.requests().is_empty(),
        "a refused draft sends nothing"
    );

    let ten = xero::create_draft_bill(&api, &bill("6-100.A_99"), key).await;
    note(&mut log, "10-character code", &ten, &server);
    ten.expect("a 10-character account code is accepted");
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(
        body_json(&requests[0])["Invoices"][0]["LineItems"],
        json!([{"Description": "Courier", "Quantity": 1, "UnitAmount": 12.5, "AccountCode": "6-100.A_99"}])
    );
}
