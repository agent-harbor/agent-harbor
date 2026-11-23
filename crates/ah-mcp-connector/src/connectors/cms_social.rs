// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `cms-social` connector (`cms-social-publisher` Extension): content
//! management and social publishing on the providers whose API host is the
//! same for every customer, each behind its own client, API base and bearer
//! credential:
//!
//! | Provider      | API base                                    | Credential variable           |
//! | ------------- | ------------------------------------------- | ----------------------------- |
//! | WordPress.com | `https://public-api.wordpress.com/wp/v2/sites` | `WORDPRESS_COM_ACCESS_TOKEN` |
//! | Webflow       | `https://api.webflow.com/v2`                | `WEBFLOW_API_TOKEN`           |
//! | X             | `https://api.x.com/2`                       | `X_ACCESS_TOKEN`              |
//! | LinkedIn      | `https://api.linkedin.com/rest`             | `LINKEDIN_ACCESS_TOKEN`       |
//!
//! Not served, because their hosts vary per customer and a connector's API
//! base is a compile-time constant (`specs/Department-SaaS-Connectors.md` §
//! The connector server): Ghost (each site's own Admin API host) and
//! self-hosted WordPress, which wait for the per-tenant host template; and
//! Bluesky, whose sessions are short-lived JWTs refreshed at the user's PDS
//! or DPoP-bound OAuth tokens, neither of which is a bearer credential the
//! broker can substitute (§ Destination lock rule 3).
//!
//! Read tools list existing posts and the scheduled queue (WordPress.com),
//! CMS collection items (Webflow) and posts with their engagement metrics (X,
//! LinkedIn). `cms.preview.render` renders a post locally, with no network,
//! for the agent to save in the workspace for review; it checks the
//! channel's length limit.
//!
//! **WordPress.com's read runs only as an approved call** (operator option 2,
//! approved 2026-11-23; `specs/Department-SaaS-Connectors.md` § Marketing
//! and CRM connector handlers, "WordPress.com: every call is an approved
//! call"). WordPress.com's one OAuth scope `posts` reads and manages posts,
//! so the session holds no WordPress.com credential: the manifest declares
//! only the executor's `wordpress-com-write-oauth` for it and lists
//! `wordpress.posts.list` in `write_gated_tools`. This handler therefore
//! serves that tool ([`APPROVED_READ_TOOLS`]) like a write tool: `read-only`
//! mode does not list it, and `write-gated` mode lists it after the read
//! tier and runs it only as the approved execution of the process the
//! approved-call executor started ([`crate::approved`]), sending no
//! idempotency key (a `GET` changes nothing). The Webflow, X and LinkedIn
//! reads and the preview stay a read tier, served in both modes.
//!
//! Write functions publish (WordPress.com posts, Webflow items, X and
//! LinkedIn posts). None of these APIs takes an idempotency key; publishing
//! Webflow items is the only naturally idempotent write
//! ([`IDEMPOTENT_WRITE_TOOLS`]).
//!
//! Staging drafts on the provider (WordPress.com drafts, Webflow draft
//! items, [`STAGING_DRAFT_TOOLS`]) are not offered: whether such a draft is
//! read-only, write-gated or a tier of its own is open operator decision P.
//! The manifest classifies them in no tier (the gateway refuses an
//! unclassified tool) and this handler lists them in no mode, so the server
//! answers a call `-32602` (unknown tool) without reaching the handler. No
//! function sends a draft: how one would be sent (directly by the handler,
//! or as an approved proposal's execution with an idempotency key) depends
//! on the option P chooses.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::support::{
    Args, BearerCredential, JsonApi, check_idempotency_key, id_schema, instant_schema,
    is_object_id, limit_schema, list_output, object_schema, percent_encode, query, rfc3339_utc,
    text, text_schema, tool, write_output, write_tool_not_executed_here,
};
use crate::handler::{
    AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput,
};
use crate::http::{ApiBase, HttpConfigError, SaasHttpClient};
use crate::registry::ConnectorContext;

/// The name the binary serves this connector as.
pub const CONNECTOR: &str = "cms-social";

/// The WordPress.com REST API (WP REST API v2 per site) base.
pub const WORDPRESS_COM_API_BASE: &str = "https://public-api.wordpress.com/wp/v2/sites";
/// The Webflow Data API v2 base.
pub const WEBFLOW_API_BASE: &str = "https://api.webflow.com/v2";
/// The X API v2 base.
pub const X_API_BASE: &str = "https://api.x.com/2";
/// The LinkedIn versioned REST API base.
pub const LINKEDIN_API_BASE: &str = "https://api.linkedin.com/rest";

/// The credential variables.
pub const WORDPRESS_COM_CREDENTIAL_ENV: &str = "WORDPRESS_COM_ACCESS_TOKEN";
/// The Webflow site token variable.
pub const WEBFLOW_CREDENTIAL_ENV: &str = "WEBFLOW_API_TOKEN";
/// The X OAuth 2.0 user token variable.
pub const X_CREDENTIAL_ENV: &str = "X_ACCESS_TOKEN";
/// The LinkedIn OAuth 2.0 token variable.
pub const LINKEDIN_CREDENTIAL_ENV: &str = "LINKEDIN_ACCESS_TOKEN";

/// The LinkedIn API version every request names (`LinkedIn-Version`,
/// <https://learn.microsoft.com/en-us/linkedin/marketing/versioning>).
/// LinkedIn serves each monthly version for about a year, so this constant
/// is moved forward with the connector.
pub const LINKEDIN_VERSION: &str = "202610";

const LINKEDIN_HEADERS: &[(&str, &str)] = &[
    ("LinkedIn-Version", LINKEDIN_VERSION),
    ("X-Restli-Protocol-Version", "2.0.0"),
];

/// The read tier: served directly, in both modes.
pub const READ_TOOLS: &[&str] = &[
    "webflow.items.list",
    "x.posts.list",
    "linkedin.posts.list",
    "cms.preview.render",
];

/// The reads served like write tools: listed only in `write-gated` mode and
/// run only as an approved execution (module documentation). The WordPress.com
/// scheduled queue is `wordpress.posts.list` with `status: future`.
pub const APPROVED_READ_TOOLS: &[&str] = &["wordpress.posts.list"];

/// The write tools.
pub const WRITE_TOOLS: &[&str] = &[
    "wordpress.posts.publish",
    "webflow.items.publish",
    "x.posts.create",
    "linkedin.posts.create",
];

/// The staging-draft tools, in no tier and never listed or executed until
/// operator decision P settles their tier.
pub const STAGING_DRAFT_TOOLS: &[&str] =
    &["wordpress.posts.create_draft", "webflow.items.create_draft"];

/// The write tools a second identical request leaves as the first did.
pub const IDEMPOTENT_WRITE_TOOLS: &[&str] = &["webflow.items.publish"];

/// The channels `cms.preview.render` renders for, with their length limit
/// in characters (`None`: no limit the connector checks). X counts 280
/// (<https://developer.x.com/en/docs/counting-characters>; its weighting of
/// URLs and wide characters is not applied, so the count is a lower bound
/// there) and LinkedIn post commentary 3000.
pub const PREVIEW_CHANNELS: &[(&str, Option<usize>)] = &[
    ("wordpress", None),
    ("webflow", None),
    ("x", Some(280)),
    ("linkedin", Some(3000)),
];

const MAX_HTML: usize = 1_000_000;

/// The four providers' APIs.
#[derive(Clone, Debug)]
pub struct CmsSocialApis {
    /// WordPress.com.
    pub wordpress: JsonApi,
    /// Webflow.
    pub webflow: JsonApi,
    /// X.
    pub x: JsonApi,
    /// LinkedIn (with its version headers).
    pub linkedin: JsonApi,
}

impl CmsSocialApis {
    /// The APIs over four clients (bound to the production bases in
    /// production) with the credentials from the environment.
    pub fn new(
        wordpress: SaasHttpClient,
        webflow: SaasHttpClient,
        x: SaasHttpClient,
        linkedin: SaasHttpClient,
        credentials: [BearerCredential; 4],
    ) -> Self {
        let [wordpress_token, webflow_token, x_token, linkedin_token] = credentials;
        Self {
            wordpress: JsonApi::new("WordPress.com", wordpress, wordpress_token),
            webflow: JsonApi::new("Webflow", webflow, webflow_token),
            x: JsonApi::new("X", x, x_token),
            linkedin: JsonApi::new("LinkedIn", linkedin, linkedin_token)
                .with_headers(LINKEDIN_HEADERS),
        }
    }
}

/// The `cms-social` connector handler.
pub struct CmsSocialConnector {
    mode: AccessMode,
    apis: CmsSocialApis,
}

impl CmsSocialConnector {
    /// A handler over `apis`.
    pub fn new(mode: AccessMode, apis: CmsSocialApis) -> Self {
        Self { mode, apis }
    }
}

/// The registry constructor.
pub fn build(context: &ConnectorContext) -> Result<Arc<dyn ConnectorHandler>, HttpConfigError> {
    let client = |base: &'static str| -> Result<SaasHttpClient, HttpConfigError> {
        SaasHttpClient::new(ApiBase::production(base)?, &context.http)
    };
    Ok(Arc::new(CmsSocialConnector::new(
        context.mode,
        CmsSocialApis::new(
            client(WORDPRESS_COM_API_BASE)?,
            client(WEBFLOW_API_BASE)?,
            client(X_API_BASE)?,
            client(LINKEDIN_API_BASE)?,
            [
                BearerCredential::from_env(WORDPRESS_COM_CREDENTIAL_ENV),
                BearerCredential::from_env(WEBFLOW_CREDENTIAL_ENV),
                BearerCredential::from_env(X_CREDENTIAL_ENV),
                BearerCredential::from_env(LINKEDIN_CREDENTIAL_ENV),
            ],
        ),
    )))
}

fn site_schema() -> Value {
    json!({"type": "string", "maxLength": 253, "description": "The WordPress.com site: its id or domain (example.wordpress.com)."})
}

fn urn_schema() -> Value {
    json!({"type": "string", "pattern": URN_PATTERN, "description": "The author: urn:li:organization:<id> or urn:li:person:<id>."})
}

const URN_PATTERN: &str = "^urn:li:(organization|person):[A-Za-z0-9_-]{1,64}$";

/// The `wordpress.posts.publish` arguments: a new post or an existing draft.
fn wordpress_publish_schema() -> Value {
    object_schema(
        json!({
            "site": site_schema(),
            "title": text_schema(1000, "The post title."),
            "content": text_schema(MAX_HTML, "The post body (HTML)."),
            "excerpt": text_schema(10_000, "The excerpt."),
            "slug": {"type": "string", "pattern": "^[a-z0-9-]{1,200}$"},
            "post_id": {"type": "integer", "minimum": 1, "description": "Publish this existing draft instead of creating a post."},
            "publish_at": instant_schema("Schedule the post for this instant instead of publishing now."),
        }),
        &["site"],
    )
}

#[async_trait]
impl ConnectorHandler for CmsSocialConnector {
    fn connector(&self) -> &str {
        CONNECTOR
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let channels: Vec<&str> = PREVIEW_CHANNELS.iter().map(|(name, _)| *name).collect();
        let mut tools = vec![
            tool(
                "webflow.items.list",
                "A Webflow CMS collection's items, with draft, archive and last-published state.",
                object_schema(
                    json!({
                        "collection_id": id_schema("The collection."),
                        "limit": limit_schema(100, 100),
                        "offset": {"type": "integer", "minimum": 0, "default": 0},
                    }),
                    &["collection_id"],
                ),
            ),
            tool(
                "x.posts.list",
                "An X account's recent posts with engagement metrics (impressions, likes, reposts, replies, quotes, bookmarks).",
                object_schema(
                    json!({
                        "user_id": {"type": "string", "pattern": "^[0-9]{1,19}$"},
                        "max_results": {"type": "integer", "minimum": 5, "maximum": 100, "default": 10},
                        "pagination_token": {"type": "string", "pattern": "^[A-Za-z0-9_-]{1,128}$"},
                    }),
                    &["user_id"],
                ),
            ),
            tool(
                "linkedin.posts.list",
                "A LinkedIn organization's or member's posts.",
                object_schema(
                    json!({
                        "author": urn_schema(),
                        "count": limit_schema(100, 10),
                        "start": {"type": "integer", "minimum": 0, "default": 0},
                    }),
                    &["author"],
                ),
            ),
            tool(
                "cms.preview.render",
                "Render a post locally for review (no network): escaped HTML for a CMS, plain text with its length for a social channel. Save the result in the workspace.",
                object_schema(
                    json!({
                        "channel": {"type": "string", "enum": channels},
                        "title": text_schema(1000, "The title (CMS channels)."),
                        "body": text_schema(MAX_HTML, "The text; blank lines separate paragraphs."),
                    }),
                    &["channel", "body"],
                ),
            ),
        ];
        if self.mode == AccessMode::WriteGated {
            tools.extend([
                tool(
                    "wordpress.posts.list",
                    "A WordPress.com site's posts: published, scheduled (the queue, status future), drafts or pending review. Held for publication.approve: the result is in the approved proposal's execution receipt.",
                    object_schema(
                        json!({
                            "site": site_schema(),
                            "status": {"type": "string", "enum": ["publish", "future", "draft", "pending", "private"]},
                            "per_page": limit_schema(100, 20),
                            "page": {"type": "integer", "minimum": 1, "default": 1},
                        }),
                        &["site"],
                    ),
                ),
                tool(
                    "wordpress.posts.publish",
                    "Publish (or schedule) a post on a WordPress.com site, new or an existing draft. Write-gated: held for publication.approve.",
                    wordpress_publish_schema(),
                ),
                tool(
                    "webflow.items.publish",
                    "Publish Webflow CMS items to the live site. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "collection_id": id_schema("The collection."),
                            "item_ids": {"type": "array", "minItems": 1, "maxItems": 100, "uniqueItems": true, "items": {"type": "string", "pattern": "^[A-Za-z0-9_-]+$"}},
                        }),
                        &["collection_id", "item_ids"],
                    ),
                ),
                tool(
                    "x.posts.create",
                    "Post to X. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({
                            "text": text_schema(280, "The post text."),
                            "reply_to": {"type": "string", "pattern": "^[0-9]{1,19}$", "description": "Reply to this post."},
                        }),
                        &["text"],
                    ),
                ),
                tool(
                    "linkedin.posts.create",
                    "Publish a public LinkedIn post. Write-gated: held for publication.approve.",
                    object_schema(
                        json!({"author": urn_schema(), "commentary": text_schema(3000, "The post text.")}),
                        &["author", "commentary"],
                    ),
                ),
            ]);
        }
        tools
    }

    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
        let arguments = &call.arguments;
        match call.name.as_str() {
            // Run only as the approved execution of the process the executor
            // started, like a write; any other call sends nothing.
            "wordpress.posts.list" => match call.approved_execution {
                Some(_) => wordpress_posts(&self.apis.wordpress, arguments).await,
                None => Err(write_tool_not_executed_here("wordpress.posts.list")),
            },
            "webflow.items.list" => webflow_items(&self.apis.webflow, arguments).await,
            "x.posts.list" => x_posts(&self.apis.x, arguments).await,
            "linkedin.posts.list" => linkedin_posts(&self.apis.linkedin, arguments).await,
            "cms.preview.render" => render_preview(arguments),
            name if WRITE_TOOLS.contains(&name) => match call.approved_execution.as_deref() {
                Some(key) => write(&self.apis, name, arguments, key).await,
                None => Err(write_tool_not_executed_here(name)),
            },
            other => Err(ToolError::failed(format!(
                "the cms-social connector has no tool {other}"
            ))),
        }
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

/// A WordPress.com site: its numeric id or its domain (lowercase labels of
/// letters, digits and `-`). It is one path segment, so no `/`, `..` or
/// other character can reshape the path.
fn wordpress_site<'a>(args: &Args<'a>) -> Result<&'a str, ToolError> {
    let site = args.req_str("site")?;
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    let numeric = site.len() <= 20 && site.bytes().all(|b| b.is_ascii_digit()) && !site.is_empty();
    let domain = site.len() <= 253 && site.contains('.') && site.split('.').all(label);
    if !numeric && !domain {
        return Err(invalid(
            "`site` must be a WordPress.com site id or domain (lowercase)",
        ));
    }
    Ok(site)
}

/// A WordPress post (<https://developer.wordpress.org/rest-api/reference/posts/>).
fn wordpress_post(post: &Value, site: &str) -> Value {
    json!({
        "source": "wordpress_com",
        "kind": "post",
        "source_id": post.get("id").cloned().unwrap_or(Value::Null),
        "site": site,
        "status": text(post, "/status"),
        "title": text(post, "/title/rendered"),
        "slug": text(post, "/slug"),
        "link": text(post, "/link"),
        "published_at": gmt(post, "/date_gmt"),
        "modified_at": gmt(post, "/modified_gmt"),
    })
}

/// WordPress `*_gmt` fields are UTC without an offset
/// (`2026-11-02T09:00:00`): as RFC 3339 UTC.
fn gmt(post: &Value, pointer: &str) -> Value {
    match post.pointer(pointer).and_then(Value::as_str) {
        Some(text) if chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").is_ok() => {
            Value::String(format!("{text}Z"))
        }
        _ => Value::Null,
    }
}

/// `GET /wp/v2/sites/{site}/posts`.
async fn wordpress_posts(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["site", "status", "per_page", "page"])?;
    let site = wordpress_site(&args)?;
    let per_page = args.limit("per_page", 20, 100)?;
    let page = args.opt_u64("page", 1, 100_000)?.unwrap_or(1);
    let mut pairs = vec![
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(status) = args.opt_enum(
        "status",
        &["publish", "future", "draft", "pending", "private"],
    )? {
        pairs.push(("status", status.to_string()));
    }
    let body = api.get(&format!("/{site}/posts{}", query(&pairs))).await?;
    let posts = body.as_array().map_or(&[][..], Vec::as_slice);
    let records = posts.iter().map(|post| wordpress_post(post, site)).collect();
    let more = posts.len() as u32 == per_page;
    let page_info =
        json!({"has_more": more, "next_page": if more { json!(page + 1) } else { Value::Null }});
    Ok(list_output(CONNECTOR, "post", records, page_info))
}

/// `GET /v2/collections/{collection_id}/items`
/// (<https://developers.webflow.com/data/reference/cms/collection-items/staged-items/list-items>).
async fn webflow_items(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["collection_id", "limit", "offset"])?;
    let collection = args.req_id("collection_id")?;
    let limit = args.limit("limit", 100, 100)?;
    let offset = args.opt_u64("offset", 0, 10_000_000)?.unwrap_or(0);
    let pairs = [("limit", limit.to_string()), ("offset", offset.to_string())];
    let body = api.get(&format!("/collections/{collection}/items{}", query(&pairs))).await?;
    let items = super::support::array(&body, "items");
    let records = items
        .iter()
        .map(|item| {
            json!({
                "source": "webflow",
                "kind": "cms_item",
                "source_id": text(item, "/id"),
                "collection_id": collection,
                "name": text(item, "/fieldData/name"),
                "slug": text(item, "/fieldData/slug"),
                "draft": item.get("isDraft").cloned().unwrap_or(Value::Null),
                "archived": item.get("isArchived").cloned().unwrap_or(Value::Null),
                "last_published_at": text(item, "/lastPublished"),
                "updated_at": text(item, "/lastUpdated"),
            })
        })
        .collect();
    let total = body.pointer("/pagination/total").and_then(Value::as_u64);
    let seen = offset + items.len() as u64;
    let more = total.is_some_and(|total| seen < total);
    let page = json!({"has_more": more, "next_offset": if more { json!(seen) } else { Value::Null }, "total": total});
    Ok(list_output(CONNECTOR, "cms_item", records, page))
}

/// `GET /2/users/{id}/tweets`
/// (<https://docs.x.com/x-api/posts/get-posts-by-user-id>).
async fn x_posts(api: &JsonApi, arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["user_id", "max_results", "pagination_token"])?;
    let user = args.req_str("user_id")?;
    if user.is_empty() || user.len() > 19 || !user.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("`user_id` must be a numeric X user id"));
    }
    let max = args.opt_u64("max_results", 5, 100)?.unwrap_or(10);
    let mut pairs = vec![
        ("max_results", max.to_string()),
        ("tweet.fields", "created_at,public_metrics".to_string()),
    ];
    if let Some(token) = args.opt_id("pagination_token")? {
        pairs.push(("pagination_token", token.to_string()));
    }
    let body = api.get(&format!("/users/{user}/tweets{}", query(&pairs))).await?;
    let records = super::support::array(&body, "data")
        .iter()
        .map(|post| {
            let metric = |name: &str| {
                post.pointer(&format!("/public_metrics/{name}")).and_then(Value::as_u64)
            };
            json!({
                "source": "x",
                "kind": "social_post",
                "source_id": text(post, "/id"),
                "text": text(post, "/text"),
                "created_at": text(post, "/created_at"),
                "impressions": metric("impression_count"),
                "likes": metric("like_count"),
                "reposts": metric("retweet_count"),
                "replies": metric("reply_count"),
                "quotes": metric("quote_count"),
                "bookmarks": metric("bookmark_count"),
            })
        })
        .collect();
    let next = text(&body, "/meta/next_token");
    Ok(list_output(
        CONNECTOR,
        "social_post",
        records,
        json!({"has_more": !next.is_null(), "next_token": next}),
    ))
}

fn linkedin_author<'a>(args: &Args<'a>, key: &str) -> Result<&'a str, ToolError> {
    let urn = args.req_str(key)?;
    let id = urn
        .strip_prefix("urn:li:organization:")
        .or_else(|| urn.strip_prefix("urn:li:person:"));
    match id {
        Some(id) if id.len() <= 64 && is_object_id(id) => Ok(urn),
        _ => Err(invalid(format!(
            "`{key}` must be urn:li:organization:<id> or urn:li:person:<id>"
        ))),
    }
}

/// `GET /rest/posts?q=author&author={urn}`
/// (<https://learn.microsoft.com/en-us/linkedin/marketing/community-management/shares/posts-api>).
async fn linkedin_posts(
    api: &JsonApi,
    arguments: &Map<String, Value>,
) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["author", "count", "start"])?;
    let author = linkedin_author(&args, "author")?;
    let count = args.limit("count", 10, 100)?;
    let start = args.opt_u64("start", 0, 10_000_000)?.unwrap_or(0);
    // The URN is percent-encoded once, as Rest.li protocol 2.0 requires of
    // a URN in a query parameter.
    let path = format!(
        "/posts?q=author&author={}&count={count}&start={start}",
        percent_encode(author)
    );
    let body = api.get(&path).await?;
    let elements = super::support::array(&body, "elements");
    let records = elements
        .iter()
        .map(|post| {
            let millis = |pointer: &str| {
                post.pointer(pointer)
                    .and_then(Value::as_i64)
                    .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
                    .map_or(Value::Null, |at| {
                        Value::String(at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                    })
            };
            json!({
                "source": "linkedin",
                "kind": "social_post",
                "source_id": text(post, "/id"),
                "author": text(post, "/author"),
                "text": text(post, "/commentary"),
                "lifecycle_state": text(post, "/lifecycleState"),
                "visibility": text(post, "/visibility"),
                "created_at": millis("/createdAt"),
                "published_at": millis("/publishedAt"),
            })
        })
        .collect();
    let total = body.pointer("/paging/total").and_then(Value::as_u64);
    let seen = start + elements.len() as u64;
    let more = total.map_or(elements.len() as u32 == count, |total| seen < total);
    Ok(list_output(
        CONNECTOR,
        "social_post",
        records,
        json!({"has_more": more, "next_start": if more { json!(seen) } else { Value::Null }}),
    ))
}

/// `text` with `&`, `<`, `>`, `"` and `'` as HTML entities.
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// `cms.preview.render`: a local preview, no network. For a CMS channel the
/// title becomes an `<h1>` and each blank-line-separated paragraph a `<p>`
/// (lines inside a paragraph joined with `<br>`), everything HTML-escaped so
/// the preview shows the text exactly and runs nothing. For a social channel
/// the text is kept as is and its length in characters checked against the
/// channel's limit; a title is refused there (social posts have none).
pub fn render_preview(arguments: &Map<String, Value>) -> Result<ToolOutput, ToolError> {
    let args = Args::new(arguments, &["channel", "title", "body"])?;
    let names: Vec<&'static str> = PREVIEW_CHANNELS.iter().map(|(name, _)| *name).collect();
    let channel = args
        .opt_enum("channel", &names)?
        .ok_or_else(|| invalid(format!("`channel` is one of {}", names.join(", "))))?;
    let limit = PREVIEW_CHANNELS
        .iter()
        .find(|(name, _)| *name == channel)
        .and_then(|(_, limit)| *limit);
    let title = args.opt_text("title", 1000)?;
    let body = args.req_text("body", MAX_HTML)?;
    let record = match limit {
        Some(limit) => {
            if title.is_some() {
                return Err(invalid(format!("a {channel} post has no `title`")));
            }
            let characters = body.chars().count();
            json!({
                "kind": "preview",
                "channel": channel,
                "format": "text",
                "text": body,
                "characters": characters,
                "limit": limit,
                "within_limit": characters <= limit,
            })
        }
        None => {
            let mut html = String::new();
            if let Some(title) = title {
                html.push_str(&format!("<h1>{}</h1>\n", escape_html(title.trim())));
            }
            // `body` holds no carriage return (a control character the
            // argument check refuses), so paragraphs split on `\n\n`.
            for paragraph in body.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
                let lines: Vec<String> =
                    paragraph.lines().map(|line| escape_html(line.trim())).collect();
                html.push_str(&format!("<p>{}</p>\n", lines.join("<br>")));
            }
            json!({
                "kind": "preview",
                "channel": channel,
                "format": "html",
                "html": html,
                "characters": body.chars().count(),
                "limit": Value::Null,
                "within_limit": true,
            })
        }
    };
    Ok(ToolOutput::new(
        json!({"connector": CONNECTOR, "kind": "preview", "record": record}),
    ))
}

/// The WordPress post body of a create: title, content and the optional
/// excerpt and slug.
fn wordpress_body(args: &Args<'_>, status: &str) -> Result<Value, ToolError> {
    let mut body = json!({
        "title": args.req_text("title", 1000)?,
        "content": args.req_text("content", MAX_HTML)?,
        "status": status,
    });
    if let Some(excerpt) = args.opt_text("excerpt", 10_000)? {
        body["excerpt"] = Value::String(excerpt.to_string());
    }
    if let Some(slug) = args.opt_str("slug")? {
        if slug.is_empty()
            || slug.len() > 200
            || !slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(invalid("`slug` is lowercase letters, digits and `-`"));
        }
        body["slug"] = Value::String(slug.to_string());
    }
    Ok(body)
}

fn wordpress_written(answer: Value, site: &str, idempotency_key: &str) -> ToolOutput {
    write_output(
        CONNECTOR,
        "post",
        wordpress_post(&answer, site),
        answer,
        idempotency_key,
        false,
    )
}

/// `wordpress.posts.publish`: a new post (`title` and `content`) or an
/// existing draft (`post_id`, `POST /wp/v2/sites/{site}/posts/{id}`), with
/// `status: publish`, or `status: future` and `date_gmt` when `publish_at`
/// schedules it. Giving both `post_id` and the content is refused: what was
/// approved is one or the other.
pub async fn wordpress_publish(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(
        arguments,
        &[
            "site",
            "post_id",
            "title",
            "content",
            "excerpt",
            "slug",
            "publish_at",
        ],
    )?;
    let site = wordpress_site(&args)?;
    let scheduled = match args.opt_str("publish_at")? {
        Some(at) => Some(rfc3339_utc("publish_at", at)?),
        None => None,
    };
    let status = if scheduled.is_some() {
        "future"
    } else {
        "publish"
    };
    let post_id = args.opt_u64("post_id", 1, u64::MAX)?;
    let (path, mut body) = match post_id {
        Some(id) => {
            if ["title", "content", "excerpt", "slug"]
                .iter()
                .any(|key| arguments.contains_key(*key))
            {
                return Err(invalid(
                    "publish either an existing `post_id` or a new post's content, not both",
                ));
            }
            (format!("/{site}/posts/{id}"), json!({"status": status}))
        }
        None => (format!("/{site}/posts"), wordpress_body(&args, status)?),
    };
    if let Some(at) = scheduled {
        body["date_gmt"] = Value::String(at.trim_end_matches('Z').to_string());
    }
    let answer = api.send_json(Method::POST, &path, &body).await?;
    Ok(wordpress_written(answer, site, idempotency_key))
}

/// `webflow.items.publish`: `POST /v2/collections/{id}/items/publish`
/// (<https://developers.webflow.com/data/reference/cms/collection-items/staged-items/publish-item>).
pub async fn webflow_publish(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["collection_id", "item_ids"])?;
    let collection = args.req_id("collection_id")?;
    let ids = args
        .opt_strings("item_ids", 100)?
        .ok_or_else(|| invalid("`item_ids` is required"))?;
    for (index, id) in ids.iter().enumerate() {
        if !is_object_id(id) || ids[..index].contains(id) {
            return Err(invalid("`item_ids` are distinct Webflow item ids"));
        }
    }
    let answer = api
        .send_json(
            Method::POST,
            &format!("/collections/{collection}/items/publish"),
            &json!({"itemIds": ids}),
        )
        .await?;
    let record = json!({
        "source": "webflow",
        "kind": "cms_publication",
        "source_id": collection,
        "published_item_ids": answer.get("publishedItemIds").cloned().unwrap_or(Value::Null),
    });
    Ok(write_output(
        CONNECTOR,
        "cms_publication",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// `x.posts.create`: `POST /2/tweets`
/// (<https://docs.x.com/x-api/posts/create-post>).
pub async fn x_create_post(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["text", "reply_to"])?;
    let text_value = args.req_text("text", 280)?;
    let mut body = json!({"text": text_value});
    if let Some(reply) = args.opt_str("reply_to")? {
        if reply.is_empty() || reply.len() > 19 || !reply.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid("`reply_to` must be a numeric post id"));
        }
        body["reply"] = json!({"in_reply_to_tweet_id": reply});
    }
    let answer = api.send_json(Method::POST, "/tweets", &body).await?;
    let record = json!({"source": "x", "kind": "social_post", "source_id": text(&answer, "/data/id"), "text": text(&answer, "/data/text")});
    Ok(write_output(
        CONNECTOR,
        "social_post",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// `linkedin.posts.create`: `POST /rest/posts`, a public, published
/// main-feed post (<https://learn.microsoft.com/en-us/linkedin/marketing/community-management/shares/posts-api#create-a-text-only-post>).
/// LinkedIn answers `201` with an empty body and the post URN in the
/// `x-restli-id` header, which this client does not read, so the record's
/// `source_id` is `null`; the post is found by `linkedin.posts.list`.
pub async fn linkedin_create_post(
    api: &JsonApi,
    arguments: &Map<String, Value>,
    idempotency_key: &str,
) -> Result<ToolOutput, ToolError> {
    check_idempotency_key(idempotency_key)?;
    let args = Args::new(arguments, &["author", "commentary"])?;
    let author = linkedin_author(&args, "author")?;
    let body = json!({
        "author": author,
        "commentary": args.req_text("commentary", 3000)?,
        "visibility": "PUBLIC",
        "distribution": {"feedDistribution": "MAIN_FEED", "targetEntities": [], "thirdPartyDistributionChannels": []},
        "lifecycleState": "PUBLISHED",
        "isReshareDisabledByAuthor": false,
    });
    let answer = api.send_json(Method::POST, "/posts", &body).await?;
    let record = json!({"source": "linkedin", "kind": "social_post", "source_id": text(&answer, "/id"), "author": author});
    Ok(write_output(
        CONNECTOR,
        "social_post",
        record,
        answer,
        idempotency_key,
        false,
    ))
}

/// Run write tool `name` as an approved proposal's execution, under its
/// idempotency key `key` (the proposal id, [`crate::approved`]). Only
/// [`ConnectorHandler::call_tool`] calls this, and only for a call the server
/// marked as the approved execution.
async fn write(
    apis: &CmsSocialApis,
    name: &str,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    match name {
        "wordpress.posts.publish" => wordpress_publish(&apis.wordpress, arguments, key).await,
        "webflow.items.publish" => webflow_publish(&apis.webflow, arguments, key).await,
        "x.posts.create" => x_create_post(&apis.x, arguments, key).await,
        "linkedin.posts.create" => linkedin_create_post(&apis.linkedin, arguments, key).await,
        other => Err(write_tool_not_executed_here(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// A CMS preview escapes everything and keeps paragraphs and line
    /// breaks; a social preview counts characters against the channel limit
    /// and takes no title.
    #[test]
    fn previews_escape_html_and_check_channel_limits() {
        let html = render_preview(&args(json!({
            "channel": "wordpress",
            "title": "Q4 <launch> & \"more\"",
            "body": "First line\nsecond <script>alert(1)</script>\n\n\n\nSecond 'para'",
        })))
        .unwrap();
        assert_eq!(
            html.structured["record"]["html"],
            "<h1>Q4 &lt;launch&gt; &amp; &quot;more&quot;</h1>\n<p>First line<br>second \
             &lt;script&gt;alert(1)&lt;/script&gt;</p>\n<p>Second &#39;para&#39;</p>\n"
        );
        let post = render_preview(&args(json!({"channel": "x", "body": "é".repeat(281)}))).unwrap();
        assert_eq!(post.structured["record"]["characters"], 281);
        assert_eq!(post.structured["record"]["within_limit"], false);
        let fits = render_preview(&args(json!({"channel": "linkedin", "body": "Hello"}))).unwrap();
        assert_eq!(fits.structured["record"]["within_limit"], true);
        for bad in [
            json!({"channel": "x", "title": "t", "body": "b"}),
            json!({"channel": "ghost", "body": "b"}),
            json!({"channel": "x", "body": "  "}),
            json!({"channel": "x", "body": "b", "extra": 1}),
        ] {
            assert!(
                matches!(
                    render_preview(&args(bad.clone())),
                    Err(ToolError::InvalidArguments(_))
                ),
                "{bad}"
            );
        }
    }
}
