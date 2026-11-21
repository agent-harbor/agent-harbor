// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `salesforce` connector (`salesforce-crm` Extension): the Salesforce
//! REST API (<https://developer.salesforce.com/docs/atlas.en-us.api_rest.meta/api_rest/intro_rest.htm>)
//! with a Salesforce OAuth access token in `SALESFORCE_ACCESS_TOKEN`, sent as
//! a bearer token.
//!
//! **No production API base yet.** Salesforce serves an org's REST API only
//! from that org's My Domain host (`<tenant>.my.salesforce.com`), and a
//! connector's API base is a compile-time constant that nothing at run time
//! may change (`specs/Department-SaaS-Connectors.md` § The connector server,
//! outbound HTTP rule 2). The per-tenant host template that would let the
//! manifest name the tenant host (§ Manifest Validation Rules) is pending
//! human approval and not implemented, so the server built for production
//! has no Salesforce client: it lists its tools and checks their arguments,
//! and every call that would reach Salesforce is a tool error that sends
//! nothing ([`TENANT_HOST_PENDING`]). The read and write functions are
//! complete and transport-independent over a [`JsonApi`]; only this crate's
//! tests, through the test-only base override, construct one.
//!
//! Reads are **bounded SOQL**: the agent never sends SOQL text. A query is
//! built by the pure [`build_soql`] from a structured request over the
//! `Account`, `Opportunity`, `Contact` and `Task` objects, with every value
//! escaped as a SOQL literal and a `LIMIT` that is always present and never
//! above [`MAX_SOQL_ROWS`]. The pipeline hygiene audit flags open
//! opportunities with the pure [`hygiene_findings`].

use std::sync::Arc;

use async_trait::async_trait;
use chrono::NaiveDate;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{date_prefix, decimal_at};
use super::support::{
    Args, JsonApi, check_idempotency_key, date_schema, limit_schema, list_output, object_schema,
    query, text, text_schema, tool, write_output, write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::HttpConfigError;
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "salesforce";

/// The environment variable the manifest injects the access token as.
pub const CREDENTIAL_ENV: &str = "SALESFORCE_ACCESS_TOKEN";

/// The provider name in tool errors.
pub const PROVIDER: &str = "Salesforce";

/// The REST API version every path names
/// (<https://developer.salesforce.com/docs/atlas.en-us.api_rest.meta/api_rest/dome_versions.htm>).
pub const API_VERSION: &str = "v61.0";

/// The read tools.
pub const READ_TOOLS: &[&str] = &["salesforce.soql.query", "salesforce.pipeline.hygiene"];

/// The write tools.
pub const WRITE_TOOLS: &[&str] = &[
    "salesforce.opportunities.update_stage",
    "salesforce.notes.create",
];

/// The write tools a second identical request leaves as the first did.
pub const IDEMPOTENT_WRITE_TOOLS: &[&str] = &["salesforce.opportunities.update_stage"];

/// The hard row cap of every query: the `LIMIT` a query carries is never
/// above it, and an answer is cut to it. It is also Salesforce's default
/// query batch size, so a capped query is answered in one batch
/// (<https://developer.salesforce.com/docs/atlas.en-us.api_rest.meta/api_rest/resources_query.htm>).
pub const MAX_SOQL_ROWS: u32 = 2000;

/// The objects a query may read.
pub const SOQL_OBJECTS: &[&str] = &["Account", "Opportunity", "Contact", "Task"];

const MAX_FIELDS: usize = 50;
const MAX_FILTERS: usize = 20;
const MAX_IN_VALUES: usize = 100;
const OPERATORS: &[&str] = &["=", "!=", "<", "<=", ">", ">=", "LIKE", "IN", "NOT IN"];

/// The tool error of a call that would reach Salesforce in a build with no
/// Salesforce API base.
pub const TENANT_HOST_PENDING: &str = "the salesforce connector cannot reach Salesforce yet: an \
     org's API is served from its own My Domain host, and the per-tenant host template that \
     would name it is pending approval (Department-SaaS-Connectors.md § Manifest Validation \
     Rules). Nothing was sent.";

/// The `salesforce` connector handler. `api` is `None` in every production
/// build (see the module documentation).
pub struct SalesforceConnector {
    mode: AccessMode,
    api: Option<JsonApi>,
}

impl SalesforceConnector {
    /// A handler over `api`, or without a Salesforce client (`None`).
    pub fn new(mode: AccessMode, api: Option<JsonApi>) -> Self {
        Self { mode, api }
    }
}

/// The registry constructor: no client, since there is no compile-time base
/// to bind one to.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    Ok(Arc::new(SalesforceConnector::new(context.mode, None)))
}

fn soql_schema() -> Value {
    let value = json!({"type": ["string", "number", "boolean", "null"]});
    object_schema(
        json!({
            "object": {"type": "string", "enum": SOQL_OBJECTS},
            "fields": {"type": "array", "minItems": 1, "maxItems": MAX_FIELDS, "uniqueItems": true,
                       "items": {"type": "string", "pattern": FIELD_PATTERN}},
            "where": {"type": "array", "maxItems": MAX_FILTERS, "items": {
                "type": "object", "additionalProperties": false, "required": ["field", "op"],
                "properties": {
                    "field": {"type": "string", "pattern": FIELD_PATTERN},
                    "op": {"type": "string", "enum": OPERATORS},
                    "value": value,
                    "values": {"type": "array", "minItems": 1, "maxItems": MAX_IN_VALUES, "items": {"type": ["string", "number"]}},
                    "date": date_schema("A date literal."),
                    "datetime": {"type": "string", "format": "date-time", "description": "A date-time literal (UTC)."},
                }}},
            "order_by": {"type": "string", "pattern": FIELD_PATTERN},
            "descending": {"type": "boolean", "default": false},
            "limit": limit_schema(MAX_SOQL_ROWS, 200),
        }),
        &["object", "fields"],
    )
}

/// The JSON Schema `pattern` of [`is_field_path`].
const FIELD_PATTERN: &str = "^[A-Za-z][A-Za-z0-9_]{0,79}(\\.[A-Za-z][A-Za-z0-9_]{0,79})?$";

/// A field (`Amount`, `Renewal_Date__c`) or one relationship hop
/// (`Account.Name`): letters, digits and `_`, starting with a letter. Nothing
/// else can appear where a field goes, so no function call, subquery,
/// keyword or literal can be smuggled into a query.
pub fn is_field_path(path: &str) -> bool {
    let segment = |s: &str| {
        !s.is_empty()
            && s.len() <= 80
            && s.as_bytes()[0].is_ascii_alphabetic()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let mut parts = path.split('.');
    let first = parts.next().is_some_and(segment);
    let rest: Vec<&str> = parts.collect();
    first && rest.len() <= 1 && rest.iter().all(|s| segment(s))
}

/// `text` as a SOQL string literal: single-quoted, with `\`, `'`, `"` and
/// the control characters SOQL defines escapes for escaped
/// (<https://developer.salesforce.com/docs/atlas.en-us.soql_sosl.meta/soql_sosl/sforce_api_calls_soql_select_quotedstringescapes.htm>).
/// Any other control character is refused.
pub fn soql_string(text: &str) -> Result<String, ToolError> {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_control() => {
                return Err(ToolError::InvalidArguments(
                    "a SOQL string value contains a control character".into(),
                ));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    Ok(out)
}

/// A JSON number as a SOQL number literal: finite, no exponent.
fn soql_number(value: &Value) -> Result<String, ToolError> {
    let text = value.to_string();
    let plain = text.strip_prefix('-').unwrap_or(&text);
    let (whole, fraction) = plain.split_once('.').unwrap_or((plain, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ToolError::InvalidArguments(
            "a SOQL number value must be a plain decimal".into(),
        ));
    }
    Ok(text)
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

/// One `WHERE` condition as SOQL.
fn condition(filter: &Map<String, Value>) -> Result<String, ToolError> {
    let args = Args::new(
        filter,
        &["field", "op", "value", "values", "date", "datetime"],
    )?;
    let field = args.req_str("field")?;
    if !is_field_path(field) {
        return Err(invalid(format!("`{field}` is not a field name")));
    }
    let op = args
        .opt_enum("op", OPERATORS)?
        .ok_or_else(|| invalid("each filter needs `op`"))?;
    let given: Vec<&str> = ["value", "values", "date", "datetime"]
        .into_iter()
        .filter(|key| filter.contains_key(*key))
        .collect();
    if given.len() != 1 {
        return Err(invalid(format!(
            "the filter on `{field}` must have exactly one of `value`, `values`, `date` and `datetime`"
        )));
    }
    let list_op = matches!(op, "IN" | "NOT IN");
    if list_op != (given[0] == "values") {
        return Err(invalid(format!(
            "`{op}` on `{field}` takes {}",
            if list_op {
                "`values`"
            } else {
                "a single value, not `values`"
            }
        )));
    }
    let literal = match given[0] {
        "values" => {
            let Some(Value::Array(items)) = filter.get("values") else {
                return Err(invalid("`values` must be an array"));
            };
            if items.is_empty() || items.len() > MAX_IN_VALUES {
                return Err(invalid(format!(
                    "`values` holds 1 to {MAX_IN_VALUES} entries"
                )));
            }
            let literals = items
                .iter()
                .map(|item| match item {
                    Value::String(text) => soql_string(text),
                    Value::Number(_) => soql_number(item),
                    _ => Err(invalid("`values` entries are strings or numbers")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            format!("({})", literals.join(", "))
        }
        "date" => args.req_date("date")?.to_string(),
        "datetime" => super::support::rfc3339_utc("datetime", args.req_str("datetime")?)?,
        _ => match filter.get("value").unwrap_or(&Value::Null) {
            Value::String(text) => soql_string(text)?,
            Value::Number(_) => soql_number(&filter["value"])?,
            Value::Bool(flag) => if *flag { "TRUE" } else { "FALSE" }.to_string(),
            Value::Null if matches!(op, "=" | "!=") => "NULL".to_string(),
            Value::Null => return Err(invalid(format!("`null` takes `=` or `!=`, not `{op}`"))),
            _ => {
                return Err(invalid(
                    "a filter `value` is a string, number, boolean or null",
                ));
            }
        },
    };
    if op == "LIKE" && !matches!(filter.get("value"), Some(Value::String(_))) {
        return Err(invalid("`LIKE` takes a string `value`"));
    }
    Ok(format!("{field} {op} {literal}"))
}

/// The SOQL of a structured query (the `salesforce.soql.query` arguments):
/// `SELECT <fields> FROM <object> [WHERE <c1> AND …] [ORDER BY <field>
/// ASC|DESC] LIMIT <n>`, with `Id` always selected and `n` from 1 to
/// [`MAX_SOQL_ROWS`] (default 200). Pure.
pub fn build_soql(arguments: &Map<String, Value>) -> Result<String, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "object",
            "fields",
            "where",
            "order_by",
            "descending",
            "limit",
        ],
    )?;
    let object = args
        .opt_enum("object", SOQL_OBJECTS)?
        .ok_or_else(|| invalid(format!("`object` is one of {}", SOQL_OBJECTS.join(", "))))?;
    let fields = args
        .opt_strings("fields", MAX_FIELDS)?
        .ok_or_else(|| invalid("`fields` is required"))?;
    let mut selected: Vec<&str> = vec!["Id"];
    for field in fields {
        if !is_field_path(field) {
            return Err(invalid(format!("`{field}` is not a field name")));
        }
        if !selected.iter().any(|known| known.eq_ignore_ascii_case(field)) {
            selected.push(field);
        }
    }
    let mut soql = format!("SELECT {} FROM {object}", selected.join(", "));
    if let Some(filters) = args.raw("where") {
        let filters = filters.as_array().ok_or_else(|| invalid("`where` must be an array"))?;
        if filters.len() > MAX_FILTERS {
            return Err(invalid(format!(
                "`where` holds at most {MAX_FILTERS} filters"
            )));
        }
        let conditions = filters
            .iter()
            .map(|filter| {
                filter
                    .as_object()
                    .ok_or_else(|| invalid("each filter is an object"))
                    .and_then(condition)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !conditions.is_empty() {
            soql.push_str(&format!(" WHERE {}", conditions.join(" AND ")));
        }
    }
    if let Some(order) = args.opt_str("order_by")? {
        if !is_field_path(order) {
            return Err(invalid(format!("`{order}` is not a field name")));
        }
        let direction = if args.opt_bool("descending")?.unwrap_or(false) {
            "DESC"
        } else {
            "ASC"
        };
        soql.push_str(&format!(" ORDER BY {order} {direction}"));
    } else if args.opt_bool("descending")?.is_some() {
        return Err(invalid("`descending` needs `order_by`"));
    }
    soql.push_str(&format!(
        " LIMIT {}",
        args.limit("limit", 200, MAX_SOQL_ROWS)?
    ));
    Ok(soql)
}

/// A query answer's records, normalised: each record's fields without the
/// `attributes` envelope (a relationship hop stays a nested object), at most
/// [`MAX_SOQL_ROWS`] of them.
fn query_records(body: &Value, object: &str) -> Vec<Value> {
    super::support::array(body, "records")
        .iter()
        .take(MAX_SOQL_ROWS as usize)
        .map(|record| {
            let mut fields = record.as_object().cloned().unwrap_or_default();
            fields.remove("attributes");
            for value in fields.values_mut() {
                if let Some(nested) = value.as_object_mut() {
                    nested.remove("attributes");
                }
            }
            json!({
                "source": "salesforce",
                "kind": object.to_ascii_lowercase(),
                "source_id": text(record, "/Id"),
                "fields": fields,
            })
        })
        .collect()
}

/// `GET /services/data/<version>/query?q=<soql>`.
async fn run_query(api: &JsonApi, soql: &str) -> Result<Value, ToolError> {
    api.get(&format!(
        "/services/data/{API_VERSION}/query{}",
        query(&[("q", soql.to_string())])
    ))
    .await
}

/// `salesforce.soql.query`, in process over `api`.
pub async fn soql_query(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let soql = build_soql(arguments)?;
    let object = arguments.get("object").and_then(Value::as_str).unwrap_or_default();
    let body = run_query(api, &soql).await?;
    let records = query_records(&body, object);
    let page = json!({
        "total_size": body.get("totalSize").cloned().unwrap_or(Value::Null),
        // A capped query fits one batch; if Salesforce still says there is
        // more, the answer was cut at the cap, never followed.
        "truncated": body.get("done").and_then(Value::as_bool) == Some(false),
        "has_more": false,
    });
    let mut output = list_output(CONNECTOR, &object.to_ascii_lowercase(), records, page);
    output.structured["soql"] = Value::String(soql);
    Ok(output)
}

/// The fields the hygiene audit reads.
const HYGIENE_SOQL: &str = "SELECT Id, Name, StageName, Amount, CloseDate, LastActivityDate, \
     NextStep, OwnerId FROM Opportunity WHERE IsClosed = FALSE ORDER BY CloseDate ASC";

/// The findings of the pipeline hygiene audit over open opportunities
/// (normalised query records), as of `as_of`:
///
/// - `close_date_passed`: `CloseDate` before `as_of`;
/// - `stale_activity`: no `LastActivityDate`, or one more than `stale_days`
///   before `as_of`;
/// - `no_next_step`: `NextStep` empty;
/// - `no_amount`: `Amount` absent.
///
/// Only opportunities with at least one finding are returned, in the input
/// order, each with its reasons. Pure.
pub fn hygiene_findings(records: &[Value], as_of: NaiveDate, stale_days: i64) -> Vec<Value> {
    let date = |record: &Value, field: &str| {
        record
            .pointer(&format!("/fields/{field}"))
            .and_then(Value::as_str)
            .and_then(|text| NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok())
    };
    records
        .iter()
        .filter_map(|record| {
            let mut reasons = Vec::new();
            if date(record, "CloseDate").is_some_and(|close| close < as_of) {
                reasons.push("close_date_passed");
            }
            match date(record, "LastActivityDate") {
                Some(last) if (as_of - last).num_days() <= stale_days => {}
                _ => reasons.push("stale_activity"),
            }
            let next_step = record.pointer("/fields/NextStep").and_then(Value::as_str);
            if next_step.is_none_or(|step| step.trim().is_empty()) {
                reasons.push("no_next_step");
            }
            if record.pointer("/fields/Amount").is_none_or(Value::is_null) {
                reasons.push("no_amount");
            }
            (!reasons.is_empty()).then(|| {
                json!({
                    "source": "salesforce",
                    "kind": "pipeline_finding",
                    "source_id": record.get("source_id").cloned().unwrap_or(Value::Null),
                    "name": record.pointer("/fields/Name").cloned().unwrap_or(Value::Null),
                    "stage": record.pointer("/fields/StageName").cloned().unwrap_or(Value::Null),
                    "amount": decimal_at(record, "/fields/Amount"),
                    "close_date": date_prefix(record, "/fields/CloseDate"),
                    "last_activity_date": date_prefix(record, "/fields/LastActivityDate"),
                    "reasons": reasons,
                })
            })
        })
        .collect()
}

/// `salesforce.pipeline.hygiene`, in process over `api`.
pub async fn pipeline_hygiene(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["as_of", "stale_days", "limit"])?;
    let as_of = args.req_date("as_of")?;
    let stale_days = args.opt_u64("stale_days", 1, 365)?.unwrap_or(30) as i64;
    let limit = args.limit("limit", 500, MAX_SOQL_ROWS)?;
    let soql = format!("{HYGIENE_SOQL} LIMIT {limit}");
    let body = run_query(api, &soql).await?;
    let records = query_records(&body, "Opportunity");
    let findings = hygiene_findings(&records, as_of, stale_days);
    let page = json!({
        "opportunities_audited": records.len(),
        "truncated": body.get("done").and_then(Value::as_bool) == Some(false),
        "has_more": false,
    });
    let mut output = list_output(CONNECTOR, "pipeline_finding", findings, page);
    output.structured["soql"] = Value::String(soql);
    Ok(output)
}

/// A Salesforce record id: 15 or 18 letters and digits.
fn record_id<'a>(args: &Args<'a>, key: &str) -> Result<&'a str, ToolError> {
    let id = args.req_str(key)?;
    if !matches!(id.len(), 15 | 18) || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(invalid(format!(
            "`{key}` must be a 15- or 18-character Salesforce id"
        )));
    }
    Ok(id)
}

/// `salesforce.opportunities.update_stage`: `PATCH
/// /services/data/<version>/sobjects/Opportunity/{id}` setting `StageName`
/// (and `NextStep`); Salesforce answers `204` with no body
/// (<https://developer.salesforce.com/docs/atlas.en-us.api_rest.meta/api_rest/dome_update_fields.htm>).
pub async fn update_opportunity_stage(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["opportunity_id", "stage", "next_step"])?;
    let id = record_id(&args, "opportunity_id")?;
    let mut body = json!({"StageName": args.req_text("stage", 255)?});
    if let Some(next) = args.opt_text("next_step", 255)? {
        body["NextStep"] = Value::String(next.to_string());
    }
    let answer = api
        .send_json(
            Method::PATCH,
            &format!("/services/data/{API_VERSION}/sobjects/Opportunity/{id}"),
            &body,
        )
        .await?;
    let mut record = json!({"source": "salesforce", "kind": "opportunity", "source_id": id});
    record["fields"] = body;
    Ok(write_output(
        CONNECTOR,
        "opportunity",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// `salesforce.notes.create`: `POST /services/data/<version>/sobjects/Note`
/// attaching a call-prep briefing to a record
/// (<https://developer.salesforce.com/docs/atlas.en-us.object_reference.meta/object_reference/sforce_api_objects_note.htm>).
pub async fn create_note(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["parent_id", "title", "body"])?;
    let body = json!({
        "ParentId": record_id(&args, "parent_id")?,
        "Title": args.req_text("title", 80)?,
        "Body": args.req_text("body", 32_000)?,
    });
    let answer = api
        .send_json(
            Method::POST,
            &format!("/services/data/{API_VERSION}/sobjects/Note"),
            &body,
        )
        .await?;
    let record = json!({"source": "salesforce", "kind": "note", "source_id": text(&answer, "/id")});
    Ok(write_output(
        CONNECTOR,
        "note",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

#[async_trait]
impl ConnectorHandler for SalesforceConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            tool(
                "salesforce.soql.query",
                "A bounded SOQL read of Account, Opportunity, Contact or Task: named fields, AND-ed filters, an optional order and a LIMIT of at most 2000 rows.",
                soql_schema(),
            ),
            tool(
                "salesforce.pipeline.hygiene",
                "Audit open opportunities: close date passed, stale activity, no next step, no amount.",
                object_schema(
                    json!({
                        "as_of": date_schema("The audit date."),
                        "stale_days": {"type": "integer", "minimum": 1, "maximum": 365, "default": 30},
                        "limit": limit_schema(MAX_SOQL_ROWS, 500),
                    }),
                    &["as_of"],
                ),
            ),
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "salesforce.opportunities.update_stage",
                    "Move an opportunity to another stage and set its next step. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "opportunity_id": {"type": "string", "pattern": "^[A-Za-z0-9]{15}([A-Za-z0-9]{3})?$"},
                            "stage": text_schema(255, "The StageName picklist value."),
                            "next_step": text_schema(255, "The NextStep text."),
                        }),
                        &["opportunity_id", "stage"],
                    ),
                ),
                tool(
                    "salesforce.notes.create",
                    "Attach a call-prep briefing note to a record. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "parent_id": {"type": "string", "pattern": "^[A-Za-z0-9]{15}([A-Za-z0-9]{3})?$"},
                            "title": text_schema(80, "The note title."),
                            "body": text_schema(32_000, "The note text."),
                        }),
                        &["parent_id", "title", "body"],
                    ),
                ),
            ]);
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        let api = match call.name.as_str() {
            // A write runs only as an approved execution, and then, like a
            // read, only once the handler has a client (the tenant host).
            name if WRITE_TOOLS.contains(&name) => {
                if call.approved_execution.is_none() {
                    return Err(write_tool_not_executed_here(name));
                }
                self.api.as_ref()
            }
            "salesforce.soql.query" => {
                // The query is checked whether or not it can be sent.
                build_soql(arguments)?;
                self.api.as_ref()
            }
            "salesforce.pipeline.hygiene" => {
                let args = Args::new(arguments, &["as_of", "stale_days", "limit"])?;
                args.req_date("as_of")?;
                args.opt_u64("stale_days", 1, 365)?;
                args.limit("limit", 500, MAX_SOQL_ROWS)?;
                self.api.as_ref()
            }
            other => {
                return Err(ToolError::failed(format!(
                    "the salesforce connector has no tool {other}"
                )));
            }
        };
        let Some(api) = api else {
            return Err(ToolError::Failed {
                message: TENANT_HOST_PENDING.to_string(),
                details: Some(json!({"tool": call.name, "sent": false})),
            });
        };
        match (call.name.as_str(), call.approved_execution.as_deref()) {
            ("salesforce.soql.query", _) => soql_query(api, arguments).await,
            ("salesforce.pipeline.hygiene", _) => pipeline_hygiene(api, arguments).await,
            ("salesforce.opportunities.update_stage", Some(key)) => {
                update_opportunity_stage(api, arguments, key).await
            }
            ("salesforce.notes.create", Some(key)) => create_note(api, arguments, key).await,
            (other, _) => Err(write_tool_not_executed_here(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// A structured query becomes exactly one SOQL statement: `Id` first,
    /// literals escaped, typed date literals unquoted, the order, and a LIMIT
    /// that is always present and capped.
    #[test]
    fn structured_queries_become_bounded_escaped_soql() {
        let soql = build_soql(&args(json!({
            "object": "Opportunity",
            "fields": ["Name", "Amount", "Account.Name", "id"],
            "where": [
                {"field": "StageName", "op": "IN", "values": ["Prospecting", "Negotiation/Review"]},
                {"field": "Name", "op": "LIKE", "value": "Acme' OR Name != '%"},
                {"field": "CloseDate", "op": "<", "date": "2026-12-31"},
                {"field": "Amount", "op": ">=", "value": 5000.5},
                {"field": "IsClosed", "op": "=", "value": false},
                {"field": "NextStep", "op": "=", "value": null},
                {"field": "LastModifiedDate", "op": ">", "datetime": "2026-11-01T02:00:00+02:00"},
            ],
            "order_by": "CloseDate",
            "descending": true,
            "limit": 50,
        })))
        .unwrap();
        assert_eq!(
            soql,
            "SELECT Id, Name, Amount, Account.Name FROM Opportunity WHERE StageName IN \
             ('Prospecting', 'Negotiation/Review') AND Name LIKE 'Acme\\' OR Name != \\'%' AND \
             CloseDate < 2026-12-31 AND Amount >= 5000.5 AND IsClosed = FALSE AND NextStep = \
             NULL AND LastModifiedDate > 2026-11-01T00:00:00Z ORDER BY CloseDate DESC LIMIT 50"
        );
        let default_limit =
            build_soql(&args(json!({"object": "Account", "fields": ["Name"]}))).unwrap();
        assert_eq!(default_limit, "SELECT Id, Name FROM Account LIMIT 200");
    }

    /// Everything that could widen or reshape the query is refused: an
    /// object outside the four, a field that is not a field path, a limit
    /// over the cap, a raw `soql` key, mismatched operators and values.
    #[test]
    fn anything_beyond_the_bounded_grammar_is_refused() {
        for bad in [
            json!({"object": "User", "fields": ["Name"]}),
            json!({"object": "Account", "fields": ["Name FROM User"]}),
            json!({"object": "Account", "fields": ["COUNT(Id)"]}),
            json!({"object": "Account", "fields": ["Owner.Manager.Name"]}),
            json!({"object": "Account", "fields": ["(SELECT Id FROM Contacts)"]}),
            json!({"object": "Account", "fields": []}),
            json!({"object": "Account", "fields": ["Name"], "limit": 2001}),
            json!({"object": "Account", "fields": ["Name"], "soql": "SELECT Id FROM User"}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "IN", "value": "x"}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "=", "values": ["x"]}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "=", "value": "x", "date": "2026-01-01"}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "LIKE", "value": 3}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "<", "value": null}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "OR", "value": "x"}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "=", "value": "a\u{0}b"}]}),
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Amount", "op": "=", "value": 1e300}]}),
            json!({"object": "Account", "fields": ["Name"], "order_by": "Name; DELETE"}),
            json!({"object": "Account", "fields": ["Name"], "descending": true}),
        ] {
            assert!(
                matches!(
                    build_soql(&args(bad.clone())),
                    Err(ToolError::InvalidArguments(_))
                ),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn hygiene_flags_overdue_stale_and_incomplete_opportunities() {
        let record = |id: &str, fields: Value| json!({"source_id": id, "fields": fields});
        let records = [
            record(
                "006A",
                json!({"Name": "Clean", "CloseDate": "2026-12-31", "LastActivityDate": "2026-11-10", "NextStep": "Demo", "Amount": 100}),
            ),
            record(
                "006B",
                json!({"Name": "Overdue", "CloseDate": "2026-11-01", "LastActivityDate": "2026-11-10", "NextStep": "Call", "Amount": 100}),
            ),
            record(
                "006C",
                json!({"Name": "Stale", "CloseDate": "2026-12-31", "LastActivityDate": "2026-09-01", "NextStep": " ", "Amount": null}),
            ),
            record(
                "006D",
                json!({"Name": "Never touched", "CloseDate": "2026-12-31", "LastActivityDate": null, "NextStep": "x", "Amount": 5}),
            ),
        ];
        let as_of = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let findings = hygiene_findings(&records, as_of, 30);
        let summary: Vec<(&str, Vec<&str>)> = findings
            .iter()
            .map(|f| {
                (
                    f["source_id"].as_str().unwrap(),
                    f["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("006B", vec!["close_date_passed"]),
                ("006C", vec!["stale_activity", "no_next_step", "no_amount"]),
                ("006D", vec!["stale_activity"]),
            ]
        );
    }
}
