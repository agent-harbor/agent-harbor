// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `mercury-brex` connector (`mercury-brex-treasury` Extension): read-only
//! treasury telemetry from two banks, each behind its own client and API
//! base:
//!
//! - **Mercury** (<https://docs.mercury.com/reference>), base
//!   `https://api.mercury.com/api/v1`, a read-only API token in
//!   `MERCURY_API_TOKEN` sent as a bearer token
//!   (<https://docs.mercury.com/reference/getting-started-with-your-api>).
//! - **Brex** (<https://developer.brex.com/openapi/transactions_api/>), base
//!   `https://platform.brexapis.com`, a read-only user token in
//!   `BREX_API_TOKEN` sent as a bearer token
//!   (<https://developer.brex.com/docs/authentication/>).
//!
//! The connector has **no write tool** in either mode: its Extension forbids
//! every tool outside its read tier (`forbidden_tools = ["*"]`), and this
//! server offers nothing that moves money. Either credential may be absent;
//! the other bank's tools still work.
//!
//! Account and routing numbers are left out of the normalised records: a
//! treasury report needs balances and movements, not the numbers that let
//! someone debit the account.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{currency_at, date_prefix, decimal_at, minor_at};
use super::support::{
    Args, BearerCredential, authorized, date_schema, id_schema, limit_schema, list_output,
    object_schema, query, send, text, tool,
};
use crate::handler::{ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "mercury-brex";

/// Mercury's API base.
pub const MERCURY_API_BASE: &str = "https://api.mercury.com/api/v1";

/// Brex's API origin.
pub const BREX_API_BASE: &str = "https://platform.brexapis.com";

/// The environment variable the manifest injects the Mercury token as.
pub const MERCURY_CREDENTIAL_ENV: &str = "MERCURY_API_TOKEN";

/// The environment variable the manifest injects the Brex token as.
pub const BREX_CREDENTIAL_ENV: &str = "BREX_API_TOKEN";

/// The read tools (the only tools).
pub const READ_TOOLS: &[&str] = &[
    "mercury.accounts.list",
    "mercury.accounts.get",
    "mercury.transactions.list",
    "brex.cash_accounts.list",
    "brex.cash_transactions.list",
    "brex.card_accounts.list",
    "brex.card_transactions.list",
];

/// One bank's API.
#[derive(Clone, Debug)]
pub struct BankApi {
    provider: &'static str,
    http: SaasHttpClient,
    credential: BearerCredential,
}

impl BankApi {
    /// The API of `provider` over `http` with `credential`.
    pub fn new(provider: &'static str, http: SaasHttpClient, credential: BearerCredential) -> Self {
        Self {
            provider,
            http,
            credential,
        }
    }

    async fn get(&self, path: &str) -> Result<Value, ToolError> {
        let request = authorized(&self.http, Method::GET, path, &self.credential)?;
        send(&self.http, self.provider, request).await
    }
}

/// The `mercury-brex` connector handler. The access mode changes nothing:
/// there is no write tool to list.
pub struct MercuryBrexConnector {
    mercury: BankApi,
    brex: BankApi,
}

impl MercuryBrexConnector {
    /// A handler over the two banks' APIs.
    pub fn new(mercury: BankApi, brex: BankApi) -> Self {
        Self { mercury, brex }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    // `context.mode` changes nothing here: the connector has no write tool.
    let mercury = SaasHttpClient::new(ApiBase::production(MERCURY_API_BASE)?, &context.http)?;
    let brex = SaasHttpClient::new(ApiBase::production(BREX_API_BASE)?, &context.http)?;
    Ok(Arc::new(MercuryBrexConnector::new(
        BankApi::new(
            "Mercury",
            mercury,
            BearerCredential::from_env(MERCURY_CREDENTIAL_ENV),
        ),
        BankApi::new(
            "Brex",
            brex,
            BearerCredential::from_env(BREX_CREDENTIAL_ENV),
        ),
    )))
}

fn brex_page_schema(with_account: bool) -> Value {
    let mut properties = json!({
        "cursor": {"type": "string", "maxLength": 1024, "description": "The previous page's page.next_cursor."},
        "limit": limit_schema(1000, 100),
        "posted_from": date_schema("Only transactions posted on or after this UTC date."),
    });
    if with_account {
        properties["account_id"] = id_schema("The cash account (from brex.cash_accounts.list).");
        object_schema(properties, &["account_id"])
    } else {
        object_schema(properties, &[])
    }
}

#[async_trait]
impl ConnectorHandler for MercuryBrexConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "mercury.accounts.list",
                "Mercury accounts (checking, savings, treasury) with available and current balances.",
                object_schema(json!({}), &[]),
            ),
            tool(
                "mercury.accounts.get",
                "One Mercury account's balances.",
                object_schema(
                    json!({"account_id": id_schema("The Mercury account id.")}),
                    &["account_id"],
                ),
            ),
            tool(
                "mercury.transactions.list",
                "A Mercury account's transactions for a date range (a settlement statement's lines).",
                object_schema(
                    json!({
                        "account_id": id_schema("The Mercury account id."),
                        "start": date_schema("First day (inclusive)."),
                        "end": date_schema("Last day (inclusive)."),
                        "limit": limit_schema(500, 100),
                        "offset": {"type": "integer", "minimum": 0, "default": 0},
                        "status": {"type": "string", "enum": ["pending", "sent", "cancelled", "failed"]},
                    }),
                    &["account_id"],
                ),
            ),
            tool(
                "brex.cash_accounts.list",
                "Brex business (cash) accounts with balances.",
                object_schema(
                    json!({"cursor": {"type": "string", "maxLength": 1024}}),
                    &[],
                ),
            ),
            tool(
                "brex.cash_transactions.list",
                "A Brex cash account's transactions.",
                brex_page_schema(true),
            ),
            tool(
                "brex.card_accounts.list",
                "Brex card accounts with balances, limits and the current statement period.",
                object_schema(json!({}), &[]),
            ),
            tool(
                "brex.card_transactions.list",
                "Brex card transactions (purchases, refunds, collections) of the primary card account.",
                brex_page_schema(false),
            ),
        ]
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "mercury.accounts.list" => mercury_accounts(&self.mercury, arguments).await,
            "mercury.accounts.get" => mercury_account(&self.mercury, arguments).await,
            "mercury.transactions.list" => mercury_transactions(&self.mercury, arguments).await,
            "brex.cash_accounts.list" => brex_cash_accounts(&self.brex, arguments).await,
            "brex.cash_transactions.list" => brex_transactions(&self.brex, arguments, true).await,
            "brex.card_accounts.list" => brex_card_accounts(&self.brex, arguments).await,
            "brex.card_transactions.list" => brex_transactions(&self.brex, arguments, false).await,
            other => Err(ToolError::failed(format!(
                "the mercury-brex connector has no tool {other}"
            ))),
        }
    }
}

/// A Mercury account as a balance record (Mercury accounts are USD).
/// <https://docs.mercury.com/reference/getaccount>
fn mercury_account_record(account: &Value) -> Value {
    json!({
        "source": "mercury",
        "kind": "bank_account",
        "source_id": text(account, "/id"),
        "name": text(account, "/name"),
        "nickname": text(account, "/nickname"),
        "type": text(account, "/type"),
        "kind_of_account": text(account, "/kind"),
        "status": text(account, "/status"),
        "currency": "USD",
        "available": decimal_at(account, "/availableBalance"),
        "current": decimal_at(account, "/currentBalance"),
    })
}

/// <https://docs.mercury.com/reference/getaccounts>
async fn mercury_accounts(
    api: &BankApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/accounts").await?;
    let records = super::support::array(&body, "accounts")
        .iter()
        .map(mercury_account_record)
        .collect();
    Ok(list_output(
        CONNECTOR,
        "bank_account",
        records,
        json!({"has_more": false}),
    ))
}

async fn mercury_account(
    api: &BankApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["account_id"])?;
    let body = api.get(&format!("/account/{}", args.req_id("account_id")?)).await?;
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "bank_account", "record": mercury_account_record(&body)}),
    ))
}

/// <https://docs.mercury.com/reference/listaccounttransactions>
async fn mercury_transactions(
    api: &BankApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["account_id", "start", "end", "limit", "offset", "status"],
    )?;
    let account = args.req_id("account_id")?;
    let limit = args.limit("limit", 100, 500)?;
    let offset = args.opt_u64("offset", 0, 10_000_000)?.unwrap_or(0);
    let (start, end) = (args.opt_date("start")?, args.opt_date("end")?);
    if let (Some(start), Some(end)) = (start, end) {
        if start > end {
            return Err(ToolError::InvalidArguments("`start` is after `end`".into()));
        }
    }
    let mut pairs = vec![("limit", limit.to_string()), ("offset", offset.to_string())];
    if let Some(start) = start {
        pairs.push(("start", start.to_string()));
    }
    if let Some(end) = end {
        pairs.push(("end", end.to_string()));
    }
    if let Some(status) = args.opt_enum("status", &["pending", "sent", "cancelled", "failed"])? {
        pairs.push(("status", status.to_string()));
    }
    let body = api.get(&format!("/account/{account}/transactions{}", query(&pairs))).await?;
    let rows = super::support::array(&body, "transactions");
    let records: Vec<Value> = rows
        .iter()
        .map(|transaction| {
            let posted = date_prefix(transaction, "/postedAt");
            json!({
                "source": "mercury",
                "kind": "bank_transaction",
                "source_id": text(transaction, "/id"),
                "account_id": account,
                "date": if posted.is_null() { date_prefix(transaction, "/createdAt") } else { posted },
                "posted_at": text(transaction, "/postedAt"),
                "currency": "USD",
                "amount": decimal_at(transaction, "/amount"),
                "description": text(transaction, "/bankDescription"),
                "counterparty": text(transaction, "/counterpartyName"),
                "status": text(transaction, "/status"),
                "type": text(transaction, "/kind"),
                "note": text(transaction, "/note"),
            })
        })
        .collect();
    let total = body.get("total").and_then(Value::as_u64);
    let seen = offset + rows.len() as u64;
    let has_more = total.map_or(rows.len() as u32 == limit, |total| seen < total);
    let page = json!({"has_more": has_more, "next_offset": if has_more { json!(seen) } else { Value::Null }, "total": total});
    Ok(list_output(CONNECTOR, "bank_transaction", records, page))
}

/// A Brex `Money` (`{amount: <minor units>, currency}`) at `pointer`.
/// <https://developer.brex.com/openapi/transactions_api/#tag/Cash-Transactions>
fn brex_money(value: &Value, pointer: &str) -> Value {
    match value.pointer(pointer) {
        Some(money) => {
            let currency = money.get("currency").and_then(Value::as_str).unwrap_or("USD");
            json!({"amount": minor_at(money, "/amount", currency), "currency": currency.to_ascii_uppercase()})
        }
        None => Value::Null,
    }
}

/// Brex list bodies are `{next_cursor, items}`; tolerate a bare array.
fn brex_items(body: &Value) -> &[Value] {
    body.as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| super::support::array(body, "items"))
}

fn brex_page(body: &Value) -> Value {
    let next = text(body, "/next_cursor");
    json!({"has_more": !next.is_null(), "next_cursor": next})
}

/// A pagination cursor is opaque but must not reshape the query: printable
/// ASCII without spaces (it is percent-encoded either way).
fn cursor<'a>(args: &Args<'a>) -> Result<Option<&'a str>, ToolError> {
    match args.opt_str("cursor")? {
        Some(cursor)
            if cursor.is_empty()
                || cursor.len() > 1024
                || !cursor.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            Err(ToolError::InvalidArguments(
                "`cursor` must be the page.next_cursor of a previous page".into(),
            ))
        }
        other => Ok(other),
    }
}

/// <https://developer.brex.com/openapi/transactions_api/#operation/listCashAccounts>
async fn brex_cash_accounts(
    api: &BankApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["cursor"])?;
    let pairs: Vec<(&str, String)> =
        cursor(&args)?.map(|c| ("cursor", c.to_string())).into_iter().collect();
    let body = api.get(&format!("/v2/accounts/cash{}", query(&pairs))).await?;
    let records = brex_items(&body)
        .iter()
        .map(|account| {
            json!({
                "source": "brex",
                "kind": "bank_account",
                "source_id": text(account, "/id"),
                "name": text(account, "/name"),
                "status": text(account, "/status"),
                "primary": account.get("primary").cloned().unwrap_or(Value::Null),
                "currency": currency_at(account, "/current_balance/currency"),
                "available": brex_money(account, "/available_balance"),
                "current": brex_money(account, "/current_balance"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "bank_account",
        records,
        brex_page(&body),
    ))
}

/// <https://developer.brex.com/openapi/transactions_api/#operation/listCardAccounts>
async fn brex_card_accounts(
    api: &BankApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/v2/accounts/card").await?;
    let records = brex_items(&body)
        .iter()
        .map(|account| {
            json!({
                "source": "brex",
                "kind": "card_account",
                "source_id": text(account, "/id"),
                "status": text(account, "/status"),
                "current": brex_money(account, "/current_balance"),
                "available": brex_money(account, "/available_balance"),
                "limit": brex_money(account, "/account_limit"),
                "statement_period": {
                    "start": date_prefix(account, "/current_statement_period/start_date"),
                    "end": date_prefix(account, "/current_statement_period/end_date"),
                },
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "card_account",
        records,
        brex_page(&body),
    ))
}

/// Cash transactions of one account
/// (<https://developer.brex.com/openapi/transactions_api/#operation/listCashTransactions>)
/// or card transactions of the primary card account
/// (<https://developer.brex.com/openapi/transactions_api/#operation/listPrimaryCardTransactions>).
async fn brex_transactions(
    api: &BankApi,
    arguments: &Map<String, Value>,
    cash: bool,
) -> Result<ToolOutput, ToolError> {
    let allowed: &[&str] = if cash {
        &["account_id", "cursor", "limit", "posted_from"]
    } else {
        &["cursor", "limit", "posted_from"]
    };
    let args = Args::new(arguments, allowed)?;
    let path = if cash {
        format!("/v2/transactions/cash/{}", args.req_id("account_id")?)
    } else {
        "/v2/transactions/card/primary".to_string()
    };
    let mut pairs = Vec::new();
    if let Some(cursor) = cursor(&args)? {
        pairs.push(("cursor", cursor.to_string()));
    }
    pairs.push(("limit", args.limit("limit", 100, 1000)?.to_string()));
    if let Some(date) = args.opt_date("posted_from")? {
        pairs.push(("posted_at_start", format!("{date}T00:00:00Z")));
    }
    let body = api.get(&format!("{path}{}", query(&pairs))).await?;
    let account = if cash {
        args.opt_id("account_id")?.map(str::to_string)
    } else {
        None
    };
    let records = brex_items(&body)
        .iter()
        .map(|transaction| {
            let money = brex_money(transaction, "/amount");
            json!({
                "source": "brex",
                "kind": if cash { "bank_transaction" } else { "card_transaction" },
                "source_id": text(transaction, "/id"),
                "account_id": account,
                "card_id": text(transaction, "/card_id"),
                "date": date_prefix(transaction, "/posted_at_date"),
                "initiated_on": date_prefix(transaction, "/initiated_at_date"),
                "currency": money.get("currency").cloned().unwrap_or(Value::Null),
                "amount": money.get("amount").cloned().unwrap_or(Value::Null),
                "description": text(transaction, "/description"),
                "type": text(transaction, "/type"),
                "merchant": text(transaction, "/merchant/raw_descriptor"),
                "transfer_id": text(transaction, "/transfer_id"),
            })
        })
        .collect();
    let kind = if cash {
        "bank_transaction"
    } else {
        "card_transaction"
    };
    Ok(list_output(CONNECTOR, kind, records, brex_page(&body)))
}
