// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `stripe` connector (`stripe-finance` Extension): Stripe's REST API
//! (<https://docs.stripe.com/api>) with a restricted key in `STRIPE_API_KEY`,
//! sent as a bearer token (<https://docs.stripe.com/api/authentication>).
//!
//! Read tools list Stripe objects with Stripe's cursor pagination (`limit` up
//! to 100 and `starting_after`, <https://docs.stripe.com/api/pagination>);
//! the next page's cursor is the last record's id when `has_more` is true.
//!
//! Write tools ([`create_refund`], [`create_credit_note`],
//! [`submit_dispute_evidence`]) send Stripe's `Idempotency-Key` header
//! (<https://docs.stripe.com/api/idempotent_requests>), so the executor of an
//! approved proposal can retry with the proposal id without refunding twice.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{currency_at, minor_at, unix_date, unix_instant};
use super::support::{
    Args, BearerCredential, authorized, check_idempotency_key, date_schema, form_body, id_schema,
    limit_schema, list_output, object_schema, query, send, text, tool, usd_schema,
    write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "stripe";

/// Stripe's API origin.
pub const API_BASE: &str = "https://api.stripe.com";

/// The environment variable the manifest injects the restricted key as.
pub const CREDENTIAL_ENV: &str = "STRIPE_API_KEY";

/// The read tools, as `[connector_policy] read_only_tools` lists them.
pub const READ_TOOLS: &[&str] = &[
    "stripe.balance.get",
    "stripe.balance_transactions.list",
    "stripe.customers.get",
    "stripe.invoices.list",
    "stripe.invoices.get",
    "stripe.subscriptions.list",
    "stripe.disputes.list",
    "stripe.events.list",
    "stripe.payouts.list",
    "stripe.radar.early_fraud_warnings.list",
];

/// The write tools, as `[connector_policy] write_gated_tools` lists them.
pub const WRITE_TOOLS: &[&str] = &[
    "stripe.refunds.create",
    "stripe.credit_notes.create",
    "stripe.disputes.submit_evidence",
];

const PROVIDER: &str = "Stripe";

/// The Stripe API as a write function needs it: the client and the key.
#[derive(Clone, Debug)]
pub struct StripeApi {
    http: SaasHttpClient,
    credential: BearerCredential,
}

impl StripeApi {
    /// The API over `http` (bound to [`API_BASE`] in production) with
    /// `credential`.
    pub fn new(http: SaasHttpClient, credential: BearerCredential) -> Self {
        Self { http, credential }
    }

    async fn get(&self, path: &str) -> Result<Value, ToolError> {
        let request = authorized(&self.http, Method::GET, path, &self.credential)?;
        send(&self.http, PROVIDER, request).await
    }

    async fn post_form(
        &self,
        path: &str,
        form: &[(String, String)],
        idempotency_key: &str,
    ) -> Result<Value, ToolError> {
        check_idempotency_key(idempotency_key)?;
        let request = authorized(&self.http, Method::POST, path, &self.credential)?
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header("Idempotency-Key", idempotency_key)
            .body(form_body(form));
        send(&self.http, PROVIDER, request).await
    }
}

/// The `stripe` connector handler.
pub struct StripeConnector {
    mode: AccessMode,
    api: StripeApi,
}

impl StripeConnector {
    /// A handler over `api`.
    pub fn new(mode: AccessMode, api: StripeApi) -> Self {
        Self { mode, api }
    }
}

/// The registry constructor: [`API_BASE`] and the key in [`CREDENTIAL_ENV`].
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(API_BASE)?, &context.http)?;
    Ok(Arc::new(StripeConnector::new(
        context.mode,
        StripeApi::new(http, BearerCredential::from_env(CREDENTIAL_ENV)),
    )))
}

fn page_schema(extra: Value) -> Value {
    let mut properties = json!({
        "limit": limit_schema(100, 25),
        "starting_after": id_schema("The last id of the previous page (its `page.next_cursor`)."),
    });
    if let (Some(target), Some(extra)) = (properties.as_object_mut(), extra.as_object()) {
        target.extend(extra.clone());
    }
    object_schema(properties, &[])
}

fn read_tools() -> Vec<ToolDefinition> {
    vec![
        tool(
            "stripe.balance.get",
            "The account's available and pending balance per currency.",
            object_schema(json!({}), &[]),
        ),
        tool(
            "stripe.balance_transactions.list",
            "Balance transactions (charges, refunds, fees, payouts) as ledger entries, newest first.",
            page_schema(json!({
                "created_from": date_schema("Only transactions created on or after this UTC date."),
                "payout": id_schema("Only the transactions settled by this payout (po_…)."),
            })),
        ),
        tool(
            "stripe.customers.get",
            "One customer.",
            object_schema(
                json!({"customer": id_schema("The customer id (cus_…).")}),
                &["customer"],
            ),
        ),
        tool(
            "stripe.invoices.list",
            "Invoices, newest first.",
            page_schema(json!({
                "status": {"type": "string", "enum": ["draft", "open", "paid", "uncollectible", "void"]},
                "customer": id_schema("Only this customer's invoices (cus_…)."),
                "created_from": date_schema("Only invoices created on or after this UTC date."),
            })),
        ),
        tool(
            "stripe.invoices.get",
            "One invoice with its lines.",
            object_schema(
                json!({"invoice": id_schema("The invoice id (in_…).")}),
                &["invoice"],
            ),
        ),
        tool(
            "stripe.subscriptions.list",
            "Subscriptions with each one's monthly recurring revenue, and this page's MRR per currency.",
            page_schema(json!({
                "status": {"type": "string", "enum": ["active", "past_due", "unpaid", "canceled", "incomplete", "incomplete_expired", "trialing", "paused", "all"]},
                "customer": id_schema("Only this customer's subscriptions (cus_…)."),
            })),
        ),
        tool(
            "stripe.disputes.list",
            "Disputes (chargebacks) with their evidence deadlines.",
            page_schema(json!({"charge": id_schema("Only the disputes of this charge (ch_…).")})),
        ),
        tool(
            "stripe.events.list",
            "Account events (the last 30 days), newest first.",
            page_schema(json!({
                "type": {"type": "string", "pattern": "^[a-z0-9_.*]+$", "description": "An event type such as invoice.payment_failed, or a prefix wildcard such as charge.dispute.*."},
            })),
        ),
        tool(
            "stripe.payouts.list",
            "Payouts to the bank account, newest first.",
            page_schema(json!({
                "status": {"type": "string", "enum": ["pending", "paid", "failed", "canceled"]},
                "arrival_from": date_schema("Only payouts arriving on or after this UTC date."),
            })),
        ),
        tool(
            "stripe.radar.early_fraud_warnings.list",
            "Radar early fraud warnings.",
            page_schema(json!({"charge": id_schema("Only the warnings of this charge (ch_…).")})),
        ),
    ]
}

fn write_tools() -> Vec<ToolDefinition> {
    vec![
        tool(
            "stripe.refunds.create",
            "Refund a USD charge in whole or in part. Write-gated: held for spend.approve, run only once approved.",
            object_schema(
                json!({
                    "charge": id_schema("The charge to refund (ch_…). Give this or payment_intent."),
                    "payment_intent": id_schema("The payment intent to refund (pi_…). Give this or charge."),
                    "amount_usd": usd_schema("The amount to refund."),
                    "reason": {"type": "string", "enum": ["duplicate", "fraudulent", "requested_by_customer"]},
                }),
                &["amount_usd"],
            ),
        ),
        tool(
            "stripe.credit_notes.create",
            "Issue a credit note against a finalized USD invoice. Write-gated: held for spend.approve.",
            object_schema(
                json!({
                    "invoice": id_schema("The invoice (in_…)."),
                    "amount_usd": usd_schema("The credit note's total."),
                    "reason": {"type": "string", "enum": ["duplicate", "fraudulent", "order_change", "product_unsatisfactory"]},
                    "memo": {"type": "string", "maxLength": 500},
                }),
                &["invoice", "amount_usd"],
            ),
        ),
        tool(
            "stripe.disputes.submit_evidence",
            "Attach text evidence to a dispute and, by default, submit it to the bank. Write-gated: held for spend.approve.",
            object_schema(
                json!({
                    "dispute": id_schema("The dispute (dp_…)."),
                    "evidence": {
                        "type": "object",
                        "description": "Evidence fields as Stripe names them (customer_communication, uncategorized_text, …); values are text or uploaded file ids.",
                        "propertyNames": {"enum": EVIDENCE_FIELDS},
                        "additionalProperties": {"type": "string", "maxLength": 20000},
                    },
                    "submit": {"type": "boolean", "default": true, "description": "Submit now (true) or only stage the evidence (false)."},
                }),
                &["dispute", "evidence"],
            ),
        ),
    ]
}

/// The dispute evidence fields Stripe accepts
/// (<https://docs.stripe.com/api/disputes/update#update_dispute-evidence>).
const EVIDENCE_FIELDS: &[&str] = &[
    "access_activity_log",
    "billing_address",
    "cancellation_policy",
    "cancellation_policy_disclosure",
    "cancellation_rebuttal",
    "customer_communication",
    "customer_email_address",
    "customer_name",
    "customer_purchase_ip",
    "customer_signature",
    "duplicate_charge_documentation",
    "duplicate_charge_explanation",
    "duplicate_charge_id",
    "product_description",
    "receipt",
    "refund_policy",
    "refund_policy_disclosure",
    "refund_refusal_explanation",
    "service_date",
    "service_documentation",
    "shipping_address",
    "shipping_carrier",
    "shipping_date",
    "shipping_documentation",
    "shipping_tracking_number",
    "uncategorized_file",
    "uncategorized_text",
];

#[async_trait]
impl ConnectorHandler for StripeConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = read_tools();
        if self.mode == AccessMode::WriteGated {
            tools.extend(write_tools());
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "stripe.balance.get" => balance(&self.api, arguments).await,
            "stripe.balance_transactions.list" => balance_transactions(&self.api, arguments).await,
            "stripe.customers.get" => customer(&self.api, arguments).await,
            "stripe.invoices.list" => invoices(&self.api, arguments).await,
            "stripe.invoices.get" => invoice(&self.api, arguments).await,
            "stripe.subscriptions.list" => subscriptions(&self.api, arguments).await,
            "stripe.disputes.list" => disputes(&self.api, arguments).await,
            "stripe.events.list" => events(&self.api, arguments).await,
            "stripe.payouts.list" => payouts(&self.api, arguments).await,
            "stripe.radar.early_fraud_warnings.list" => fraud_warnings(&self.api, arguments).await,
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => write(&self.api, name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
            other => Err(ToolError::failed(format!(
                "the stripe connector has no tool {other}"
            ))),
        }
    }
}

/// `limit` and `starting_after` of a list call, then `extra`.
fn page_query(args: &Args<'_>, extra: Vec<(&'static str, String)>) -> Result<String, ToolError> {
    let mut pairs = vec![("limit", args.limit("limit", 25, 100)?.to_string())];
    if let Some(cursor) = args.opt_id("starting_after")? {
        pairs.push(("starting_after", cursor.to_string()));
    }
    pairs.extend(extra);
    Ok(query(&pairs))
}

fn day_start(date: chrono::NaiveDate) -> String {
    date.and_hms_opt(0, 0, 0)
        .map_or(0, |time| time.and_utc().timestamp())
        .to_string()
}

/// The `page` of a Stripe list body: `has_more`, and the cursor to pass as
/// `starting_after` for the next page.
fn stripe_page(body: &Value) -> Value {
    let has_more = body.get("has_more").and_then(Value::as_bool).unwrap_or(false);
    let next = if has_more {
        body.get("data")
            .and_then(Value::as_array)
            .and_then(|data| data.last())
            .map_or(Value::Null, |last| text(last, "/id"))
    } else {
        Value::Null
    };
    json!({"has_more": has_more, "next_cursor": next})
}

fn data(body: &Value) -> &[Value] {
    super::support::array(body, "data")
}

fn currency(object: &Value) -> String {
    object.get("currency").and_then(Value::as_str).unwrap_or("usd").to_string()
}

async fn balance(api: &StripeApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/v1/balance").await?;
    // One record per currency, folding the available and pending arrays.
    let mut by_currency: Vec<(String, Value, Value)> = Vec::new();
    for (field, slot) in [("available", 1), ("pending", 2)] {
        for entry in super::support::array(&body, field) {
            let code = currency(entry);
            let amount = minor_at(entry, "/amount", &code);
            match by_currency.iter_mut().find(|(known, ..)| *known == code) {
                Some(row) if slot == 1 => row.1 = amount,
                Some(row) => row.2 = amount,
                None if slot == 1 => by_currency.push((code, amount, Value::Null)),
                None => by_currency.push((code, Value::Null, amount)),
            }
        }
    }
    let records = by_currency
        .into_iter()
        .map(|(code, available, pending)| {
            json!({
                "source": "stripe",
                "kind": "balance",
                "source_id": "balance",
                "currency": code.to_ascii_uppercase(),
                "available": available,
                "pending": pending,
                "livemode": body.get("livemode").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "balance",
        records,
        json!({"has_more": false, "next_cursor": null}),
    ))
}

fn ledger_entry(entry: &Value) -> Value {
    let code = currency(entry);
    json!({
        "source": "stripe",
        "kind": "ledger_entry",
        "source_id": text(entry, "/id"),
        "type": text(entry, "/type"),
        "reporting_category": text(entry, "/reporting_category"),
        "description": text(entry, "/description"),
        "status": text(entry, "/status"),
        "created_at": unix_instant(entry, "/created"),
        "available_on": unix_date(entry, "/available_on"),
        "currency": code.to_ascii_uppercase(),
        "amount": minor_at(entry, "/amount", &code),
        "fee": minor_at(entry, "/fee", &code),
        "net": minor_at(entry, "/net", &code),
        "source_object": entry.get("source").cloned().unwrap_or(Value::Null),
    })
}

async fn balance_transactions(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["limit", "starting_after", "created_from", "payout"],
    )?;
    let mut extra = Vec::new();
    if let Some(date) = args.opt_date("created_from")? {
        extra.push(("created[gte]", day_start(date)));
    }
    if let Some(payout) = args.opt_id("payout")? {
        extra.push(("payout", payout.to_string()));
    }
    let body = api
        .get(&format!(
            "/v1/balance_transactions{}",
            page_query(&args, extra)?
        ))
        .await?;
    let records = data(&body).iter().map(ledger_entry).collect();
    Ok(list_output(
        CONNECTOR,
        "ledger_entry",
        records,
        stripe_page(&body),
    ))
}

fn customer_record(customer: &Value) -> Value {
    let code = currency(customer);
    json!({
        "source": "stripe",
        "kind": "customer",
        "source_id": text(customer, "/id"),
        "name": text(customer, "/name"),
        "email": text(customer, "/email"),
        "created_at": unix_instant(customer, "/created"),
        "currency": currency_at(customer, "/currency"),
        "balance": minor_at(customer, "/balance", &code),
        "delinquent": customer.get("delinquent").cloned().unwrap_or(Value::Null),
    })
}

async fn customer(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["customer"])?;
    let id = args.req_id("customer")?;
    let body = api.get(&format!("/v1/customers/{id}")).await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "customer",
        "record": customer_record(&body),
        "raw": body,
    })))
}

fn invoice_record(invoice: &Value) -> Value {
    let code = currency(invoice);
    json!({
        "source": "stripe",
        "kind": "invoice",
        "source_id": text(invoice, "/id"),
        "number": text(invoice, "/number"),
        "customer": text(invoice, "/customer"),
        "subscription": text(invoice, "/subscription"),
        "status": text(invoice, "/status"),
        "currency": code.to_ascii_uppercase(),
        "total": minor_at(invoice, "/total", &code),
        "amount_due": minor_at(invoice, "/amount_due", &code),
        "amount_paid": minor_at(invoice, "/amount_paid", &code),
        "amount_remaining": minor_at(invoice, "/amount_remaining", &code),
        "issued_at": unix_instant(invoice, "/created"),
        "due_on": unix_date(invoice, "/due_date"),
        "period_start": unix_date(invoice, "/period_start"),
        "period_end": unix_date(invoice, "/period_end"),
        "hosted_invoice_url": text(invoice, "/hosted_invoice_url"),
    })
}

async fn invoices(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "limit",
            "starting_after",
            "status",
            "customer",
            "created_from",
        ],
    )?;
    let mut extra = Vec::new();
    if let Some(status) = args.opt_enum(
        "status",
        &["draft", "open", "paid", "uncollectible", "void"],
    )? {
        extra.push(("status", status.to_string()));
    }
    if let Some(customer) = args.opt_id("customer")? {
        extra.push(("customer", customer.to_string()));
    }
    if let Some(date) = args.opt_date("created_from")? {
        extra.push(("created[gte]", day_start(date)));
    }
    let body = api.get(&format!("/v1/invoices{}", page_query(&args, extra)?)).await?;
    let records = data(&body).iter().map(invoice_record).collect();
    Ok(list_output(
        CONNECTOR,
        "invoice",
        records,
        stripe_page(&body),
    ))
}

async fn invoice(api: &StripeApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["invoice"])?;
    let id = args.req_id("invoice")?;
    let body = api.get(&format!("/v1/invoices/{id}")).await?;
    let lines: Vec<Value> = body
        .pointer("/lines/data")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|line| {
            let code = currency(line);
            json!({
                "source_id": text(line, "/id"),
                "description": text(line, "/description"),
                "amount": minor_at(line, "/amount", &code),
                "currency": code.to_ascii_uppercase(),
                "quantity": line.get("quantity").cloned().unwrap_or(Value::Null),
                "period_start": unix_date(line, "/period/start"),
                "period_end": unix_date(line, "/period/end"),
            })
        })
        .collect();
    let mut record = invoice_record(&body);
    record["lines"] = Value::Array(lines);
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "invoice",
        "record": record,
        "raw": body,
    })))
}

/// One subscription item's monthly recurring amount in minor units: its
/// price's `unit_amount` times its quantity, scaled from the price's
/// `recurring.interval` × `interval_count` to one month (a year is 12 months,
/// a week 12/52 of one, a day 12/365), rounded half up. `None` for an item
/// without a recurring unit price (metered or tiered prices).
/// <https://docs.stripe.com/api/subscription_items/object>
fn monthly_minor(item: &Value) -> Option<i64> {
    let unit = item.pointer("/price/unit_amount").and_then(Value::as_i64)?;
    let quantity = item.get("quantity").and_then(Value::as_i64).unwrap_or(1);
    let count = item
        .pointer("/price/recurring/interval_count")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);
    let (numerator, denominator) =
        match item.pointer("/price/recurring/interval").and_then(Value::as_str)? {
            "month" => (1, count),
            "year" => (1, 12 * count),
            "week" => (52, 12 * count),
            "day" => (365, 12 * count),
            _ => return None,
        };
    let total = i128::from(unit) * i128::from(quantity) * numerator;
    let denominator = i128::from(denominator);
    i64::try_from((2 * total + denominator) / (2 * denominator)).ok()
}

/// Statuses whose subscriptions count towards MRR: billing and collecting
/// (`active`) or billing and failing to collect (`past_due`). Trials and
/// cancelled, paused or incomplete subscriptions do not.
const MRR_STATUSES: &[&str] = &["active", "past_due"];

async fn subscriptions(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["limit", "starting_after", "status", "customer"],
    )?;
    let mut extra = Vec::new();
    if let Some(status) = args.opt_enum(
        "status",
        &[
            "active",
            "past_due",
            "unpaid",
            "canceled",
            "incomplete",
            "incomplete_expired",
            "trialing",
            "paused",
            "all",
        ],
    )? {
        extra.push(("status", status.to_string()));
    }
    if let Some(customer) = args.opt_id("customer")? {
        extra.push(("customer", customer.to_string()));
    }
    let body = api.get(&format!("/v1/subscriptions{}", page_query(&args, extra)?)).await?;
    let mut mrr: Vec<(String, i64)> = Vec::new();
    let mut counted = 0usize;
    let records: Vec<Value> = data(&body)
        .iter()
        .map(|subscription| {
            let code = currency(subscription);
            let items = subscription.pointer("/items/data").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            let monthly: Option<i64> = items.iter().map(monthly_minor).sum();
            let status = subscription.get("status").and_then(Value::as_str).unwrap_or_default();
            if let (Some(amount), true) = (monthly, MRR_STATUSES.contains(&status)) {
                counted += 1;
                match mrr.iter_mut().find(|(known, _)| *known == code) {
                    Some(entry) => entry.1 += amount,
                    None => mrr.push((code.clone(), amount)),
                }
            }
            json!({
                "source": "stripe",
                "kind": "subscription",
                "source_id": text(subscription, "/id"),
                "customer": text(subscription, "/customer"),
                "status": status,
                "currency": code.to_ascii_uppercase(),
                "monthly_recurring_amount": monthly.map_or(Value::Null, |m| Value::String(super::normalize::minor_to_decimal(m, &code))),
                "started_at": unix_instant(subscription, "/start_date"),
                "cancel_at_period_end": subscription.get("cancel_at_period_end").cloned().unwrap_or(Value::Null),
                "canceled_at": unix_instant(subscription, "/canceled_at"),
                "cancellation_reason": text(subscription, "/cancellation_details/reason"),
                "cancellation_feedback": text(subscription, "/cancellation_details/feedback"),
            })
        })
        .collect();
    let mut output = list_output(CONNECTOR, "subscription", records, stripe_page(&body));
    let mrr: Map<String, Value> = mrr
        .into_iter()
        .map(|(code, amount)| {
            (
                code.to_ascii_uppercase(),
                Value::String(super::normalize::minor_to_decimal(amount, &code)),
            )
        })
        .collect();
    output.structured["page_metrics"] = json!({
        "mrr_by_currency": mrr,
        "subscriptions_counted": counted,
        "note": "Over this page only, before discounts and taxes; sum the pages for the account's MRR. Counted statuses: active, past_due.",
    });
    Ok(output)
}

async fn disputes(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["limit", "starting_after", "charge"])?;
    let mut extra = Vec::new();
    if let Some(charge) = args.opt_id("charge")? {
        extra.push(("charge", charge.to_string()));
    }
    let body = api.get(&format!("/v1/disputes{}", page_query(&args, extra)?)).await?;
    let records = data(&body)
        .iter()
        .map(|dispute| {
            let code = currency(dispute);
            json!({
                "source": "stripe",
                "kind": "dispute",
                "source_id": text(dispute, "/id"),
                "charge": text(dispute, "/charge"),
                "currency": code.to_ascii_uppercase(),
                "amount": minor_at(dispute, "/amount", &code),
                "reason": text(dispute, "/reason"),
                "status": text(dispute, "/status"),
                "created_at": unix_instant(dispute, "/created"),
                "evidence_due_by": unix_instant(dispute, "/evidence_details/due_by"),
                "evidence_submission_count": dispute.pointer("/evidence_details/submission_count").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "dispute",
        records,
        stripe_page(&body),
    ))
}

async fn events(api: &StripeApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["limit", "starting_after", "type"])?;
    let mut extra = Vec::new();
    if let Some(kind) = args.opt_str("type")? {
        let well_formed = !kind.is_empty()
            && kind.len() <= 100
            && kind.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'*')
            });
        if !well_formed {
            return Err(ToolError::InvalidArguments(
                "`type` must be an event type such as invoice.payment_failed".into(),
            ));
        }
        extra.push(("type", kind.to_string()));
    }
    let body = api.get(&format!("/v1/events{}", page_query(&args, extra)?)).await?;
    let records = data(&body)
        .iter()
        .map(|event| {
            json!({
                "source": "stripe",
                "kind": "event",
                "source_id": text(event, "/id"),
                "type": text(event, "/type"),
                "created_at": unix_instant(event, "/created"),
                "object_type": text(event, "/data/object/object"),
                "object_id": text(event, "/data/object/id"),
            })
        })
        .collect();
    Ok(list_output(CONNECTOR, "event", records, stripe_page(&body)))
}

async fn payouts(api: &StripeApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["limit", "starting_after", "status", "arrival_from"],
    )?;
    let mut extra = Vec::new();
    if let Some(status) = args.opt_enum("status", &["pending", "paid", "failed", "canceled"])? {
        extra.push(("status", status.to_string()));
    }
    if let Some(date) = args.opt_date("arrival_from")? {
        extra.push(("arrival_date[gte]", day_start(date)));
    }
    let body = api.get(&format!("/v1/payouts{}", page_query(&args, extra)?)).await?;
    let records = data(&body)
        .iter()
        .map(|payout| {
            let code = currency(payout);
            json!({
                "source": "stripe",
                "kind": "payout",
                "source_id": text(payout, "/id"),
                "currency": code.to_ascii_uppercase(),
                "amount": minor_at(payout, "/amount", &code),
                "status": text(payout, "/status"),
                "method": text(payout, "/method"),
                "arrival_on": unix_date(payout, "/arrival_date"),
                "created_at": unix_instant(payout, "/created"),
                "balance_transaction": text(payout, "/balance_transaction"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "payout",
        records,
        stripe_page(&body),
    ))
}

async fn fraud_warnings(
    api: &StripeApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["limit", "starting_after", "charge"])?;
    let mut extra = Vec::new();
    if let Some(charge) = args.opt_id("charge")? {
        extra.push(("charge", charge.to_string()));
    }
    let body = api
        .get(&format!(
            "/v1/radar/early_fraud_warnings{}",
            page_query(&args, extra)?
        ))
        .await?;
    let records = data(&body)
        .iter()
        .map(|warning| {
            json!({
                "source": "stripe",
                "kind": "early_fraud_warning",
                "source_id": text(warning, "/id"),
                "charge": text(warning, "/charge"),
                "fraud_type": text(warning, "/fraud_type"),
                "actionable": warning.get("actionable").cloned().unwrap_or(Value::Null),
                "created_at": unix_instant(warning, "/created"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "early_fraud_warning",
        records,
        stripe_page(&body),
    ))
}

/// Refuse unless the Stripe object at `path` is in USD: the amount was
/// approved as USD (`amount_field = "$.amount_usd"`), and Stripe takes a
/// refund or credit note in the currency of what it refunds.
async fn require_usd(api: &StripeApi, path: &str, what: &str) -> Result<(), ToolError> {
    let object = api.get(path).await?;
    match object.get("currency").and_then(Value::as_str) {
        Some(code) if code.eq_ignore_ascii_case("usd") => Ok(()),
        other => Err(ToolError::Failed {
            message: format!(
                "{what} is not in USD ({}): the amount was approved in US dollars, so it is not \
                 sent",
                other.unwrap_or("no currency")
            ),
            details: Some(json!({"currency": other})),
        }),
    }
}

/// `stripe.refunds.create`: refund `amount_usd` of a USD charge (or payment
/// intent), with `idempotency_key` (the proposal id) as Stripe's
/// `Idempotency-Key`. The charge's currency is read first and anything but
/// USD is refused before the refund is sent.
/// <https://docs.stripe.com/api/refunds/create>
pub async fn create_refund(
    api: &StripeApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["charge", "payment_intent", "amount_usd", "reason"],
    )?;
    let amount = args.req_usd_cents("amount_usd")?;
    let reason = args.opt_enum(
        "reason",
        &["duplicate", "fraudulent", "requested_by_customer"],
    )?;
    check_idempotency_key(idempotency_key)?;
    let (field, id, path) = match (args.opt_id("charge")?, args.opt_id("payment_intent")?) {
        (Some(charge), None) => ("charge", charge, format!("/v1/charges/{charge}")),
        (None, Some(intent)) => (
            "payment_intent",
            intent,
            format!("/v1/payment_intents/{intent}"),
        ),
        _ => {
            return Err(ToolError::InvalidArguments(
                "give exactly one of `charge` and `payment_intent`".into(),
            ));
        }
    };
    require_usd(api, &path, &format!("the {field} {id}")).await?;
    let mut form = vec![
        (field.to_string(), id.to_string()),
        ("amount".into(), amount.to_string()),
    ];
    if let Some(reason) = reason {
        form.push(("reason".into(), reason.to_string()));
    }
    let refund = api.post_form("/v1/refunds", &form, idempotency_key).await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "refund",
        "record": {
            "source": "stripe",
            "source_id": text(&refund, "/id"),
            "status": text(&refund, "/status"),
            "currency": currency_at(&refund, "/currency"),
            "amount": minor_at(&refund, "/amount", &currency(&refund)),
            "charge": text(&refund, "/charge"),
        },
        "raw": refund,
    })))
}

/// `stripe.credit_notes.create`: a credit note of `amount_usd` against a USD
/// invoice. <https://docs.stripe.com/api/credit_notes/create>
pub async fn create_credit_note(
    api: &StripeApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["invoice", "amount_usd", "reason", "memo"])?;
    let invoice = args.req_id("invoice")?;
    let amount = args.req_usd_cents("amount_usd")?;
    let reason = args.opt_enum(
        "reason",
        &[
            "duplicate",
            "fraudulent",
            "order_change",
            "product_unsatisfactory",
        ],
    )?;
    let memo = args.opt_text("memo", 500)?;
    check_idempotency_key(idempotency_key)?;
    require_usd(
        api,
        &format!("/v1/invoices/{invoice}"),
        &format!("the invoice {invoice}"),
    )
    .await?;
    let mut form = vec![
        ("invoice".to_string(), invoice.to_string()),
        ("amount".into(), amount.to_string()),
    ];
    if let Some(reason) = reason {
        form.push(("reason".into(), reason.to_string()));
    }
    if let Some(memo) = memo {
        form.push(("memo".into(), memo.to_string()));
    }
    let note = api.post_form("/v1/credit_notes", &form, idempotency_key).await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "credit_note",
        "record": {
            "source": "stripe",
            "source_id": text(&note, "/id"),
            "number": text(&note, "/number"),
            "invoice": text(&note, "/invoice"),
            "status": text(&note, "/status"),
            "currency": currency_at(&note, "/currency"),
            "total": minor_at(&note, "/total", &currency(&note)),
        },
        "raw": note,
    })))
}

/// `stripe.disputes.submit_evidence`: update a dispute's `evidence[…]`
/// fields and, unless `submit` is false, submit it.
/// <https://docs.stripe.com/api/disputes/update>
pub async fn submit_dispute_evidence(
    api: &StripeApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["dispute", "evidence", "submit"])?;
    let dispute = args.req_id("dispute")?;
    let submit = args.opt_bool("submit")?.unwrap_or(true);
    let Some(Value::Object(evidence)) = args.raw("evidence") else {
        return Err(ToolError::InvalidArguments(
            "`evidence` must be an object".into(),
        ));
    };
    if evidence.is_empty() {
        return Err(ToolError::InvalidArguments(
            "`evidence` names no field".into(),
        ));
    }
    check_idempotency_key(idempotency_key)?;
    let mut form = Vec::new();
    for (field, value) in evidence {
        if !EVIDENCE_FIELDS.contains(&field.as_str()) {
            return Err(ToolError::InvalidArguments(format!(
                "`evidence.{field}` is not a Stripe evidence field"
            )));
        }
        match value.as_str() {
            Some(text) if text.chars().count() <= 20_000 => {
                form.push((format!("evidence[{field}]"), text.to_string()));
            }
            _ => {
                return Err(ToolError::InvalidArguments(format!(
                    "`evidence.{field}` must be text of at most 20000 characters"
                )));
            }
        }
    }
    form.push(("submit".into(), submit.to_string()));
    let updated = api
        .post_form(&format!("/v1/disputes/{dispute}"), &form, idempotency_key)
        .await?;
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "dispute",
        "record": {
            "source": "stripe",
            "source_id": text(&updated, "/id"),
            "status": text(&updated, "/status"),
            "evidence_submission_count": updated.pointer("/evidence_details/submission_count").cloned().unwrap_or(Value::Null),
        },
        "raw": updated,
    })))
}

/// Run write tool `name` as an approved proposal's execution, under its
/// idempotency key `key` (the proposal id, [`crate::approved`]). Only
/// [`ConnectorHandler::call_tool`] calls this, and only for a call the server
/// marked as the approved execution.
async fn write(
    api: &StripeApi,
    name: &str,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    match name {
        "stripe.refunds.create" => create_refund(api, arguments, key).await,
        "stripe.credit_notes.create" => create_credit_note(api, arguments, key).await,
        "stripe.disputes.submit_evidence" => submit_dispute_evidence(api, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monthly_recurring_amounts_scale_each_interval_to_a_month() {
        let item = |unit: i64, quantity: i64, interval: &str, count: i64| json!({"quantity": quantity, "price": {"unit_amount": unit, "recurring": {"interval": interval, "interval_count": count}}});
        assert_eq!(monthly_minor(&item(4_900, 3, "month", 1)), Some(14_700));
        assert_eq!(monthly_minor(&item(120_000, 1, "year", 1)), Some(10_000));
        assert_eq!(monthly_minor(&item(9_000, 1, "month", 3)), Some(3_000));
        assert_eq!(monthly_minor(&item(1_000, 1, "week", 1)), Some(4_333));
        assert_eq!(monthly_minor(&item(100, 1, "day", 1)), Some(3_042));
        assert_eq!(
            monthly_minor(&json!({"price": {"unit_amount": null}})),
            None
        );
    }
}
