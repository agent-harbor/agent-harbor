// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `quickbooks` connector (`quickbooks-accounting` Extension): the
//! QuickBooks Online Accounting API
//! (<https://developer.intuit.com/app/developer/qbo/docs/api/accounting/all-entities/account>)
//! with an Intuit OAuth 2.0 access token in `QUICKBOOKS_ACCESS_TOKEN`, sent as
//! a bearer token.
//!
//! Every path names the company (`/v3/company/{realmId}/…`), so each tool
//! takes `realm_id`: the company id Intuit returns with the authorization
//! (`realm_id` of the sealed OAuth bundle). How a session learns it without
//! the agent passing it is not specified yet (M4 Outstanding Tasks).
//!
//! Every request carries `minorversion=75`, the minor version Intuit requires
//! since August 2025
//! (<https://developer.intuit.com/app/developer/qbo/docs/learn/explore-the-quickbooks-online-api/minor-versions>).
//! Lists use the query endpoint
//! (<https://developer.intuit.com/app/developer/qbo/docs/learn/explore-the-quickbooks-online-api/data-queries>)
//! with `STARTPOSITION`/`MAXRESULTS` paging. Write functions pass the
//! proposal id as `requestid`, Intuit's idempotency parameter
//! (<https://developer.intuit.com/app/developer/qbo/docs/develop/rest-api-features#idempotency>).
//!
//! **Every tool runs only as an approved call, the reads included**
//! (operator option 4, approved 2026-11-21; `specs/Department-SaaS-Connectors.md`
//! § Finance connector handlers, "QuickBooks: every call is an approved
//! call"). Intuit has no scope narrower than
//! `com.intuit.quickbooks.accounting`, so the session holds no QuickBooks
//! credential: the manifest declares only the executor's `qbo-write-oauth`
//! and lists every tool in `write_gated_tools`. The handler therefore has no
//! read tier: in `read-only` mode it lists nothing, and in `write-gated` mode
//! it lists every tool and runs one, read or write, only as the approved
//! execution of the process the approved-call executor started
//! ([`crate::approved`]). A read sends no idempotency key: a `GET` changes
//! nothing at Intuit.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{currency_at, date_prefix, decimal_at, qbo_report};
use super::support::{
    Args, BearerCredential, authorized, cents_to_json_number, check_idempotency_key, date_schema,
    id_schema, list_output, object_schema, query, send, text, tool, usd_schema,
    write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "quickbooks";

/// The production QuickBooks Online API base (the sandbox is a different
/// host and is deliberately not reachable).
pub const API_BASE: &str = "https://quickbooks.api.intuit.com/v3";

/// The environment variable the manifest injects the access token as.
pub const CREDENTIAL_ENV: &str = "QUICKBOOKS_ACCESS_TOKEN";

/// The minor version every request names.
pub const MINOR_VERSION: &str = "75";

/// The read tools. Each runs only as an approved execution, like a write
/// tool (module documentation): none is a read tier.
pub const READ_TOOLS: &[&str] = &[
    "quickbooks.accounts.list",
    "quickbooks.bills.list",
    "quickbooks.reports.balance_sheet",
    "quickbooks.reports.profit_and_loss",
    "quickbooks.reports.general_ledger",
    "quickbooks.reports.trial_balance",
];

/// The write tools.
pub const WRITE_TOOLS: &[&str] = &[
    "quickbooks.journal_entries.create",
    "quickbooks.bills.categorize",
    "quickbooks.invoices.create",
];

const PROVIDER: &str = "QuickBooks Online";

/// The QuickBooks Online API as a write function needs it.
#[derive(Clone, Debug)]
pub struct QuickBooksApi {
    http: SaasHttpClient,
    credential: BearerCredential,
}

impl QuickBooksApi {
    /// The API over `http` (bound to [`API_BASE`] in production).
    pub fn new(http: SaasHttpClient, credential: BearerCredential) -> Self {
        Self { http, credential }
    }

    async fn get(&self, path: &str) -> Result<Value, ToolError> {
        let request = authorized(&self.http, Method::GET, path, &self.credential)?;
        send(&self.http, PROVIDER, request).await
    }

    async fn post_json(&self, path: &str, body: &Value) -> Result<Value, ToolError> {
        let request = authorized(&self.http, Method::POST, path, &self.credential)?
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        send(&self.http, PROVIDER, request).await
    }
}

/// The `quickbooks` connector handler.
pub struct QuickBooksConnector {
    mode: AccessMode,
    api: QuickBooksApi,
}

impl QuickBooksConnector {
    /// A handler over `api`.
    pub fn new(mode: AccessMode, api: QuickBooksApi) -> Self {
        Self { mode, api }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(API_BASE)?, &context.http)?;
    Ok(Arc::new(QuickBooksConnector::new(
        context.mode,
        QuickBooksApi::new(http, BearerCredential::from_env(CREDENTIAL_ENV)),
    )))
}

fn realm_schema() -> Value {
    json!({"type": "string", "pattern": "^[0-9]+$", "maxLength": 32, "description": "The QuickBooks company id (realmId)."})
}

fn query_page_schema() -> Value {
    object_schema(
        json!({
            "realm_id": realm_schema(),
            "start_position": {"type": "integer", "minimum": 1, "default": 1},
            "max_results": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 100},
        }),
        &["realm_id"],
    )
}

fn report_schema(needs_range: bool) -> Value {
    let mut properties = json!({
        "realm_id": realm_schema(),
        "start_date": date_schema("The first day of the period."),
        "end_date": date_schema("The last day of the period."),
        "accounting_method": {"type": "string", "enum": ["Accrual", "Cash"]},
    });
    if needs_range {
        object_schema(properties, &["realm_id", "start_date", "end_date"])
    } else {
        properties["start_date"] = date_schema("Optional: the first day of the period.");
        object_schema(properties, &["realm_id", "end_date"])
    }
}

fn line_schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "array", "minItems": 1, "maxItems": MAX_LINES, "items": object_schema(properties, required)})
}

const MAX_LINES: usize = 100;

#[async_trait]
impl ConnectorHandler for QuickBooksConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        // No read tier: every tool is write-gated (module documentation), so
        // `read-only` mode serves nothing.
        if self.mode != AccessMode::WriteGated {
            return Vec::new();
        }
        let mut tools = vec![
            tool(
                "quickbooks.accounts.list",
                "The chart of accounts with current balances.",
                query_page_schema(),
            ),
            tool(
                "quickbooks.bills.list",
                "Vendor bills with their expense lines and accounts.",
                query_page_schema(),
            ),
            tool(
                "quickbooks.reports.balance_sheet",
                "The balance sheet as of end_date.",
                report_schema(false),
            ),
            tool(
                "quickbooks.reports.profit_and_loss",
                "Profit and loss for the period.",
                report_schema(true),
            ),
            tool(
                "quickbooks.reports.general_ledger",
                "General ledger entries for the period, by account.",
                report_schema(true),
            ),
            tool(
                "quickbooks.reports.trial_balance",
                "The trial balance for the period.",
                report_schema(true),
            ),
        ];
        tools.extend([
            tool(
                "quickbooks.journal_entries.create",
                "Post a balanced USD journal entry (debits equal credits equal total_usd). Write-gated: held for spend.approve.",
                object_schema(
                    json!({
                        "realm_id": realm_schema(),
                        "txn_date": date_schema("The entry's date (default: today in the company's time zone)."),
                        "doc_number": {"type": "string", "maxLength": 21},
                        "private_note": {"type": "string", "maxLength": 4000},
                        "total_usd": usd_schema("The entry's total: the sum of the debit lines, which must equal the sum of the credit lines."),
                        "lines": line_schema(json!({
                            "posting_type": {"type": "string", "enum": ["Debit", "Credit"]},
                            "account_id": id_schema("The account (Account.Id)."),
                            "amount_usd": usd_schema("The line amount."),
                            "description": {"type": "string", "maxLength": 4000},
                        }), &["posting_type", "account_id", "amount_usd"]),
                    }),
                    &["realm_id", "total_usd", "lines"],
                ),
            ),
            tool(
                "quickbooks.bills.categorize",
                "Re-point vendor bill expense lines to other accounts. Write-gated: held for spend.approve.",
                object_schema(
                    json!({
                        "realm_id": realm_schema(),
                        "bill_id": id_schema("The bill (Bill.Id)."),
                        "lines": line_schema(json!({
                            "line_id": id_schema("The bill line (Line.Id)."),
                            "account_id": id_schema("The account the line is categorized to."),
                        }), &["line_id", "account_id"]),
                    }),
                    &["realm_id", "bill_id", "lines"],
                ),
            ),
            tool(
                "quickbooks.invoices.create",
                "Create an unsent USD customer invoice. Write-gated: held for spend.approve.",
                object_schema(
                    json!({
                        "realm_id": realm_schema(),
                        "customer_id": id_schema("The customer (Customer.Id)."),
                        "txn_date": date_schema("The invoice date."),
                        "due_date": date_schema("The due date."),
                        "lines": line_schema(json!({
                            "item_id": id_schema("The product or service (Item.Id)."),
                            "amount_usd": usd_schema("The line amount."),
                            "description": {"type": "string", "maxLength": 4000},
                        }), &["item_id", "amount_usd"]),
                    }),
                    &["realm_id", "customer_id", "lines"],
                ),
            ),
        ]);
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let name = call.name.as_str();
        if !READ_TOOLS.contains(&name) && !WRITE_TOOLS.contains(&name) {
            return Err(ToolError::failed(format!(
                "the quickbooks connector has no tool {name}"
            )));
        }
        // Every tool, read or write, runs only as the approved execution of
        // the process the executor started; any other call sends nothing.
        let Some(key) = call.approved_execution.as_deref() else {
            return Err(write_tool_not_executed_here(name));
        };
        let arguments = &call.arguments;
        match name {
            "quickbooks.accounts.list" => accounts(&self.api, arguments).await,
            "quickbooks.bills.list" => bills(&self.api, arguments).await,
            "quickbooks.reports.balance_sheet" => {
                report(&self.api, arguments, "BalanceSheet", false).await
            }
            "quickbooks.reports.profit_and_loss" => {
                report(&self.api, arguments, "ProfitAndLoss", true).await
            }
            "quickbooks.reports.general_ledger" => {
                report(&self.api, arguments, "GeneralLedger", true).await
            }
            "quickbooks.reports.trial_balance" => {
                report(&self.api, arguments, "TrialBalance", true).await
            }
            write_tool => write(&self.api, write_tool, arguments, key).await,
        }
    }
}

/// The company id: digits only (Intuit realm ids are numeric), so it is a
/// safe path segment.
fn realm<'a>(args: &Args<'a>) -> Result<&'a str, ToolError> {
    let realm = args.req_str("realm_id")?;
    if realm.len() > 32 || !realm.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ToolError::InvalidArguments(
            "`realm_id` must be the numeric QuickBooks company id".into(),
        ));
    }
    Ok(realm)
}

/// Run `select * from <entity>` with paging, returning the entity array and
/// the page.
async fn query_entity(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
    entity: &str,
) -> Result<(Vec<Value>, Value), ToolError> {
    let args = Args::new(arguments, &["realm_id", "start_position", "max_results"])?;
    let realm = realm(&args)?;
    let start = args.opt_u64("start_position", 1, 1_000_000_000)?.unwrap_or(1);
    let max = args.opt_u64("max_results", 1, 1000)?.unwrap_or(100);
    // The statement is built only from constants and checked integers.
    let statement = format!("select * from {entity} STARTPOSITION {start} MAXRESULTS {max}");
    let path = format!(
        "/company/{realm}/query{}",
        query(&[
            ("query", statement),
            ("minorversion", MINOR_VERSION.to_string())
        ])
    );
    let body = api.get(&path).await?;
    let rows = body
        .pointer(&format!("/QueryResponse/{entity}"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // A full page may have more after it; a short one is the last.
    let next = (rows.len() as u64 == max).then(|| start + max);
    let page = json!({"has_more": next.is_some(), "next_start_position": next});
    Ok((rows, page))
}

fn reference(value: &Value, pointer: &str) -> Value {
    match value.pointer(pointer) {
        Some(reference) => {
            json!({"id": text(reference, "/value"), "name": text(reference, "/name")})
        }
        None => Value::Null,
    }
}

async fn accounts(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let (rows, page) = query_entity(api, arguments, "Account").await?;
    let records = rows
        .iter()
        .map(|account| {
            json!({
                "source": "quickbooks",
                "kind": "account",
                "source_id": text(account, "/Id"),
                "name": text(account, "/Name"),
                "fully_qualified_name": text(account, "/FullyQualifiedName"),
                "number": text(account, "/AcctNum"),
                "classification": text(account, "/Classification"),
                "type": text(account, "/AccountType"),
                "subtype": text(account, "/AccountSubType"),
                "currency": currency_at(account, "/CurrencyRef/value"),
                "balance": decimal_at(account, "/CurrentBalance"),
                "active": account.get("Active").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(list_output(CONNECTOR, "account", records, page))
}

fn bill_record(bill: &Value) -> Value {
    let lines: Vec<Value> = bill
        .get("Line")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|line| {
            json!({
                "line_id": text(line, "/Id"),
                "description": text(line, "/Description"),
                "amount": decimal_at(line, "/Amount"),
                "detail_type": text(line, "/DetailType"),
                "account": reference(line, "/AccountBasedExpenseLineDetail/AccountRef"),
            })
        })
        .collect();
    json!({
        "source": "quickbooks",
        "kind": "bill",
        "source_id": text(bill, "/Id"),
        "sync_token": text(bill, "/SyncToken"),
        "number": text(bill, "/DocNumber"),
        "vendor": reference(bill, "/VendorRef"),
        "date": date_prefix(bill, "/TxnDate"),
        "due_on": date_prefix(bill, "/DueDate"),
        "currency": currency_at(bill, "/CurrencyRef/value"),
        "total": decimal_at(bill, "/TotalAmt"),
        "balance": decimal_at(bill, "/Balance"),
        "lines": lines,
    })
}

async fn bills(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let (rows, page) = query_entity(api, arguments, "Bill").await?;
    Ok(list_output(
        CONNECTOR,
        "bill",
        rows.iter().map(bill_record).collect(),
        page,
    ))
}

/// GET `reports/<name>` for the period; `needs_start` reports cover a range.
/// <https://developer.intuit.com/app/developer/qbo/docs/api/accounting/report-entities/profitandloss>
async fn report(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
    name: &str,
    needs_start: bool,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["realm_id", "start_date", "end_date", "accounting_method"],
    )?;
    let realm = realm(&args)?;
    let end = args.req_date("end_date")?;
    let start = if needs_start {
        Some(args.req_date("start_date")?)
    } else {
        args.opt_date("start_date")?
    };
    if start.is_some_and(|start| start > end) {
        return Err(ToolError::InvalidArguments(
            "`start_date` is after `end_date`".into(),
        ));
    }
    let mut pairs = Vec::new();
    if let Some(start) = start {
        pairs.push(("start_date", start.to_string()));
    }
    pairs.push(("end_date", end.to_string()));
    if let Some(method) = args.opt_enum("accounting_method", &["Accrual", "Cash"])? {
        pairs.push(("accounting_method", method.to_string()));
    }
    pairs.push(("minorversion", MINOR_VERSION.to_string()));
    let body = api.get(&format!("/company/{realm}/reports/{name}{}", query(&pairs))).await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "report",
        "record": qbo_report(&body),
    })))
}

fn write_path(realm: &str, entity: &str, idempotency_key: &str, update: bool) -> String {
    let mut pairs = Vec::new();
    if update {
        pairs.push(("operation", "update".to_string()));
    }
    pairs.push(("minorversion", MINOR_VERSION.to_string()));
    pairs.push(("requestid", idempotency_key.to_string()));
    format!("/company/{realm}/{entity}{}", query(&pairs))
}

/// `quickbooks.journal_entries.create`: a USD journal entry whose debit lines
/// and credit lines each sum to `total_usd` (an unbalanced entry is refused
/// before anything is sent).
/// <https://developer.intuit.com/app/developer/qbo/docs/api/accounting/all-entities/journalentry#create-a-journalentry>
pub async fn create_journal_entry(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "realm_id",
            "txn_date",
            "doc_number",
            "private_note",
            "total_usd",
            "lines",
        ],
    )?;
    let realm = realm(&args)?;
    let total = args.req_usd_cents("total_usd")?;
    let txn_date = args.opt_date("txn_date")?;
    let doc_number = args.opt_text("doc_number", 21)?;
    let note = args.opt_text("private_note", 4000)?;
    check_idempotency_key(idempotency_key)?;
    let (mut debits, mut credits) = (0i64, 0i64);
    let mut lines = Vec::new();
    for line in args.req_objects("lines", MAX_LINES)? {
        let line = Args::new(
            line,
            &["posting_type", "account_id", "amount_usd", "description"],
        )?;
        let posting = line.opt_enum("posting_type", &["Debit", "Credit"])?.ok_or_else(|| {
            ToolError::InvalidArguments("each line needs a `posting_type`".into())
        })?;
        let amount = line.req_usd_cents("amount_usd")?;
        if posting == "Debit" {
            debits += amount
        } else {
            credits += amount
        }
        let mut detail = json!({
            "Amount": cents_to_json_number(amount),
            "DetailType": "JournalEntryLineDetail",
            "JournalEntryLineDetail": {"PostingType": posting, "AccountRef": {"value": line.req_id("account_id")?}},
        });
        if let Some(description) = line.opt_text("description", 4000)? {
            detail["Description"] = Value::String(description.to_string());
        }
        lines.push(detail);
    }
    if debits != total || credits != total {
        return Err(ToolError::InvalidArguments(format!(
            "the entry is not balanced at total_usd: debits {}, credits {}, total {}",
            super::support::cents_to_decimal(debits),
            super::support::cents_to_decimal(credits),
            super::support::cents_to_decimal(total)
        )));
    }
    let mut entry = json!({"Line": lines, "CurrencyRef": {"value": "USD"}});
    if let Some(date) = txn_date {
        entry["TxnDate"] = Value::String(date.to_string());
    }
    if let Some(number) = doc_number {
        entry["DocNumber"] = Value::String(number.to_string());
    }
    if let Some(note) = note {
        entry["PrivateNote"] = Value::String(note.to_string());
    }
    let created = api
        .post_json(
            &write_path(realm, "journalentry", idempotency_key, false),
            &entry,
        )
        .await?;
    let record = created.get("JournalEntry").cloned().unwrap_or(Value::Null);
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "journal_entry",
        "record": {
            "source": "quickbooks",
            "source_id": text(&record, "/Id"),
            "date": date_prefix(&record, "/TxnDate"),
            "currency": currency_at(&record, "/CurrencyRef/value"),
            "total": decimal_at(&record, "/TotalAmt"),
        },
        "raw": created,
    })))
}

/// `quickbooks.bills.categorize`: read the bill, point each named
/// account-based expense line at its new account, and send the bill back as a
/// full update with the `SyncToken` read (so a bill changed meanwhile is
/// refused by Intuit rather than overwritten).
/// <https://developer.intuit.com/app/developer/qbo/docs/api/accounting/all-entities/bill#full-update-a-bill>
pub async fn categorize_bill(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["realm_id", "bill_id", "lines"])?;
    let realm = realm(&args)?;
    let bill_id = args.req_id("bill_id")?;
    let mut changes = Vec::new();
    for line in args.req_objects("lines", MAX_LINES)? {
        let line = Args::new(line, &["line_id", "account_id"])?;
        changes.push((
            line.req_id("line_id")?.to_string(),
            line.req_id("account_id")?.to_string(),
        ));
    }
    check_idempotency_key(idempotency_key)?;
    let read = api
        .get(&format!(
            "/company/{realm}/bill/{bill_id}{}",
            query(&[("minorversion", MINOR_VERSION.to_string())])
        ))
        .await?;
    let mut bill = read
        .get("Bill")
        .cloned()
        .ok_or_else(|| ToolError::failed("QuickBooks returned no Bill"))?;
    let Some(bill_lines) = bill.get_mut("Line").and_then(Value::as_array_mut) else {
        return Err(ToolError::failed("the bill has no lines"));
    };
    for (line_id, account_id) in &changes {
        let line = bill_lines
            .iter_mut()
            .find(|line| line.get("Id").and_then(Value::as_str) == Some(line_id.as_str()))
            .ok_or_else(|| {
                ToolError::InvalidArguments(format!("the bill has no line {line_id}"))
            })?;
        let reference =
            line.pointer_mut("/AccountBasedExpenseLineDetail/AccountRef").ok_or_else(|| {
                ToolError::InvalidArguments(format!(
                    "line {line_id} is not an account-based expense line"
                ))
            })?;
        *reference = json!({"value": account_id});
    }
    let updated = api.post_json(&write_path(realm, "bill", idempotency_key, true), &bill).await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "bill",
        "record": bill_record(updated.get("Bill").unwrap_or(&Value::Null)),
        "raw": updated,
    })))
}

/// `quickbooks.invoices.create`: a USD invoice to a customer, created without
/// being emailed. <https://developer.intuit.com/app/developer/qbo/docs/api/accounting/all-entities/invoice#create-an-invoice>
pub async fn create_invoice(
    api: &QuickBooksApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["realm_id", "customer_id", "txn_date", "due_date", "lines"],
    )?;
    let realm = realm(&args)?;
    let customer = args.req_id("customer_id")?;
    let txn_date = args.opt_date("txn_date")?;
    let due_date = args.opt_date("due_date")?;
    let mut lines = Vec::new();
    for line in args.req_objects("lines", MAX_LINES)? {
        let line = Args::new(line, &["item_id", "amount_usd", "description"])?;
        let mut detail = json!({
            "Amount": cents_to_json_number(line.req_usd_cents("amount_usd")?),
            "DetailType": "SalesItemLineDetail",
            "SalesItemLineDetail": {"ItemRef": {"value": line.req_id("item_id")?}},
        });
        if let Some(description) = line.opt_text("description", 4000)? {
            detail["Description"] = Value::String(description.to_string());
        }
        lines.push(detail);
    }
    check_idempotency_key(idempotency_key)?;
    let mut invoice = json!({
        "CustomerRef": {"value": customer},
        "CurrencyRef": {"value": "USD"},
        "EmailStatus": "NotSet",
        "Line": lines,
    });
    if let Some(date) = txn_date {
        invoice["TxnDate"] = Value::String(date.to_string());
    }
    if let Some(date) = due_date {
        invoice["DueDate"] = Value::String(date.to_string());
    }
    let created = api
        .post_json(
            &write_path(realm, "invoice", idempotency_key, false),
            &invoice,
        )
        .await?;
    let record = created.get("Invoice").cloned().unwrap_or(Value::Null);
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "invoice",
        "record": {
            "source": "quickbooks",
            "source_id": text(&record, "/Id"),
            "number": text(&record, "/DocNumber"),
            "customer": reference(&record, "/CustomerRef"),
            "currency": currency_at(&record, "/CurrencyRef/value"),
            "total": decimal_at(&record, "/TotalAmt"),
            "due_on": date_prefix(&record, "/DueDate"),
        },
        "raw": created,
    })))
}

/// Run write tool `name` as an approved proposal's execution, under its
/// idempotency key `key` (the proposal id, [`crate::approved`]). Only
/// [`ConnectorHandler::call_tool`] calls this, and only for a call the server
/// marked as the approved execution.
async fn write(
    api: &QuickBooksApi,
    name: &str,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    match name {
        "quickbooks.journal_entries.create" => create_journal_entry(api, arguments, key).await,
        "quickbooks.bills.categorize" => categorize_bill(api, arguments, key).await,
        "quickbooks.invoices.create" => create_invoice(api, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}
