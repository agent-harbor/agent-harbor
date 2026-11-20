// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `xero` connector (`xero-accounting` Extension): the Xero Accounting API
//! (<https://developer.xero.com/documentation/api/accounting/overview>) with a
//! Xero OAuth 2.0 access token in `XERO_ACCESS_TOKEN`, sent as a bearer token.
//!
//! One token can reach several organisations, so every accounting call names
//! one with the `Xero-Tenant-Id` header
//! (<https://developer.xero.com/documentation/guides/oauth2/tenants>): each
//! tool takes `tenant_id`, and `xero.connections.list` lists the tenants the
//! token was granted. Lists page with `page` (100 records a page,
//! <https://developer.xero.com/documentation/api/accounting/overview#paging>).
//! Write functions create documents in Xero's own `DRAFT` status and send the
//! proposal id as Xero's `Idempotency-Key`
//! (<https://developer.xero.com/documentation/guides/idempotent-requests/idempotency>).

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{currency_at, date_prefix, decimal_at, xero_report};
use super::support::{
    Args, BearerCredential, authorized, cents_to_decimal, cents_to_json_number,
    check_idempotency_key, date_schema, id_schema, is_object_id, list_output, object_schema, query,
    send, text, tool, usd_schema, write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "xero";

/// Xero's API origin (`/connections` and `/api.xro/2.0/…` live under it).
pub const API_BASE: &str = "https://api.xero.com";

/// The environment variable the manifest injects the access token as.
pub const CREDENTIAL_ENV: &str = "XERO_ACCESS_TOKEN";

/// The read tools.
pub const READ_TOOLS: &[&str] = &[
    "xero.connections.list",
    "xero.bank_transactions.list",
    "xero.invoices.list",
    "xero.currencies.list",
    "xero.tracking_categories.list",
    "xero.reports.aged_payables",
    "xero.reports.aged_receivables",
    "xero.reports.profit_and_loss",
    "xero.reports.balance_sheet",
];

/// The write tools.
pub const WRITE_TOOLS: &[&str] = &["xero.bills.create_draft", "xero.credit_notes.create_draft"];

const PROVIDER: &str = "Xero";

/// Xero's page size for the paged endpoints.
const PAGE_SIZE: usize = 100;

/// The Xero API as a write function needs it.
#[derive(Clone, Debug)]
pub struct XeroApi {
    http: SaasHttpClient,
    credential: BearerCredential,
}

impl XeroApi {
    /// The API over `http` (bound to [`API_BASE`] in production).
    pub fn new(http: SaasHttpClient, credential: BearerCredential) -> Self {
        Self { http, credential }
    }

    async fn get(&self, path: &str, tenant: Option<&str>) -> Result<Value, ToolError> {
        let mut request = authorized(&self.http, Method::GET, path, &self.credential)?;
        if let Some(tenant) = tenant {
            request = request.header("Xero-Tenant-Id", tenant);
        }
        send(&self.http, PROVIDER, request).await
    }

    async fn put_json(
        &self,
        path: &str,
        tenant: &str,
        body: &Value,
        idempotency_key: &str,
    ) -> Result<Value, ToolError> {
        check_idempotency_key(idempotency_key)?;
        let request = authorized(&self.http, Method::PUT, path, &self.credential)?
            .header("Xero-Tenant-Id", tenant)
            .header("Idempotency-Key", idempotency_key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        send(&self.http, PROVIDER, request).await
    }
}

/// The `xero` connector handler.
pub struct XeroConnector {
    mode: AccessMode,
    api: XeroApi,
}

impl XeroConnector {
    /// A handler over `api`.
    pub fn new(mode: AccessMode, api: XeroApi) -> Self {
        Self { mode, api }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(API_BASE)?, &context.http)?;
    Ok(Arc::new(XeroConnector::new(
        context.mode,
        XeroApi::new(http, BearerCredential::from_env(CREDENTIAL_ENV)),
    )))
}

fn tenant_schema() -> Value {
    id_schema("The organisation's tenant id (from xero.connections.list).")
}

fn paged_schema(extra: Value) -> Value {
    let mut properties = json!({
        "tenant_id": tenant_schema(),
        "page": {"type": "integer", "minimum": 1, "default": 1},
    });
    if let (Some(target), Some(extra)) = (properties.as_object_mut(), extra.as_object()) {
        target.extend(extra.clone());
    }
    object_schema(properties, &["tenant_id"])
}

fn tenant_only_schema() -> Value {
    object_schema(json!({"tenant_id": tenant_schema()}), &["tenant_id"])
}

const INVOICE_STATUSES: &[&str] = &[
    "DRAFT",
    "SUBMITTED",
    "AUTHORISED",
    "PAID",
    "VOIDED",
    "DELETED",
];

const MAX_LINES: usize = 100;

fn draft_schema(contact: &str, with_due_date: bool) -> Value {
    let mut schema = object_schema(
        json!({
            "tenant_id": tenant_schema(),
            "contact_id": id_schema(contact),
            "date": date_schema("The document date."),
            "due_date": date_schema("The due date."),
            "reference": {"type": "string", "maxLength": 255},
            "total_usd": usd_schema("The document total: the sum of its lines, tax included."),
            "line_items": {
                "type": "array", "minItems": 1, "maxItems": MAX_LINES,
                "items": object_schema(json!({
                    "description": {"type": "string", "minLength": 1, "maxLength": 4000},
                    "amount_usd": usd_schema("The line amount, tax included."),
                    "account_code": {"type": "string", "pattern": "^[A-Za-z0-9_.-]+$", "maxLength": 10},
                    "tax_type": {"type": "string", "pattern": "^[A-Z0-9_]+$", "maxLength": 50},
                }), &["description", "amount_usd", "account_code"]),
            },
        }),
        &["tenant_id", "contact_id", "total_usd", "line_items"],
    );
    if !with_due_date {
        if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            properties.remove("due_date");
        }
    }
    schema
}

#[async_trait]
impl ConnectorHandler for XeroConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            tool(
                "xero.connections.list",
                "The organisations (tenants) this token may access.",
                object_schema(json!({}), &[]),
            ),
            tool(
                "xero.bank_transactions.list",
                "Bank transactions (spend and receive money), with currency and FX rate.",
                paged_schema(json!({})),
            ),
            tool(
                "xero.invoices.list",
                "Sales invoices and bills.",
                paged_schema(
                    json!({"statuses": {"type": "array", "items": {"type": "string", "enum": INVOICE_STATUSES}, "uniqueItems": true}}),
                ),
            ),
            tool(
                "xero.currencies.list",
                "The currencies the organisation trades in.",
                tenant_only_schema(),
            ),
            tool(
                "xero.tracking_categories.list",
                "Tracking categories and their options.",
                tenant_only_schema(),
            ),
            tool(
                "xero.reports.aged_payables",
                "Aged payables for one contact.",
                object_schema(
                    json!({"tenant_id": tenant_schema(), "contact_id": id_schema("The contact."), "date": date_schema("Age as of this date.")}),
                    &["tenant_id", "contact_id"],
                ),
            ),
            tool(
                "xero.reports.aged_receivables",
                "Aged receivables for one contact.",
                object_schema(
                    json!({"tenant_id": tenant_schema(), "contact_id": id_schema("The contact."), "date": date_schema("Age as of this date.")}),
                    &["tenant_id", "contact_id"],
                ),
            ),
            tool(
                "xero.reports.profit_and_loss",
                "Profit and loss for the period.",
                object_schema(
                    json!({"tenant_id": tenant_schema(), "from_date": date_schema("First day."), "to_date": date_schema("Last day.")}),
                    &["tenant_id", "from_date", "to_date"],
                ),
            ),
            tool(
                "xero.reports.balance_sheet",
                "The balance sheet as of a date.",
                object_schema(
                    json!({"tenant_id": tenant_schema(), "date": date_schema("As of this date.")}),
                    &["tenant_id", "date"],
                ),
            ),
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "xero.bills.create_draft",
                    "Create a draft USD bill (accounts payable) in Xero. Write-gated: held for spend.approve.",
                    draft_schema("The supplier.", true),
                ),
                tool(
                    "xero.credit_notes.create_draft",
                    "Create a draft USD customer credit note in Xero. Write-gated: held for spend.approve.",
                    draft_schema("The customer.", false),
                ),
            ]);
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "xero.connections.list" => connections(&self.api, arguments).await,
            "xero.bank_transactions.list" => bank_transactions(&self.api, arguments).await,
            "xero.invoices.list" => invoices(&self.api, arguments).await,
            "xero.currencies.list" => currencies(&self.api, arguments).await,
            "xero.tracking_categories.list" => tracking_categories(&self.api, arguments).await,
            "xero.reports.aged_payables" => {
                aged(&self.api, arguments, "AgedPayablesByContact").await
            }
            "xero.reports.aged_receivables" => {
                aged(&self.api, arguments, "AgedReceivablesByContact").await
            }
            "xero.reports.profit_and_loss" => profit_and_loss(&self.api, arguments).await,
            "xero.reports.balance_sheet" => balance_sheet(&self.api, arguments).await,
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => write(&self.api, name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
            other => Err(ToolError::failed(format!(
                "the xero connector has no tool {other}"
            ))),
        }
    }
}

async fn connections(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/connections", None).await?;
    let records = body
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|connection| {
            json!({
                "source": "xero",
                "kind": "tenant",
                "source_id": text(connection, "/tenantId"),
                "connection_id": text(connection, "/id"),
                "name": text(connection, "/tenantName"),
                "type": text(connection, "/tenantType"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "tenant",
        records,
        json!({"has_more": false, "next_page": null}),
    ))
}

/// The tenant id and the requested page.
fn tenant_page<'a>(args: &Args<'a>) -> Result<(&'a str, u64), ToolError> {
    Ok((
        args.req_id("tenant_id")?,
        args.opt_u64("page", 1, 1_000_000)?.unwrap_or(1),
    ))
}

fn xero_page(records: usize, page: u64) -> Value {
    let more = records == PAGE_SIZE;
    json!({"has_more": more, "next_page": if more { json!(page + 1) } else { Value::Null }})
}

fn contact(value: &Value) -> Value {
    match value.get("Contact") {
        Some(contact) => json!({"id": text(contact, "/ContactID"), "name": text(contact, "/Name")}),
        None => Value::Null,
    }
}

async fn bank_transactions(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id", "page"])?;
    let (tenant, page) = tenant_page(&args)?;
    let body = api
        .get(
            &format!(
                "/api.xro/2.0/BankTransactions{}",
                query(&[("page", page.to_string())])
            ),
            Some(tenant),
        )
        .await?;
    let rows = super::support::array(&body, "BankTransactions");
    let records = rows
        .iter()
        .map(|transaction| {
            let kind = transaction.get("Type").and_then(Value::as_str).unwrap_or_default();
            json!({
                "source": "xero",
                "kind": "bank_transaction",
                "source_id": text(transaction, "/BankTransactionID"),
                "type": kind,
                "direction": if kind.starts_with("RECEIVE") { "in" } else if kind.starts_with("SPEND") { "out" } else { "other" },
                "date": date_prefix(transaction, "/DateString"),
                "contact": contact(transaction),
                "reference": text(transaction, "/Reference"),
                "status": text(transaction, "/Status"),
                "currency": currency_at(transaction, "/CurrencyCode"),
                "currency_rate": decimal_at(transaction, "/CurrencyRate"),
                "subtotal": decimal_at(transaction, "/SubTotal"),
                "total_tax": decimal_at(transaction, "/TotalTax"),
                "total": decimal_at(transaction, "/Total"),
                "bank_account": transaction.get("BankAccount").map_or(Value::Null, |account| json!({
                    "id": text(account, "/AccountID"), "code": text(account, "/Code"), "name": text(account, "/Name"),
                })),
                "reconciled": transaction.get("IsReconciled").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "bank_transaction",
        records,
        xero_page(rows.len(), page),
    ))
}

async fn invoices(api: &XeroApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id", "page", "statuses"])?;
    let (tenant, page) = tenant_page(&args)?;
    let mut pairs = vec![("page", page.to_string())];
    if let Some(statuses) = args.raw("statuses") {
        let statuses = statuses.as_array().filter(|list| !list.is_empty()).ok_or_else(|| {
            ToolError::InvalidArguments("`statuses` must be a non-empty array".into())
        })?;
        let mut names = Vec::new();
        for status in statuses {
            match status.as_str().filter(|name| INVOICE_STATUSES.contains(name)) {
                Some(name) if !names.contains(&name) => names.push(name),
                Some(_) => {}
                None => {
                    return Err(ToolError::InvalidArguments(format!(
                        "`statuses` entries must be among {}",
                        INVOICE_STATUSES.join(", ")
                    )));
                }
            }
        }
        pairs.push(("Statuses", names.join(",")));
    }
    let body = api
        .get(
            &format!("/api.xro/2.0/Invoices{}", query(&pairs)),
            Some(tenant),
        )
        .await?;
    let rows = super::support::array(&body, "Invoices");
    let records = rows
        .iter()
        .map(|invoice| {
            json!({
                "source": "xero",
                "kind": "invoice",
                "source_id": text(invoice, "/InvoiceID"),
                "type": text(invoice, "/Type"),
                "number": text(invoice, "/InvoiceNumber"),
                "reference": text(invoice, "/Reference"),
                "contact": contact(invoice),
                "status": text(invoice, "/Status"),
                "date": date_prefix(invoice, "/DateString"),
                "due_on": date_prefix(invoice, "/DueDateString"),
                "currency": currency_at(invoice, "/CurrencyCode"),
                "currency_rate": decimal_at(invoice, "/CurrencyRate"),
                "total": decimal_at(invoice, "/Total"),
                "amount_due": decimal_at(invoice, "/AmountDue"),
                "amount_paid": decimal_at(invoice, "/AmountPaid"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "invoice",
        records,
        xero_page(rows.len(), page),
    ))
}

async fn currencies(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id"])?;
    let body = api.get("/api.xro/2.0/Currencies", Some(args.req_id("tenant_id")?)).await?;
    let records = super::support::array(&body, "Currencies")
        .iter()
        .map(|currency| {
            json!({
                "source": "xero",
                "kind": "currency",
                "source_id": text(currency, "/Code"),
                "description": text(currency, "/Description"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "currency",
        records,
        json!({"has_more": false, "next_page": null}),
    ))
}

async fn tracking_categories(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id"])?;
    let body = api
        .get(
            "/api.xro/2.0/TrackingCategories",
            Some(args.req_id("tenant_id")?),
        )
        .await?;
    let records = super::support::array(&body, "TrackingCategories")
        .iter()
        .map(|category| {
            let options: Vec<Value> = super::support::array(category, "Options")
                .iter()
                .map(|option| json!({"id": text(option, "/TrackingOptionID"), "name": text(option, "/Name"), "status": text(option, "/Status")}))
                .collect();
            json!({
                "source": "xero",
                "kind": "tracking_category",
                "source_id": text(category, "/TrackingCategoryID"),
                "name": text(category, "/Name"),
                "status": text(category, "/Status"),
                "options": options,
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "tracking_category",
        records,
        json!({"has_more": false, "next_page": null}),
    ))
}

fn report_output(body: &Value) -> ToolOutput {
    ToolOutput::new(json!({"connector": CONNECTOR, "kind": "report", "record": xero_report(body)}))
}

/// <https://developer.xero.com/documentation/api/accounting/reports#aged-payables-by-contact>
async fn aged(
    api: &XeroApi,
    arguments: &Map<String, Value>,
    report: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id", "contact_id", "date"])?;
    let tenant = args.req_id("tenant_id")?;
    let mut pairs = vec![("contactId", args.req_id("contact_id")?.to_string())];
    if let Some(date) = args.opt_date("date")? {
        pairs.push(("date", date.to_string()));
    }
    let body = api
        .get(
            &format!("/api.xro/2.0/Reports/{report}{}", query(&pairs)),
            Some(tenant),
        )
        .await?;
    Ok(report_output(&body))
}

/// <https://developer.xero.com/documentation/api/accounting/reports#profit-and-loss>
async fn profit_and_loss(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id", "from_date", "to_date"])?;
    let tenant = args.req_id("tenant_id")?;
    let (from, to) = (args.req_date("from_date")?, args.req_date("to_date")?);
    if from > to {
        return Err(ToolError::InvalidArguments(
            "`from_date` is after `to_date`".into(),
        ));
    }
    let pairs = [("fromDate", from.to_string()), ("toDate", to.to_string())];
    let body = api
        .get(
            &format!("/api.xro/2.0/Reports/ProfitAndLoss{}", query(&pairs)),
            Some(tenant),
        )
        .await?;
    Ok(report_output(&body))
}

/// <https://developer.xero.com/documentation/api/accounting/reports#balance-sheet>
async fn balance_sheet(
    api: &XeroApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["tenant_id", "date"])?;
    let tenant = args.req_id("tenant_id")?;
    let pairs = [("date", args.req_date("date")?.to_string())];
    let body = api
        .get(
            &format!("/api.xro/2.0/Reports/BalanceSheet{}", query(&pairs)),
            Some(tenant),
        )
        .await?;
    Ok(report_output(&body))
}

/// The document of a draft bill or credit note: USD, `LineAmountTypes =
/// Inclusive` (so the document total is the sum of the line amounts, tax
/// included, and equals the `total_usd` that was approved), one unit per
/// line. Returns the tenant and the document.
fn draft_document(
    arguments: &Map<String, Value>,
    kind: &str,
) -> Result<(String, Value), ToolError> {
    let args = Args::new(
        arguments,
        &[
            "tenant_id",
            "contact_id",
            "date",
            "due_date",
            "reference",
            "total_usd",
            "line_items",
        ],
    )?;
    let tenant = args.req_id("tenant_id")?.to_string();
    let total = args.req_usd_cents("total_usd")?;
    let mut sum = 0i64;
    let mut lines = Vec::new();
    for line in args.req_objects("line_items", MAX_LINES)? {
        let line = Args::new(
            line,
            &["description", "amount_usd", "account_code", "tax_type"],
        )?;
        let amount = line.req_usd_cents("amount_usd")?;
        sum += amount;
        let description = line
            .opt_text("description", 4000)?
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidArguments("each line needs a `description`".into()))?;
        let code = line.req_str("account_code")?;
        if code.len() > 10
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return Err(ToolError::InvalidArguments(
                "`account_code` must be a Xero account code".into(),
            ));
        }
        let mut item = json!({
            "Description": description,
            "Quantity": 1,
            "UnitAmount": cents_to_json_number(amount),
            "AccountCode": code,
        });
        if let Some(tax) = line.opt_str("tax_type")? {
            if tax.is_empty()
                || tax.len() > 50
                || !tax.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(ToolError::InvalidArguments(
                    "`tax_type` must be a Xero tax type code".into(),
                ));
            }
            item["TaxType"] = Value::String(tax.to_string());
        }
        lines.push(item);
    }
    if sum != total {
        return Err(ToolError::InvalidArguments(format!(
            "the line amounts sum to {}, not total_usd {}",
            cents_to_decimal(sum),
            cents_to_decimal(total)
        )));
    }
    let contact = args.req_id("contact_id")?;
    debug_assert!(is_object_id(contact));
    let mut document = json!({
        "Type": kind,
        "Status": "DRAFT",
        "Contact": {"ContactID": contact},
        "CurrencyCode": "USD",
        "LineAmountTypes": "Inclusive",
        "LineItems": lines,
    });
    if let Some(date) = args.opt_date("date")? {
        document["Date"] = Value::String(date.to_string());
    }
    if let Some(date) = args.opt_date("due_date")? {
        document["DueDate"] = Value::String(date.to_string());
    }
    if let Some(reference) = args.opt_text("reference", 255)? {
        document["Reference"] = Value::String(reference.to_string());
    }
    Ok((tenant, document))
}

fn created_document(body: &Value, collection: &str, id_field: &str, kind: &str) -> ToolOutput {
    let document = body.pointer(&format!("/{collection}/0")).unwrap_or(&Value::Null);
    ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": kind,
        "record": {
            "source": "xero",
            "source_id": text(document, &format!("/{id_field}")),
            "type": text(document, "/Type"),
            "status": text(document, "/Status"),
            "currency": currency_at(document, "/CurrencyCode"),
            "total": decimal_at(document, "/Total"),
        },
        "raw": body,
    }))
}

/// `xero.bills.create_draft`: a `DRAFT` accounts-payable invoice (`ACCPAY`).
/// <https://developer.xero.com/documentation/api/accounting/invoices#put-invoices>
pub async fn create_draft_bill(
    api: &XeroApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let (tenant, document) = draft_document(arguments, "ACCPAY")?;
    let body = api
        .put_json(
            "/api.xro/2.0/Invoices",
            &tenant,
            &json!({"Invoices": [document]}),
            idempotency_key,
        )
        .await?;
    Ok(created_document(&body, "Invoices", "InvoiceID", "bill"))
}

/// `xero.credit_notes.create_draft`: a `DRAFT` customer credit note
/// (`ACCRECCREDIT`).
/// <https://developer.xero.com/documentation/api/accounting/creditnotes#put-creditnotes>
pub async fn create_draft_credit_note(
    api: &XeroApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let (tenant, mut document) = draft_document(arguments, "ACCRECCREDIT")?;
    // A credit note has no due date.
    if let Some(object) = document.as_object_mut() {
        if object.remove("DueDate").is_some() {
            return Err(ToolError::InvalidArguments(
                "a credit note takes no `due_date`".into(),
            ));
        }
    }
    let body = api
        .put_json(
            "/api.xro/2.0/CreditNotes",
            &tenant,
            &json!({"CreditNotes": [document]}),
            idempotency_key,
        )
        .await?;
    Ok(created_document(
        &body,
        "CreditNotes",
        "CreditNoteID",
        "credit_note",
    ))
}

/// Run write tool `name` as an approved proposal's execution, under its
/// idempotency key `key` (the proposal id, [`crate::approved`]). Only
/// [`ConnectorHandler::call_tool`] calls this, and only for a call the server
/// marked as the approved execution.
async fn write(
    api: &XeroApi,
    name: &str,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    match name {
        "xero.bills.create_draft" => create_draft_bill(api, arguments, key).await,
        "xero.credit_notes.create_draft" => create_draft_credit_note(api, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}
