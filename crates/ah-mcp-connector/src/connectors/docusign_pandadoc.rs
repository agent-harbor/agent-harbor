// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `docusign-pandadoc` connector (`docusign-pandadoc-legal` Extension):
//! contract intake on PandaDoc and DocuSign eSignature, and the clause diff
//! of a contract against a playbook. It has no write tier yet (below).
//!
//! - **PandaDoc** (<https://developers.pandadoc.com/reference/about>) with an
//!   OAuth access token in `PANDADOC_ACCESS_TOKEN`, sent as a bearer token
//!   (<https://developers.pandadoc.com/docs/oauth2-authentication>) to the
//!   compile-time base [`PANDADOC_API_BASE`]: document listing (the MSA, DPA
//!   and NDA intake queue) and document details (recipients, template
//!   variables, totals).
//! - **DocuSign** (<https://developers.docusign.com/docs/esign-rest-api/>)
//!   with an OAuth access token in `DOCUSIGN_ACCESS_TOKEN`. **No production
//!   API base yet:** DocuSign serves an account's eSignature API from that
//!   account's base URI host (`na3.docusign.net`, …), which the per-tenant
//!   host template would name (`specs/Department-SaaS-Connectors.md` §
//!   Manifest Validation Rules, pending approval), and a connector's API
//!   base is a compile-time constant. So the server built for production has
//!   no DocuSign client: it lists the DocuSign tools and checks their
//!   arguments, and a call that would reach DocuSign is a tool error that
//!   sends nothing ([`DOCUSIGN_TENANT_HOST_PENDING`]), as for Salesforce. The
//!   DocuSign listing function ([`list_envelopes`]) is complete over a
//!   [`JsonApi`]; only this crate's tests construct one.
//! - **Clause diff** (`legal.clauses.diff`): a read tool that sends nothing,
//!   comparing a contract's Markdown with a playbook clause by clause
//!   ([`super::contract_clauses`]).
//!
//! **Writes (operator decision O).** The catalog's write column for this
//! connector is "`legal.approve` / `publication.approve`" for every write it
//! lists: creating a draft envelope or document from an approved template,
//! and sending a redlined response or a signature request. A write-gated
//! rule names exactly one approval category, and which one applies to these
//! tools is open operator decision O. So every write tool
//! ([`BLOCKED_ON_DECISION_O`]) is in no manifest tier (the gateway refuses it
//! as unclassified), listed in no mode, and sent by no function, and the
//! manifest fixes `--mode read-only`; the mode changes nothing here.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::contract_clauses::{DEFAULT_PLAYBOOK, DEFAULT_PLAYBOOK_NAME, clause_diff};
use super::normalize::decimal_at;
use super::support::{
    Args, BearerCredential, JsonApi, array, date_schema, id_schema, limit_schema, list_output,
    object_schema, query, text, text_schema, tool,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "docusign-pandadoc";

/// PandaDoc's API origin.
pub const PANDADOC_API_BASE: &str = "https://api.pandadoc.com";

/// The environment variable the manifest injects the PandaDoc token as.
pub const PANDADOC_CREDENTIAL_ENV: &str = "PANDADOC_ACCESS_TOKEN";

/// The environment variable the manifest injects the DocuSign token as.
pub const DOCUSIGN_CREDENTIAL_ENV: &str = "DOCUSIGN_ACCESS_TOKEN";

/// The read tools.
pub const READ_TOOLS: &[&str] = &[
    "pandadoc.documents.list",
    "pandadoc.documents.details",
    "docusign.envelopes.list",
    "legal.clauses.diff",
];

/// The catalog's write tools (drafts from an approved template and sends),
/// whose approval category is "`legal.approve` / `publication.approve`": in
/// no tier, never listed or executed until operator decision O settles how
/// such a tool is routed.
pub const BLOCKED_ON_DECISION_O: &[&str] = &[
    "pandadoc.documents.create_from_template",
    "docusign.envelopes.create_draft",
    "pandadoc.documents.send",
    "docusign.envelopes.send",
];

/// The tool error of a call that would reach DocuSign in a build with no
/// DocuSign API base.
pub const DOCUSIGN_TENANT_HOST_PENDING: &str = "the docusign-pandadoc connector cannot reach \
     DocuSign yet: an account's eSignature API is served from its own base URI host, and the \
     per-tenant host template that would name it is pending approval \
     (Department-SaaS-Connectors.md § Manifest Validation Rules). Nothing was sent.";

/// The PandaDoc document statuses a listing can filter on, with the numeric
/// codes the list endpoint takes
/// (<https://developers.pandadoc.com/reference/list-documents>).
pub const PANDADOC_STATUSES: &[(&str, u8)] = &[
    ("draft", 0),
    ("sent", 1),
    ("completed", 2),
    ("viewed", 5),
    ("waiting_approval", 6),
    ("approved", 7),
    ("rejected", 8),
    ("voided", 11),
    ("declined", 12),
];

/// The DocuSign envelope statuses a listing can filter on
/// (<https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/liststatuschanges/>).
pub const DOCUSIGN_STATUSES: &[&str] = &[
    "created",
    "sent",
    "delivered",
    "signed",
    "completed",
    "declined",
    "voided",
];

/// The eSignature REST API version every DocuSign path names.
pub const DOCUSIGN_API_VERSION: &str = "v2.1";

/// The longest Markdown text the clause diff accepts, per argument.
pub const MAX_DIFF_MARKDOWN: usize = 512 * 1024;

/// The `docusign-pandadoc` connector handler. `docusign` is `None` in every
/// production build (see the module documentation).
pub struct DocusignPandadocConnector {
    pandadoc: JsonApi,
    docusign: Option<JsonApi>,
}

impl DocusignPandadocConnector {
    /// A handler over the PandaDoc API and, when given, a DocuSign API. The
    /// access mode does not change what it lists: there is no write tier
    /// until operator decision O.
    pub fn new(_mode: AccessMode, pandadoc: JsonApi, docusign: Option<JsonApi>) -> Self {
        Self { pandadoc, docusign }
    }
}

/// The PandaDoc API over `http` (bound to [`PANDADOC_API_BASE`] in
/// production).
pub fn pandadoc_api(http: SaasHttpClient, credential: BearerCredential) -> JsonApi {
    JsonApi::new("PandaDoc", http, credential)
}

/// A DocuSign API over `http`: in tests only, through the base override.
pub fn docusign_api(http: SaasHttpClient, credential: BearerCredential) -> JsonApi {
    JsonApi::new("DocuSign", http, credential)
}

/// The registry constructor: PandaDoc at its compile-time base, no DocuSign
/// client.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let http = SaasHttpClient::new(ApiBase::production(PANDADOC_API_BASE)?, &context.http)?;
    Ok(Arc::new(DocusignPandadocConnector::new(
        context.mode,
        pandadoc_api(http, BearerCredential::from_env(PANDADOC_CREDENTIAL_ENV)),
        None,
    )))
}

fn markdown_schema(description: &str) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_DIFF_MARKDOWN, "description": description})
}

#[async_trait]
impl ConnectorHandler for DocusignPandadocConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let statuses: Vec<&str> = PANDADOC_STATUSES.iter().map(|(name, _)| *name).collect();
        vec![
            tool(
                "pandadoc.documents.list",
                "PandaDoc documents (the MSA, DPA and NDA intake queue), most recently changed first.",
                object_schema(
                    json!({
                        "status": {"type": "string", "enum": statuses},
                        "query": text_schema(200, "Text to match in document names."),
                        "count": limit_schema(100, 50),
                        "page": {"type": "integer", "minimum": 1, "maximum": 10_000, "default": 1},
                    }),
                    &[],
                ),
            ),
            tool(
                "pandadoc.documents.details",
                "One PandaDoc document's details: status, signers and whether each has completed, template variables, total and template.",
                object_schema(
                    json!({"document_id": id_schema("The document.")}),
                    &["document_id"],
                ),
            ),
            tool(
                "docusign.envelopes.list",
                "DocuSign envelopes changed since a date, optionally in one status.",
                object_schema(
                    json!({
                        "account_id": id_schema("The DocuSign account (its API account id)."),
                        "from_date": date_schema("Envelopes whose status changed on or after this date."),
                        "status": {"type": "string", "enum": DOCUSIGN_STATUSES},
                        "count": limit_schema(100, 50),
                        "start_position": {"type": "integer", "minimum": 0, "maximum": 1_000_000, "default": 0},
                    }),
                    &["account_id", "from_date"],
                ),
            ),
            tool(
                "legal.clauses.diff",
                "Diff a contract's Markdown clause by clause against a playbook (by default Agent Harbor's commercial-terms template): matched, missing and extra clauses, each pair with a CriticMarkup redline. Sends nothing.",
                object_schema(
                    json!({
                        "document_markdown": markdown_schema("The contract as Markdown, clauses under headings."),
                        "playbook_markdown": markdown_schema("A playbook to compare with instead of the default template."),
                    }),
                    &["document_markdown"],
                ),
            ),
        ]
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            "pandadoc.documents.list" => pandadoc_list(&self.pandadoc, arguments).await,
            "pandadoc.documents.details" => pandadoc_details(&self.pandadoc, arguments).await,
            "docusign.envelopes.list" => {
                let request = envelope_list_request(arguments)?;
                match &self.docusign {
                    Some(api) => list_envelopes_with(api, request).await,
                    None => Err(ToolError::failed(DOCUSIGN_TENANT_HOST_PENDING)),
                }
            }
            "legal.clauses.diff" => clauses_diff(arguments),
            other => Err(ToolError::failed(format!(
                "the docusign-pandadoc connector has no tool {other}"
            ))),
        }
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

/// A PandaDoc status without its `document.` prefix.
fn pandadoc_status(value: &Value) -> Value {
    match value.get("status").and_then(Value::as_str) {
        Some(status) => {
            Value::String(status.strip_prefix("document.").unwrap_or(status).to_string())
        }
        None => Value::Null,
    }
}

/// A PandaDoc document in a listing.
fn pandadoc_record(document: &Value) -> Value {
    json!({
        "source": "pandadoc",
        "kind": "contract",
        "source_id": text(document, "/id"),
        "name": text(document, "/name"),
        "status": pandadoc_status(document),
        "created_at": text(document, "/date_created"),
        "modified_at": text(document, "/date_modified"),
        "expires_at": text(document, "/expiration_date"),
    })
}

/// `GET /public/v1/documents`
/// (<https://developers.pandadoc.com/reference/list-documents>).
async fn pandadoc_list(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["status", "query", "count", "page"])?;
    let statuses: Vec<&'static str> = PANDADOC_STATUSES.iter().map(|(name, _)| *name).collect();
    let count = args.limit("count", 50, 100)?;
    let page = args.opt_u64("page", 1, 10_000)?.unwrap_or(1);
    let mut pairs = vec![
        ("count", count.to_string()),
        ("page", page.to_string()),
        ("order_by", "-date_modified".to_string()),
    ];
    if let Some(status) = args.opt_enum("status", &statuses)? {
        let code = PANDADOC_STATUSES.iter().find(|(name, _)| *name == status).map(|(_, c)| *c);
        pairs.push(("status", code.unwrap_or_default().to_string()));
    }
    if let Some(text) = args.opt_text("query", 200)? {
        pairs.push(("q", text.to_string()));
    }
    let body = api.get(&format!("/public/v1/documents{}", query(&pairs))).await?;
    let records: Vec<Value> = array(&body, "results").iter().map(pandadoc_record).collect();
    // The listing carries no total: a full page may have a next one.
    let page_info = json!({"has_more": records.len() as u32 == count, "next_page": page + 1});
    Ok(list_output(CONNECTOR, "contract", records, page_info))
}

/// `GET /public/v1/documents/{id}/details`
/// (<https://developers.pandadoc.com/reference/document-details>). Signers
/// are `{signer_name, email, role, completed}`, the keys the
/// `contract_signatory_pii` and `crm_contact_pii` shield patterns cover.
async fn pandadoc_details(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["document_id"])?;
    let id = args.req_id("document_id")?;
    let body = api.get(&format!("/public/v1/documents/{id}/details")).await?;
    let signers: Vec<Value> = array(&body, "recipients")
        .iter()
        .map(|recipient| {
            let name = [
                recipient.get("first_name").and_then(Value::as_str).unwrap_or(""),
                recipient.get("last_name").and_then(Value::as_str).unwrap_or(""),
            ]
            .iter()
            .filter(|part| !part.trim().is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
            json!({
                "signer_name": if name.is_empty() { Value::Null } else { Value::String(name) },
                "email": text(recipient, "/email"),
                "role": text(recipient, "/role"),
                "completed": recipient.get("has_completed").and_then(Value::as_bool).unwrap_or(false),
                "signing_order": recipient.get("signing_order").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let tokens: Vec<Value> = array(&body, "tokens")
        .iter()
        .map(|token| json!({"name": text(token, "/name"), "value": text(token, "/value")}))
        .collect();
    let currency = match text(&body, "/grand_total/currency") {
        Value::String(code) => Value::String(code.to_ascii_uppercase()),
        other => other,
    };
    let mut record = pandadoc_record(&body);
    record["completed_at"] = text(&body, "/date_completed");
    record["template_id"] = text(&body, "/template/id");
    record["template_name"] = text(&body, "/template/name");
    record["total"] = decimal_at(&body, "/grand_total/amount");
    record["currency"] = currency;
    record["signers"] = Value::Array(signers);
    record["tokens"] = Value::Array(tokens);
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "contract", "record": record}),
    ))
}

/// A checked `docusign.envelopes.list` request.
struct EnvelopeListRequest {
    account: String,
    query: String,
}

/// Check the arguments of `docusign.envelopes.list` (before anything could
/// be sent, so a bad call is `-32602` with or without a DocuSign client).
fn envelope_list_request(arguments: &Map<String, Value>) -> Result<EnvelopeListRequest, ToolError> {
    let args = Args::new(
        arguments,
        &[
            "account_id",
            "from_date",
            "status",
            "count",
            "start_position",
        ],
    )?;
    let account = args.req_id("account_id")?.to_string();
    let mut pairs = vec![
        (
            "from_date",
            args.req_date("from_date")?.format("%Y-%m-%d").to_string(),
        ),
        ("count", args.limit("count", 50, 100)?.to_string()),
        (
            "start_position",
            args.opt_u64("start_position", 0, 1_000_000)?.unwrap_or(0).to_string(),
        ),
    ];
    if let Some(status) = args.opt_enum("status", DOCUSIGN_STATUSES)? {
        pairs.push(("status", status.to_string()));
    }
    Ok(EnvelopeListRequest {
        account,
        query: query(&pairs),
    })
}

/// `docusign.envelopes.list`, in process over `api`:
/// `GET /restapi/v2.1/accounts/{accountId}/envelopes`
/// (<https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/liststatuschanges/>).
pub async fn list_envelopes(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    list_envelopes_with(api, envelope_list_request(arguments)?).await
}

async fn list_envelopes_with(
    api: &JsonApi,
    request: EnvelopeListRequest,
) -> Result<ToolOutput, ToolError> {
    let body = api
        .get(&format!(
            "/restapi/{DOCUSIGN_API_VERSION}/accounts/{}/envelopes{}",
            request.account, request.query
        ))
        .await?;
    let records = array(&body, "envelopes").iter().map(envelope_record).collect();
    let as_count = |key: &str| {
        body.get(key)
            .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
    };
    let page = json!({
        "has_more": matches!((as_count("endPosition"), as_count("totalSetSize")), (Some(end), Some(total)) if end + 1 < total),
        "next_start_position": as_count("endPosition").map(|end| end + 1),
    });
    Ok(list_output(CONNECTOR, "envelope", records, page))
}

/// A DocuSign envelope.
fn envelope_record(envelope: &Value) -> Value {
    json!({
        "source": "docusign",
        "kind": "envelope",
        "source_id": text(envelope, "/envelopeId"),
        "subject": text(envelope, "/emailSubject"),
        "status": text(envelope, "/status"),
        "created_at": text(envelope, "/createdDateTime"),
        "sent_at": text(envelope, "/sentDateTime"),
        "completed_at": text(envelope, "/completedDateTime"),
        "status_changed_at": text(envelope, "/statusChangedDateTime"),
    })
}

/// A Markdown argument of at most [`MAX_DIFF_MARKDOWN`] characters, with
/// CRLF line endings accepted and no other control character but tabs.
fn markdown_argument(args: &Args<'_>, key: &str) -> Result<Option<String>, ToolError> {
    let Some(text) = args.opt_str(key)? else {
        return Ok(None);
    };
    if text.chars().count() > MAX_DIFF_MARKDOWN {
        return Err(invalid(format!(
            "`{key}` is longer than {MAX_DIFF_MARKDOWN} characters"
        )));
    }
    let text = text.replace("\r\n", "\n");
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(invalid(format!("`{key}` contains control characters")));
    }
    Ok(Some(text))
}

/// `legal.clauses.diff`: [`clause_diff`] of the document against the given
/// playbook or [`DEFAULT_PLAYBOOK`]. Sends nothing.
fn clauses_diff(arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["document_markdown", "playbook_markdown"])?;
    let document = markdown_argument(&args, "document_markdown")?
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid("`document_markdown` is required"))?;
    let given = markdown_argument(&args, "playbook_markdown")?;
    let (playbook_name, playbook) = match &given {
        Some(text) if !text.trim().is_empty() => ("provided", text.as_str()),
        Some(_) => return Err(invalid("`playbook_markdown` is empty")),
        None => (DEFAULT_PLAYBOOK_NAME, DEFAULT_PLAYBOOK),
    };
    let mut record = clause_diff(playbook, &document);
    record["playbook"] = Value::String(playbook_name.to_string());
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "clause_diff", "record": record}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pandadoc_statuses_lose_their_prefix() {
        assert_eq!(
            pandadoc_status(&json!({"status": "document.draft"})),
            "draft"
        );
        assert_eq!(pandadoc_status(&json!({"status": "sent"})), "sent");
        assert_eq!(pandadoc_status(&json!({})), Value::Null);
    }

    #[test]
    fn envelope_list_arguments_are_checked_before_anything_is_sent() {
        let map = |value: Value| value.as_object().unwrap().clone();
        let request = envelope_list_request(&map(
            json!({"account_id": "8a1b", "from_date": "2026-11-01", "status": "completed"}),
        ))
        .unwrap();
        assert_eq!(request.account, "8a1b");
        assert_eq!(
            request.query,
            "?from_date=2026-11-01&count=50&start_position=0&status=completed"
        );
        for bad in [
            json!({"account_id": "a/b", "from_date": "2026-11-01"}),
            json!({"account_id": "a", "from_date": "11/01/2026"}),
            json!({"account_id": "a", "from_date": "2026-11-01", "status": "purged"}),
            json!({"account_id": "a"}),
            json!({"account_id": "a", "from_date": "2026-11-01", "count": 101}),
        ] {
            assert!(envelope_list_request(&map(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_clause_diff_tool_accepts_crlf_and_defaults_to_the_template() {
        let arguments = json!({"document_markdown": "## Pricing\r\n\r\nOne flat cap.\r\n"});
        let output = clauses_diff(arguments.as_object().unwrap()).unwrap();
        let record = &output.structured["record"];
        assert_eq!(record["playbook"], DEFAULT_PLAYBOOK_NAME);
        assert_eq!(record["summary"]["matched"], 1);
        for bad in [
            json!({}),
            json!({"document_markdown": "  "}),
            json!({"document_markdown": "x", "playbook_markdown": ""}),
            json!({"document_markdown": "a\u{7}b"}),
            json!({"document_markdown": "x", "other": 1}),
        ] {
            assert!(
                matches!(
                    clauses_diff(bad.as_object().unwrap()),
                    Err(ToolError::InvalidArguments(_))
                ),
                "{bad}"
            );
        }
    }
}
