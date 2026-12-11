// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The four Finance & Billing connectors served by the built
//! `ah-mcp-connector` binary over real pipes (milestone M4;
//! `specs/Department-SaaS-Connectors.md` § Finance connector handlers): each
//! lists exactly the tools its packaged Extension's tiers name, each read tool
//! reaches the provider's documented endpoint with the bearer credential and
//! normalises the answer, and no write tool is executed by the server.
//!
//! What is a stand-in, and why:
//!
//! - **The SaaS APIs are fixture replays** inside an `InterceptingProxy`. A
//!   test cannot hold a live Stripe, Intuit, Xero, Mercury or Brex credential,
//!   and the claims are about what request reaches the provider and how its
//!   answer is normalised, which only a recorder at the receiving end with a
//!   known answer can show. The answers are **hand-authored** from each
//!   provider's public API reference (`tests/fixtures/finance/*.json`, each
//!   entry citing its page and marked `hand_authored`), not captured traffic.
//! - **The proxy stands in for the egress broker** (M7c), terminating TLS
//!   with a per-test CA for the connector's real production host. It is the
//!   framework's credential-free fixture mode: the binary is the production
//!   one, its API bases are the compile-time constants, and it reaches them
//!   only because `HTTPS_PROXY` and `SSL_CERT_FILE` say so.
//! - **The credentials are placeholders** (`ah_broker_ref:…`), which is also
//!   what a brokered session would hold.

mod common;

use ah_mcp_connector::test_support::{FixtureSet, RecordedRequest};
use common::{Session, assert_reads, finance_fixtures, manifest_tiers};
use serde_json::{Value, json};

const SUITE: &str = "finance_connectors";

const STRIPE_TOKEN: &str = "ah_broker_ref:stripe:stripe-restricted-key";
/// QuickBooks has no session credential: only the executor gives the
/// connector one (operator option 4).
const QBO_TOKEN: &str = "ah_broker_ref:quickbooks:qbo-write-oauth";
const XERO_TOKEN: &str = "ah_broker_ref:xero:xero-oauth";
const MERCURY_TOKEN: &str = "ah_broker_ref:mercury:mercury-read-token";
const BREX_TOKEN: &str = "ah_broker_ref:brex:brex-read-token";

const REALM: &str = "9130357766900456";
const TENANT: &str = "70784a63-d24b-46a9-a4db-0e70a274b056";

/// [`Session::start`] in this suite.
async fn start_session(
    name: &str,
    args: &[&str],
    fixtures: FixtureSet,
    env: &[(&str, &str)],
) -> Session {
    Session::start(SUITE, name, args, fixtures, env).await
}

/// Each connector lists exactly its packaged Extension's read tier in
/// `read-only` mode and its read and write tiers in `write-gated` mode (in the
/// manifest's order), never a forbidden tool; in `read-only` mode a write tool
/// is an unknown tool (-32602); nothing touches the network.
#[tokio::test]
async fn each_connector_lists_exactly_its_manifest_tiers_in_each_mode() {
    for (handler, extension) in [
        ("stripe", "stripe-finance"),
        ("quickbooks", "quickbooks-accounting"),
        ("xero", "xero-accounting"),
        ("mercury-brex", "mercury-brex-treasury"),
    ] {
        let (read, write, forbidden) = manifest_tiers(extension);
        for mode in ["read-only", "write-gated"] {
            let mut session = start_session(
                &format!("tiers-{handler}-{mode}"),
                &[handler, "--mode", mode],
                FixtureSet::default(),
                &[],
            )
            .await;
            let listed = session.list().await;
            let mut expected = read.clone();
            if mode == "write-gated" {
                expected.extend(write.iter().cloned());
            }
            assert_eq!(listed, expected, "{handler} --mode {mode}");
            for tool in &forbidden {
                assert!(!listed.contains(tool), "{handler} lists forbidden {tool}");
            }
            if mode == "read-only" {
                for tool in &write {
                    let answer = session.call(tool, json!({})).await;
                    assert_eq!(
                        answer["error"]["code"], -32602,
                        "{handler}: {tool}: {answer}"
                    );
                }
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{handler}: {requests:?}");
        }
        if extension == "mercury-brex-treasury" {
            assert!(
                write.is_empty() && forbidden == ["*"],
                "the treasury connector is read-only"
            );
        }
    }
}

#[tokio::test]
async fn stripe_reads_replay_the_documented_endpoints_and_normalise_them() {
    let mut s = start_session(
        "stripe",
        &["stripe", "--mode", "write-gated"],
        finance_fixtures("stripe-reads.json"),
        &[("STRIPE_API_KEY", STRIPE_TOKEN)],
    )
    .await;

    let balance = s.read("stripe.balance.get", json!({})).await;
    assert_eq!(
        balance["records"],
        json!([
            {"source": "stripe", "kind": "balance", "source_id": "balance", "currency": "USD", "available": "6666.70", "pending": "614.14", "livemode": false},
            {"source": "stripe", "kind": "balance", "source_id": "balance", "currency": "JPY", "available": "1500", "pending": null, "livemode": false},
        ])
    );

    let ledger = s
        .read(
            "stripe.balance_transactions.list",
            json!({"limit": 2, "payout": "po_1OaFDbEcg9tTZuTgNYmX0PKB"}),
        )
        .await;
    assert_eq!(ledger["kind"], "ledger_entry");
    assert_eq!(ledger["count"], 2);
    assert_eq!(
        ledger["page"],
        json!({"has_more": true, "next_cursor": "txn_3MmlLrLkdIwHu7ix0ROwVDLb"})
    );
    let charge = &ledger["records"][1];
    assert_eq!(charge["source_id"], "txn_3MmlLrLkdIwHu7ix0ROwVDLb");
    assert_eq!(
        (&charge["amount"], &charge["fee"], &charge["net"]),
        (&json!("150.25"), &json!("4.66"), &json!("145.59"))
    );
    assert_eq!(charge["created_at"], "2023-03-27T22:12:35Z");
    assert_eq!(charge["available_on"], "2023-04-01");
    assert_eq!(charge["source_object"], "ch_3MmlLrLkdIwHu7ix0snN0B15");
    assert_eq!(ledger["records"][0]["amount"], "-4.00");

    let customer = s
        .read(
            "stripe.customers.get",
            json!({"customer": "cus_NffrFeUfNV2Hib"}),
        )
        .await;
    assert_eq!(customer["record"]["balance"], "-25.00");
    assert_eq!(customer["record"]["email"], "jennyrosen@example.com");
    assert_eq!(customer["raw"]["object"], "customer");

    let invoices = s.read("stripe.invoices.list", json!({"status": "open"})).await;
    let invoice = &invoices["records"][0];
    assert_eq!(
        (
            &invoice["source_id"],
            &invoice["total"],
            &invoice["amount_due"],
            &invoice["due_on"]
        ),
        (
            &json!("in_1MtHbELkdIwHu7ixl4OzzPMv"),
            &json!("150.25"),
            &json!("150.25"),
            &json!("2023-05-04")
        )
    );
    assert_eq!(
        invoices["page"],
        json!({"has_more": false, "next_cursor": null})
    );
    let one = s
        .read(
            "stripe.invoices.get",
            json!({"invoice": "in_1MtHbELkdIwHu7ixl4OzzPMv"}),
        )
        .await;
    assert_eq!(
        one["record"]["lines"][0]["description"],
        "Consulting, October"
    );
    assert_eq!(one["record"]["lines"][0]["amount"], "150.25");

    let subscriptions = s.read("stripe.subscriptions.list", json!({})).await;
    let monthly: Vec<&Value> = subscriptions["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| &record["monthly_recurring_amount"])
        .collect();
    assert_eq!(
        monthly,
        [&json!("147.00"), &json!("100.00"), &json!("49.00")]
    );
    // Active and past-due count; the cancelled one does not.
    assert_eq!(
        subscriptions["page_metrics"]["mrr_by_currency"],
        json!({"USD": "247.00"})
    );
    assert_eq!(subscriptions["page_metrics"]["subscriptions_counted"], 2);
    assert_eq!(
        subscriptions["records"][2]["cancellation_reason"],
        "cancellation_requested"
    );

    let disputes = s.read("stripe.disputes.list", json!({})).await;
    assert_eq!(
        disputes["records"][0]["evidence_due_by"],
        "2023-04-23T23:59:59Z"
    );
    assert_eq!(disputes["records"][0]["amount"], "10.00");
    let events = s
        .read(
            "stripe.events.list",
            json!({"limit": 10, "type": "invoice.payment_failed"}),
        )
        .await;
    assert_eq!(
        events["records"][0]["object_id"],
        "in_1NG8Dt2eZvKYlo2CwJlb7pVJ"
    );
    assert_eq!(
        events["page"]["next_cursor"],
        "evt_1NG8Du2eZvKYlo2CUI79vXWy"
    );
    let payouts = s.read("stripe.payouts.list", json!({"status": "paid"})).await;
    assert_eq!(payouts["records"][0]["amount"], "11.00");
    assert_eq!(payouts["records"][0]["arrival_on"], "2023-04-05");
    let warnings = s.read("stripe.radar.early_fraud_warnings.list", json!({})).await;
    assert_eq!(warnings["records"][0]["fraud_type"], "misc");

    // A provider error is a tool error carrying Stripe's status and body.
    let refused = s.call("stripe.customers.get", json!({"customer": "cus_Revoked"})).await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(
        refused["result"]["structuredContent"]["details"]["status"],
        401
    );
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("credential was refused")
    );

    // Bad arguments are protocol errors and send nothing.
    for (tool, arguments) in [
        (
            "stripe.customers.get",
            json!({"customer": "cus_1/../../v1/payouts"}),
        ),
        ("stripe.invoices.list", json!({"status": "paid&limit=100"})),
        ("stripe.balance.get", json!({"unexpected": 1})),
        ("stripe.balance_transactions.list", json!({"limit": 101})),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    // A write tool is listed but never executed by the server.
    let before = s.proxy.requests().len();
    let held = s
        .call(
            "stripe.refunds.create",
            json!({"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150}),
        )
        .await;
    assert_eq!(held["result"]["isError"], true, "{held}");
    assert_eq!(
        held["result"]["structuredContent"]["details"]["executed"],
        false
    );
    assert_eq!(
        s.proxy.requests().len(),
        before,
        "a write tool sent nothing"
    );

    let requests = s.finish().await;
    assert_eq!(
        assert_reads(&requests, "api.stripe.com", STRIPE_TOKEN),
        [
            "/v1/balance",
            "/v1/balance_transactions?limit=2&payout=po_1OaFDbEcg9tTZuTgNYmX0PKB",
            "/v1/customers/cus_NffrFeUfNV2Hib",
            "/v1/invoices?limit=25&status=open",
            "/v1/invoices/in_1MtHbELkdIwHu7ixl4OzzPMv",
            "/v1/subscriptions?limit=25",
            "/v1/disputes?limit=25",
            "/v1/events?limit=10&type=invoice.payment_failed",
            "/v1/payouts?limit=25&status=paid",
            "/v1/radar/early_fraud_warnings?limit=25",
            "/v1/customers/cus_Revoked",
        ]
    );
}

/// QuickBooks serves a read only as the approved call of a process the
/// executor started, once per process (operator option 4, 2026-11-21:
/// `specs/Department-SaaS-Connectors.md` § Finance connector handlers,
/// "QuickBooks: every call is an approved call"). Each call here therefore
/// runs in a process of its own, started with `AH_CONNECTOR_APPROVED_CALL`
/// as the executor starts it, and carries that key; the requests of every
/// process are collected in order.
struct ApprovedQuickBooks {
    requests: Vec<RecordedRequest>,
    calls: u32,
}

impl ApprovedQuickBooks {
    fn new() -> Self {
        Self {
            requests: Vec::new(),
            calls: 0,
        }
    }

    /// The approved call of `tool`; the whole answer.
    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.calls += 1;
        let key = format!("prop_01JE0000000000000000QB{:04}", self.calls);
        let mut s = start_session(
            &format!("quickbooks-{}", self.calls),
            &["quickbooks", "--mode", "write-gated"],
            finance_fixtures("quickbooks-reads.json"),
            &[
                ("QUICKBOOKS_ACCESS_TOKEN", QBO_TOKEN),
                (ah_mcp_connector::APPROVED_CALL_ENV, key.as_str()),
            ],
        )
        .await;
        let answer = s.call_keyed(tool, arguments, &key).await;
        self.requests.extend(s.finish().await);
        answer
    }

    /// The approved call of `tool`, which must succeed; its structured
    /// content.
    async fn read(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.call(tool, arguments).await;
        assert_eq!(answer["result"]["isError"], false, "{tool}: {answer}");
        answer["result"]["structuredContent"].clone()
    }
}

#[tokio::test]
async fn quickbooks_reads_replay_the_documented_endpoints_and_flatten_reports() {
    let mut s = ApprovedQuickBooks::new();

    let accounts = s
        .read(
            "quickbooks.accounts.list",
            json!({"realm_id": REALM, "max_results": 2}),
        )
        .await;
    assert_eq!(
        accounts["page"],
        json!({"has_more": true, "next_start_position": 3})
    );
    assert_eq!(
        accounts["records"][0],
        json!({"source": "quickbooks", "kind": "account", "source_id": "35", "name": "Checking", "fully_qualified_name": "Checking",
               "number": "1010", "classification": "Asset", "type": "Bank", "subtype": "Checking", "currency": "USD",
               "balance": "1201", "active": true})
    );

    let bills = s.read("quickbooks.bills.list", json!({"realm_id": REALM})).await;
    assert_eq!(bills["page"]["has_more"], false);
    let bill = &bills["records"][0];
    assert_eq!(
        (&bill["source_id"], &bill["sync_token"], &bill["total"]),
        (&json!("146"), &json!("2"), &json!("200"))
    );
    assert_eq!(
        bill["lines"][0]["account"],
        json!({"id": "29", "name": "Uncategorized Expense"})
    );
    assert_eq!(bill["vendor"]["name"], "Bob's Burger Joint");

    let sheet = s
        .read(
            "quickbooks.reports.balance_sheet",
            json!({"realm_id": REALM, "end_date": "2026-10-31"}),
        )
        .await;
    let report = &sheet["record"];
    assert_eq!(report["report"], "BalanceSheet");
    assert_eq!(
        report["period"],
        json!({"start": "2026-01-01", "end": "2026-10-31"})
    );
    assert_eq!(report["columns"], json!(["", "Total"]));
    assert_eq!(
        report["rows"][0],
        json!({"section": ["ASSETS", "Bank Accounts"], "type": "data", "cells": [{"value": "Checking", "id": "35"}, {"value": "1201.00"}]})
    );
    let summaries: Vec<&Value> = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["type"] == "summary")
        .map(|row| &row["cells"][0]["value"])
        .collect();
    assert_eq!(
        summaries,
        [
            &json!("Total Bank Accounts"),
            &json!("TOTAL ASSETS"),
            &json!("TOTAL LIABILITIES AND EQUITY")
        ]
    );

    let pnl = s
        .read(
            "quickbooks.reports.profit_and_loss",
            json!({"realm_id": REALM, "start_date": "2026-10-01", "end_date": "2026-10-31", "accounting_method": "Accrual"}),
        )
        .await;
    assert_eq!(pnl["record"]["basis"], "Accrual");
    let last = pnl["record"]["rows"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        last,
        json!({"section": ["NetIncome"], "type": "summary", "cells": [{"value": "Net Income"}, {"value": "4300.00"}]})
    );

    let ledger = s
        .read(
            "quickbooks.reports.general_ledger",
            json!({"realm_id": REALM, "start_date": "2026-10-01", "end_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(
        ledger["record"]["columns"],
        json!(["Date", "Transaction Type", "No.", "Amount"])
    );
    assert_eq!(
        ledger["record"]["rows"][1]["cells"][1],
        json!({"value": "Expense", "id": "160"})
    );
    assert_eq!(ledger["record"]["rows"][1]["section"], json!(["Checking"]));

    let trial = s
        .read(
            "quickbooks.reports.trial_balance",
            json!({"realm_id": REALM, "start_date": "2026-10-01", "end_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(trial["record"]["rows"].as_array().unwrap().len(), 4);

    for (tool, arguments) in [
        ("quickbooks.accounts.list", json!({"realm_id": "1/../2"})),
        (
            "quickbooks.reports.balance_sheet",
            json!({"realm_id": REALM}),
        ),
        (
            "quickbooks.reports.profit_and_loss",
            json!({"realm_id": REALM, "start_date": "2026-11-01", "end_date": "2026-10-31"}),
        ),
        (
            "quickbooks.accounts.list",
            json!({"realm_id": REALM, "max_results": 1001}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    // A process the executor did not start (a session's) runs neither a read
    // nor a write: each is the not-executed tool error and sends nothing.
    let mut session = start_session(
        "quickbooks-session",
        &["quickbooks", "--mode", "write-gated"],
        finance_fixtures("quickbooks-reads.json"),
        &[("QUICKBOOKS_ACCESS_TOKEN", QBO_TOKEN)],
    )
    .await;
    for (tool, arguments) in [
        (
            "quickbooks.journal_entries.create",
            json!({"realm_id": REALM}),
        ),
        ("quickbooks.accounts.list", json!({"realm_id": REALM})),
    ] {
        let held = session.call(tool, arguments).await;
        assert_eq!(
            held["result"]["structuredContent"]["details"]["executed"], false,
            "{tool}: {held}"
        );
    }
    assert!(
        session.finish().await.is_empty(),
        "the session process sent nothing"
    );

    let requests = s.requests;
    let prefix = format!("/v3/company/{REALM}");
    assert_eq!(
        assert_reads(&requests, "quickbooks.api.intuit.com", QBO_TOKEN),
        [
            format!(
                "{prefix}/query?query=select%20%2A%20from%20Account%20STARTPOSITION%201%20MAXRESULTS%202&minorversion=75"
            ),
            format!(
                "{prefix}/query?query=select%20%2A%20from%20Bill%20STARTPOSITION%201%20MAXRESULTS%20100&minorversion=75"
            ),
            format!("{prefix}/reports/BalanceSheet?end_date=2026-10-31&minorversion=75"),
            format!(
                "{prefix}/reports/ProfitAndLoss?start_date=2026-10-01&end_date=2026-10-31&accounting_method=Accrual&minorversion=75"
            ),
            format!(
                "{prefix}/reports/GeneralLedger?start_date=2026-10-01&end_date=2026-10-31&minorversion=75"
            ),
            format!(
                "{prefix}/reports/TrialBalance?start_date=2026-10-01&end_date=2026-10-31&minorversion=75"
            ),
        ]
    );
}

#[tokio::test]
async fn xero_reads_name_the_tenant_and_normalise_transactions_and_reports() {
    let mut s = start_session(
        "xero",
        &["xero", "--mode", "read-only"],
        finance_fixtures("xero-reads.json"),
        &[("XERO_ACCESS_TOKEN", XERO_TOKEN)],
    )
    .await;

    let tenants = s.read("xero.connections.list", json!({})).await;
    assert_eq!(
        tenants["records"],
        json!([{"source": "xero", "kind": "tenant", "source_id": TENANT, "connection_id": "e1eede29-f875-4a5d-8470-17f6a29a88b1",
                "name": "Maple Florists Inc", "type": "ORGANISATION"}])
    );

    let transactions = s.read("xero.bank_transactions.list", json!({"tenant_id": TENANT})).await;
    assert_eq!(
        transactions["page"],
        json!({"has_more": false, "next_page": null})
    );
    let spend = &transactions["records"][0];
    assert_eq!(
        (&spend["direction"], &spend["date"], &spend["total"]),
        (&json!("out"), &json!("2026-10-15"), &json!("1250"))
    );
    assert_eq!(spend["contact"]["name"], "Rex Media Group");
    let fx = &transactions["records"][1];
    assert_eq!(
        (&fx["direction"], &fx["currency"], &fx["currency_rate"]),
        (&json!("in"), &json!("EUR"), &json!("1.0825"))
    );

    let invoices = s
        .read(
            "xero.invoices.list",
            json!({"tenant_id": TENANT, "page": 2, "statuses": ["AUTHORISED", "PAID", "PAID"]}),
        )
        .await;
    assert_eq!(invoices["records"][0]["amount_due"], "1150");
    assert_eq!(invoices["records"][0]["due_on"], "2026-10-31");

    let currencies = s.read("xero.currencies.list", json!({"tenant_id": TENANT})).await;
    assert_eq!(currencies["count"], 2);
    let categories = s
        .read(
            "xero.tracking_categories.list",
            json!({"tenant_id": TENANT}),
        )
        .await;
    assert_eq!(categories["records"][0]["options"][1]["name"], "West Coast");

    let payables = s
        .read("xero.reports.aged_payables", json!({"tenant_id": TENANT, "contact_id": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9", "date": "2026-10-31"}))
        .await;
    let report = &payables["record"];
    assert_eq!(
        report["columns"],
        json!(["Date", "Reference", "Due Date", "Total", "Due"])
    );
    assert_eq!(report["rows"][0]["cells"][3]["value"], "1250.00");
    assert_eq!(report["rows"][1]["type"], "summary");
    let receivables = s
        .read(
            "xero.reports.aged_receivables",
            json!({"tenant_id": TENANT, "contact_id": "565acaa9-e7f3-4fbf-80c3-16b081ddae10"}),
        )
        .await;
    assert_eq!(
        receivables["record"]["rows"][0]["cells"][1]["value"],
        "INV-0003"
    );
    let pnl = s
        .read(
            "xero.reports.profit_and_loss",
            json!({"tenant_id": TENANT, "from_date": "2026-10-01", "to_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(
        pnl["record"]["rows"][0],
        json!({"section": ["Income"], "type": "data", "cells": [
            {"value": "Sales", "id": "e2bacdc6-2006-43c2-a5da-3c0e5f43b452"},
            {"value": "1000.00", "id": "e2bacdc6-2006-43c2-a5da-3c0e5f43b452"}]})
    );
    let sheet = s
        .read(
            "xero.reports.balance_sheet",
            json!({"tenant_id": TENANT, "date": "2026-10-31"}),
        )
        .await;
    assert_eq!(sheet["record"]["rows"][1]["cells"][1]["value"], "-1250.00");

    for (tool, arguments) in [
        ("xero.bank_transactions.list", json!({})),
        (
            "xero.invoices.list",
            json!({"tenant_id": TENANT, "statuses": ["UNKNOWN"]}),
        ),
        (
            "xero.reports.aged_payables",
            json!({"tenant_id": TENANT, "contact_id": "a&b"}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    let requests = s.finish().await;
    let targets = assert_reads(&requests, "api.xero.com", XERO_TOKEN);
    // `/connections` names no tenant; every accounting call names one.
    assert_eq!(requests[0].header("xero-tenant-id"), None);
    for request in &requests[1..] {
        assert_eq!(
            request.header("xero-tenant-id"),
            Some(TENANT),
            "{request:?}"
        );
    }
    assert_eq!(
        targets,
        [
            "/connections",
            "/api.xro/2.0/BankTransactions?page=1",
            "/api.xro/2.0/Invoices?page=2&Statuses=AUTHORISED%2CPAID",
            "/api.xro/2.0/Currencies",
            "/api.xro/2.0/TrackingCategories",
            "/api.xro/2.0/Reports/AgedPayablesByContact?contactId=c6c7b870-bb4d-489a-921e-2f0ee4192ff9&date=2026-10-31",
            "/api.xro/2.0/Reports/AgedReceivablesByContact?contactId=565acaa9-e7f3-4fbf-80c3-16b081ddae10",
            "/api.xro/2.0/Reports/ProfitAndLoss?fromDate=2026-10-01&toDate=2026-10-31",
            "/api.xro/2.0/Reports/BalanceSheet?date=2026-10-31",
        ]
    );
}

#[tokio::test]
async fn mercury_brex_reads_reach_each_bank_with_its_own_token_and_drop_account_numbers() {
    let mut s = start_session(
        "mercury_brex",
        &["mercury-brex", "--mode", "read-only"],
        finance_fixtures("mercury-brex-reads.json"),
        &[
            ("MERCURY_API_TOKEN", MERCURY_TOKEN),
            ("BREX_API_TOKEN", BREX_TOKEN),
        ],
    )
    .await;
    const ACCOUNT: &str = "a5a4b4f3-1b5e-4c55-9d3e-2b7c1f6f6a01";

    let accounts = s.read("mercury.accounts.list", json!({})).await;
    assert_eq!(
        accounts["records"][0],
        json!({"source": "mercury", "kind": "bank_account", "source_id": ACCOUNT, "name": "Mercury Checking ••4567",
               "nickname": "Operating", "type": "mercury", "kind_of_account": "checking", "status": "active",
               "currency": "USD", "available": "125000.42", "current": "126500.42"})
    );
    assert_eq!(accounts["records"][1]["available"], "2000000");
    let one = s.read("mercury.accounts.get", json!({"account_id": ACCOUNT})).await;
    assert_eq!(one["record"]["current"], "126500.42");

    let day = s
        .read(
            "mercury.transactions.list",
            json!({"account_id": ACCOUNT, "start": "2026-10-31", "end": "2026-10-31", "limit": 2}),
        )
        .await;
    assert_eq!(
        day["page"],
        json!({"has_more": true, "next_offset": 2, "total": 3})
    );
    assert_eq!(day["records"][0]["amount"], "14559");
    assert_eq!(day["records"][0]["date"], "2026-10-31");
    assert_eq!(day["records"][1]["amount"], "-48250");
    assert_eq!(day["records"][1]["status"], "pending");
    // A pending transaction has no posting date: its creation date stands in.
    assert_eq!(day["records"][1]["date"], "2026-10-31");

    let cash = s.read("brex.cash_accounts.list", json!({})).await;
    assert_eq!(
        cash["records"][0]["current"],
        json!({"amount": "12345.67", "currency": "USD"})
    );
    let cash_transactions = s
        .read(
            "brex.cash_transactions.list",
            json!({"account_id": "dpacc_cl1h3j5k7l9m1n3p5r7t9v1x3", "posted_from": "2026-10-01"}),
        )
        .await;
    assert_eq!(
        cash_transactions["page"],
        json!({"has_more": true, "next_cursor": "Y3Vyc29yLTI"})
    );
    assert_eq!(cash_transactions["records"][0]["amount"], "-3812.50");
    let cards = s.read("brex.card_accounts.list", json!({})).await;
    assert_eq!(
        cards["records"][0]["limit"],
        json!({"amount": "100000.00", "currency": "USD"})
    );
    assert_eq!(
        cards["records"][0]["statement_period"],
        json!({"start": "2026-10-01", "end": "2026-10-31"})
    );
    let card_transactions = s
        .read(
            "brex.card_transactions.list",
            json!({"cursor": "Y3Vyc29yLTE", "limit": 50}),
        )
        .await;
    assert_eq!(card_transactions["records"][0]["merchant"], "OPENAI *API");
    assert_eq!(card_transactions["page"]["has_more"], false);

    // A wire transfer is not a tool of this server at all.
    let wire = s.call("mercury.wires.create", json!({"amount": 1})).await;
    assert_eq!(wire["error"]["code"], -32602, "{wire}");

    let requests = s.finish().await;
    let (mercury, brex): (Vec<RecordedRequest>, Vec<RecordedRequest>) = requests
        .iter()
        .cloned()
        .partition(|request| request.tunnel.as_deref() == Some("api.mercury.com:443"));
    assert_eq!(
        assert_reads(&mercury, "api.mercury.com", MERCURY_TOKEN),
        [
            "/api/v1/accounts".to_string(),
            format!("/api/v1/account/{ACCOUNT}"),
            format!(
                "/api/v1/account/{ACCOUNT}/transactions?limit=2&offset=0&start=2026-10-31&end=2026-10-31"
            ),
        ]
    );
    assert_eq!(
        assert_reads(&brex, "platform.brexapis.com", BREX_TOKEN),
        [
            "/v2/accounts/cash",
            "/v2/transactions/cash/dpacc_cl1h3j5k7l9m1n3p5r7t9v1x3?limit=100&posted_at_start=2026-10-01T00%3A00%3A00Z",
            "/v2/accounts/card",
            "/v2/transactions/card/primary?cursor=Y3Vyc29yLTE&limit=50",
        ]
    );
}

/// Account and routing numbers in the providers' answers are not in any
/// normalised record the treasury connector returns.
#[tokio::test]
async fn treasury_records_carry_no_account_or_routing_numbers() {
    let mut s = start_session(
        "treasury_numbers",
        &["mercury-brex", "--mode", "read-only"],
        finance_fixtures("mercury-brex-reads.json"),
        &[
            ("MERCURY_API_TOKEN", MERCURY_TOKEN),
            ("BREX_API_TOKEN", BREX_TOKEN),
        ],
    )
    .await;
    let mut answers = Vec::new();
    for (tool, arguments) in [
        ("mercury.accounts.list", json!({})),
        (
            "mercury.accounts.get",
            json!({"account_id": "a5a4b4f3-1b5e-4c55-9d3e-2b7c1f6f6a01"}),
        ),
        ("brex.cash_accounts.list", json!({})),
    ] {
        answers.push(s.call(tool, arguments).await.to_string());
    }
    s.finish().await;
    for answer in answers {
        for number in [
            "202281234567",
            "202289876543",
            "084106768",
            "123456789012",
            "121145349",
        ] {
            assert!(!answer.contains(number), "{number} leaked: {answer}");
        }
    }
}

/// Without its credential a connector still lists its tools, a call is a
/// tool error naming the missing variable, and nothing is sent; with only one
/// of the treasury connector's two tokens, the other bank still works.
#[tokio::test]
async fn a_missing_credential_is_a_tool_error_and_sends_nothing() {
    let mut s = start_session(
        "no_credential",
        &["stripe", "--mode", "read-only"],
        finance_fixtures("stripe-reads.json"),
        &[],
    )
    .await;
    assert!(!s.list().await.is_empty());
    let answer = s.call("stripe.balance.get", json!({})).await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("STRIPE_API_KEY is not set")
    );
    let connects = s.proxy.connects();
    assert!(s.finish().await.is_empty());
    assert!(connects.is_empty(), "no tunnel was opened: {connects:?}");

    let mut s = start_session(
        "brex_only",
        &["mercury-brex", "--mode", "read-only"],
        finance_fixtures("mercury-brex-reads.json"),
        &[("BREX_API_TOKEN", BREX_TOKEN)],
    )
    .await;
    let mercury = s.call("mercury.accounts.list", json!({})).await;
    assert!(
        mercury["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("MERCURY_API_TOKEN is not set"),
        "{mercury}"
    );
    s.read("brex.cash_accounts.list", json!({})).await;
    let requests = s.finish().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].tunnel.as_deref(),
        Some("platform.brexapis.com:443")
    );
}

/// A fixture set written for one test: exchanges that need not exist outside
/// it (`entries` is a JSON array of `test_support::Fixture` objects).
fn test_fixtures(entries: Value) -> FixtureSet {
    FixtureSet::from_json(&entries.to_string()).expect("the test's fixtures parse")
}

/// The approved call of QuickBooks `tool` in a process of its own, started
/// as the executor starts one ([`ApprovedQuickBooks`]) and replaying
/// `fixtures`; the whole answer and every request the process sent.
async fn approved_quickbooks_call(
    name: &str,
    fixtures: FixtureSet,
    tool: &str,
    arguments: Value,
) -> (Value, Vec<RecordedRequest>) {
    let key = "prop_01JE0000000000000000QBX001";
    let mut s = start_session(
        name,
        &["quickbooks", "--mode", "write-gated"],
        fixtures,
        &[
            ("QUICKBOOKS_ACCESS_TOKEN", QBO_TOKEN),
            (ah_mcp_connector::APPROVED_CALL_ENV, key),
        ],
    )
    .await;
    let answer = s.call_keyed(tool, arguments, key).await;
    (answer, s.finish().await)
}

/// A QuickBooks `realm_id` is the numeric company id of 1 to 32 digits (the
/// tools' `realm_id` schema: `pattern` `^[0-9]+$`, `maxLength` 32): one of 32
/// digits is placed in the request path as given, one of 33 is `-32602` and
/// sends nothing (§ Finance connector handlers, "Company and tenant" and
/// "Arguments").
#[tokio::test]
async fn a_quickbooks_realm_id_of_up_to_32_digits_is_sent_and_a_longer_one_refused() {
    let realm = "1".repeat(32);
    let path = format!(
        "/v3/company/{realm}/query?query=select%20%2A%20from%20Account%20STARTPOSITION%201%20MAXRESULTS%20100&minorversion=75"
    );
    let (answer, requests) = approved_quickbooks_call(
        "quickbooks_realm_32",
        test_fixtures(json!([{"method": "GET", "path": path, "body": {"QueryResponse": {}}}])),
        "quickbooks.accounts.list",
        json!({"realm_id": realm}),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({"connector": "quickbooks", "kind": "account", "count": 0, "records": [],
               "page": {"has_more": false, "next_start_position": null}})
    );
    assert_eq!(
        assert_reads(&requests, "quickbooks.api.intuit.com", QBO_TOKEN),
        [path]
    );

    let (answer, requests) = approved_quickbooks_call(
        "quickbooks_realm_33",
        FixtureSet::default(),
        "quickbooks.accounts.list",
        json!({"realm_id": "1".repeat(33)}),
    )
    .await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert!(
        requests.is_empty(),
        "a refused call sends nothing: {requests:?}"
    );
}

/// A QuickBooks report section is flattened whatever parts it carries: a
/// row with nested rows is a section even without a `Header`, a `Summary` or
/// its `type`, titled by its `group`, and its data rows keep that section
/// path rather than being dropped (`normalize::qbo_report`; § Finance
/// connector handlers, "Normalised records": reports are flattened to
/// `rows`, each with its `section` path, `type` and `cells`).
#[tokio::test]
async fn quickbooks_report_sections_without_a_header_summary_or_type_keep_their_rows() {
    let path = format!(
        "/v3/company/{REALM}/reports/GeneralLedger?start_date=2026-09-01&end_date=2026-09-30&minorversion=75"
    );
    let report = json!({
        "Header": {"ReportName": "GeneralLedger", "ReportBasis": "Accrual", "StartPeriod": "2026-09-01", "EndPeriod": "2026-09-30", "Currency": "USD"},
        "Columns": {"Column": [{"ColTitle": "Date", "ColType": "tx_date"}, {"ColTitle": "Amount", "ColType": "subt_nat_amount"}]},
        "Rows": {"Row": [
            {"type": "Section", "group": "Checking",
             "Rows": {"Row": [
                 {"type": "Data", "ColData": [{"value": "2026-09-02"}, {"value": "4500.00"}]},
                 {"type": "Data", "ColData": [{"value": "2026-09-05", "id": "160"}, {"value": "-200.00"}]}
             ]}},
            // A section sent without its `type`: its nested rows make it one.
            {"group": "Savings",
             "Rows": {"Row": [{"type": "Data", "ColData": [{"value": "2026-09-30"}, {"value": "12.34"}]}]}},
            {"type": "Data", "ColData": [{"value": "TOTAL"}, {"value": "4312.34"}]}
        ]}
    });
    let (answer, requests) = approved_quickbooks_call(
        "quickbooks_headerless_section",
        test_fixtures(json!([{"method": "GET", "path": path, "body": report}])),
        "quickbooks.reports.general_ledger",
        json!({"realm_id": REALM, "start_date": "2026-09-01", "end_date": "2026-09-30"}),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let record = &answer["result"]["structuredContent"]["record"];
    assert_eq!(record["columns"], json!(["Date", "Amount"]));
    assert_eq!(
        record["rows"],
        json!([
            {"section": ["Checking"], "type": "data", "cells": [{"value": "2026-09-02"}, {"value": "4500.00"}]},
            {"section": ["Checking"], "type": "data", "cells": [{"value": "2026-09-05", "id": "160"}, {"value": "-200.00"}]},
            {"section": ["Savings"], "type": "data", "cells": [{"value": "2026-09-30"}, {"value": "12.34"}]},
            {"section": [], "type": "data", "cells": [{"value": "TOTAL"}, {"value": "4312.34"}]}
        ])
    );
    assert_eq!(
        assert_reads(&requests, "quickbooks.api.intuit.com", QBO_TOKEN),
        [path]
    );
}

/// A subscription's monthly recurring amount scales its price's
/// `recurring.interval` × `interval_count` to one month (a year is 12 months,
/// a day 12/365 of one), rounded half up, so a biennial and a seven-day
/// price are each counted at their monthly share in the page's MRR
/// (`stripe::monthly_minor`'s documentation; § Finance connector handlers,
/// "Normalised records": each subscription's monthly recurring amount and the
/// page's MRR per currency).
#[tokio::test]
async fn stripe_mrr_scales_multi_year_and_multi_day_intervals_to_one_month() {
    let item = |id: &str, unit: i64, interval: &str, count: i64| {
        json!({"id": id, "object": "subscription_item", "quantity": 1,
               "price": {"id": format!("price_{id}"), "object": "price", "currency": "usd", "unit_amount": unit,
                         "recurring": {"interval": interval, "interval_count": count, "usage_type": "licensed"}}})
    };
    let subscription = |id: &str, item: Value| {
        json!({"id": id, "object": "subscription", "currency": "usd", "customer": "cus_NffrFeUfNV2Hib",
               "status": "active", "start_date": 1679609767, "cancel_at_period_end": false,
               "items": {"object": "list", "data": [item]}})
    };
    let mut s = start_session(
        "stripe_intervals",
        &["stripe", "--mode", "read-only"],
        test_fixtures(json!([{
            "method": "GET", "path": "/v1/subscriptions?limit=25&status=active",
            "body": {"object": "list", "url": "/v1/subscriptions", "has_more": false, "data": [
                // $2,400 every two years is $100.00 a month.
                subscription("sub_biennial", item("si_biennial", 240_000, "year", 2)),
                // $7.00 every seven days is 7.00 × 365 / 12 / 7 = $30.4166… a month.
                subscription("sub_sevenday", item("si_sevenday", 700, "day", 7))
            ]}
        }])),
        &[("STRIPE_API_KEY", STRIPE_TOKEN)],
    )
    .await;
    let page = s.read("stripe.subscriptions.list", json!({"status": "active"})).await;
    let monthly: Vec<&Value> = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| &record["monthly_recurring_amount"])
        .collect();
    assert_eq!(monthly, [&json!("100.00"), &json!("30.42")]);
    assert_eq!(
        page["page_metrics"]["mrr_by_currency"],
        json!({"USD": "130.42"})
    );
    assert_eq!(page["page_metrics"]["subscriptions_counted"], 2);
    let requests = s.finish().await;
    assert_eq!(
        assert_reads(&requests, "api.stripe.com", STRIPE_TOKEN),
        ["/v1/subscriptions?limit=25&status=active"]
    );
}

/// A Xero profit and loss report may cover a single day (`from_date` equal to
/// `to_date`, both inclusive), while a `from_date` after `to_date` is
/// `-32602` and sends nothing (§ Finance connector handlers, "Arguments").
#[tokio::test]
async fn a_one_day_xero_profit_and_loss_is_sent_and_a_reversed_period_refused() {
    let path = "/api.xro/2.0/Reports/ProfitAndLoss?fromDate=2026-10-31&toDate=2026-10-31";
    let mut s = start_session(
        "xero_one_day",
        &["xero", "--mode", "read-only"],
        test_fixtures(json!([{
            "method": "GET", "path": path,
            "body": {"Reports": [{
                "ReportID": "ProfitAndLoss", "ReportName": "Profit and Loss", "ReportType": "ProfitAndLoss",
                "ReportTitles": ["Profit & Loss", "Maple Florists Inc", "31 October 2026"], "ReportDate": "1 November 2026",
                "Rows": [
                    {"RowType": "Header", "Cells": [{"Value": ""}, {"Value": "31 Oct 26"}]},
                    {"RowType": "Section", "Title": "Income", "Rows": [
                        {"RowType": "Row", "Cells": [{"Value": "Sales"}, {"Value": "120.00"}]}]}
                ]}]}
        }])),
        &[("XERO_ACCESS_TOKEN", XERO_TOKEN)],
    )
    .await;
    let day = s
        .read(
            "xero.reports.profit_and_loss",
            json!({"tenant_id": TENANT, "from_date": "2026-10-31", "to_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(day["record"]["columns"], json!(["", "31 Oct 26"]));
    assert_eq!(
        day["record"]["rows"],
        json!([{"section": ["Income"], "type": "data", "cells": [{"value": "Sales"}, {"value": "120.00"}]}])
    );
    let reversed = s
        .call(
            "xero.reports.profit_and_loss",
            json!({"tenant_id": TENANT, "from_date": "2026-11-01", "to_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(reversed["error"]["code"], -32602, "{reversed}");
    let requests = s.finish().await;
    assert_eq!(assert_reads(&requests, "api.xero.com", XERO_TOKEN), [path]);
    assert_eq!(requests[0].header("xero-tenant-id"), Some(TENANT));
}

/// Mercury's transaction list accepts a range whose `start` is not after its
/// `end` and refuses a reversed one; its `page` continues from the offset
/// after the rows read, and when Mercury's answer carries no `total` a full
/// page is taken to have more after it and a short one to be the last. A
/// Brex `cursor` that is not 1 to 1024 printable ASCII characters other than
/// a space is refused (`mercury_brex`'s cursor rule). Each refusal is
/// `-32602` and sends nothing (§ Finance connector handlers, "Arguments", and
/// "Normalised records": a `page` to continue from).
#[tokio::test]
async fn treasury_ranges_pages_without_a_total_and_cursors_are_checked() {
    const ACCOUNT: &str = "a5a4b4f3-1b5e-4c55-9d3e-2b7c1f6f6a01";
    let page_path = |offset: u32| {
        format!(
            "/api/v1/account/{ACCOUNT}/transactions?limit=2&offset={offset}&start=2026-10-01&end=2026-10-31"
        )
    };
    let transaction = |id: &str, amount: f64, posted: &str| {
        json!({"id": id, "amount": amount, "bankDescription": "STRIPE TRANSFER", "counterpartyName": "Stripe",
               "createdAt": posted, "postedAt": posted, "status": "sent", "kind": "externalTransfer", "note": null})
    };
    let mut s = start_session(
        "treasury_pages",
        &["mercury-brex", "--mode", "read-only"],
        test_fixtures(json!([
            {"method": "GET", "path": page_path(0), "body": {"transactions": [
                transaction("f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a11", 150.25, "2026-10-02T13:20:00Z"),
                transaction("f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a12", 99.5, "2026-10-09T13:20:00Z")]}},
            {"method": "GET", "path": page_path(2), "body": {"transactions": [
                transaction("f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a13", 10.0, "2026-10-16T13:20:00Z")]}}
        ])),
        &[
            ("MERCURY_API_TOKEN", MERCURY_TOKEN),
            ("BREX_API_TOKEN", BREX_TOKEN),
        ],
    )
    .await;
    let range =
        json!({"account_id": ACCOUNT, "start": "2026-10-01", "end": "2026-10-31", "limit": 2});
    let first = s.read("mercury.transactions.list", range.clone()).await;
    assert_eq!(first["count"], 2);
    assert_eq!(
        first["page"],
        json!({"has_more": true, "next_offset": 2, "total": null})
    );
    let mut next = range.clone();
    next["offset"] = json!(2);
    let last = s.read("mercury.transactions.list", next).await;
    assert_eq!(last["records"][0]["amount"], "10");
    assert_eq!(
        last["page"],
        json!({"has_more": false, "next_offset": null, "total": null})
    );

    let long = "a".repeat(1025);
    for (tool, arguments) in [
        (
            "mercury.transactions.list",
            json!({"account_id": ACCOUNT, "start": "2026-11-01", "end": "2026-10-31"}),
        ),
        ("brex.cash_accounts.list", json!({"cursor": ""})),
        ("brex.cash_accounts.list", json!({"cursor": "Y3Vy c29y"})),
        ("brex.cash_accounts.list", json!({"cursor": long})),
        (
            "brex.card_transactions.list",
            json!({"cursor": "Y3Vyc29y\u{e9}"}),
        ),
        (
            "brex.cash_transactions.list",
            json!({"account_id": "dpacc_cl1h3j5k7l9m1n3p5r7t9v1x3", "cursor": "a\tb"}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    let requests = s.finish().await;
    assert_eq!(
        assert_reads(&requests, "api.mercury.com", MERCURY_TOKEN),
        [page_path(0), page_path(2)]
    );
}
