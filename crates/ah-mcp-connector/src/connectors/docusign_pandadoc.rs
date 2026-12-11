// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `docusign-pandadoc` connector (`docusign-pandadoc-legal` Extension):
//! contract intake on PandaDoc and DocuSign eSignature, and the clause diff
//! of a contract against a playbook; and, in `write-gated` mode, two
//! PandaDoc and two DocuSign write tools (below).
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
//!   DocuSign functions (the listing [`list_envelopes`] and the writes
//!   [`create_draft_envelope`] and [`send_envelope`]) are complete over a
//!   [`JsonApi`]; only this crate's tests construct one.
//! - **Clause diff** (`legal.clauses.diff`): a read tool that sends nothing,
//!   comparing a contract's Markdown with a playbook clause by clause
//!   ([`super::contract_clauses`]).
//!
//! **Write tools** (`specs/Department-SaaS-Connectors.md` § Legal and
//! knowledge connector handlers, "The write-gated mode" and "Write tools";
//! M6 S2 and S3a, approval pending). In `write-gated` mode the handler also
//! lists the [`WRITE_TOOLS`], after the read tier: a PandaDoc document
//! created from a template ([`create_document_from_template`]) and a DocuSign
//! draft envelope from a template ([`create_draft_envelope`]), capability
//! `contracts.draft`; a PandaDoc document sent for signature
//! ([`send_document`]) and a DocuSign draft envelope sent
//! ([`send_envelope`]), capability `contracts.send`; all decided under
//! `legal.approve`. The Connector Tool Gateway holds each as a proposal, and
//! the handler runs one only as the execution of an approved proposal
//! ([`crate::approved`]); any other call of one is the not-executed tool
//! error and sends nothing. In `read-only` mode they are not listed, so a
//! call of one is an unknown tool. The executor runs a PandaDoc write with
//! `pandadoc-write-oauth` (scopes `read` and `write`), injected into the
//! [`PANDADOC_CREDENTIAL_ENV`] the session's read-only `pandadoc-oauth` uses.
//! DocuSign's executor credential (`docusign-write-oauth`, into
//! [`DOCUSIGN_CREDENTIAL_ENV`]) is not declared until M6 S3b. Each provider's
//! client holds only its own variable's credential, so a DocuSign request can
//! never carry PandaDoc's token. Neither provider takes an idempotency key,
//! so the proposal id is only returned with the result. An approved DocuSign
//! write checks its arguments and then, in a build with no DocuSign client
//! (every production build), is [`DOCUSIGN_TENANT_HOST_PENDING`]; over a
//! client whose variable is unset it is the missing-credential tool error,
//! with nothing sent.
//!
//! Operator decision (a) (no DocuSign session credential, its read run by
//! the executor) is not built here yet (M6 S3b): the read is still served to
//! the session, as built.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::contract_clauses::{DEFAULT_PLAYBOOK, DEFAULT_PLAYBOOK_NAME, clause_diff};
use super::normalize::decimal_at;
use super::support::{
    Args, BearerCredential, JsonApi, array, check_idempotency_key, date_schema, id_schema,
    is_plain_email, limit_schema, list_output, object_schema, query, text, text_schema, tool,
    write_output, write_tool_not_executed_here,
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

/// The write tools, listed in `write-gated` mode only and run only as an
/// approved execution, in the order the manifest's write tier names them:
/// the PandaDoc writes (M6 S2), then the DocuSign writes (M6 S3a). None is
/// idempotent: a second create adds a second document or envelope, what
/// PandaDoc answers to a second send of a sent document is not documented,
/// and DocuSign's send is a status read and a `PUT`, two requests.
pub const WRITE_TOOLS: &[&str] = &[
    "pandadoc.documents.create_from_template",
    "pandadoc.documents.send",
    "docusign.envelopes.create_draft",
    "docusign.envelopes.send",
];

/// The longest DocuSign email subject, in characters (DocuSign's own limit;
/// a longer one is refused, not truncated).
pub const MAX_EMAIL_SUBJECT_CHARS: usize = 100;

/// The longest DocuSign email message (`emailBlurb`), in characters.
pub const MAX_EMAIL_BLURB_CHARS: usize = 10_000;

/// The most template roles one draft envelope fills.
pub const MAX_TEMPLATE_ROLES: usize = 50;

/// The longest template role name or signer name, in characters.
pub const MAX_TEMPLATE_ROLE_TEXT_CHARS: usize = 100;

/// The status a draft envelope is created in, and the only one
/// [`send_envelope`] sends from: `created` saves a draft and sends nothing to
/// a recipient.
pub const DOCUSIGN_DRAFT_STATUS: &str = "created";

/// The longest document name a create accepts, in characters.
pub const MAX_DOCUMENT_NAME_CHARS: usize = 255;

/// The most recipients one created document names.
pub const MAX_RECIPIENTS: usize = 50;

/// The longest recipient role, first name or last name, in characters.
pub const MAX_RECIPIENT_TEXT_CHARS: usize = 100;

/// The most template variables (`tokens`) one created document sets.
pub const MAX_TOKENS: usize = 100;

/// The longest template variable name, in characters.
pub const MAX_TOKEN_NAME_CHARS: usize = 100;

/// The longest template variable value, in characters.
pub const MAX_TOKEN_VALUE_CHARS: usize = 4000;

/// The longest email subject of a send, in characters.
pub const MAX_SUBJECT_CHARS: usize = 255;

/// The longest email message of a send, in characters.
pub const MAX_MESSAGE_CHARS: usize = 5000;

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
    mode: AccessMode,
    pandadoc: JsonApi,
    docusign: Option<JsonApi>,
}

impl DocusignPandadocConnector {
    /// A handler over the PandaDoc API and, when given, a DocuSign API;
    /// `write-gated` mode also lists [`WRITE_TOOLS`].
    pub fn new(mode: AccessMode, pandadoc: JsonApi, docusign: Option<JsonApi>) -> Self {
        Self {
            mode,
            pandadoc,
            docusign,
        }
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

/// The schema of a required, non-blank text field of at most `max`
/// characters inside a nested object.
fn bounded_text_schema(max: usize, description: &str) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": max, "pattern": "\\S", "description": description})
}

/// The schema of `recipients` ([`create_document_from_template`]).
fn recipients_schema() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": MAX_RECIPIENTS,
        "description": "The template's recipients, each assigned one of its roles.",
        "items": object_schema(
            json!({
                "email": {"type": "string", "format": "email", "description": "A plain address (local@domain)."},
                "role": bounded_text_schema(MAX_RECIPIENT_TEXT_CHARS, "The template role this recipient fills. Required: PandaDoc adds a recipient without a role as a CC."),
                "first_name": bounded_text_schema(MAX_RECIPIENT_TEXT_CHARS, "The recipient's first name."),
                "last_name": bounded_text_schema(MAX_RECIPIENT_TEXT_CHARS, "The recipient's last name."),
            }),
            &["email", "role"],
        ),
    })
}

/// The schema of `template_roles` ([`create_draft_envelope`]).
fn template_roles_schema() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": MAX_TEMPLATE_ROLES,
        "description": "The template's roles to fill, each role name at most once, with its signer.",
        "items": object_schema(
            json!({
                "role_name": bounded_text_schema(MAX_TEMPLATE_ROLE_TEXT_CHARS, "The template role, as the template names it."),
                "name": bounded_text_schema(MAX_TEMPLATE_ROLE_TEXT_CHARS, "The signer's name."),
                "email": {"type": "string", "format": "email", "description": "The signer's plain address (local@domain)."},
            }),
            &["role_name", "name", "email"],
        ),
    })
}

/// The schema of `tokens` ([`create_document_from_template`]).
fn tokens_schema() -> Value {
    json!({
        "type": "array",
        "maxItems": MAX_TOKENS,
        "description": "Template variables to fill, each name at most once.",
        "items": object_schema(
            json!({
                "name": bounded_text_schema(MAX_TOKEN_NAME_CHARS, "The variable's name, e.g. Client.Company."),
                "value": bounded_text_schema(MAX_TOKEN_VALUE_CHARS, "The variable's value."),
            }),
            &["name", "value"],
        ),
    })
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
        let mut tools = vec![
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
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "pandadoc.documents.create_from_template",
                    "Create a PandaDoc document from a template, with its recipients in the template's roles and optional template variables and folder. PandaDoc creates it asynchronously (status uploaded, then draft). Write-gated: held as a contracts.draft proposal for legal.approve.",
                    object_schema(
                        json!({
                            "template_id": id_schema("The template."),
                            "name": text_schema(MAX_DOCUMENT_NAME_CHARS, "The new document's name."),
                            "recipients": recipients_schema(),
                            "tokens": tokens_schema(),
                            "folder_id": id_schema("The folder to create the document in."),
                        }),
                        &["template_id", "name", "recipients"],
                    ),
                ),
                tool(
                    "pandadoc.documents.send",
                    "Send a PandaDoc document in draft status to its recipients for signature; PandaDoc emails them. Write-gated: held as a contracts.send proposal for legal.approve.",
                    object_schema(
                        json!({
                            "document_id": id_schema("The document, which must be in draft status."),
                            "subject": text_schema(MAX_SUBJECT_CHARS, "The email subject."),
                            "message": text_schema(MAX_MESSAGE_CHARS, "The email message."),
                        }),
                        &["document_id"],
                    ),
                ),
                tool(
                    "docusign.envelopes.create_draft",
                    "Create a DocuSign draft envelope from a template, with a signer in each named template role; a draft is saved and nothing is sent to anyone. Write-gated: held as a contracts.draft proposal for legal.approve.",
                    object_schema(
                        json!({
                            "account_id": id_schema("The DocuSign account (its API account id)."),
                            "template_id": id_schema("The template."),
                            "email_subject": bounded_text_schema(MAX_EMAIL_SUBJECT_CHARS, "The envelope's email subject (DocuSign's limit, not truncated)."),
                            "email_blurb": bounded_text_schema(MAX_EMAIL_BLURB_CHARS, "The envelope's email message."),
                            "template_roles": template_roles_schema(),
                        }),
                        &["account_id", "template_id", "email_subject", "template_roles"],
                    ),
                ),
                tool(
                    "docusign.envelopes.send",
                    "Send a DocuSign draft envelope (status created) to its recipients; DocuSign emails them. Write-gated: held as a contracts.send proposal for legal.approve.",
                    object_schema(
                        json!({
                            "account_id": id_schema("The DocuSign account (its API account id)."),
                            "envelope_id": id_schema("The envelope, which must be a draft (status created)."),
                        }),
                        &["account_id", "envelope_id"],
                    ),
                ),
            ]);
        }
        tools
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
            // Only an approved proposal's execution runs a write; any other
            // call of one sends nothing (`crate::approved`).
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => self.write(name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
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
            json!({
                "signer_name": signer_name(recipient),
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

/// A PandaDoc recipient's first and last name joined, or `null` when it has
/// neither.
fn signer_name(recipient: &Value) -> Value {
    let name = [
        recipient.get("first_name").and_then(Value::as_str).unwrap_or(""),
        recipient.get("last_name").and_then(Value::as_str).unwrap_or(""),
    ]
    .iter()
    .filter(|part| !part.trim().is_empty())
    .copied()
    .collect::<Vec<_>>()
    .join(" ");
    if name.is_empty() {
        Value::Null
    } else {
        Value::String(name)
    }
}

/// A required, non-blank text field `key` of a nested object (a recipient or
/// a template variable) of at most `max` characters, refusing control
/// characters other than newlines and tabs, as [`Args::req_text`] does for a
/// top-level argument. `what` names the object in the error.
fn nested_text<'a>(
    args: &Args<'a>,
    what: &str,
    key: &str,
    max: usize,
) -> Result<&'a str, ToolError> {
    args.req_text(key, max).map_err(|_| {
        invalid(format!(
            "{what}: `{key}` is required, 1 to {max} characters, not blank, without control \
             characters"
        ))
    })
}

/// An optional, non-blank text field of a nested object, as [`nested_text`].
fn nested_opt_text<'a>(
    args: &Args<'a>,
    what: &str,
    key: &str,
    max: usize,
) -> Result<Option<&'a str>, ToolError> {
    if args.raw(key).is_none_or(Value::is_null) {
        return Ok(None);
    }
    nested_text(args, what, key, max).map(Some)
}

/// An optional, non-blank top-level text argument of at most `max`
/// characters: absent is `None`; present, it must hold a non-blank character
/// ("Text arguments ... may not be blank").
fn opt_nonblank_text<'a>(
    args: &Args<'a>,
    key: &str,
    max: usize,
) -> Result<Option<&'a str>, ToolError> {
    match args.opt_text(key, max)? {
        Some(text) if text.trim().is_empty() => Err(invalid(format!(
            "`{key}` may not be blank (1 to {max} characters)"
        ))),
        other => Ok(other),
    }
}

/// The body of `POST /public/v1/documents` for
/// `pandadoc.documents.create_from_template`, checked against its rule
/// (`specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
/// handlers, "Write tools"): `template_id` an id; `name` 1 to
/// [`MAX_DOCUMENT_NAME_CHARS`] characters; `recipients` 1 to
/// [`MAX_RECIPIENTS`] objects of exactly `email` (a plain address), `role` (1
/// to [`MAX_RECIPIENT_TEXT_CHARS`] characters, required because PandaDoc adds
/// a recipient without a role as a CC) and the optional `first_name` and
/// `last_name` (as long); `tokens`, optional, at most [`MAX_TOKENS`] objects of
/// exactly `name` (unique, 1 to [`MAX_TOKEN_NAME_CHARS`] characters) and
/// `value` (1 to [`MAX_TOKEN_VALUE_CHARS`]); `folder_id`, optional, an id. No
/// text may be blank. The body names exactly those fields under PandaDoc's
/// names (`template_uuid`, `folder_uuid`) and sends an optional one only when
/// given: never pricing tables, fields, images, content placeholders or
/// metadata. Pure.
/// <https://developers.pandadoc.com/reference/create-document-from-pandadoc-template>
pub fn document_from_template_body(arguments: &Map<String, Value>) -> Result<Value, ToolError> {
    let args = Args::new(
        arguments,
        &["template_id", "name", "recipients", "tokens", "folder_id"],
    )?;
    let template = args.req_id("template_id")?;
    let name = args.req_text("name", MAX_DOCUMENT_NAME_CHARS)?;
    let mut recipients = Vec::new();
    for (index, recipient) in
        args.req_objects("recipients", MAX_RECIPIENTS)?.into_iter().enumerate()
    {
        let what = format!("recipients[{index}]");
        let fields = Args::new(recipient, &["email", "role", "first_name", "last_name"])
            .map_err(|error| invalid(format!("{what}: {error}")))?;
        let email = fields.opt_str("email").ok().flatten().filter(|email| is_plain_email(email));
        let Some(email) = email else {
            return Err(invalid(format!(
                "{what}: `email` is required and must be a plain address (local@domain)"
            )));
        };
        let role = nested_text(&fields, &what, "role", MAX_RECIPIENT_TEXT_CHARS)?;
        let mut entry = Map::new();
        entry.insert("email".into(), Value::String(email.to_string()));
        entry.insert("role".into(), Value::String(role.to_string()));
        for key in ["first_name", "last_name"] {
            if let Some(text) = nested_opt_text(&fields, &what, key, MAX_RECIPIENT_TEXT_CHARS)? {
                entry.insert(key.into(), Value::String(text.to_string()));
            }
        }
        recipients.push(Value::Object(entry));
    }
    let mut body = Map::new();
    body.insert("name".into(), Value::String(name.to_string()));
    body.insert("template_uuid".into(), Value::String(template.to_string()));
    body.insert("recipients".into(), Value::Array(recipients));
    match args.raw("tokens") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) if items.len() <= MAX_TOKENS => {
            let mut names = std::collections::BTreeSet::new();
            let mut tokens = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let what = format!("tokens[{index}]");
                let token =
                    item.as_object().ok_or_else(|| invalid(format!("{what} must be an object")))?;
                let fields = Args::new(token, &["name", "value"])
                    .map_err(|error| invalid(format!("{what}: {error}")))?;
                let name = nested_text(&fields, &what, "name", MAX_TOKEN_NAME_CHARS)?;
                let value = nested_text(&fields, &what, "value", MAX_TOKEN_VALUE_CHARS)?;
                if !names.insert(name) {
                    return Err(invalid(format!(
                        "{what}: the template variable {name:?} is named twice"
                    )));
                }
                tokens.push(json!({"name": name, "value": value}));
            }
            body.insert("tokens".into(), Value::Array(tokens));
        }
        Some(_) => {
            return Err(invalid(format!(
                "`tokens` must be an array of at most {MAX_TOKENS} objects"
            )));
        }
    }
    if let Some(folder) = args.opt_id("folder_id")? {
        body.insert("folder_uuid".into(), Value::String(folder.to_string()));
    }
    Ok(Value::Object(body))
}

/// The path and body of `POST /public/v1/documents/{document_id}/send` for
/// `pandadoc.documents.send`, checked against its rule: `document_id` an
/// id; `subject`, optional, 1 to [`MAX_SUBJECT_CHARS`] characters; `message`,
/// optional, 1 to [`MAX_MESSAGE_CHARS`]; neither blank. The body is `subject`
/// and `message` when given (`{}` with neither) and nothing else: never
/// `silent`, so PandaDoc emails the recipients as its default does, and
/// never `sender`, `reply_to`, `forwarding_settings` or `selected_approvers`.
/// Pure. <https://developers.pandadoc.com/reference/send-document>
pub fn send_request(arguments: &Map<String, Value>) -> Result<(String, Value), ToolError> {
    let args = Args::new(arguments, &["document_id", "subject", "message"])?;
    let document = args.req_id("document_id")?;
    let mut body = Map::new();
    if let Some(subject) = opt_nonblank_text(&args, "subject", MAX_SUBJECT_CHARS)? {
        body.insert("subject".into(), Value::String(subject.to_string()));
    }
    if let Some(message) = opt_nonblank_text(&args, "message", MAX_MESSAGE_CHARS)? {
        body.insert("message".into(), Value::String(message.to_string()));
    }
    Ok((
        format!("/public/v1/documents/{document}/send"),
        Value::Object(body),
    ))
}

/// PandaDoc's answer with each recipient's `shared_link` removed: the link
/// opens the document as that recipient and lets whoever holds it sign, so
/// it never reaches the session, whose receipt and proposal artifact carry
/// the raw answer (§ Legal and knowledge connector handlers,
/// "`pandadoc.documents.send`"). Pure.
pub fn without_signing_links(mut answer: Value) -> Value {
    if let Some(recipients) = answer.get_mut("recipients").and_then(Value::as_array_mut) {
        for recipient in recipients {
            if let Some(recipient) = recipient.as_object_mut() {
                recipient.remove("shared_link");
            }
        }
    }
    answer
}

/// `pandadoc.documents.create_from_template`: `POST /public/v1/documents`
/// with [`document_from_template_body`]. The result is the `contract` record
/// of a listing; PandaDoc creates the document asynchronously, so its status
/// is usually `uploaded` and becomes `draft` later. Not idempotent: a
/// second send creates a second document.
pub async fn create_document_from_template(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let body = document_from_template_body(arguments)?;
    let answer = api.send_json(Method::POST, "/public/v1/documents", &body).await?;
    let record = pandadoc_record(&answer);
    Ok(write_output(
        CONNECTOR,
        "contract",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// `pandadoc.documents.send`: `POST /public/v1/documents/{id}/send` with
/// [`send_request`]. PandaDoc sends only a document in `document.draft`; it
/// refuses any other status, a send repeated after a lost answer included,
/// and that refusal is the provider error (the status is not read first).
/// The result is the listing's `contract` record with `recipients` as
/// `{signer_name, email}`, and the raw answer [`without_signing_links`]. Not
/// idempotent.
pub async fn send_document(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let (path, body) = send_request(arguments)?;
    let answer = without_signing_links(api.send_json(Method::POST, &path, &body).await?);
    let mut record = pandadoc_record(&answer);
    record["recipients"] = array(&answer, "recipients")
        .iter()
        .map(|recipient| json!({"signer_name": signer_name(recipient), "email": text(recipient, "/email")}))
        .collect();
    Ok(write_output(
        CONNECTOR,
        "contract",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

impl DocusignPandadocConnector {
    /// Run write tool `name` as an approved proposal's execution, under its
    /// idempotency key `key` (the proposal id, [`crate::approved`]). Only
    /// [`ConnectorHandler::call_tool`] calls this, and only for a call the
    /// server marked as the approved execution. A DocuSign write's arguments
    /// and key are checked first, so a malformed call is `-32602` in every
    /// build; a valid one is [`DOCUSIGN_TENANT_HOST_PENDING`] in a build with
    /// no DocuSign client, having sent nothing.
    async fn write(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        key: &str,
    ) -> Result<ToolOutput, ToolError> {
        match name {
            "pandadoc.documents.create_from_template" => {
                create_document_from_template(&self.pandadoc, arguments, key).await
            }
            "pandadoc.documents.send" => send_document(&self.pandadoc, arguments, key).await,
            "docusign.envelopes.create_draft" => {
                check_idempotency_key(key)?;
                draft_envelope_request(arguments)?;
                match &self.docusign {
                    Some(api) => create_draft_envelope(api, arguments, key).await,
                    None => Err(ToolError::failed(DOCUSIGN_TENANT_HOST_PENDING)),
                }
            }
            "docusign.envelopes.send" => {
                check_idempotency_key(key)?;
                envelope_path(arguments)?;
                match &self.docusign {
                    Some(api) => send_envelope(api, arguments, key).await,
                    None => Err(ToolError::failed(DOCUSIGN_TENANT_HOST_PENDING)),
                }
            }
            other => Err(write_tool_not_executed_here(other)),
        }
    }
}

/// The path and body of `POST /restapi/v2.1/accounts/{account_id}/envelopes`
/// for `docusign.envelopes.create_draft`, checked against its rule
/// (`specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
/// handlers, "Write tools"): `account_id` and `template_id` ids;
/// `email_subject` 1 to [`MAX_EMAIL_SUBJECT_CHARS`] characters (DocuSign's
/// limit, refused rather than truncated); `email_blurb`, optional, 1 to
/// [`MAX_EMAIL_BLURB_CHARS`]; `template_roles` 1 to [`MAX_TEMPLATE_ROLES`]
/// objects of exactly `role_name` (unique, 1 to
/// [`MAX_TEMPLATE_ROLE_TEXT_CHARS`] characters), `name` (as long) and `email`
/// (a plain address). No text may be blank. The body names exactly those
/// fields under DocuSign's names, `emailBlurb` only when given, and the
/// constant `status` [`DOCUSIGN_DRAFT_STATUS`], which saves a draft and sends
/// nothing to a recipient: never `transactionId`, documents or any other
/// field. Pure.
/// <https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/create/>
pub fn draft_envelope_request(
    arguments: &Map<String, Value>,
) -> Result<(String, Value), ToolError> {
    let args = Args::new(
        arguments,
        &[
            "account_id",
            "template_id",
            "email_subject",
            "email_blurb",
            "template_roles",
        ],
    )?;
    let account = args.req_id("account_id")?;
    let template = args.req_id("template_id")?;
    let subject = args.req_text("email_subject", MAX_EMAIL_SUBJECT_CHARS)?;
    let blurb = opt_nonblank_text(&args, "email_blurb", MAX_EMAIL_BLURB_CHARS)?;
    let mut role_names = std::collections::BTreeSet::new();
    let mut roles = Vec::new();
    for (index, role) in
        args.req_objects("template_roles", MAX_TEMPLATE_ROLES)?.into_iter().enumerate()
    {
        let what = format!("template_roles[{index}]");
        let fields = Args::new(role, &["role_name", "name", "email"])
            .map_err(|error| invalid(format!("{what}: {error}")))?;
        let role_name = nested_text(&fields, &what, "role_name", MAX_TEMPLATE_ROLE_TEXT_CHARS)?;
        let name = nested_text(&fields, &what, "name", MAX_TEMPLATE_ROLE_TEXT_CHARS)?;
        let email = fields.opt_str("email").ok().flatten().filter(|email| is_plain_email(email));
        let Some(email) = email else {
            return Err(invalid(format!(
                "{what}: `email` is required and must be a plain address (local@domain)"
            )));
        };
        if !role_names.insert(role_name) {
            return Err(invalid(format!(
                "{what}: the template role {role_name:?} is named twice"
            )));
        }
        roles.push(json!({"roleName": role_name, "name": name, "email": email}));
    }
    let mut body = Map::new();
    body.insert("templateId".into(), Value::String(template.to_string()));
    body.insert("templateRoles".into(), Value::Array(roles));
    body.insert("emailSubject".into(), Value::String(subject.to_string()));
    if let Some(blurb) = blurb {
        body.insert("emailBlurb".into(), Value::String(blurb.to_string()));
    }
    body.insert(
        "status".into(),
        Value::String(DOCUSIGN_DRAFT_STATUS.to_string()),
    );
    Ok((
        format!("/restapi/{DOCUSIGN_API_VERSION}/accounts/{account}/envelopes"),
        Value::Object(body),
    ))
}

/// The path of one envelope, `/restapi/v2.1/accounts/{account_id}/envelopes/
/// {envelope_id}`, for `docusign.envelopes.send`, checked against its rule:
/// exactly `account_id` and `envelope_id`, both ids. Both the status read and
/// the send use it. Pure.
pub fn envelope_path(arguments: &Map<String, Value>) -> Result<String, ToolError> {
    let args = Args::new(arguments, &["account_id", "envelope_id"])?;
    let account = args.req_id("account_id")?;
    let envelope = args.req_id("envelope_id")?;
    Ok(format!(
        "/restapi/{DOCUSIGN_API_VERSION}/accounts/{account}/envelopes/{envelope}"
    ))
}

/// The `envelope` record of a DocuSign write's answer:
/// `{source, kind, source_id, status, status_changed_at}`, where
/// `status_changed_at` is the answer's `statusDateTime` (`null` when it has
/// none, as an update's answer does).
fn envelope_write_record(answer: &Value) -> Value {
    json!({
        "source": "docusign",
        "kind": "envelope",
        "source_id": text(answer, "/envelopeId"),
        "status": text(answer, "/status"),
        "status_changed_at": text(answer, "/statusDateTime"),
    })
}

/// `docusign.envelopes.create_draft`: `POST …/envelopes` with
/// [`draft_envelope_request`]. The result is the `envelope` record of
/// DocuSign's answer (an `EnvelopeSummary`: `envelopeId`, `status`
/// `created`, `statusDateTime`). Not idempotent: a second send creates a
/// second draft.
pub async fn create_draft_envelope(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let (path, body) = draft_envelope_request(arguments)?;
    let answer = api.send_json(Method::POST, &path, &body).await?;
    let record = envelope_write_record(&answer);
    Ok(write_output(
        CONNECTOR,
        "envelope",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// `docusign.envelopes.send`: reads the envelope (`GET` of
/// [`envelope_path`],
/// <https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/get/>)
/// and, only when its status is [`DOCUSIGN_DRAFT_STATUS`], sends it with
/// `PUT` of the same path and exactly `{"status": "sent"}` ("To send a draft
/// envelope",
/// <https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/update/>).
/// An envelope in any other status (one already sent, as a send repeated
/// after a lost answer finds it, included) is a tool error naming that
/// status, after the read alone; a refused read is DocuSign's provider error
/// and nothing is written. The result is the `envelope` record with
/// `source_id` from the answer's `envelopeId` and status `sent`. Not
/// idempotent: the read and the `PUT` are two requests.
pub async fn send_envelope(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let path = envelope_path(arguments)?;
    let envelope = api.get(&path).await?;
    let status = envelope.get("status").and_then(Value::as_str);
    if status != Some(DOCUSIGN_DRAFT_STATUS) {
        let shown = status.unwrap_or("unknown");
        return Err(ToolError::Failed {
            message: format!(
                "the DocuSign envelope is `{shown}`, not `{DOCUSIGN_DRAFT_STATUS}`: only a draft \
                 envelope can be sent. Nothing was written."
            ),
            details: Some(json!({
                "envelope_id": text(&envelope, "/envelopeId"),
                "envelope_status": status,
            })),
        });
    }
    let answer = api.send_json(Method::PUT, &path, &json!({"status": "sent"})).await?;
    let mut record = envelope_write_record(&answer);
    record["status"] = Value::String("sent".to_string());
    Ok(write_output(
        CONNECTOR,
        "envelope",
        record,
        answer,
        idempotency_key,
        false,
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
