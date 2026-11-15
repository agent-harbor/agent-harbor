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

use ah_mcp_connector::test_support::{FixtureSet, InterceptingProxy, RecordedRequest, TestCa};
use common::{Connector, TestLog, finance_fixtures, manifest_tiers};
use serde_json::{Value, json};

const SUITE: &str = "finance_connectors";

const STRIPE_TOKEN: &str = "ah_broker_ref:stripe:stripe-restricted-key";
const QBO_TOKEN: &str = "ah_broker_ref:quickbooks:qbo-oauth";
const XERO_TOKEN: &str = "ah_broker_ref:xero:xero-oauth";
const MERCURY_TOKEN: &str = "ah_broker_ref:mercury:mercury-read-token";
const BREX_TOKEN: &str = "ah_broker_ref:brex:brex-read-token";

const REALM: &str = "9130357766900456";
const TENANT: &str = "70784a63-d24b-46a9-a4db-0e70a274b056";

/// A connector served by the binary behind an intercepting proxy that replays
/// `fixtures`.
struct Session {
    proxy: InterceptingProxy,
    connector: Connector,
    log: TestLog,
    _ca_dir: tempfile::TempDir,
    next_id: u64,
}

impl Session {
    async fn start(name: &str, args: &[&str], fixtures: FixtureSet, env: &[(&str, &str)]) -> Self {
        let mut log = TestLog::new(SUITE, name);
        let ca = TestCa::generate().expect("generate the test CA");
        let ca_dir = tempfile::tempdir().expect("CA dir");
        let ca_path = ca_dir.path().join("session-ca.pem");
        std::fs::write(&ca_path, ca.certificate_pem()).expect("write the CA bundle");
        let proxy = InterceptingProxy::start(ca, fixtures).await.expect("start the proxy");
        let proxy_url = proxy.proxy_url();
        let ca_path = ca_path.to_string_lossy().into_owned();
        let mut full_env = vec![
            ("HTTPS_PROXY", proxy_url.as_str()),
            ("SSL_CERT_FILE", ca_path.as_str()),
        ];
        full_env.extend_from_slice(env);
        let mut connector = Connector::start(args, &full_env);
        let init = connector
            .request(
                &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                    "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}}),
                &mut log,
            )
            .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18", "{init}");
        Self {
            proxy,
            connector,
            log,
            _ca_dir: ca_dir,
            next_id: 1,
        }
    }

    async fn list(&mut self) -> Vec<String> {
        let id = self.next_id;
        self.next_id += 1;
        let answer = self
            .connector
            .request(
                &json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}),
                &mut self.log,
            )
            .await;
        let tools = answer["result"]["tools"].as_array().unwrap_or_else(|| panic!("{answer}"));
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(
                tool["description"].as_str().is_some_and(|d| !d.is_empty()),
                "{tool}"
            );
        }
        tools.iter().map(|tool| tool["name"].as_str().unwrap().to_string()).collect()
    }

    /// `tools/call`; the whole answer.
    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.connector
            .request(
                &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}),
                &mut self.log,
            )
            .await
    }

    /// `tools/call` that must succeed; its structured content.
    async fn read(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.call(tool, arguments).await;
        assert_eq!(answer["result"]["isError"], false, "{tool}: {answer}");
        answer["result"]["structuredContent"].clone()
    }

    async fn finish(mut self) -> Vec<RecordedRequest> {
        let (code, rest, stderr) = self.connector.finish(&mut self.log).await;
        assert_eq!(code, Some(0), "clean exit; stderr: {stderr}");
        assert!(
            rest.trim().is_empty(),
            "nothing unsolicited on stdout: {rest}"
        );
        let requests = self.proxy.requests();
        self.log.note(&format!(
            "connects: {:?}\nrequests: {requests:#?}",
            self.proxy.connects()
        ));
        requests
    }
}

/// Every request reached `host` through the tunnel, as `GET` with the bearer
/// `token`; returns the request targets in order.
fn assert_reads(requests: &[RecordedRequest], host: &str, token: &str) -> Vec<String> {
    for request in requests {
        assert_eq!(
            request.tunnel.as_deref(),
            Some(format!("{host}:443").as_str()),
            "{request:?}"
        );
        assert_eq!(request.header("host"), Some(host), "{request:?}");
        assert_eq!(request.method, "GET", "{request:?}");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {token}").as_str())
        );
        assert_eq!(request.header("accept"), Some("application/json"));
    }
    requests.iter().map(|request| request.path.clone()).collect()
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
            let mut session = Session::start(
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
    let mut s = Session::start(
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

#[tokio::test]
async fn quickbooks_reads_replay_the_documented_endpoints_and_flatten_reports() {
    let mut s = Session::start(
        "quickbooks",
        &["quickbooks", "--mode", "write-gated"],
        finance_fixtures("quickbooks-reads.json"),
        &[("QUICKBOOKS_ACCESS_TOKEN", QBO_TOKEN)],
    )
    .await;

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
    let held = s
        .call(
            "quickbooks.journal_entries.create",
            json!({"realm_id": REALM}),
        )
        .await;
    assert_eq!(
        held["result"]["structuredContent"]["details"]["executed"], false,
        "{held}"
    );

    let requests = s.finish().await;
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
    let mut s = Session::start(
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
    let mut s = Session::start(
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
    let mut s = Session::start(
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
    let mut s = Session::start(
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

    let mut s = Session::start(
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
