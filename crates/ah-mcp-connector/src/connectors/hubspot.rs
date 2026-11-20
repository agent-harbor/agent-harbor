// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `hubspot` connector (`hubspot-crm` Extension): the HubSpot CRM and
//! Marketing APIs (<https://developers.hubspot.com/docs/api/overview>) with a
//! HubSpot OAuth access token or private-app token in `HUBSPOT_ACCESS_TOKEN`,
//! sent as a bearer token
//! (<https://developers.hubspot.com/docs/api/intro-to-auth>).
//!
//! Read tools list contacts, companies and deals (the CRM v3 objects API,
//! cursor-paged with `after`), the deal pipelines and their stages, a
//! pipeline's deals filtered by stage (the search API), a pipeline summary
//! (count, amount, stage funnel and win cycle per stage, computed by the pure
//! [`summarize_pipeline`]) and marketing email engagement statistics.
//!
//! Write functions (deal stage transitions, notes, tasks and sequence
//! enrolment) are transport-independent: an approved `publication.approve`
//! proposal's executor calls them with the proposal id as the idempotency
//! key. HubSpot's APIs take no idempotency key, so the key is returned with
//! the result for the receipt and only the stage transition (a `PATCH` that
//! sets a value) is naturally idempotent ([`IDEMPOTENT_WRITE_TOOLS`]).
//!
//! Marketing email drafts ([`STAGING_DRAFT_TOOLS`]) are not offered: a draft
//! creates an object in the portal, and whether that is read-only,
//! write-gated or a tier of its own is open operator decision P. The
//! manifest classifies the tool in no tier and this handler lists it in no
//! mode, so the server answers a call `-32602` (unknown tool). No function
//! sends a draft: how one would be sent depends on the option P chooses.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::normalize::{date_prefix, decimal_at};
use super::support::{
    Args, BearerCredential, JsonApi, check_idempotency_key, id_schema, instant_schema,
    is_plain_email, limit_schema, list_output, object_schema, query, rfc3339_utc, text,
    text_schema, tool, write_output, write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "hubspot";

/// HubSpot's API origin.
pub const API_BASE: &str = "https://api.hubapi.com";

/// The environment variable the manifest injects the access token as.
pub const CREDENTIAL_ENV: &str = "HUBSPOT_ACCESS_TOKEN";

/// The provider name in tool errors.
pub const PROVIDER: &str = "HubSpot";

/// The read tools.
pub const READ_TOOLS: &[&str] = &[
    "hubspot.contacts.list",
    "hubspot.companies.list",
    "hubspot.deals.list",
    "hubspot.pipelines.list",
    "hubspot.deals.search",
    "hubspot.pipelines.summary",
    "hubspot.marketing_emails.list",
];

/// The write tools.
pub const WRITE_TOOLS: &[&str] = &[
    "hubspot.deals.update_stage",
    "hubspot.notes.create",
    "hubspot.tasks.create",
    "hubspot.sequences.enroll",
];

/// The staging-draft tool, in no tier and never listed or executed until
/// operator decision P settles its tier.
pub const STAGING_DRAFT_TOOLS: &[&str] = &["hubspot.marketing_emails.create_draft"];

/// The write tools a second identical request leaves as the first did.
pub const IDEMPOTENT_WRITE_TOOLS: &[&str] = &["hubspot.deals.update_stage"];

/// The properties each object list returns. Contact fields are personal data
/// the connector's `crm_contact_pii` shield pattern covers.
const CONTACT_PROPERTIES: &str = "email,firstname,lastname,phone,company,lifecyclestage";
const COMPANY_PROPERTIES: &str =
    "name,domain,industry,lifecyclestage,numberofemployees,annualrevenue";
const DEAL_PROPERTIES: &[&str] = &[
    "dealname",
    "amount",
    "deal_currency_code",
    "dealstage",
    "pipeline",
    "closedate",
    "createdate",
    "hs_lastmodifieddate",
    "hubspot_owner_id",
];

/// The search API's page size limit
/// (<https://developers.hubspot.com/docs/api/crm/search#limitations>).
const SEARCH_PAGE: u32 = 200;

/// The most deals [`summarize_pipeline`] is given: five search pages. A
/// larger pipeline is summarised over its first deals by close date and the
/// summary says `truncated`.
pub const MAX_SUMMARY_DEALS: usize = 1000;

/// HubSpot-defined association type ids
/// (<https://developers.hubspot.com/docs/api/crm/associations/v4#association-type-id-values>):
/// note to contact, company and deal; task to contact, company and deal.
const NOTE_ASSOCIATIONS: [(&str, u32); 3] =
    [("contact_id", 202), ("company_id", 190), ("deal_id", 214)];
const TASK_ASSOCIATIONS: [(&str, u32); 3] =
    [("contact_id", 204), ("company_id", 192), ("deal_id", 216)];

/// The `hubspot` connector handler.
pub struct HubSpotConnector {
    mode: AccessMode,
    api: JsonApi,
}

impl HubSpotConnector {
    /// A handler over `api`.
    pub fn new(mode: AccessMode, api: JsonApi) -> Self {
        Self { mode, api }
    }
}

/// The API over `http` (bound to [`API_BASE`] in production).
pub fn api(http: SaasHttpClient, credential: BearerCredential) -> JsonApi {
    JsonApi::new(PROVIDER, http, credential)
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(API_BASE)?, &context.http)?;
    Ok(Arc::new(HubSpotConnector::new(
        context.mode,
        api(http, BearerCredential::from_env(CREDENTIAL_ENV)),
    )))
}

fn after_schema() -> Value {
    json!({"type": "string", "pattern": "^[A-Za-z0-9_-]+$", "maxLength": 255, "description": "The previous page's page.next_after."})
}

fn object_list_schema() -> Value {
    object_schema(
        json!({"limit": limit_schema(100, 100), "after": after_schema()}),
        &[],
    )
}

fn associations_schema(mut properties: Value) -> Value {
    for (key, _) in NOTE_ASSOCIATIONS {
        properties[key] = id_schema("A record to attach it to.");
    }
    properties
}

#[async_trait]
impl ConnectorHandler for HubSpotConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            tool(
                "hubspot.contacts.list",
                "CRM contacts with email, name, phone, company and lifecycle stage.",
                object_list_schema(),
            ),
            tool(
                "hubspot.companies.list",
                "CRM companies with domain, industry, size and lifecycle stage.",
                object_list_schema(),
            ),
            tool(
                "hubspot.deals.list",
                "CRM deals with amount, stage, pipeline and close date.",
                object_list_schema(),
            ),
            tool(
                "hubspot.pipelines.list",
                "The deal pipelines and their stages (with win probability and whether a stage is closed).",
                object_schema(json!({}), &[]),
            ),
            tool(
                "hubspot.deals.search",
                "The deals of one pipeline, optionally in one stage, by close date.",
                object_schema(
                    json!({
                        "pipeline_id": id_schema("The pipeline (from hubspot.pipelines.list)."),
                        "stage_id": id_schema("Only deals in this stage."),
                        "limit": limit_schema(SEARCH_PAGE, 100),
                        "after": after_schema(),
                    }),
                    &["pipeline_id"],
                ),
            ),
            tool(
                "hubspot.pipelines.summary",
                "One pipeline summarised per stage: deal count, amount per currency, the stage funnel and the win cycle in days.",
                object_schema(
                    json!({"pipeline_id": id_schema("The pipeline (from hubspot.pipelines.list).")}),
                    &["pipeline_id"],
                ),
            ),
            tool(
                "hubspot.marketing_emails.list",
                "Marketing emails with their engagement statistics (sent, delivered, opens, clicks, bounces, unsubscribes).",
                object_list_schema(),
            ),
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "hubspot.deals.update_stage",
                    "Move a deal to another stage. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "deal_id": id_schema("The deal."),
                            "stage_id": id_schema("The stage to move it to."),
                            "pipeline_id": id_schema("The pipeline, when the stage is in another pipeline."),
                        }),
                        &["deal_id", "stage_id"],
                    ),
                ),
                tool(
                    "hubspot.notes.create",
                    "Log a note on contacts, companies or deals. Write-gated: held for publication.approve.",
                    object_schema(
                        associations_schema(json!({
                            "body": text_schema(65_536, "The note text."),
                            "timestamp": instant_schema("When the activity happened."),
                        })),
                        &["body", "timestamp"],
                    ),
                ),
                tool(
                    "hubspot.tasks.create",
                    "Create a task on contacts, companies or deals. Write-gated: held for publication.approve.",
                    object_schema(
                        associations_schema(json!({
                            "subject": text_schema(255, "The task subject."),
                            "body": text_schema(65_536, "The task notes."),
                            "due": instant_schema("When the task is due."),
                            "priority": {"type": "string", "enum": ["LOW", "MEDIUM", "HIGH"]},
                        })),
                        &["subject", "due"],
                    ),
                ),
                tool(
                    "hubspot.sequences.enroll",
                    "Enroll a contact in a sales sequence. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "sequence_id": id_schema("The sequence."),
                            "contact_id": id_schema("The contact."),
                            "user_id": id_schema("The HubSpot user the sequence sends as."),
                            "sender_email": {"type": "string", "maxLength": 254, "description": "The user's connected inbox address."},
                        }),
                        &["sequence_id", "contact_id", "user_id", "sender_email"],
                    ),
                ),
            ]);
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "hubspot.contacts.list" => {
                let list = ObjectList {
                    object: "contacts",
                    kind: "contact",
                    properties: CONTACT_PROPERTIES.into(),
                    record: contact_record,
                };
                objects(&self.api, arguments, list).await
            }
            "hubspot.companies.list" => {
                let list = ObjectList {
                    object: "companies",
                    kind: "company",
                    properties: COMPANY_PROPERTIES.into(),
                    record: company_record,
                };
                objects(&self.api, arguments, list).await
            }
            "hubspot.deals.list" => {
                let list = ObjectList {
                    object: "deals",
                    kind: "deal",
                    properties: DEAL_PROPERTIES.join(","),
                    record: deal_record,
                };
                objects(&self.api, arguments, list).await
            }
            "hubspot.pipelines.list" => pipelines(&self.api, arguments).await,
            "hubspot.deals.search" => deals_search(&self.api, arguments).await,
            "hubspot.pipelines.summary" => pipeline_summary(&self.api, arguments).await,
            "hubspot.marketing_emails.list" => marketing_emails(&self.api, arguments).await,
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => write(&self.api, name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
            other => Err(ToolError::failed(format!(
                "the hubspot connector has no tool {other}"
            ))),
        }
    }
}

/// A property of a CRM object (`properties.<name>`), `null` when absent or
/// empty (HubSpot sends an unset property as `null` or `""`).
fn property(object: &Value, name: &str) -> Value {
    match object.pointer(&format!("/properties/{name}")) {
        Some(Value::String(text)) if !text.is_empty() => Value::String(text.clone()),
        _ => Value::Null,
    }
}

/// A property holding a decimal number (`amount`), as a decimal string.
fn decimal_property(object: &Value, name: &str) -> Value {
    decimal_at(object, &format!("/properties/{name}"))
}

/// A property holding an instant, as its `YYYY-MM-DD` date.
fn date_property(object: &Value, name: &str) -> Value {
    date_prefix(object, &format!("/properties/{name}"))
}

/// <https://developers.hubspot.com/docs/api/crm/contacts>
fn contact_record(object: &Value) -> Value {
    json!({
        "source": "hubspot",
        "kind": "contact",
        "source_id": text(object, "/id"),
        "email": property(object, "email"),
        "firstname": property(object, "firstname"),
        "lastname": property(object, "lastname"),
        "phone": property(object, "phone"),
        "company": property(object, "company"),
        "lifecycle_stage": property(object, "lifecyclestage"),
        "created_at": text(object, "/createdAt"),
        "updated_at": text(object, "/updatedAt"),
    })
}

/// <https://developers.hubspot.com/docs/api/crm/companies>
fn company_record(object: &Value) -> Value {
    json!({
        "source": "hubspot",
        "kind": "company",
        "source_id": text(object, "/id"),
        "name": property(object, "name"),
        "domain": property(object, "domain"),
        "industry": property(object, "industry"),
        "lifecycle_stage": property(object, "lifecyclestage"),
        "employees": property(object, "numberofemployees"),
        "annual_revenue": decimal_property(object, "annualrevenue"),
        "created_at": text(object, "/createdAt"),
        "updated_at": text(object, "/updatedAt"),
    })
}

/// <https://developers.hubspot.com/docs/api/crm/deals>. A deal with no
/// `deal_currency_code` is in the portal's company currency, which the
/// object does not carry: `currency` is then `null`, not guessed.
fn deal_record(object: &Value) -> Value {
    let currency = match property(object, "deal_currency_code") {
        Value::String(code) => Value::String(code.to_ascii_uppercase()),
        other => other,
    };
    json!({
        "source": "hubspot",
        "kind": "deal",
        "source_id": text(object, "/id"),
        "name": property(object, "dealname"),
        "amount": decimal_property(object, "amount"),
        "currency": currency,
        "pipeline_id": property(object, "pipeline"),
        "stage_id": property(object, "dealstage"),
        "close_date": date_property(object, "closedate"),
        "created_on": date_property(object, "createdate"),
        "owner_id": property(object, "hubspot_owner_id"),
        "updated_at": property(object, "hs_lastmodifieddate"),
    })
}

/// The `after` cursor of a CRM list or search answer.
fn crm_page(body: &Value) -> Value {
    let next = text(body, "/paging/next/after");
    json!({"has_more": !next.is_null(), "next_after": next})
}

/// A pagination cursor (`after`): HubSpot's are numeric or opaque tokens of
/// letters, digits, `_` and `-`.
fn after<'a>(args: &Args<'a>) -> Result<Option<&'a str>, ToolError> {
    args.opt_id("after")
}

/// One CRM object list: the API's object type, the record kind, the
/// properties requested and the normaliser.
struct ObjectList {
    object: &'static str,
    kind: &'static str,
    properties: String,
    record: fn(&Value) -> Value,
}

/// `GET /crm/v3/objects/<object>`
/// (<https://developers.hubspot.com/docs/api/crm/understanding-the-crm#get-records>).
async fn objects(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    list: ObjectList,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["limit", "after"])?;
    let mut pairs = vec![
        ("limit", args.limit("limit", 100, 100)?.to_string()),
        ("properties", list.properties.clone()),
    ];
    if let Some(after) = after(&args)? {
        pairs.push(("after", after.to_string()));
    }
    let body = api.get(&format!("/crm/v3/objects/{}{}", list.object, query(&pairs))).await?;
    let records: Vec<Value> =
        super::support::array(&body, "results").iter().map(list.record).collect();
    Ok(list_output(CONNECTOR, list.kind, records, crm_page(&body)))
}

/// One pipeline with its stages in display order.
fn pipeline_record(pipeline: &Value) -> Value {
    let mut stages: Vec<&Value> = super::support::array(pipeline, "stages").iter().collect();
    stages.sort_by_key(|stage| stage.get("displayOrder").and_then(Value::as_i64).unwrap_or(0));
    let stages: Vec<Value> = stages
        .into_iter()
        .map(|stage| {
            json!({
                "id": text(stage, "/id"),
                "label": text(stage, "/label"),
                "probability": decimal_at(stage, "/metadata/probability"),
                "closed": stage.pointer("/metadata/isClosed").and_then(|v| match v {
                    Value::Bool(flag) => Some(*flag),
                    Value::String(text) => Some(text == "true"),
                    _ => None,
                }),
            })
        })
        .collect();
    json!({
        "source": "hubspot",
        "kind": "pipeline",
        "source_id": text(pipeline, "/id"),
        "label": text(pipeline, "/label"),
        "stages": stages,
    })
}

/// `GET /crm/v3/pipelines/deals`
/// (<https://developers.hubspot.com/docs/api/crm/pipelines>).
async fn pipelines(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/crm/v3/pipelines/deals").await?;
    let records = super::support::array(&body, "results").iter().map(pipeline_record).collect();
    Ok(list_output(
        CONNECTOR,
        "pipeline",
        records,
        json!({"has_more": false}),
    ))
}

/// The search request for the deals of `pipeline` (in `stage`), by close
/// date. <https://developers.hubspot.com/docs/api/crm/search>
fn deal_search_body(pipeline: &str, stage: Option<&str>, limit: u32, after: Option<&str>) -> Value {
    let mut filters =
        vec![json!({"propertyName": "pipeline", "operator": "EQ", "value": pipeline})];
    if let Some(stage) = stage {
        filters.push(json!({"propertyName": "dealstage", "operator": "EQ", "value": stage}));
    }
    let mut body = json!({
        "filterGroups": [{"filters": filters}],
        "sorts": [{"propertyName": "closedate", "direction": "ASCENDING"}],
        "properties": DEAL_PROPERTIES,
        "limit": limit,
    });
    if let Some(after) = after {
        body["after"] = Value::String(after.to_string());
    }
    body
}

async fn deals_search(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["pipeline_id", "stage_id", "limit", "after"])?;
    let body = deal_search_body(
        args.req_id("pipeline_id")?,
        args.opt_id("stage_id")?,
        args.limit("limit", 100, SEARCH_PAGE)?,
        after(&args)?,
    );
    let answer = api.send_json(Method::POST, "/crm/v3/objects/deals/search", &body).await?;
    let records = super::support::array(&answer, "results").iter().map(deal_record).collect();
    let mut page = crm_page(&answer);
    page["total"] = answer.get("total").cloned().unwrap_or(Value::Null);
    Ok(list_output(CONNECTOR, "deal", records, page))
}

/// `pipeline` (a [`pipeline_record`]) summarised over `deals` (normalised
/// [`deal_record`]s), per stage in display order:
///
/// - `count` and `amount` per currency (decimal strings; a deal without an
///   amount counts but adds nothing, a deal without a currency sums under
///   `"unknown"`);
/// - `reached`: the deals in this stage or a later open stage, or won — the
///   stage funnel, and `conversion_from_previous` its ratio to the previous
///   stage's `reached` (`null` for the first stage or when that is 0). Closed
///   stages with a probability below 1 (lost) are not part of the funnel;
/// - for the won stages (closed, probability 1), `average_cycle_days`: the
///   mean days from a deal's creation to its close date.
///
/// Deals in a stage the pipeline does not list are counted under
/// `unstaged`. Pure, so the pipeline-velocity rules are tested without a
/// network.
pub fn summarize_pipeline(pipeline: &Value, deals: &[Value]) -> Value {
    let stages = super::support::array(pipeline, "stages");
    let probability = |stage: &Value| {
        stage
            .get("probability")
            .and_then(Value::as_str)
            .and_then(|p| p.parse::<f64>().ok())
    };
    let closed = |stage: &Value| stage.get("closed").and_then(Value::as_bool).unwrap_or(false);
    let won = |stage: &Value| closed(stage) && probability(stage).is_some_and(|p| p >= 1.0);
    let lost = |stage: &Value| closed(stage) && !won(stage);
    let index_of: BTreeMap<&str, usize> = stages
        .iter()
        .enumerate()
        .filter_map(|(index, stage)| stage.get("id").and_then(Value::as_str).map(|id| (id, index)))
        .collect();
    // The funnel position of each stage: open stages in order, won stages
    // after every open one; lost stages have none.
    let open_positions: Vec<usize> = (0..stages.len()).filter(|&i| !closed(&stages[i])).collect();
    let mut counts = vec![0usize; stages.len()];
    let mut amounts: Vec<BTreeMap<String, i128>> = vec![BTreeMap::new(); stages.len()];
    let mut cycle_days: Vec<Vec<i64>> = vec![Vec::new(); stages.len()];
    let mut unstaged = 0usize;
    for deal in deals {
        let Some(&index) =
            deal.get("stage_id").and_then(Value::as_str).and_then(|id| index_of.get(id))
        else {
            unstaged += 1;
            continue;
        };
        counts[index] += 1;
        if let Some(cents) = deal.get("amount").and_then(Value::as_str).and_then(decimal_to_cents) {
            let currency =
                deal.get("currency").and_then(Value::as_str).unwrap_or("unknown").to_string();
            *amounts[index].entry(currency).or_default() += cents;
        }
        if won(&stages[index]) {
            let day = |key: &str| {
                deal.get(key)
                    .and_then(Value::as_str)
                    .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            };
            if let (Some(created), Some(closed_on)) = (day("created_on"), day("close_date")) {
                cycle_days[index].push((closed_on - created).num_days());
            }
        }
    }
    let won_total: usize = (0..stages.len()).filter(|&i| won(&stages[i])).map(|i| counts[i]).sum();
    let reached = |index: usize| -> Option<usize> {
        let stage = &stages[index];
        if lost(stage) {
            return None;
        }
        if won(stage) {
            return Some(won_total);
        }
        let position = open_positions.iter().position(|&i| i == index)?;
        Some(open_positions[position..].iter().map(|&i| counts[i]).sum::<usize>() + won_total)
    };
    let mut previous_reached: Option<usize> = None;
    let summaries: Vec<Value> = stages
        .iter()
        .enumerate()
        .map(|(index, stage)| {
            let reached_here = reached(index);
            let conversion = match (previous_reached, reached_here) {
                (Some(previous), Some(here)) if previous > 0 => {
                    json!(format!("{:.4}", here as f64 / previous as f64))
                }
                _ => Value::Null,
            };
            if reached_here.is_some() && !won(stage) {
                previous_reached = reached_here;
            }
            let amount: Map<String, Value> = amounts[index]
                .iter()
                .map(|(currency, cents)| (currency.clone(), json!(cents_text(*cents))))
                .collect();
            let average_cycle = (!cycle_days[index].is_empty()).then(|| {
                let total: i64 = cycle_days[index].iter().sum();
                format!("{:.1}", total as f64 / cycle_days[index].len() as f64)
            });
            json!({
                "stage_id": stage.get("id").cloned().unwrap_or(Value::Null),
                "label": stage.get("label").cloned().unwrap_or(Value::Null),
                "closed": closed(stage),
                "won": won(stage),
                "count": counts[index],
                "amount": amount,
                "reached": reached_here,
                "conversion_from_previous": conversion,
                "average_cycle_days": average_cycle,
            })
        })
        .collect();
    json!({
        "pipeline_id": pipeline.get("source_id").cloned().unwrap_or(Value::Null),
        "label": pipeline.get("label").cloned().unwrap_or(Value::Null),
        "deals": deals.len(),
        "unstaged": unstaged,
        "stages": summaries,
    })
}

/// A decimal string (`"1250.5"`) as hundredths, for exact sums. More than two
/// decimals, a sign other than `-`, or anything else is `None`.
fn decimal_to_cents(text: &str) -> Option<i128> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let fraction = fraction.trim_end_matches('0');
    if whole.is_empty() || whole.len() > 18 || fraction.len() > 2 {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let cents =
        whole.parse::<i128>().ok()? * 100 + format!("{fraction:0<2}").parse::<i128>().ok()?;
    Some(if negative { -cents } else { cents })
}

fn cents_text(cents: i128) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let magnitude = cents.unsigned_abs();
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

/// `GET /crm/v3/pipelines/deals/{pipelineId}`, then the pipeline's deals
/// through the search API, at most [`MAX_SUMMARY_DEALS`].
async fn pipeline_summary(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["pipeline_id"])?;
    let pipeline_id = args.req_id("pipeline_id")?;
    let pipeline =
        pipeline_record(&api.get(&format!("/crm/v3/pipelines/deals/{pipeline_id}")).await?);
    let mut deals = Vec::new();
    let mut cursor: Option<String> = None;
    let mut truncated = false;
    loop {
        let body = deal_search_body(pipeline_id, None, SEARCH_PAGE, cursor.as_deref());
        let answer = api.send_json(Method::POST, "/crm/v3/objects/deals/search", &body).await?;
        deals.extend(super::support::array(&answer, "results").iter().map(deal_record));
        let next = answer.pointer("/paging/next/after").and_then(Value::as_str).map(str::to_string);
        match next {
            Some(next) if deals.len() < MAX_SUMMARY_DEALS => cursor = Some(next),
            Some(_) => {
                truncated = true;
                break;
            }
            None => break,
        }
    }
    deals.truncate(MAX_SUMMARY_DEALS);
    let mut summary = summarize_pipeline(&pipeline, &deals);
    summary["truncated"] = Value::Bool(truncated);
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "pipeline_summary", "record": summary}),
    ))
}

/// `GET /marketing/v3/emails?includeStats=true`
/// (<https://developers.hubspot.com/docs/api/marketing/emails/marketing-emails>).
async fn marketing_emails(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["limit", "after"])?;
    let mut pairs = vec![
        ("limit", args.limit("limit", 100, 100)?.to_string()),
        ("includeStats", "true".to_string()),
    ];
    if let Some(after) = after(&args)? {
        pairs.push(("after", after.to_string()));
    }
    let body = api.get(&format!("/marketing/v3/emails{}", query(&pairs))).await?;
    let records = super::support::array(&body, "results")
        .iter()
        .map(|email| {
            let counter = |name: &str| {
                email.pointer(&format!("/stats/counters/{name}")).and_then(Value::as_u64)
            };
            let ratio = |name: &str| decimal_at(email, &format!("/stats/ratios/{name}"));
            json!({
                "source": "hubspot",
                "kind": "marketing_email",
                "source_id": text(email, "/id"),
                "name": text(email, "/name"),
                "subject": text(email, "/subject"),
                "state": text(email, "/state"),
                "published_at": text(email, "/publishDate"),
                "sent": counter("sent"),
                "delivered": counter("delivered"),
                "opens": counter("open"),
                "clicks": counter("click"),
                "bounces": counter("bounce"),
                "unsubscribes": counter("unsubscribed"),
                "open_ratio": ratio("openratio"),
                "click_ratio": ratio("clickratio"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "marketing_email",
        records,
        crm_page(&body),
    ))
}

/// The `associations` of a note or task: each of `contact_id`, `company_id`
/// and `deal_id` given, with its HubSpot-defined type. At least one is
/// required, so an activity is never logged against nothing.
fn associations(args: &Args<'_>, types: &[(&str, u32); 3]) -> Result<Vec<Value>, ToolError> {
    let mut out = Vec::new();
    for (key, type_id) in types {
        if let Some(id) = args.opt_id(key)? {
            out.push(json!({
                "to": {"id": id},
                "types": [{"associationCategory": "HUBSPOT_DEFINED", "associationTypeId": type_id}],
            }));
        }
    }
    if out.is_empty() {
        return Err(ToolError::InvalidArguments(
            "name at least one of `contact_id`, `company_id` and `deal_id`".into(),
        ));
    }
    Ok(out)
}

/// The result of a create: HubSpot deduplicates nothing.
fn created(body: &Value, kind: &str, idempotency_key: &str) -> ToolOutput {
    write_output(
        CONNECTOR,
        kind,
        json!({"source": "hubspot", "kind": kind, "source_id": text(body, "/id")}),
        body.clone(),
        idempotency_key,
        false,
    )
}

/// `hubspot.deals.update_stage`: `PATCH /crm/v3/objects/deals/{dealId}`
/// setting `dealstage` (and `pipeline`)
/// (<https://developers.hubspot.com/docs/api/crm/deals>).
pub async fn update_deal_stage(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["deal_id", "stage_id", "pipeline_id"])?;
    let deal = args.req_id("deal_id")?;
    let mut properties = json!({"dealstage": args.req_id("stage_id")?});
    if let Some(pipeline) = args.opt_id("pipeline_id")? {
        properties["pipeline"] = Value::String(pipeline.to_string());
    }
    let body = api
        .send_json(
            Method::PATCH,
            &format!("/crm/v3/objects/deals/{deal}"),
            &json!({"properties": properties}),
        )
        .await?;
    Ok(write_output(
        CONNECTOR,
        "deal",
        deal_record(&body),
        body,
        idempotency_key,
        false,
    ))
}

/// `hubspot.notes.create`: `POST /crm/v3/objects/notes`
/// (<https://developers.hubspot.com/docs/api/crm/notes>).
pub async fn create_note(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(
        arguments,
        &["body", "timestamp", "contact_id", "company_id", "deal_id"],
    )?;
    let body = json!({
        "properties": {
            "hs_note_body": args.req_text("body", 65_536)?,
            "hs_timestamp": rfc3339_utc("timestamp", args.req_str("timestamp")?)?,
        },
        "associations": associations(&args, &NOTE_ASSOCIATIONS)?,
    });
    let answer = api.send_json(Method::POST, "/crm/v3/objects/notes", &body).await?;
    Ok(created(&answer, "note", idempotency_key))
}

/// `hubspot.tasks.create`: `POST /crm/v3/objects/tasks`, `NOT_STARTED`
/// (<https://developers.hubspot.com/docs/api/crm/tasks>).
pub async fn create_task(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(
        arguments,
        &[
            "subject",
            "body",
            "due",
            "priority",
            "contact_id",
            "company_id",
            "deal_id",
        ],
    )?;
    let mut properties = json!({
        "hs_task_subject": args.req_text("subject", 255)?,
        "hs_timestamp": rfc3339_utc("due", args.req_str("due")?)?,
        "hs_task_status": "NOT_STARTED",
    });
    if let Some(body) = args.opt_text("body", 65_536)? {
        properties["hs_task_body"] = Value::String(body.to_string());
    }
    if let Some(priority) = args.opt_enum("priority", &["LOW", "MEDIUM", "HIGH"])? {
        properties["hs_task_priority"] = Value::String(priority.to_string());
    }
    let body =
        json!({"properties": properties, "associations": associations(&args, &TASK_ASSOCIATIONS)?});
    let answer = api.send_json(Method::POST, "/crm/v3/objects/tasks", &body).await?;
    Ok(created(&answer, "task", idempotency_key))
}

/// `hubspot.sequences.enroll`: `POST
/// /automation/v4/sequences/enrollments?userId=…`
/// (<https://developers.hubspot.com/docs/api/automation/sequences>).
pub async fn enroll_in_sequence(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(
        arguments,
        &["sequence_id", "contact_id", "user_id", "sender_email"],
    )?;
    let sender = args.req_str("sender_email")?;
    if !is_plain_email(sender) {
        return Err(ToolError::InvalidArguments(
            "`sender_email` must be an email address".into(),
        ));
    }
    let body = json!({
        "sequenceId": args.req_id("sequence_id")?,
        "contactId": args.req_id("contact_id")?,
        "senderEmail": sender,
    });
    let path = format!(
        "/automation/v4/sequences/enrollments{}",
        query(&[("userId", args.req_id("user_id")?.to_string())])
    );
    let answer = api.send_json(Method::POST, &path, &body).await?;
    let mut output = created(&answer, "sequence_enrollment", idempotency_key);
    // HubSpot sends these ids as strings or numbers; they are kept as sent.
    output.structured["record"]["sequence_id"] =
        answer.get("sequenceId").cloned().unwrap_or(Value::Null);
    output.structured["record"]["contact_id"] =
        answer.get("toObjectId").cloned().unwrap_or(Value::Null);
    Ok(output)
}

/// Run write tool `name` as an approved proposal's execution, under its
/// idempotency key `key` (the proposal id, [`crate::approved`]). Only
/// [`ConnectorHandler::call_tool`] calls this, and only for a call the server
/// marked as the approved execution.
async fn write(
    api: &JsonApi,
    name: &str,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    match name {
        "hubspot.deals.update_stage" => update_deal_stage(api, arguments, key).await,
        "hubspot.notes.create" => create_note(api, arguments, key).await,
        "hubspot.tasks.create" => create_task(api, arguments, key).await,
        "hubspot.sequences.enroll" => enroll_in_sequence(api, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(id: &str, closed: bool, probability: &str) -> Value {
        json!({"id": id, "label": id, "closed": closed, "probability": probability})
    }

    fn deal(stage: &str, amount: Option<&str>, created: &str, close: &str) -> Value {
        json!({"stage_id": stage, "amount": amount, "currency": "USD", "created_on": created, "close_date": close})
    }

    /// The funnel counts a deal in every open stage up to its own and in the
    /// won stage, lost deals leave the funnel, amounts sum exactly per
    /// currency, the win cycle averages creation-to-close days, and a deal in
    /// an unknown stage is counted apart.
    #[test]
    fn a_pipeline_summary_counts_the_funnel_amounts_and_win_cycle() {
        let pipeline = json!({"source_id": "default", "label": "Sales", "stages": [
            stage("qualified", false, "0.2"),
            stage("proposal", false, "0.6"),
            stage("won", true, "1.0"),
            stage("lost", true, "0.0"),
        ]});
        let deals = [
            deal("qualified", Some("1000.10"), "2026-09-01", "2026-12-01"),
            deal("qualified", None, "2026-09-02", "2026-12-01"),
            deal("proposal", Some("2500"), "2026-08-01", "2026-11-30"),
            deal("won", Some("4000.50"), "2026-07-01", "2026-07-31"),
            deal("won", Some("0.40"), "2026-07-01", "2026-08-10"),
            deal("lost", Some("900"), "2026-06-01", "2026-06-15"),
            deal("archived-stage", Some("1"), "2026-06-01", "2026-06-15"),
        ];
        let summary = summarize_pipeline(&pipeline, &deals);
        assert_eq!(summary["deals"], 7);
        assert_eq!(summary["unstaged"], 1);
        let stages = summary["stages"].as_array().unwrap();
        let field = |i: usize, key: &str| stages[i][key].clone();
        assert_eq!(field(0, "count"), 2);
        assert_eq!(field(0, "amount"), json!({"USD": "1000.10"}));
        // qualified: 2 + proposal 1 + won 2.
        assert_eq!(field(0, "reached"), 5);
        assert_eq!(field(0, "conversion_from_previous"), Value::Null);
        assert_eq!(field(1, "reached"), 3);
        assert_eq!(field(1, "conversion_from_previous"), "0.6000");
        assert_eq!(field(2, "reached"), 2);
        assert_eq!(field(2, "won"), true);
        assert_eq!(field(2, "amount"), json!({"USD": "4000.90"}));
        assert_eq!(field(2, "average_cycle_days"), "35.0");
        assert_eq!(field(3, "reached"), Value::Null);
        assert_eq!(field(3, "count"), 1);
    }

    #[test]
    fn decimal_amounts_sum_exactly() {
        assert_eq!(decimal_to_cents("1250.5"), Some(125_050));
        assert_eq!(decimal_to_cents("-0.01"), Some(-1));
        assert_eq!(decimal_to_cents("10.000"), Some(1000));
        for bad in ["", "1.005", "1e3", "+1", "1,000", "abc"] {
            assert_eq!(decimal_to_cents(bad), None, "{bad}");
        }
        assert_eq!(cents_text(-5), "-0.05");
    }
}
