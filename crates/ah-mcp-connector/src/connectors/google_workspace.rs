// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `google-workspace` connector (`google-workspace-docs` Extension):
//! Google Drive, Docs and Sheets with one Google OAuth access token in
//! `GOOGLE_WORKSPACE_ACCESS_TOKEN`, sent as a bearer token
//! (<https://developers.google.com/identity/protocols/oauth2>) to three
//! compile-time bases:
//!
//! - Drive v3 (<https://developers.google.com/drive/api/reference/rest/v3>):
//!   the files of a folder and a document's comment threads;
//! - Docs v1 (<https://developers.google.com/docs/api/reference/rest/v1/documents>):
//!   a document's structure, read with suggestions inline and rendered as
//!   Markdown by the pure [`document_markdown`];
//! - Sheets v4 (<https://developers.google.com/sheets/api/reference/rest/v4/spreadsheets.values>):
//!   one range of values.
//!
//! **Read-only.** The catalog's write capability, proposing tracked-change
//! replies and suggestions, has a conditional approval category
//! ("`legal.approve` for legal folders"), and a write-gated rule names
//! exactly one category: that is open operator decision O. Until it is
//! decided the tools ([`BLOCKED_ON_DECISION_O`]) are in no manifest tier
//! (the gateway refuses them as unclassified), this handler lists them in no
//! mode (the server answers `-32602`), and no function sends one. The
//! manifest fixes `--mode read-only`; the mode changes nothing here.
//!
//! The server writes no file: the connector's skill has the agent file the
//! Markdown it returns (counterparty contracts under `departments/legal/msas/`).

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::markdown::{self, Style};
use super::support::{
    Args, BearerCredential, JsonApi, array, id_schema, limit_schema, list_output, object_schema,
    page_token_schema, percent_encode, query, text, text_schema, tool,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "google-workspace";

/// The Drive v3 API base.
pub const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";

/// The Docs v1 API base.
pub const DOCS_API_BASE: &str = "https://docs.googleapis.com";

/// The Sheets v4 API base.
pub const SHEETS_API_BASE: &str = "https://sheets.googleapis.com";

/// The environment variable the manifest injects the access token as (one
/// token for all three APIs).
pub const CREDENTIAL_ENV: &str = "GOOGLE_WORKSPACE_ACCESS_TOKEN";

/// The read tools.
pub const READ_TOOLS: &[&str] = &[
    "gdrive.files.list",
    "gdocs.documents.markdown",
    "gdocs.comments.list",
    "gsheets.values.get",
];

/// The write tools whose approval category is conditional in the catalog
/// (`legal.approve` for legal folders): in no tier, never listed or executed
/// until operator decision O settles how such a tool is routed.
pub const BLOCKED_ON_DECISION_O: &[&str] = &["gdocs.comments.reply", "gdocs.suggestions.create"];

/// The MIME type of a Google Docs document
/// (<https://developers.google.com/drive/api/guides/mime-types>).
pub const GOOGLE_DOC_MIME: &str = "application/vnd.google-apps.document";

/// Comment pages read for one document (100 comments each, the API's
/// maximum page size); beyond them the result says `comments_truncated`.
pub const MAX_COMMENT_PAGES: usize = 5;

/// The most rows of a Sheets range returned; beyond them the result says
/// `truncated`.
pub const MAX_SHEET_ROWS: usize = 10_000;

/// The longest A1-notation range accepted.
const MAX_RANGE_LEN: usize = 256;

/// The Drive comment fields read: `comments.list` returns no field unless
/// `fields` names it
/// (<https://developers.google.com/drive/api/guides/manage-comments>).
const COMMENT_FIELDS: &str = "comments(id,author(displayName,emailAddress),content,\
     quotedFileContent(value),resolved,deleted,createdTime,modifiedTime,\
     replies(id,author(displayName,emailAddress),content,action,deleted,createdTime)),\
     nextPageToken";

/// The Drive file fields read.
const FILE_FIELDS: &str = "nextPageToken,files(id,name,mimeType,modifiedTime,webViewLink)";

/// The three APIs, one credential.
#[derive(Clone, Debug)]
pub struct GoogleWorkspaceApis {
    /// Drive v3.
    pub drive: JsonApi,
    /// Docs v1.
    pub docs: JsonApi,
    /// Sheets v4.
    pub sheets: JsonApi,
}

impl GoogleWorkspaceApis {
    /// The APIs over three clients (bound to the production bases in
    /// production) with one credential.
    pub fn new(
        drive: SaasHttpClient,
        docs: SaasHttpClient,
        sheets: SaasHttpClient,
        credential: BearerCredential,
    ) -> Self {
        Self {
            drive: JsonApi::new("Google Drive", drive, credential.clone()),
            docs: JsonApi::new("Google Docs", docs, credential.clone()),
            sheets: JsonApi::new("Google Sheets", sheets, credential),
        }
    }
}

/// The `google-workspace` connector handler.
pub struct GoogleWorkspaceConnector {
    apis: GoogleWorkspaceApis,
}

impl GoogleWorkspaceConnector {
    /// A handler over `apis`. The access mode does not change what it lists:
    /// it has no write tool.
    pub fn new(_mode: AccessMode, apis: GoogleWorkspaceApis) -> Self {
        Self { apis }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let client = |base: &'static str| -> Result<SaasHttpClient, HttpConfigError> {
        SaasHttpClient::new(ApiBase::production(base)?, &context.http)
    };
    Ok(Arc::new(GoogleWorkspaceConnector::new(
        context.mode,
        GoogleWorkspaceApis::new(
            client(DRIVE_API_BASE)?,
            client(DOCS_API_BASE)?,
            client(SHEETS_API_BASE)?,
            BearerCredential::from_env(CREDENTIAL_ENV),
        ),
    )))
}

#[async_trait]
impl ConnectorHandler for GoogleWorkspaceConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        vec![
            tool(
                "gdrive.files.list",
                "The files of one Drive folder (shared drives included), newest change first.",
                object_schema(
                    json!({
                        "folder_id": id_schema("The folder."),
                        "google_docs_only": {"type": "boolean", "default": false, "description": "Only Google Docs documents."},
                        "page_size": limit_schema(100, 50),
                        "page_token": page_token_schema("The previous page's page.next_page_token."),
                    }),
                    &["folder_id"],
                ),
            ),
            tool(
                "gdocs.documents.markdown",
                "A Google Docs document as Markdown, with suggested edits inline as CriticMarkup and, by default, its comment threads.",
                object_schema(
                    json!({
                        "document_id": id_schema("The document."),
                        "include_comments": {"type": "boolean", "default": true},
                    }),
                    &["document_id"],
                ),
            ),
            tool(
                "gdocs.comments.list",
                "The comment threads of a Drive file, with quoted text, replies and whether each is resolved.",
                object_schema(
                    json!({
                        "document_id": id_schema("The document (any Drive file id)."),
                        "page_size": limit_schema(100, 100),
                        "page_token": page_token_schema("The previous page's page.next_page_token."),
                    }),
                    &["document_id"],
                ),
            ),
            tool(
                "gsheets.values.get",
                "One range of a spreadsheet as formatted values: the first row as columns, then rows.",
                object_schema(
                    json!({
                        "spreadsheet_id": id_schema("The spreadsheet."),
                        "range": text_schema(MAX_RANGE_LEN, "An A1-notation range, such as 'Vendors'!A1:F200."),
                    }),
                    &["spreadsheet_id", "range"],
                ),
            ),
        ]
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "gdrive.files.list" => files_list(&self.apis.drive, arguments).await,
            "gdocs.documents.markdown" => document(&self.apis, arguments).await,
            "gdocs.comments.list" => comments_list(&self.apis.drive, arguments).await,
            "gsheets.values.get" => sheet_values(&self.apis.sheets, arguments).await,
            other => Err(ToolError::failed(format!(
                "the google-workspace connector has no tool {other}"
            ))),
        }
    }
}

/// `GET /files?q='<folder>' in parents and trashed = false`
/// (<https://developers.google.com/drive/api/reference/rest/v3/files/list>,
/// query terms: <https://developers.google.com/drive/api/guides/ref-search-terms>).
/// The folder id is a checked id, so it cannot close the quoted literal.
async fn files_list(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(
        arguments,
        &["folder_id", "google_docs_only", "page_size", "page_token"],
    )?;
    let folder = args.req_id("folder_id")?;
    let mut q = format!("'{folder}' in parents and trashed = false");
    if args.opt_bool("google_docs_only")?.unwrap_or(false) {
        q.push_str(&format!(" and mimeType = '{GOOGLE_DOC_MIME}'"));
    }
    let mut pairs = vec![
        ("q", q),
        ("fields", FILE_FIELDS.to_string()),
        ("pageSize", args.limit("page_size", 50, 100)?.to_string()),
        ("orderBy", "modifiedTime desc".to_string()),
        ("supportsAllDrives", "true".to_string()),
        ("includeItemsFromAllDrives", "true".to_string()),
    ];
    if let Some(token) = args.opt_page_token("page_token")? {
        pairs.push(("pageToken", token.to_string()));
    }
    let body = api.get(&format!("/files{}", query(&pairs))).await?;
    let records = array(&body, "files")
        .iter()
        .map(|file| {
            json!({
                "source": "google-drive",
                "kind": "file",
                "source_id": text(file, "/id"),
                "name": text(file, "/name"),
                "mime_type": text(file, "/mimeType"),
                "is_google_doc": file.get("mimeType").and_then(Value::as_str) == Some(GOOGLE_DOC_MIME),
                "modified_at": text(file, "/modifiedTime"),
                "web_view_link": text(file, "/webViewLink"),
            })
        })
        .collect();
    Ok(list_output(CONNECTOR, "file", records, token_page(&body)))
}

/// The `nextPageToken` of a Google list answer.
fn token_page(body: &Value) -> Value {
    let next = text(body, "/nextPageToken");
    json!({"has_more": !next.is_null(), "next_page_token": next})
}

/// A Drive user (`author`), with the name under `full_name` and the address
/// under `email`, the keys the `crm_contact_pii` shield pattern covers.
fn user(value: &Value, pointer: &str) -> Value {
    match value.pointer(pointer) {
        Some(author) if author.is_object() => json!({
            "full_name": text(author, "/displayName"),
            "email": text(author, "/emailAddress"),
        }),
        _ => Value::Null,
    }
}

/// One Drive comment thread, normalised; `None` for a deleted comment.
/// <https://developers.google.com/drive/api/reference/rest/v3/comments>
fn comment_record(comment: &Value) -> Option<Value> {
    if comment.get("deleted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let replies: Vec<Value> = array(comment, "replies")
        .iter()
        .filter(|reply| reply.get("deleted").and_then(Value::as_bool) != Some(true))
        .map(|reply| {
            json!({
                "source_id": text(reply, "/id"),
                "author": user(reply, "/author"),
                "content": text(reply, "/content"),
                // `resolve` or `reopen` when the reply changed the thread.
                "action": text(reply, "/action"),
                "created_at": text(reply, "/createdTime"),
            })
        })
        .collect();
    Some(json!({
        "source": "google-docs",
        "kind": "comment",
        "source_id": text(comment, "/id"),
        "author": user(comment, "/author"),
        "content": text(comment, "/content"),
        "quoted_text": text(comment, "/quotedFileContent/value"),
        "resolved": comment.get("resolved").and_then(Value::as_bool).unwrap_or(false),
        "created_at": text(comment, "/createdTime"),
        "modified_at": text(comment, "/modifiedTime"),
        "replies": replies,
    }))
}

/// `GET /files/{fileId}/comments` for one page.
async fn comment_page(
    api: &JsonApi,
    document: &str,
    page_size: u32,
    token: Option<&str>,
) -> Result<Value, ToolError> {
    let mut pairs = vec![
        ("fields", COMMENT_FIELDS.to_string()),
        ("pageSize", page_size.to_string()),
        ("includeDeleted", "false".to_string()),
    ];
    if let Some(token) = token {
        pairs.push(("pageToken", token.to_string()));
    }
    api.get(&format!("/files/{document}/comments{}", query(&pairs))).await
}

async fn comments_list(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["document_id", "page_size", "page_token"])?;
    let document = args.req_id("document_id")?;
    let body = comment_page(
        api,
        document,
        args.limit("page_size", 100, 100)?,
        args.opt_page_token("page_token")?,
    )
    .await?;
    let records = array(&body, "comments").iter().filter_map(comment_record).collect();
    Ok(list_output(
        CONNECTOR,
        "comment",
        records,
        token_page(&body),
    ))
}

/// `GET /v1/documents/{documentId}?suggestionsViewMode=SUGGESTIONS_INLINE`
/// (<https://developers.google.com/docs/api/how-tos/suggestions>), rendered
/// by [`document_markdown`], and its comment threads (at most
/// [`MAX_COMMENT_PAGES`] pages) rendered by [`comment_threads_markdown`].
async fn document(
    apis: &GoogleWorkspaceApis,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["document_id", "include_comments"])?;
    let id = args.req_id("document_id")?;
    let include_comments = args.opt_bool("include_comments")?.unwrap_or(true);
    let body = apis
        .docs
        .get(&format!(
            "/v1/documents/{id}{}",
            query(&[("suggestionsViewMode", "SUGGESTIONS_INLINE".to_string())])
        ))
        .await?;
    let rendered = document_markdown(&body);
    let mut record = json!({
        "source": "google-docs",
        "kind": "document",
        "source_id": text(&body, "/documentId"),
        "title": text(&body, "/title"),
        "revision_id": text(&body, "/revisionId"),
        "markdown": rendered.markdown,
        "suggestion_ids": rendered.suggestion_ids.into_iter().collect::<Vec<_>>(),
    });
    if include_comments {
        let mut comments = Vec::new();
        let mut token: Option<String> = None;
        let mut truncated = false;
        for page in 0..MAX_COMMENT_PAGES {
            let answer = comment_page(&apis.drive, id, 100, token.as_deref()).await?;
            comments.extend(array(&answer, "comments").iter().filter_map(comment_record));
            token = answer.get("nextPageToken").and_then(Value::as_str).map(str::to_string);
            if token.is_none() {
                break;
            }
            truncated = page + 1 == MAX_COMMENT_PAGES;
        }
        record["comments_markdown"] = Value::String(comment_threads_markdown(&comments));
        record["comments"] = Value::Array(comments);
        record["comments_truncated"] = Value::Bool(truncated);
    }
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "document", "record": record}),
    ))
}

/// `GET /v4/spreadsheets/{id}/values/{range}`
/// (<https://developers.google.com/sheets/api/reference/rest/v4/spreadsheets.values/get>),
/// the range percent-encoded as one path segment.
async fn sheet_values(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["spreadsheet_id", "range"])?;
    let spreadsheet = args.req_id("spreadsheet_id")?;
    let range = args.req_text("range", MAX_RANGE_LEN)?;
    if range.contains(['\n', '\t']) {
        return Err(ToolError::InvalidArguments(
            "`range` must be one A1-notation range".into(),
        ));
    }
    let pairs = [
        ("majorDimension", "ROWS".to_string()),
        ("valueRenderOption", "FORMATTED_VALUE".to_string()),
    ];
    let body = api
        .get(&format!(
            "/v4/spreadsheets/{spreadsheet}/values/{}{}",
            percent_encode(range),
            query(&pairs)
        ))
        .await?;
    let values = array(&body, "values");
    let cells = |row: &Value| -> Vec<Value> {
        row.as_array()
            .map(|cells| {
                cells
                    .iter()
                    .map(|cell| match cell {
                        Value::String(_) | Value::Null => cell.clone(),
                        other => Value::String(other.to_string()),
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let columns = values.first().map(cells).unwrap_or_default();
    let rows: Vec<Value> = values
        .iter()
        .skip(1)
        .take(MAX_SHEET_ROWS)
        .map(|row| Value::Array(cells(row)))
        .collect();
    let record = json!({
        "source": "google-sheets",
        "kind": "sheet_range",
        "source_id": spreadsheet,
        "range": text(&body, "/range"),
        "columns": columns,
        "rows": rows,
        "truncated": values.len().saturating_sub(1) > MAX_SHEET_ROWS,
    });
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "sheet_range", "record": record}),
    ))
}

/// A document rendered by [`document_markdown`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentMarkdown {
    /// The Markdown text.
    pub markdown: String,
    /// The ids of the suggestions the text shows inline.
    pub suggestion_ids: BTreeSet<String>,
}

/// A Google Docs document (the `documents.get` resource, read with
/// `suggestionsViewMode=SUGGESTIONS_INLINE`) as Markdown. Pure.
///
/// - `TITLE` is a level-1 heading and `HEADING_1` to `HEADING_5` are levels 2
///   to 6 (`HEADING_6` is level 6 too), so a titled document keeps one
///   top-level heading; `SUBTITLE` is an italic paragraph.
/// - A bulleted paragraph is a list item, ordered when its nesting level has
///   a glyph type (`DECIMAL`, `ALPHA`, …) and unordered when it has a glyph
///   symbol, indented three spaces per nesting level; consecutive items
///   form one list.
/// - Text runs keep bold, italic, strikethrough and `http(s)`/`mailto`
///   links; a run with a suggested insertion is `{++…++}` and one with a
///   suggested deletion `{--…--}` (CriticMarkup), and their ids are
///   collected.
/// - A table is a pipe table, each cell's paragraphs joined by a space.
/// - Rich links render as links, people chips as their names, horizontal
///   rules as `---`; images, equations, footnotes, section breaks and the
///   table of contents are left out.
///
/// <https://developers.google.com/docs/api/concepts/structure>
pub fn document_markdown(document: &Value) -> DocumentMarkdown {
    let mut renderer = DocRenderer {
        lists: document.get("lists").cloned().unwrap_or(Value::Null),
        suggestion_ids: BTreeSet::new(),
    };
    let blocks = renderer.blocks(array(
        document.pointer("/body").unwrap_or(&Value::Null),
        "content",
    ));
    DocumentMarkdown {
        markdown: markdown::join_blocks(&blocks),
        suggestion_ids: renderer.suggestion_ids,
    }
}

struct DocRenderer {
    lists: Value,
    suggestion_ids: BTreeSet<String>,
}

impl DocRenderer {
    /// The Markdown blocks of a list of structural elements; consecutive
    /// list items are one block.
    fn blocks(&mut self, content: &[Value]) -> Vec<String> {
        let mut blocks: Vec<String> = Vec::new();
        let mut in_list = false;
        for element in content {
            if let Some(paragraph) = element.get("paragraph") {
                let inline = self.inline(paragraph);
                if inline.trim().is_empty() {
                    continue;
                }
                if let Some(bullet) = paragraph.get("bullet") {
                    let item = self.list_item(bullet, inline.trim());
                    match blocks.last_mut() {
                        Some(last) if in_list => {
                            last.push('\n');
                            last.push_str(&item);
                        }
                        _ => blocks.push(item),
                    }
                    in_list = true;
                    continue;
                }
                in_list = false;
                let style = paragraph
                    .pointer("/paragraphStyle/namedStyleType")
                    .and_then(Value::as_str)
                    .unwrap_or("NORMAL_TEXT");
                let level = match style {
                    "TITLE" => Some(1),
                    "HEADING_1" => Some(2),
                    "HEADING_2" => Some(3),
                    "HEADING_3" => Some(4),
                    "HEADING_4" => Some(5),
                    "HEADING_5" | "HEADING_6" => Some(6),
                    _ => None,
                };
                blocks.push(match level {
                    Some(level) => format!("{} {}", "#".repeat(level), inline.trim()),
                    None if style == "SUBTITLE" => format!("*{}*", inline.trim()),
                    None => inline.trim().to_string(),
                });
            } else if let Some(table) = element.get("table") {
                in_list = false;
                let rows: Vec<Vec<String>> = array(table, "tableRows")
                    .iter()
                    .map(|row| {
                        array(row, "tableCells")
                            .iter()
                            .map(|cell| {
                                array(cell, "content")
                                    .iter()
                                    .filter_map(|inner| inner.get("paragraph"))
                                    .map(|paragraph| self.inline(paragraph).trim().to_string())
                                    .filter(|text| !text.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .collect()
                    })
                    .collect();
                blocks.push(markdown::table(&rows));
            } else {
                // A section break or a table of contents (whose entries
                // repeat the headings).
                in_list = false;
            }
        }
        blocks
    }

    /// A list item at its nesting level.
    fn list_item(&self, bullet: &Value, text: &str) -> String {
        let level = bullet.get("nestingLevel").and_then(Value::as_u64).unwrap_or(0).min(8) as usize;
        let ordered = bullet
            .get("listId")
            .and_then(Value::as_str)
            .and_then(|list| {
                self.lists.get(list)?.pointer(&format!("/listProperties/nestingLevels/{level}"))
            })
            .and_then(|nesting| nesting.get("glyphType"))
            .and_then(Value::as_str)
            .is_some_and(|glyph| !matches!(glyph, "GLYPH_TYPE_UNSPECIFIED" | "NONE"));
        // Three spaces per level nest an item under an ordered (`1. `) or
        // an unordered (`- `) parent alike
        // (https://spec.commonmark.org/0.31.2/#list-items).
        let indent = "   ".repeat(level);
        if ordered {
            format!("{indent}1. {text}")
        } else {
            format!("{indent}- {text}")
        }
    }

    /// A paragraph's elements as inline Markdown.
    fn inline(&mut self, paragraph: &Value) -> String {
        let mut out = String::new();
        for element in array(paragraph, "elements") {
            let rendered = if let Some(run) = element.get("textRun") {
                let content = run.get("content").and_then(Value::as_str).unwrap_or("");
                let style = run.get("textStyle").unwrap_or(&Value::Null);
                let flag = |key: &str| style.get(key).and_then(Value::as_bool).unwrap_or(false);
                let link = style.pointer("/link/url").and_then(Value::as_str);
                markdown::styled(
                    content,
                    Style {
                        bold: flag("bold"),
                        italic: flag("italic"),
                        strikethrough: flag("strikethrough"),
                        code: false,
                        link,
                    },
                )
            } else if let Some(link) = element.get("richLink") {
                let title = link
                    .pointer("/richLinkProperties/title")
                    .and_then(Value::as_str)
                    .unwrap_or("link");
                markdown::styled(
                    title,
                    Style {
                        link: link.pointer("/richLinkProperties/uri").and_then(Value::as_str),
                        ..Style::default()
                    },
                )
            } else if let Some(person) = element.get("person") {
                markdown::escape(
                    person
                        .pointer("/personProperties/name")
                        .or_else(|| person.pointer("/personProperties/email"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
            } else if element.get("horizontalRule").is_some() {
                // A rule inside a paragraph ends it visually; render it as a
                // thematic break on its own line.
                "\n\n---\n\n".to_string()
            } else {
                continue;
            };
            out.push_str(&self.suggested(element, rendered));
        }
        out
    }

    /// `rendered` wrapped as a suggested insertion or deletion when the
    /// element (`textRun`, `richLink`, …) carries suggestion ids.
    fn suggested(&mut self, element: &Value, rendered: String) -> String {
        let inner = element
            .as_object()
            .and_then(|object| object.values().find(|value| value.is_object()))
            .unwrap_or(&Value::Null);
        let ids = |key: &str| -> Vec<String> {
            array(inner, key).iter().filter_map(Value::as_str).map(str::to_string).collect()
        };
        let (inserted, deleted) = (ids("suggestedInsertionIds"), ids("suggestedDeletionIds"));
        let marked = !inserted.is_empty() || !deleted.is_empty();
        self.suggestion_ids.extend(inserted.iter().cloned());
        self.suggestion_ids.extend(deleted.iter().cloned());
        if !marked {
            return rendered;
        }
        markdown::suggestion(&rendered, !inserted.is_empty())
    }
}

/// Comment threads (normalised [`comment_record`]s) as Markdown: one section
/// per thread with its author, time and resolution, the quoted document
/// text as a block quote, the comment, and each reply as a list item. Empty
/// when there are no threads. Pure.
pub fn comment_threads_markdown(comments: &[Value]) -> String {
    if comments.is_empty() {
        return String::new();
    }
    let name = |value: &Value| {
        value
            .pointer("/author/full_name")
            .and_then(Value::as_str)
            .map(markdown::escape)
            .unwrap_or_else(|| "unknown".to_string())
    };
    fn field<'v>(value: &'v Value, key: &str) -> &'v str {
        value.get(key).and_then(Value::as_str).unwrap_or("")
    }
    let mut blocks = vec!["## Comment threads".to_string()];
    for (index, comment) in comments.iter().enumerate() {
        let resolved = comment.get("resolved").and_then(Value::as_bool).unwrap_or(false);
        blocks.push(format!(
            "### {}. {}, {}{}",
            index + 1,
            name(comment),
            field(comment, "created_at"),
            if resolved { " (resolved)" } else { "" }
        ));
        let quoted = field(comment, "quoted_text");
        if !quoted.trim().is_empty() {
            blocks.push(format!("> {}", markdown::escape(quoted)));
        }
        blocks.push(markdown::escape(field(comment, "content")));
        let replies: Vec<String> = array(comment, "replies")
            .iter()
            .map(|reply| {
                let action = match field(reply, "action") {
                    "" => String::new(),
                    action => format!(" ({action})"),
                };
                format!(
                    "- {}{action}: {}",
                    name(reply),
                    markdown::escape(field(reply, "content"))
                )
            })
            .collect();
        if !replies.is_empty() {
            blocks.push(replies.join("\n"));
        }
    }
    markdown::join_blocks(&blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(content: &str) -> Value {
        json!({"textRun": {"content": content, "textStyle": {}}})
    }

    fn paragraph(style: &str, elements: Vec<Value>) -> Value {
        json!({"paragraph": {"elements": elements, "paragraphStyle": {"namedStyleType": style}}})
    }

    /// Headings by named style, emphasis and links, ordered and unordered
    /// nested lists from the document's list properties, a table, and a
    /// suggested insertion and deletion rendered inline with their ids.
    #[test]
    fn a_document_renders_as_markdown_with_its_suggestions() {
        let document = json!({
            "documentId": "doc1",
            "lists": {
                "kix.num": {"listProperties": {"nestingLevels": [{"glyphType": "DECIMAL"}]}},
                "kix.dot": {"listProperties": {"nestingLevels": [{"glyphSymbol": "●"}, {"glyphSymbol": "○"}]}},
            },
            "body": {"content": [
                {"sectionBreak": {}},
                paragraph("TITLE", vec![run("Master Services Agreement\n")]),
                paragraph("HEADING_1", vec![run("1. Fees\n")]),
                paragraph("NORMAL_TEXT", vec![
                    run("Invoices are due "),
                    json!({"textRun": {"content": "net 60", "textStyle": {}, "suggestedDeletionIds": ["suggest.del"]}}),
                    json!({"textRun": {"content": "net 30", "textStyle": {}, "suggestedInsertionIds": ["suggest.ins"]}}),
                    run(" from "),
                    json!({"textRun": {"content": "receipt", "textStyle": {"bold": true, "link": {"url": "https://example.com/terms"}}}}),
                    run(" (2 * 3_x).\n"),
                ]),
                json!({"paragraph": {"elements": [run("First\n")], "bullet": {"listId": "kix.num"}, "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}}}),
                json!({"paragraph": {"elements": [run("Second\n")], "bullet": {"listId": "kix.num"}}}),
                json!({"paragraph": {"elements": [run("Nested\n")], "bullet": {"listId": "kix.dot", "nestingLevel": 1}}}),
                paragraph("NORMAL_TEXT", vec![run("\n")]),
                {"table": {"tableRows": [
                    {"tableCells": [{"content": [paragraph("NORMAL_TEXT", vec![run("Term\n")])]}, {"content": [paragraph("NORMAL_TEXT", vec![run("Value\n")])]}]},
                    {"tableCells": [{"content": [paragraph("NORMAL_TEXT", vec![run("Cap\n")])]}, {"content": [paragraph("NORMAL_TEXT", vec![run("1 | 2\n")])]}]},
                ]}},
                paragraph("SUBTITLE", vec![run("Draft\n")]),
            ]},
        });
        let rendered = document_markdown(&document);
        assert_eq!(
            rendered.markdown,
            "# Master Services Agreement\n\n## 1. Fees\n\n\
             Invoices are due {--net 60--}{++net 30++} from [**receipt**](<https://example.com/terms>) (2 \\* 3\\_x).\n\n\
             1. First\n1. Second\n   - Nested\n\n\
             | Term | Value |\n| --- | --- |\n| Cap | 1 \\| 2 |\n\n*Draft*\n"
        );
        assert_eq!(
            rendered.suggestion_ids.into_iter().collect::<Vec<_>>(),
            ["suggest.del", "suggest.ins"]
        );
        assert_eq!(document_markdown(&json!({})).markdown, "");
    }

    #[test]
    fn comment_threads_render_with_quotes_replies_and_resolution() {
        let comments = vec![
            json!({"author": {"full_name": "Dana Lee"}, "created_at": "2026-11-02T10:00:00Z", "resolved": true,
                   "quoted_text": "net 60", "content": "We need *net 30*.",
                   "replies": [{"author": {"full_name": "Sam Ortiz"}, "content": "Agreed", "action": "resolve"}]}),
            json!({"author": null, "created_at": "2026-11-03T08:00:00Z", "content": "Check the cap", "replies": []}),
        ];
        assert_eq!(
            comment_threads_markdown(&comments),
            "## Comment threads\n\n### 1. Dana Lee, 2026-11-02T10:00:00Z (resolved)\n\n> net 60\n\n\
             We need \\*net 30\\*.\n\n- Sam Ortiz (resolve): Agreed\n\n\
             ### 2. unknown, 2026-11-03T08:00:00Z\n\nCheck the cap\n"
        );
        assert_eq!(comment_threads_markdown(&[]), "");
    }

    #[test]
    fn deleted_comments_and_replies_are_dropped() {
        assert_eq!(comment_record(&json!({"id": "c", "deleted": true})), None);
        let record = comment_record(&json!({"id": "c", "content": "x", "replies": [
            {"id": "r1", "content": "kept"}, {"id": "r2", "deleted": true}]}))
        .unwrap();
        assert_eq!(record["replies"].as_array().unwrap().len(), 1);
        assert_eq!(record["author"], Value::Null);
        assert_eq!(record["resolved"], false);
    }
}
