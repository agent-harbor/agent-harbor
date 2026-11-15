// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `google-analytics` connector (`google-analytics-search-console`
//! Extension): read-only telemetry from two Google APIs, each behind its own
//! client and API base, with one Google OAuth 2.0 access token (scopes
//! `analytics.readonly` and `webmasters.readonly`) in
//! `GOOGLE_ANALYTICS_ACCESS_TOKEN`, sent as a bearer token:
//!
//! - **Google Analytics 4**, the Data API
//!   (<https://developers.google.com/analytics/devguides/reporting/data/v1/rest>),
//!   base `https://analyticsdata.googleapis.com`: bounded `runReport`
//!   reports (dimensions and metrics by API name, at most
//!   [`MAX_GA4_ROWS`] rows) and a landing-page report.
//! - **Search Console**, the Search Console API
//!   (<https://developers.google.com/webmaster-tools/v1/api_reference_index>),
//!   base `https://searchconsole.googleapis.com`: the verified sites, search
//!   analytics (at most [`MAX_GSC_ROWS`] rows), URL inspection (index and
//!   crawl status), and CTR regression detection, which compares two periods
//!   with the pure [`detect_ctr_anomalies`].
//!
//! The connector has **no write tool** in either mode: its Extension forbids
//! every tool outside its read tier (`forbidden_tools = ["*"]`).
//! Report metrics are returned as the API sends them (GA4 metric values are
//! decimal strings; Search Console clicks and impressions are counts, CTR and
//! position JSON numbers): they are measurements, not money.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::support::{
    Args, BearerCredential, JsonApi, date_schema, limit_schema, list_output, object_schema,
    percent_encode, text, tool,
};
use crate::handler::{ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "google-analytics";

/// The GA4 Data API origin.
pub const GA4_API_BASE: &str = "https://analyticsdata.googleapis.com";

/// The Search Console API origin.
pub const SEARCH_CONSOLE_API_BASE: &str = "https://searchconsole.googleapis.com";

/// The environment variable the manifest injects the access token as.
pub const CREDENTIAL_ENV: &str = "GOOGLE_ANALYTICS_ACCESS_TOKEN";

/// The read tools (the only tools).
pub const READ_TOOLS: &[&str] = &[
    "ga4.reports.run",
    "ga4.reports.landing_pages",
    "gsc.sites.list",
    "gsc.search_analytics.query",
    "gsc.url_inspection.inspect",
    "gsc.ctr_anomalies.detect",
];

/// The hard row cap of a GA4 report.
pub const MAX_GA4_ROWS: u32 = 10_000;

/// The hard row cap of a Search Console query, the API's own maximum
/// (<https://developers.google.com/webmaster-tools/v1/searchanalytics/query>).
pub const MAX_GSC_ROWS: u32 = 25_000;

/// The Data API's limits on one request
/// (<https://developers.google.com/analytics/devguides/reporting/data/v1/rest/v1beta/properties/runReport>).
const MAX_DIMENSIONS: usize = 9;
const MAX_METRICS: usize = 10;

const GSC_DIMENSIONS: &[&str] = &[
    "query",
    "page",
    "country",
    "device",
    "date",
    "searchAppearance",
];

/// The `google-analytics` connector handler. The access mode changes
/// nothing: there is no write tool to list.
pub struct GoogleAnalyticsConnector {
    ga4: JsonApi,
    search_console: JsonApi,
}

impl GoogleAnalyticsConnector {
    /// A handler over the two APIs.
    pub fn new(ga4: JsonApi, search_console: JsonApi) -> Self {
        Self {
            ga4,
            search_console,
        }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let credential = BearerCredential::from_env(CREDENTIAL_ENV);
    let ga4 = SaasHttpClient::new(ApiBase::production(GA4_API_BASE)?, &context.http)?;
    let gsc = SaasHttpClient::new(ApiBase::production(SEARCH_CONSOLE_API_BASE)?, &context.http)?;
    Ok(Arc::new(GoogleAnalyticsConnector::new(
        JsonApi::new("Google Analytics", ga4, credential.clone()),
        JsonApi::new("Search Console", gsc, credential),
    )))
}

fn property_schema() -> Value {
    json!({"type": "string", "pattern": "^[0-9]{1,20}$", "description": "The GA4 property id (digits)."})
}

fn site_schema() -> Value {
    json!({"type": "string", "maxLength": 2048, "description": "The Search Console property: a URL prefix (https://example.com/) or sc-domain:example.com."})
}

fn period_properties() -> Value {
    json!({"start_date": date_schema("First day."), "end_date": date_schema("Last day.")})
}

fn names_schema(max: usize, what: &str) -> Value {
    json!({"type": "array", "minItems": 1, "maxItems": max, "uniqueItems": true,
           "items": {"type": "string", "pattern": API_NAME_PATTERN}, "description": what})
}

/// The JSON Schema `pattern` of [`is_api_name`].
const API_NAME_PATTERN: &str = "^[A-Za-z][A-Za-z0-9_:]{0,99}$";

/// A GA4 dimension or metric API name (`sessionDefaultChannelGroup`,
/// `customEvent:plan`).
fn is_api_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
}

fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    base
}

#[async_trait]
impl ConnectorHandler for GoogleAnalyticsConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "ga4.reports.run",
                "A bounded GA4 report: dimensions and metrics by API name over a date range (acquisition and conversion funnels), at most 10000 rows.",
                object_schema(
                    merge(
                        period_properties(),
                        json!({
                            "property_id": property_schema(),
                            "dimensions": names_schema(MAX_DIMENSIONS, "Dimension API names."),
                            "metrics": names_schema(MAX_METRICS, "Metric API names."),
                            "order_by_metric": {"type": "string", "pattern": API_NAME_PATTERN, "description": "Sort by this metric, descending."},
                            "limit": limit_schema(MAX_GA4_ROWS, 1000),
                            "offset": {"type": "integer", "minimum": 0, "default": 0},
                        }),
                    ),
                    &["property_id", "start_date", "end_date", "metrics"],
                ),
            ),
            tool(
                "ga4.reports.landing_pages",
                "GA4 landing pages by sessions, with bounce rate and key events.",
                object_schema(
                    merge(
                        period_properties(),
                        json!({"property_id": property_schema(), "limit": limit_schema(MAX_GA4_ROWS, 100)}),
                    ),
                    &["property_id", "start_date", "end_date"],
                ),
            ),
            tool(
                "gsc.sites.list",
                "The Search Console properties this token can read.",
                object_schema(json!({}), &[]),
            ),
            tool(
                "gsc.search_analytics.query",
                "Search Console clicks, impressions, CTR and position by query, page, country, device or date, at most 25000 rows.",
                object_schema(
                    merge(
                        period_properties(),
                        json!({
                            "site_url": site_schema(),
                            "dimensions": {"type": "array", "maxItems": 3, "uniqueItems": true, "items": {"type": "string", "enum": GSC_DIMENSIONS}},
                            "limit": limit_schema(MAX_GSC_ROWS, 1000),
                            "start_row": {"type": "integer", "minimum": 0, "default": 0},
                        }),
                    ),
                    &["site_url", "start_date", "end_date"],
                ),
            ),
            tool(
                "gsc.url_inspection.inspect",
                "A URL's Google index and crawl status (verdict, coverage, robots.txt, last crawl).",
                object_schema(
                    json!({"site_url": site_schema(), "url": {"type": "string", "maxLength": 2048, "description": "The page to inspect, under the property."}}),
                    &["site_url", "url"],
                ),
            ),
            tool(
                "gsc.ctr_anomalies.detect",
                "CTR regressions: queries or pages whose click-through rate fell by at least the threshold from a baseline period to the current one, with enough impressions in both.",
                object_schema(
                    json!({
                        "site_url": site_schema(),
                        "dimension": {"type": "string", "enum": ["query", "page"], "default": "query"},
                        "current_start": date_schema("First day of the current period."),
                        "current_end": date_schema("Last day of the current period."),
                        "baseline_start": date_schema("First day of the baseline period."),
                        "baseline_end": date_schema("Last day of the baseline period."),
                        "min_impressions": {"type": "integer", "minimum": 1, "default": 100},
                        "min_relative_drop": {"type": "number", "exclusiveMinimum": 0, "maximum": 1, "default": 0.3},
                        "limit": limit_schema(MAX_GSC_ROWS, 1000),
                    }),
                    &[
                        "site_url",
                        "current_start",
                        "current_end",
                        "baseline_start",
                        "baseline_end",
                    ],
                ),
            ),
        ]
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "ga4.reports.run" => ga4_report(&self.ga4, arguments).await,
            "ga4.reports.landing_pages" => ga4_landing_pages(&self.ga4, arguments).await,
            "gsc.sites.list" => gsc_sites(&self.search_console, arguments).await,
            "gsc.search_analytics.query" => gsc_query(&self.search_console, arguments).await,
            "gsc.url_inspection.inspect" => gsc_inspect(&self.search_console, arguments).await,
            "gsc.ctr_anomalies.detect" => gsc_ctr_anomalies(&self.search_console, arguments).await,
            other => Err(ToolError::failed(format!(
                "the google-analytics connector has no tool {other}"
            ))),
        }
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

/// A checked date range.
fn period(args: &Args<'_>, start: &str, end: &str) -> Result<(String, String), ToolError> {
    let (from, to) = (args.req_date(start)?, args.req_date(end)?);
    if from > to {
        return Err(invalid(format!("`{start}` is after `{end}`")));
    }
    Ok((from.to_string(), to.to_string()))
}

fn property_id<'a>(args: &Args<'a>) -> Result<&'a str, ToolError> {
    let id = args.req_str("property_id")?;
    if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("`property_id` must be a GA4 property id (digits)"));
    }
    Ok(id)
}

fn api_names<'a>(
    args: &Args<'a>,
    key: &str,
    max: usize,
) -> Result<Option<Vec<&'a str>>, ToolError> {
    let names = args.opt_strings(key, max)?;
    if let Some(names) = &names {
        for (index, name) in names.iter().enumerate() {
            if !is_api_name(name) {
                return Err(invalid(format!("`{name}` is not a GA4 API name")));
            }
            if names[..index].contains(name) {
                return Err(invalid(format!("`{key}` names `{name}` twice")));
            }
        }
    }
    Ok(names)
}

/// A `runReport` answer as `columns` and `rows`, each row with its
/// `dimensions` and `metrics` by name.
fn ga4_rows(body: &Value) -> (Vec<Value>, Vec<Value>) {
    let headers = |key: &str| -> Vec<String> {
        super::support::array(body, key)
            .iter()
            .filter_map(|header| header.get("name").and_then(Value::as_str).map(str::to_string))
            .collect()
    };
    let (dimension_names, metric_names) = (headers("dimensionHeaders"), headers("metricHeaders"));
    let columns = dimension_names
        .iter()
        .map(|name| json!({"name": name, "type": "dimension"}))
        .chain(super::support::array(body, "metricHeaders").iter().map(|header| {
            json!({"name": text(header, "/name"), "type": "metric", "metric_type": text(header, "/type")})
        }))
        .collect();
    let values = |row: &Value, key: &str, names: &[String]| -> Map<String, Value> {
        names
            .iter()
            .zip(super::support::array(row, key))
            .map(|(name, value)| (name.clone(), text(value, "/value")))
            .collect()
    };
    let rows = super::support::array(body, "rows")
        .iter()
        .take(MAX_GA4_ROWS as usize)
        .map(|row| {
            json!({
                "dimensions": values(row, "dimensionValues", &dimension_names),
                "metrics": values(row, "metricValues", &metric_names),
            })
        })
        .collect();
    (columns, rows)
}

fn ga4_output(property: &str, body: &Value, limit: u32, offset: u64) -> ToolOutput {
    let (columns, rows) = ga4_rows(body);
    let total = body.get("rowCount").and_then(Value::as_u64);
    let seen = offset + rows.len() as u64;
    let has_more = total.is_some_and(|total| seen < total);
    ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "report",
        "record": {
            "source": "ga4",
            "kind": "report",
            "source_id": format!("properties/{property}"),
            "columns": columns,
            "rows": rows,
            "row_count": total,
            "currency": text(body, "/metadata/currencyCode"),
            "time_zone": text(body, "/metadata/timeZone"),
        },
        "page": {"has_more": has_more, "next_offset": if has_more { json!(seen) } else { Value::Null }, "limit": limit},
    }))
}

/// `POST /v1beta/properties/{property}:runReport`.
async fn run_report(api: &JsonApi, property: &str, body: &Value) -> Result<Value, ToolError> {
    api.send_json(
        Method::POST,
        &format!("/v1beta/properties/{property}:runReport"),
        body,
    )
    .await
}

async fn ga4_report(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "property_id",
            "start_date",
            "end_date",
            "dimensions",
            "metrics",
            "order_by_metric",
            "limit",
            "offset",
        ],
    )?;
    let property = property_id(&args)?;
    let (start, end) = period(&args, "start_date", "end_date")?;
    let dimensions = api_names(&args, "dimensions", MAX_DIMENSIONS)?.unwrap_or_default();
    let metrics = api_names(&args, "metrics", MAX_METRICS)?
        .ok_or_else(|| invalid("`metrics` is required"))?;
    let limit = args.limit("limit", 1000, MAX_GA4_ROWS)?;
    let offset = args.opt_u64("offset", 0, 100_000_000)?.unwrap_or(0);
    let mut body = json!({
        "dateRanges": [{"startDate": start, "endDate": end}],
        "dimensions": dimensions.iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
        "metrics": metrics.iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
        "limit": limit.to_string(),
        "offset": offset.to_string(),
    });
    if let Some(order) = args.opt_str("order_by_metric")? {
        if !metrics.contains(&order) {
            return Err(invalid(
                "`order_by_metric` must be one of the requested `metrics`",
            ));
        }
        body["orderBys"] = json!([{"metric": {"metricName": order}, "desc": true}]);
    }
    let answer = run_report(api, property, &body).await?;
    Ok(ga4_output(property, &answer, limit, offset))
}

async fn ga4_landing_pages(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["property_id", "start_date", "end_date", "limit"],
    )?;
    let property = property_id(&args)?;
    let (start, end) = period(&args, "start_date", "end_date")?;
    let limit = args.limit("limit", 100, MAX_GA4_ROWS)?;
    let body = json!({
        "dateRanges": [{"startDate": start, "endDate": end}],
        "dimensions": [{"name": "landingPagePlusQueryString"}],
        "metrics": [{"name": "sessions"}, {"name": "bounceRate"}, {"name": "keyEvents"}],
        "orderBys": [{"metric": {"metricName": "sessions"}, "desc": true}],
        "limit": limit.to_string(),
    });
    let answer = run_report(api, property, &body).await?;
    Ok(ga4_output(property, &answer, limit, 0))
}

/// A Search Console property: `sc-domain:<host>` or an `http(s)://` URL
/// prefix, printable ASCII. It is percent-encoded as one path segment.
fn site_url<'a>(args: &Args<'a>, key: &str) -> Result<&'a str, ToolError> {
    let site = args.req_str(key)?;
    let shaped = site.len() <= 2048
        && site.bytes().all(|b| b.is_ascii_graphic())
        && (site.starts_with("sc-domain:")
            || site.starts_with("https://")
            || site.starts_with("http://"));
    if !shaped {
        return Err(invalid(format!(
            "`{key}` must be a Search Console property (https://example.com/ or sc-domain:example.com)"
        )));
    }
    Ok(site)
}

fn site_path(site: &str, rest: &str) -> String {
    format!("/webmasters/v3/sites/{}{rest}", percent_encode(site))
}

/// `GET /webmasters/v3/sites`
/// (<https://developers.google.com/webmaster-tools/v1/sites/list>).
async fn gsc_sites(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    Args::new(arguments, &[])?;
    let body = api.get("/webmasters/v3/sites").await?;
    let records = super::support::array(&body, "siteEntry")
        .iter()
        .map(|site| {
            json!({
                "source": "search_console",
                "kind": "site",
                "source_id": text(site, "/siteUrl"),
                "permission_level": text(site, "/permissionLevel"),
            })
        })
        .collect();
    Ok(list_output(
        CONNECTOR,
        "site",
        records,
        json!({"has_more": false}),
    ))
}

/// One Search Console row, its `keys` named by the requested dimensions.
fn gsc_row(row: &Value, dimensions: &[&str]) -> Value {
    let keys: Map<String, Value> = dimensions
        .iter()
        .zip(super::support::array(row, "keys"))
        .map(|(name, key)| (name.to_string(), key.clone()))
        .collect();
    json!({
        "keys": keys,
        "clicks": row.get("clicks").cloned().unwrap_or(Value::Null),
        "impressions": row.get("impressions").cloned().unwrap_or(Value::Null),
        "ctr": row.get("ctr").cloned().unwrap_or(Value::Null),
        "position": row.get("position").cloned().unwrap_or(Value::Null),
    })
}

/// `POST /webmasters/v3/sites/{siteUrl}/searchAnalytics/query`
/// (<https://developers.google.com/webmaster-tools/v1/searchanalytics/query>).
async fn search_analytics(
    api: &JsonApi,
    site: &str,
    (start, end): (String, String),
    dimensions: &[&str],
    limit: u32,
    start_row: u64,
) -> Result<Value, ToolError> {
    let body = json!({
        "startDate": start,
        "endDate": end,
        "dimensions": dimensions,
        "rowLimit": limit,
        "startRow": start_row,
        "type": "web",
    });
    api.send_json(
        Method::POST,
        &site_path(site, "/searchAnalytics/query"),
        &body,
    )
    .await
}

async fn gsc_query(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "site_url",
            "start_date",
            "end_date",
            "dimensions",
            "limit",
            "start_row",
        ],
    )?;
    let site = site_url(&args, "site_url")?;
    let range = period(&args, "start_date", "end_date")?;
    let mut dimensions: Vec<&str> = Vec::new();
    for name in args.opt_strings("dimensions", 3)?.unwrap_or_default() {
        let known =
            GSC_DIMENSIONS.iter().copied().find(|known| *known == name).ok_or_else(|| {
                invalid(format!(
                    "`dimensions` entries are among {}",
                    GSC_DIMENSIONS.join(", ")
                ))
            })?;
        if dimensions.contains(&known) {
            return Err(invalid(format!("`dimensions` names `{known}` twice")));
        }
        dimensions.push(known);
    }
    let limit = args.limit("limit", 1000, MAX_GSC_ROWS)?;
    let start_row = args.opt_u64("start_row", 0, 10_000_000)?.unwrap_or(0);
    let body = search_analytics(api, site, range, &dimensions, limit, start_row).await?;
    let rows: Vec<Value> = super::support::array(&body, "rows")
        .iter()
        .take(MAX_GSC_ROWS as usize)
        .map(|row| gsc_row(row, &dimensions))
        .collect();
    let has_more = rows.len() as u32 == limit;
    let page = json!({"has_more": has_more, "next_start_row": if has_more { json!(start_row + rows.len() as u64) } else { Value::Null }});
    let mut output = list_output(CONNECTOR, "search_analytics_row", rows, page);
    output.structured["site_url"] = Value::String(site.to_string());
    Ok(output)
}

/// `POST /v1/urlInspection/index:inspect`
/// (<https://developers.google.com/webmaster-tools/v1/urlInspection.index/inspect>).
async fn gsc_inspect(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["site_url", "url"])?;
    let site = site_url(&args, "site_url")?;
    let url = args.req_str("url")?;
    if url.len() > 2048
        || !url.bytes().all(|b| b.is_ascii_graphic())
        || !(url.starts_with("https://") || url.starts_with("http://"))
    {
        return Err(invalid("`url` must be an absolute http(s) URL"));
    }
    let body = api
        .send_json(
            Method::POST,
            "/v1/urlInspection/index:inspect",
            &json!({"inspectionUrl": url, "siteUrl": site}),
        )
        .await?;
    let index = |field: &str| {
        text(
            &body,
            &format!("/inspectionResult/indexStatusResult/{field}"),
        )
    };
    Ok(ToolOutput::new(json!({
        "connector": CONNECTOR,
        "kind": "url_inspection",
        "record": {
            "source": "search_console",
            "kind": "url_inspection",
            "source_id": url,
            "verdict": index("verdict"),
            "coverage_state": index("coverageState"),
            "robots_txt_state": index("robotsTxtState"),
            "indexing_state": index("indexingState"),
            "page_fetch_state": index("pageFetchState"),
            "last_crawl_time": index("lastCrawlTime"),
            "google_canonical": index("googleCanonical"),
        },
    })))
}

/// The thresholds of [`detect_ctr_anomalies`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CtrThresholds {
    /// A key is compared only when it had at least this many impressions in
    /// **both** periods, so a handful of impressions cannot make an anomaly.
    pub min_impressions: u64,
    /// The smallest relative CTR drop reported, `(baseline - current) /
    /// baseline`, from 0 (exclusive) to 1.
    pub min_relative_drop: f64,
}

/// CTR regressions between a `baseline` and a `current` period, from
/// Search Console rows (`{keys: [<key>], clicks, impressions, ctr,
/// position}`) grouped by one dimension.
///
/// A key is reported when it appears in both periods with at least
/// `min_impressions` impressions in each, its baseline CTR is above zero,
/// and its CTR fell by at least `min_relative_drop` of the baseline. Each
/// anomaly carries both periods' clicks, impressions, CTR and position, the
/// relative drop and the position change (positive is worse). They are
/// ordered by relative drop, largest first, then by key. CTR is recomputed
/// from clicks and impressions when both are present, so a provider's
/// rounding cannot create or hide an anomaly. Pure.
pub fn detect_ctr_anomalies(
    baseline: &[Value],
    current: &[Value],
    thresholds: CtrThresholds,
) -> Vec<Value> {
    struct Row {
        clicks: f64,
        impressions: f64,
        ctr: f64,
        position: Option<f64>,
    }
    let index = |rows: &[Value]| -> BTreeMap<String, Row> {
        rows.iter()
            .filter_map(|row| {
                let key = row.pointer("/keys/0").and_then(Value::as_str)?.to_string();
                let clicks = row.get("clicks").and_then(Value::as_f64).unwrap_or(0.0);
                let impressions = row.get("impressions").and_then(Value::as_f64)?;
                let ctr = if impressions > 0.0 {
                    clicks / impressions
                } else {
                    row.get("ctr").and_then(Value::as_f64).unwrap_or(0.0)
                };
                let position = row.get("position").and_then(Value::as_f64);
                Some((
                    key,
                    Row {
                        clicks,
                        impressions,
                        ctr,
                        position,
                    },
                ))
            })
            .collect()
    };
    let (before, after) = (index(baseline), index(current));
    let minimum = thresholds.min_impressions as f64;
    let mut anomalies: Vec<(f64, String, Value)> = before
        .iter()
        .filter_map(|(key, old)| {
            let new = after.get(key)?;
            if old.impressions < minimum || new.impressions < minimum || old.ctr <= 0.0 {
                return None;
            }
            let drop = (old.ctr - new.ctr) / old.ctr;
            // A drop exactly at the threshold counts, whatever the last bit
            // of the floating-point division says.
            if drop + 1e-9 < thresholds.min_relative_drop {
                return None;
            }
            let round = |value: f64| (value * 10_000.0).round() / 10_000.0;
            let period = |row: &Row| {
                json!({"clicks": row.clicks, "impressions": row.impressions, "ctr": round(row.ctr), "position": row.position.map(round)})
            };
            let position_change = match (old.position, new.position) {
                (Some(old), Some(new)) => json!(round(new - old)),
                _ => Value::Null,
            };
            Some((
                drop,
                key.clone(),
                json!({
                    "source": "search_console",
                    "kind": "ctr_anomaly",
                    "source_id": key,
                    "baseline": period(old),
                    "current": period(new),
                    "relative_drop": round(drop),
                    "position_change": position_change,
                }),
            ))
        })
        .collect();
    anomalies.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    anomalies.into_iter().map(|(_, _, anomaly)| anomaly).collect()
}

async fn gsc_ctr_anomalies(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "site_url",
            "dimension",
            "current_start",
            "current_end",
            "baseline_start",
            "baseline_end",
            "min_impressions",
            "min_relative_drop",
            "limit",
        ],
    )?;
    let site = site_url(&args, "site_url")?;
    let dimension = args.opt_enum("dimension", &["query", "page"])?.unwrap_or("query");
    let current = period(&args, "current_start", "current_end")?;
    let baseline = period(&args, "baseline_start", "baseline_end")?;
    let min_impressions = args.opt_u64("min_impressions", 1, 1_000_000_000)?.unwrap_or(100);
    let min_relative_drop = match args.raw("min_relative_drop") {
        None | Some(Value::Null) => 0.3,
        Some(value) => value
            .as_f64()
            .filter(|drop| *drop > 0.0 && *drop <= 1.0)
            .ok_or_else(|| invalid("`min_relative_drop` must be a number above 0 and at most 1"))?,
    };
    let limit = args.limit("limit", 1000, MAX_GSC_ROWS)?;
    let thresholds = CtrThresholds {
        min_impressions,
        min_relative_drop,
    };
    let baseline_body =
        search_analytics(api, site, baseline.clone(), &[dimension], limit, 0).await?;
    let current_body = search_analytics(api, site, current.clone(), &[dimension], limit, 0).await?;
    let anomalies = detect_ctr_anomalies(
        super::support::array(&baseline_body, "rows"),
        super::support::array(&current_body, "rows"),
        thresholds,
    );
    let mut output = list_output(
        CONNECTOR,
        "ctr_anomaly",
        anomalies,
        json!({"has_more": false}),
    );
    output.structured["comparison"] = json!({
        "site_url": site,
        "dimension": dimension,
        "baseline": {"start": baseline.0, "end": baseline.1},
        "current": {"start": current.0, "end": current.1},
        "min_impressions": min_impressions,
        "min_relative_drop": min_relative_drop,
    });
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, clicks: u64, impressions: u64, position: f64) -> Value {
        json!({"keys": [key], "clicks": clicks, "impressions": impressions, "ctr": 0.0, "position": position})
    }

    /// A drop at or above the threshold with enough impressions in both
    /// periods is an anomaly; a smaller drop, a rise, too few impressions on
    /// either side, a key missing from one period and a zero baseline are
    /// not. Anomalies come largest drop first.
    #[test]
    fn ctr_anomalies_need_a_real_drop_on_enough_impressions() {
        let baseline = [
            row("pricing", 100, 1000, 3.0),  // CTR 0.10
            row("docs", 50, 1000, 5.0),      // CTR 0.05
            row("blog", 80, 1000, 4.0),      // CTR 0.08
            row("tiny", 9, 50, 2.0),         // too few impressions
            row("gone", 40, 1000, 6.0),      // not in the current period
            row("zero", 0, 1000, 9.0),       // CTR 0
            row("rising", 10, 1000, 8.0),    // CTR 0.01
            row("thin-now", 100, 1000, 3.0), // too few impressions now
        ];
        let current = [
            row("pricing", 40, 1000, 4.5), // 0.04: drop 0.6
            row("docs", 30, 1000, 5.0),    // 0.03: drop 0.4
            row("blog", 70, 1000, 4.0),    // 0.07: drop 0.125
            row("tiny", 0, 60, 2.0),
            row("zero", 0, 1000, 9.0),
            row("rising", 50, 1000, 3.0),
            row("thin-now", 0, 99, 3.0),
            row("new", 0, 1000, 3.0),
        ];
        let thresholds = CtrThresholds {
            min_impressions: 100,
            min_relative_drop: 0.3,
        };
        let anomalies = detect_ctr_anomalies(&baseline, &current, thresholds);
        let keys: Vec<&str> = anomalies.iter().map(|a| a["source_id"].as_str().unwrap()).collect();
        assert_eq!(keys, ["pricing", "docs"]);
        assert_eq!(anomalies[0]["relative_drop"], json!(0.6));
        assert_eq!(anomalies[0]["baseline"]["ctr"], json!(0.1));
        assert_eq!(anomalies[0]["current"]["ctr"], json!(0.04));
        assert_eq!(anomalies[0]["position_change"], json!(1.5));
        // Exactly at the threshold counts.
        let at = detect_ctr_anomalies(
            &[row("k", 10, 100, 1.0)],
            &[row("k", 7, 100, 1.0)],
            thresholds,
        );
        assert_eq!(at.len(), 1, "{at:?}");
        // Ties order by key.
        let tied = detect_ctr_anomalies(
            &[row("b", 10, 100, 1.0), row("a", 10, 100, 1.0)],
            &[row("b", 5, 100, 1.0), row("a", 5, 100, 1.0)],
            thresholds,
        );
        let keys: Vec<&str> = tied.iter().map(|a| a["source_id"].as_str().unwrap()).collect();
        assert_eq!(keys, ["a", "b"]);
    }

    #[test]
    fn api_names_are_identifiers() {
        for good in [
            "sessions",
            "sessionDefaultChannelGroup",
            "customEvent:plan_tier",
        ] {
            assert!(is_api_name(good), "{good}");
        }
        for bad in [
            "",
            "1sessions",
            "sessions,users",
            "a b",
            "a/b",
            &"x".repeat(101),
        ] {
            assert!(!is_api_name(bad), "{bad}");
        }
    }
}
