// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `notion` connector (`notion-knowledge` Extension): the Notion API
//! (<https://developers.notion.com/reference/intro>) with an integration
//! token in `NOTION_ACCESS_TOKEN`, sent as a bearer token
//! (<https://developers.notion.com/reference/authentication>), with the API
//! version pinned by the `Notion-Version` header ([`NOTION_VERSION`]).
//!
//! Read tools search the pages and databases shared with the integration,
//! read a page's properties, query a database's rows (optionally only those
//! edited at or after an instant, the cursor a later poll would keep), and
//! mirror a page into Markdown: its block tree, read to a bounded depth and size,
//! rendered by the pure [`blocks_markdown`]. Property values are flattened
//! by the pure [`property_value`].
//!
//! **Write tools** (`specs/Department-SaaS-Connectors.md` § Legal and
//! knowledge connector handlers, "The write-gated mode" and "Write tools";
//! M6, approval pending). In `write-gated` mode the handler also lists
//! [`WRITE_TOOLS`], after the read tier: setting a page's property values
//! ([`update_page_properties`]) and adding a row to a database
//! ([`create_database_row`]). Both are held by the Connector Tool Gateway as
//! `knowledge.write` proposals (bundle `publication.approve`), and the
//! handler runs one only as the execution of an approved proposal
//! ([`crate::approved`]); any other call of one is the not-executed tool
//! error and sends nothing. In `read-only` mode they are not listed, so a call
//! of one is an unknown tool. The executor runs them with the
//! `notion-write-token` integration (update and insert content), injected
//! into the same [`CREDENTIAL_ENV`] the session's read-only integration
//! uses. Notion takes no idempotency key, so the proposal id is only
//! returned with the result. A page's content (its blocks) is not offered
//! as a write, and `notion.pages.archive` stays forbidden.
//!
//! The server writes no file: the skill has the agent save the mirror under
//! the connector's `artifact_inbox_dir`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::markdown::{self, Style};
use super::support::{
    Args, BearerCredential, JsonApi, array, check_idempotency_key, id_schema, instant_schema,
    limit_schema, list_output, object_schema, query, rfc3339_utc, text, text_schema, tool,
    write_output, write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "notion";

/// Notion's API origin.
pub const API_BASE: &str = "https://api.notion.com";

/// The environment variable the manifest injects the token as.
pub const CREDENTIAL_ENV: &str = "NOTION_ACCESS_TOKEN";

/// The provider name in tool errors.
pub const PROVIDER: &str = "Notion";

/// The API version every request names
/// (<https://developers.notion.com/reference/versioning>): the version whose
/// databases are queried by id, before data sources split them.
pub const NOTION_VERSION: &str = "2022-06-28";

const HEADERS: &[(&str, &str)] = &[("Notion-Version", NOTION_VERSION)];

/// The read tools.
pub const READ_TOOLS: &[&str] = &[
    "notion.search",
    "notion.pages.get",
    "notion.pages.markdown",
    "notion.databases.query",
];

/// The write tools, listed in `write-gated` mode only and run only as an
/// approved execution, in the order the manifest's write tier names them.
pub const WRITE_TOOLS: &[&str] = &["notion.pages.update", "notion.databases.create_row"];

/// The write tools a second identical request leaves as the first did: a
/// `PATCH` that sets the given property values. The manifest's rule declares
/// it `idempotent = true`; a row creation is not (a resend adds a row).
pub const IDEMPOTENT_WRITE_TOOLS: &[&str] = &["notion.pages.update"];

/// The property value types a write may set: the one key of each value
/// object of API version [`NOTION_VERSION`]
/// (<https://developers.notion.com/reference/page-property-values>). Every
/// other type is computed by Notion (`formula`, `rollup`, the created and
/// edited times and people, `unique_id`, `button`), holds uploaded files
/// whose URLs Notion signs (`files`), or is a wiki page's verification, and
/// is refused before anything is sent.
pub const WRITABLE_PROPERTY_TYPES: &[&str] = &[
    "title",
    "rich_text",
    "number",
    "select",
    "multi_select",
    "status",
    "date",
    "checkbox",
    "url",
    "email",
    "phone_number",
    "people",
    "relation",
];

/// The most property values one write sets.
pub const MAX_WRITE_PROPERTIES: usize = 100;

/// The longest property name or id a write accepts, in characters.
pub const MAX_PROPERTY_KEY_CHARS: usize = 200;

/// The most blocks one mirror reads; beyond them the result says
/// `blocks_truncated`.
pub const MAX_MIRROR_BLOCKS: usize = 1000;

/// How deep a mirror follows nested blocks (a top-level block is depth 1).
pub const MAX_MIRROR_DEPTH: usize = 4;

/// The Notion API's page size limit
/// (<https://developers.notion.com/reference/intro#pagination>).
const PAGE_SIZE: u32 = 100;

/// The `notion` connector handler.
pub struct NotionConnector {
    mode: AccessMode,
    api: JsonApi,
}

impl NotionConnector {
    /// A handler over `api`; `write-gated` mode also lists [`WRITE_TOOLS`].
    pub fn new(mode: AccessMode, api: JsonApi) -> Self {
        Self { mode, api }
    }
}

/// The API over `http` (bound to [`API_BASE`] in production), with the
/// version header.
pub fn api(http: SaasHttpClient, credential: BearerCredential) -> JsonApi {
    JsonApi::new(PROVIDER, http, credential).with_headers(HEADERS)
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(API_BASE)?, &context.http)?;
    Ok(Arc::new(NotionConnector::new(
        context.mode,
        api(http, BearerCredential::from_env(CREDENTIAL_ENV)),
    )))
}

fn cursor_schema() -> Value {
    id_schema("The previous page's page.next_cursor.")
}

/// The schema of a write's `properties` ([`writable_properties`]).
fn properties_schema() -> Value {
    json!({
        "type": "object",
        "description": "Property values by property name or id, each a Notion property value object (API version 2022-06-28) with exactly one key naming its type, e.g. {\"Status\": {\"status\": {\"name\": \"Active\"}}}.",
        "minProperties": 1,
        "maxProperties": MAX_WRITE_PROPERTIES,
        "propertyNames": {"minLength": 1, "maxLength": MAX_PROPERTY_KEY_CHARS},
        "additionalProperties": {
            "type": "object",
            "minProperties": 1,
            "maxProperties": 1,
            "propertyNames": {"enum": WRITABLE_PROPERTY_TYPES},
        },
    })
}

#[async_trait]
impl ConnectorHandler for NotionConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            tool(
                "notion.search",
                "Pages and databases shared with the integration whose title matches, most recently edited first.",
                object_schema(
                    json!({
                        "query": text_schema(500, "Text to match in titles (all when absent)."),
                        "object": {"type": "string", "enum": ["page", "database"]},
                        "page_size": limit_schema(PAGE_SIZE, 50),
                        "start_cursor": cursor_schema(),
                    }),
                    &[],
                ),
            ),
            tool(
                "notion.pages.get",
                "One page with its properties flattened to plain values.",
                object_schema(json!({"page_id": id_schema("The page.")}), &["page_id"]),
            ),
            tool(
                "notion.pages.markdown",
                "One page mirrored to Markdown: its properties and its block tree (bounded depth and size).",
                object_schema(json!({"page_id": id_schema("The page.")}), &["page_id"]),
            ),
            tool(
                "notion.databases.query",
                "The rows of a database (vendor registries, compliance checklists, roadmaps), optionally only those edited at or after an instant, oldest edit first.",
                object_schema(
                    json!({
                        "database_id": id_schema("The database."),
                        "edited_after": instant_schema("Only rows edited at or after this instant."),
                        "page_size": limit_schema(PAGE_SIZE, 100),
                        "start_cursor": cursor_schema(),
                    }),
                    &["database_id"],
                ),
            ),
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "notion.pages.update",
                    "Set property values of one page (a database row's fields). Never its content, archive state, icon or cover. Write-gated: held as a knowledge.write proposal for publication.approve.",
                    object_schema(
                        json!({
                            "page_id": id_schema("The page."),
                            "properties": properties_schema(),
                        }),
                        &["page_id", "properties"],
                    ),
                ),
                tool(
                    "notion.databases.create_row",
                    "Add one row (a page) to a database with the given property values, which must include its title property. Write-gated: held as a knowledge.write proposal for publication.approve.",
                    object_schema(
                        json!({
                            "database_id": id_schema("The database."),
                            "properties": properties_schema(),
                        }),
                        &["database_id", "properties"],
                    ),
                ),
            ]);
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "notion.search" => search(&self.api, arguments).await,
            "notion.pages.get" => page_get(&self.api, arguments).await,
            "notion.pages.markdown" => page_markdown(&self.api, arguments).await,
            "notion.databases.query" => database_query(&self.api, arguments).await,
            // Only an approved proposal's execution runs a write; any other
            // call of one sends nothing (`crate::approved`).
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => write(&self.api, name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
            other => Err(ToolError::failed(format!(
                "the notion connector has no tool {other}"
            ))),
        }
    }
}

/// The `next_cursor` of a Notion list answer.
fn cursor_page(body: &Value) -> Value {
    json!({
        "has_more": body.get("has_more").and_then(Value::as_bool).unwrap_or(false),
        "next_cursor": text(body, "/next_cursor"),
    })
}

/// The plain text of a rich text array.
fn plain(rich_text: &Value) -> String {
    rich_text
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| part.get("plain_text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

/// A rich text array as inline Markdown: each part's annotations (bold,
/// italic, strikethrough, code) and link
/// (<https://developers.notion.com/reference/rich-text>).
fn rich_markdown(rich_text: &Value) -> String {
    let Some(parts) = rich_text.as_array() else {
        return String::new();
    };
    parts
        .iter()
        .map(|part| {
            let content = part.get("plain_text").and_then(Value::as_str).unwrap_or("");
            let flag = |key: &str| {
                part.pointer(&format!("/annotations/{key}"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            markdown::styled(
                content,
                Style {
                    bold: flag("bold"),
                    italic: flag("italic"),
                    strikethrough: flag("strikethrough"),
                    code: flag("code"),
                    link: part.get("href").and_then(Value::as_str),
                },
            )
        })
        .collect()
}

/// A Notion property value as a plain JSON value, by its `type`
/// (<https://developers.notion.com/reference/property-value-object>):
/// title and rich text as their plain text; numbers and checkboxes as
/// themselves; select and status as the option name; multi-select as the
/// names; dates as `{start, end}`; people as `{full_name, email}` (the keys
/// the `crm_contact_pii` shield pattern covers); relations as page ids;
/// files as their names; a formula or rollup as its computed value; a unique
/// id as `PREFIX-n`; times and URL, email and phone values as strings. An
/// empty value is `null`, and an unknown type is `null`. Pure.
pub fn property_value(property: &Value) -> Value {
    let Some(kind) = property.get("type").and_then(Value::as_str) else {
        return Value::Null;
    };
    let value = property.get(kind).unwrap_or(&Value::Null);
    let non_empty = |text: String| {
        if text.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        }
    };
    let names = |items: &Value| -> Value {
        Value::Array(
            items
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.get("name").cloned()).collect())
                .unwrap_or_default(),
        )
    };
    match kind {
        "title" | "rich_text" => non_empty(plain(value)),
        "number" | "checkbox" | "url" | "email" | "phone_number" | "created_time"
        | "last_edited_time" => value.clone(),
        "select" | "status" => value.get("name").cloned().unwrap_or(Value::Null),
        "multi_select" | "files" => names(value),
        "date" => match value {
            Value::Object(date) => json!({
                "start": date.get("start").cloned().unwrap_or(Value::Null),
                "end": date.get("end").cloned().unwrap_or(Value::Null),
            }),
            _ => Value::Null,
        },
        "people" => Value::Array(
            value
                .as_array()
                .map(|people| {
                    people
                        .iter()
                        .map(|person| {
                            json!({
                                "full_name": text(person, "/name"),
                                "email": text(person, "/person/email"),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "relation" => Value::Array(
            value
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.get("id").cloned()).collect())
                .unwrap_or_default(),
        ),
        "created_by" | "last_edited_by" => value.get("id").cloned().unwrap_or(Value::Null),
        "formula" | "rollup" => match value.get("type").and_then(Value::as_str) {
            Some("array") => {
                Value::Array(array(value, "array").iter().map(property_value).collect())
            }
            Some(inner) => {
                let inner_value = value.get(inner).cloned().unwrap_or(Value::Null);
                if inner == "date" {
                    property_value(&json!({"type": "date", "date": inner_value}))
                } else {
                    inner_value
                }
            }
            None => Value::Null,
        },
        "unique_id" => match (
            value.get("prefix").and_then(Value::as_str),
            value.get("number"),
        ) {
            (Some(prefix), Some(Value::Number(number))) => json!(format!("{prefix}-{number}")),
            (None, Some(number)) => number.clone(),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

/// A page (or database row) normalised: its title, parent, times and every
/// property flattened by [`property_value`].
/// <https://developers.notion.com/reference/page>
fn page_record(page: &Value) -> Value {
    let properties = flattened_properties(page);
    let title = page
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|properties| {
            properties
                .values()
                .find(|p| p.get("type").and_then(Value::as_str) == Some("title"))
        })
        .map(property_value)
        .unwrap_or(Value::Null);
    json!({
        "source": "notion",
        "kind": "page",
        "source_id": text(page, "/id"),
        "url": text(page, "/url"),
        "title": title,
        "parent": parent(page),
        "created_at": text(page, "/created_time"),
        "last_edited_at": text(page, "/last_edited_time"),
        "archived": page.get("archived").and_then(Value::as_bool).unwrap_or(false),
        "properties": properties,
    })
}

/// Every property of a page, flattened by [`property_value`].
fn flattened_properties(page: &Value) -> Map<String, Value> {
    page.get("properties")
        .and_then(Value::as_object)
        .map(|properties| {
            properties
                .iter()
                .map(|(name, value)| (name.clone(), property_value(value)))
                .collect()
        })
        .unwrap_or_default()
}

/// `{type, id}` of an object's parent (`workspace` has no id).
fn parent(object: &Value) -> Value {
    let kind = object.pointer("/parent/type").and_then(Value::as_str);
    match kind {
        Some(kind) => json!({
            "type": kind,
            "id": object.pointer(&format!("/parent/{kind}")).filter(|id| id.is_string()).cloned().unwrap_or(Value::Null),
        }),
        None => Value::Null,
    }
}

/// A database normalised (its title and property names).
/// <https://developers.notion.com/reference/database>
fn database_record(database: &Value) -> Value {
    let columns: Vec<&String> = database
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().collect())
        .unwrap_or_default();
    json!({
        "source": "notion",
        "kind": "database",
        "source_id": text(database, "/id"),
        "url": text(database, "/url"),
        "title": match plain(database.get("title").unwrap_or(&Value::Null)) {
            title if title.is_empty() => Value::Null,
            title => Value::String(title),
        },
        "parent": parent(database),
        "last_edited_at": text(database, "/last_edited_time"),
        "columns": columns,
    })
}

/// `POST /v1/search` (<https://developers.notion.com/reference/post-search>).
async fn search(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["query", "object", "page_size", "start_cursor"])?;
    let mut body = json!({
        "page_size": args.limit("page_size", 50, PAGE_SIZE)?,
        "sort": {"direction": "descending", "timestamp": "last_edited_time"},
    });
    if let Some(text) = args.opt_text("query", 500)? {
        body["query"] = Value::String(text.to_string());
    }
    if let Some(object) = args.opt_enum("object", &["page", "database"])? {
        body["filter"] = json!({"property": "object", "value": object});
    }
    if let Some(cursor) = args.opt_id("start_cursor")? {
        body["start_cursor"] = Value::String(cursor.to_string());
    }
    let answer = api.send_json(Method::POST, "/v1/search", &body).await?;
    let records = array(&answer, "results")
        .iter()
        .map(
            |object| match object.get("object").and_then(Value::as_str) {
                Some("database") => database_record(object),
                _ => page_record(object),
            },
        )
        .collect();
    Ok(list_output(
        CONNECTOR,
        "page_or_database",
        records,
        cursor_page(&answer),
    ))
}

/// `GET /v1/pages/{page_id}` (<https://developers.notion.com/reference/retrieve-a-page>).
async fn fetch_page(api: &JsonApi, args: &Args<'_>) -> Result<Value, ToolError> {
    let id = args.req_id("page_id")?;
    Ok(page_record(&api.get(&format!("/v1/pages/{id}")).await?))
}

async fn page_get(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["page_id"])?;
    let record = fetch_page(api, &args).await?;
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "page", "record": record}),
    ))
}

/// The mirror's block budget, shared by the whole recursive read.
struct Budget {
    remaining: usize,
    truncated: bool,
}

/// `GET /v1/blocks/{id}/children`, every page
/// (<https://developers.notion.com/reference/get-block-children>), with each
/// block that has children given them under `children`, down to
/// [`MAX_MIRROR_DEPTH`] and at most [`MAX_MIRROR_BLOCKS`] blocks in all.
/// Child pages and databases are not descended into: they are pages of
/// their own.
fn block_tree<'a>(
    api: &'a JsonApi,
    block_id: String,
    depth: usize,
    budget: &'a mut Budget,
) -> Pin<Box<dyn Future<Output = Result<Vec<Value>, ToolError>> + Send + 'a>> {
    Box::pin(async move {
        let mut blocks = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            if budget.remaining == 0 {
                budget.truncated = true;
                break;
            }
            let mut pairs = vec![("page_size", PAGE_SIZE.to_string())];
            if let Some(cursor) = &cursor {
                pairs.push(("start_cursor", cursor.clone()));
            }
            let answer =
                api.get(&format!("/v1/blocks/{block_id}/children{}", query(&pairs))).await?;
            for block in array(&answer, "results") {
                if budget.remaining == 0 {
                    budget.truncated = true;
                    break;
                }
                budget.remaining -= 1;
                blocks.push(block.clone());
            }
            match answer.get("next_cursor").and_then(Value::as_str) {
                Some(next) if answer.get("has_more").and_then(Value::as_bool) == Some(true) => {
                    if !super::support::is_object_id(next) {
                        return Err(ToolError::failed("Notion answered an unusable next_cursor"));
                    }
                    cursor = Some(next.to_string());
                }
                _ => break,
            }
        }
        for block in &mut blocks {
            let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
            let nested = block.get("has_children").and_then(Value::as_bool) == Some(true)
                && !matches!(kind, "child_page" | "child_database");
            if !nested {
                continue;
            }
            if depth >= MAX_MIRROR_DEPTH {
                budget.truncated = true;
                continue;
            }
            let Some(id) = block
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| super::support::is_object_id(id))
            else {
                continue;
            };
            let children = block_tree(api, id.to_string(), depth + 1, budget).await?;
            block["children"] = Value::Array(children);
        }
        Ok(blocks)
    })
}

/// `notion.pages.markdown`: the page, its block tree and the Markdown.
async fn page_markdown(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["page_id"])?;
    let mut record = fetch_page(api, &args).await?;
    let mut budget = Budget {
        remaining: MAX_MIRROR_BLOCKS,
        truncated: false,
    };
    let blocks = block_tree(api, args.req_id("page_id")?.to_string(), 1, &mut budget).await?;
    let body = blocks_markdown(&blocks);
    let title = record.get("title").and_then(Value::as_str).map(markdown::escape);
    record["markdown"] = Value::String(match title {
        Some(title) => markdown::join_blocks(&[format!("# {title}"), body]),
        None => body,
    });
    record["blocks_read"] = json!(MAX_MIRROR_BLOCKS - budget.remaining);
    record["blocks_truncated"] = Value::Bool(budget.truncated);
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "page", "record": record}),
    ))
}

/// `POST /v1/databases/{id}/query`
/// (<https://developers.notion.com/reference/post-database-query>), oldest
/// edit first, optionally only the rows edited at or after `edited_after`
/// (the `last_edited_time` timestamp filter).
async fn database_query(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["database_id", "edited_after", "page_size", "start_cursor"],
    )?;
    let database = args.req_id("database_id")?;
    let mut body = json!({
        "page_size": args.limit("page_size", 100, PAGE_SIZE)?,
        "sorts": [{"timestamp": "last_edited_time", "direction": "ascending"}],
    });
    if let Some(after) = args.opt_str("edited_after")? {
        // Inclusive, Notion's `on_or_after`
        // (<https://developers.notion.com/reference/post-database-query-filter#timestamp>),
        // as `specs/Department-SaaS-Connectors.md` § Legal and knowledge
        // connector handlers ("Notion mirror") requires: a mirror resumes from
        // the newest `last_edited_at` it saved, and other rows can carry that
        // same instant (rows edited together, or one added or edited at that
        // instant after the poll read). The exclusive `after` skipped them on
        // every later poll. The rows at the
        // instant that the mirror already holds come back again, and it skips
        // each whose id and `last_edited_at` it holds (skill `notion-mirror`,
        // "File"); the connector keeps no poll state. `rfc3339_utc` drops
        // fractions of a second, which under an inclusive condition can only
        // add rows, never drop one.
        body["filter"] = json!({
            "timestamp": "last_edited_time",
            "last_edited_time": {"on_or_after": rfc3339_utc("edited_after", after)?},
        });
    }
    if let Some(cursor) = args.opt_id("start_cursor")? {
        body["start_cursor"] = Value::String(cursor.to_string());
    }
    let answer = api
        .send_json(
            Method::POST,
            &format!("/v1/databases/{database}/query"),
            &body,
        )
        .await?;
    let records = array(&answer, "results").iter().map(page_record).collect();
    Ok(list_output(
        CONNECTOR,
        "page",
        records,
        cursor_page(&answer),
    ))
}

/// The `properties` argument of a write, checked against the rule of
/// `notion.pages.update` (`specs/Department-SaaS-Connectors.md` § Legal and
/// knowledge connector handlers, "Write tools"): an object of 1 to
/// [`MAX_WRITE_PROPERTIES`] entries, each keyed by a property name or id of 1
/// to [`MAX_PROPERTY_KEY_CHARS`] characters that is not blank, each value a
/// property value object with exactly one key, one of
/// [`WRITABLE_PROPERTY_TYPES`]. What is inside that key is returned as given:
/// Notion validates it, and a refusal is a provider error. Pure.
pub fn writable_properties(arguments: &Map<String, Value>) -> Result<Value, ToolError> {
    let invalid = |message: String| ToolError::InvalidArguments(message);
    let properties = match arguments.get("properties") {
        None | Some(Value::Null) => return Err(invalid("`properties` is required".into())),
        Some(Value::Object(properties)) => properties,
        Some(_) => return Err(invalid("`properties` must be an object".into())),
    };
    if properties.is_empty() || properties.len() > MAX_WRITE_PROPERTIES {
        return Err(invalid(format!(
            "`properties` must hold from 1 to {MAX_WRITE_PROPERTIES} property values"
        )));
    }
    for (key, value) in properties {
        let length = key.chars().count();
        if length == 0 || length > MAX_PROPERTY_KEY_CHARS || key.trim().is_empty() {
            return Err(invalid(format!(
                "each `properties` key must be a property name or id of 1 to \
                 {MAX_PROPERTY_KEY_CHARS} characters, not blank"
            )));
        }
        let kind = match value {
            Value::Object(object) if object.len() == 1 => object.keys().next().map(String::as_str),
            _ => None,
        };
        match kind {
            Some(kind) if WRITABLE_PROPERTY_TYPES.contains(&kind) => {}
            Some(kind) => {
                return Err(invalid(format!(
                    "property {key:?}: a write cannot set a `{kind}` value (writable types: {})",
                    WRITABLE_PROPERTY_TYPES.join(", ")
                )));
            }
            None => {
                return Err(invalid(format!(
                    "property {key:?} must be a property value object with exactly one key, its \
                     type (one of {})",
                    WRITABLE_PROPERTY_TYPES.join(", ")
                )));
            }
        }
    }
    Ok(Value::Object(properties.clone()))
}

/// The result of a Notion write: the page it set or created, as
/// `{source, kind, source_id, url, last_edited_at, properties}` with the
/// properties flattened as `notion.pages.get` flattens them. Notion takes no
/// idempotency key, so the key is returned and nothing deduplicates it.
fn written_page(page: Value, idempotency_key: &str) -> ToolOutput {
    let record = json!({
        "source": "notion",
        "kind": "page",
        "source_id": text(&page, "/id"),
        "url": text(&page, "/url"),
        "last_edited_at": text(&page, "/last_edited_time"),
        "properties": flattened_properties(&page),
    });
    write_output(CONNECTOR, "page", record, page, idempotency_key, false)
}

/// `notion.pages.update`: `PATCH /v1/pages/{page_id}` with the body
/// `{"properties": …}` and nothing else, so it never archives, trashes or
/// restyles the page and changes no block
/// (<https://developers.notion.com/reference/patch-page>). Idempotent: a
/// second send sets the same values again.
pub async fn update_page_properties(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["page_id", "properties"])?;
    let page = args.req_id("page_id")?;
    let properties = writable_properties(arguments)?;
    let answer = api
        .send_json(
            Method::PATCH,
            &format!("/v1/pages/{page}"),
            &json!({"properties": properties}),
        )
        .await?;
    Ok(written_page(answer, idempotency_key))
}

/// `notion.databases.create_row`: `POST /v1/pages` with the database parent
/// of API version [`NOTION_VERSION`] and the properties, never `children`,
/// `icon`, `cover` or a template
/// (<https://developers.notion.com/reference/post-page>). A database with
/// more than one data source refuses this request under that version, which
/// is a provider error. Not idempotent: a second send adds a second row.
pub async fn create_database_row(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["database_id", "properties"])?;
    let database = args.req_id("database_id")?;
    let properties = writable_properties(arguments)?;
    let body = json!({"parent": {"database_id": database}, "properties": properties});
    let answer = api.send_json(Method::POST, "/v1/pages", &body).await?;
    Ok(written_page(answer, idempotency_key))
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
        "notion.pages.update" => update_page_properties(api, arguments, key).await,
        "notion.databases.create_row" => create_database_row(api, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}

/// A block tree (Notion block objects, each with its nested blocks under
/// `children`) as Markdown. Pure.
///
/// - Paragraphs, headings (`heading_1` to `heading_3` are levels 2 to 4, the
///   page title being level 1), quotes and callouts (`> `), code (a fenced
///   block with its language), dividers (`---`) and equations (a `math`
///   fence).
/// - Bulleted, numbered and to-do items (`- [ ]`, `- [x]`) and toggles (a
///   bulleted item); consecutive items form one list.
/// - Tables from their `table_row` children, the first row as the header.
/// - Child pages and databases as a line naming them; bookmarks, embeds and
///   link previews as links; images, files, PDFs and videos as their caption
///   only (Notion's file URLs are signed and expire within an hour).
/// - Nested blocks are indented three spaces under their parent.
///
/// <https://developers.notion.com/reference/block>
pub fn blocks_markdown(blocks: &[Value]) -> String {
    markdown::join_blocks(&render_blocks(blocks))
}

fn render_blocks(blocks: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_list = false;
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = block.get(kind).unwrap_or(&Value::Null);
        let rich = || rich_markdown(payload.get("rich_text").unwrap_or(&Value::Null));
        let caption = || {
            let caption = rich_markdown(payload.get("caption").unwrap_or(&Value::Null));
            if caption.trim().is_empty() {
                kind.to_string()
            } else {
                caption
            }
        };
        let item = match kind {
            "bulleted_list_item" | "toggle" => Some(format!("- {}", rich())),
            "numbered_list_item" => Some(format!("1. {}", rich())),
            "to_do" => {
                let checked = payload.get("checked").and_then(Value::as_bool).unwrap_or(false);
                Some(format!(
                    "- [{}] {}",
                    if checked { "x" } else { " " },
                    rich()
                ))
            }
            _ => None,
        };
        let children = array(block, "children");
        if let Some(mut item) = item {
            let nested = markdown::join_blocks(&render_blocks(children));
            if !nested.is_empty() {
                item.push('\n');
                item.push_str(&indent(nested.trim_end()));
            }
            match out.last_mut() {
                Some(last) if in_list => {
                    last.push('\n');
                    last.push_str(&item);
                }
                _ => out.push(item),
            }
            in_list = true;
            continue;
        }
        in_list = false;
        let rendered = match kind {
            "paragraph" => rich(),
            "heading_1" => format!("## {}", rich()),
            "heading_2" => format!("### {}", rich()),
            "heading_3" => format!("#### {}", rich()),
            "quote" => format!("> {}", rich()),
            "callout" => format!("> {}", rich()),
            "code" => {
                let language = payload
                    .get("language")
                    .and_then(Value::as_str)
                    .filter(|l| {
                        l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'+')
                    })
                    .unwrap_or("");
                fenced(
                    &plain(payload.get("rich_text").unwrap_or(&Value::Null)),
                    language,
                )
            }
            "equation" => fenced(
                payload.get("expression").and_then(Value::as_str).unwrap_or(""),
                "math",
            ),
            "divider" => "---".to_string(),
            "child_page" | "child_database" => format!(
                "*{}: {}*",
                if kind == "child_page" {
                    "Page"
                } else {
                    "Database"
                },
                markdown::escape(payload.get("title").and_then(Value::as_str).unwrap_or(""))
            ),
            "bookmark" | "embed" | "link_preview" => {
                let url = payload.get("url").and_then(Value::as_str).unwrap_or("");
                let label = rich_markdown(payload.get("caption").unwrap_or(&Value::Null));
                markdown::styled(
                    if label.trim().is_empty() { url } else { &label },
                    Style {
                        link: Some(url),
                        ..Style::default()
                    },
                )
            }
            "image" | "file" | "pdf" | "video" | "audio" => format!("*[{}]*", caption()),
            "table" => {
                let rows: Vec<Vec<String>> = children
                    .iter()
                    .filter(|row| row.get("type").and_then(Value::as_str) == Some("table_row"))
                    .map(|row| {
                        array(row.get("table_row").unwrap_or(&Value::Null), "cells")
                            .iter()
                            .map(rich_markdown)
                            .collect()
                    })
                    .collect();
                markdown::table(&rows)
            }
            // Column layouts, synced blocks and the like only group their
            // children.
            _ => String::new(),
        };
        if kind != "table" {
            let nested = markdown::join_blocks(&render_blocks(children));
            let rendered = if nested.is_empty() {
                rendered
            } else if rendered.trim().is_empty() {
                nested.trim_end().to_string()
            } else {
                format!("{rendered}\n\n{}", indent(nested.trim_end()))
            };
            out.push(rendered);
        } else {
            out.push(rendered);
        }
    }
    out
}

/// Every line of `text` indented three spaces (blank lines stay blank).
fn indent(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("   {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` as a fenced code block whose fence is longer than any backtick run
/// inside it (<https://spec.commonmark.org/0.31.2/#fenced-code-blocks>).
fn fenced(text: &str, info: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{info}\n{}\n{fence}", text.trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rich(text: &str) -> Value {
        json!([{"type": "text", "plain_text": text, "annotations": {}}])
    }

    fn block(kind: &str, payload: Value) -> Value {
        json!({"object": "block", "type": kind, kind: payload, "has_children": false})
    }

    #[test]
    fn property_values_flatten_by_type() {
        let cases = [
            (
                json!({"type": "title", "title": rich("Acme MSA")}),
                json!("Acme MSA"),
            ),
            (json!({"type": "rich_text", "rich_text": []}), Value::Null),
            (json!({"type": "number", "number": 12.5}), json!(12.5)),
            (
                json!({"type": "select", "select": {"name": "Active"}}),
                json!("Active"),
            ),
            (json!({"type": "select", "select": null}), Value::Null),
            (
                json!({"type": "status", "status": {"name": "In review"}}),
                json!("In review"),
            ),
            (
                json!({"type": "multi_select", "multi_select": [{"name": "DPA"}, {"name": "SOC2"}]}),
                json!(["DPA", "SOC2"]),
            ),
            (
                json!({"type": "date", "date": {"start": "2026-12-01", "end": null}}),
                json!({"start": "2026-12-01", "end": null}),
            ),
            (json!({"type": "checkbox", "checkbox": true}), json!(true)),
            (
                json!({"type": "people", "people": [{"object": "user", "id": "u1", "name": "Dana Lee", "person": {"email": "dana@example.com"}}]}),
                json!([{"full_name": "Dana Lee", "email": "dana@example.com"}]),
            ),
            (
                json!({"type": "relation", "relation": [{"id": "p1"}]}),
                json!(["p1"]),
            ),
            (
                json!({"type": "formula", "formula": {"type": "number", "number": 3}}),
                json!(3),
            ),
            (
                json!({"type": "rollup", "rollup": {"type": "date", "date": {"start": "2026-01-01"}}}),
                json!({"start": "2026-01-01", "end": null}),
            ),
            (
                json!({"type": "rollup", "rollup": {"type": "array", "array": [{"type": "number", "number": 1}]}}),
                json!([1]),
            ),
            (
                json!({"type": "unique_id", "unique_id": {"prefix": "VEN", "number": 42}}),
                json!("VEN-42"),
            ),
            (
                json!({"type": "unique_id", "unique_id": {"prefix": null, "number": 7}}),
                json!(7),
            ),
            (
                json!({"type": "files", "files": [{"name": "dpa.pdf"}]}),
                json!(["dpa.pdf"]),
            ),
            (json!({"type": "button", "button": {}}), Value::Null),
            (json!({}), Value::Null),
        ];
        for (property, expected) in cases {
            assert_eq!(property_value(&property), expected, "{property}");
        }
    }

    /// Headings, annotated and linked text, a list with a nested child and a
    /// checked to-do, a code block, a table from its rows, a child page and
    /// an image caption.
    #[test]
    fn a_block_tree_renders_as_markdown() {
        let mut item = block(
            "bulleted_list_item",
            json!({"rich_text": rich("Renewal terms")}),
        );
        item["children"] = json!([block(
            "paragraph",
            json!({"rich_text": rich("Auto-renews yearly")})
        )]);
        let mut table = block(
            "table",
            json!({"table_width": 2, "has_column_header": true}),
        );
        table["children"] = json!([
            block(
                "table_row",
                json!({"cells": [rich("Vendor"), rich("Status")]})
            ),
            block(
                "table_row",
                json!({"cells": [rich("Acme | Co"), rich("Active")]})
            ),
        ]);
        let blocks = vec![
            block("heading_1", json!({"rich_text": rich("Vendor registry")})),
            block(
                "paragraph",
                json!({"rich_text": [
                    {"plain_text": "See ", "annotations": {}},
                    {"plain_text": "policy", "annotations": {"bold": true}, "href": "https://example.com/policy"},
                    {"plain_text": " now", "annotations": {"italic": true}},
                ]}),
            ),
            item,
            block(
                "to_do",
                json!({"rich_text": rich("Signed DPA"), "checked": true}),
            ),
            block(
                "code",
                json!({"rich_text": rich("a = 1"), "language": "python"}),
            ),
            table,
            block("child_page", json!({"title": "Acme"})),
            block("image", json!({"caption": rich("Org chart")})),
            block("divider", json!({})),
        ];
        assert_eq!(
            blocks_markdown(&blocks),
            "## Vendor registry\n\nSee [**policy**](<https://example.com/policy>) *now*\n\n\
             - Renewal terms\n   Auto-renews yearly\n- [x] Signed DPA\n\n\
             ```python\na = 1\n```\n\n\
             | Vendor | Status |\n| --- | --- |\n| Acme \\| Co | Active |\n\n\
             *Page: Acme*\n\n*[Org chart]*\n\n---\n"
        );
        assert_eq!(blocks_markdown(&[]), "");
    }

    #[test]
    fn pages_normalise_their_title_parent_and_properties() {
        let page = json!({
            "object": "page", "id": "p1", "url": "https://www.notion.so/p1", "archived": false,
            "created_time": "2026-10-01T00:00:00.000Z", "last_edited_time": "2026-11-01T00:00:00.000Z",
            "parent": {"type": "database_id", "database_id": "d1"},
            "properties": {"Name": {"type": "title", "title": rich("Acme")}, "Tier": {"type": "select", "select": {"name": "Gold"}}},
        });
        let record = page_record(&page);
        assert_eq!(record["title"], "Acme");
        assert_eq!(record["parent"], json!({"type": "database_id", "id": "d1"}));
        assert_eq!(record["properties"]["Tier"], "Gold");
        let workspace = json!({"parent": {"type": "workspace", "workspace": true}});
        assert_eq!(parent(&workspace), json!({"type": "workspace", "id": null}));
    }
}
