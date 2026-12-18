// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The async cloud-session client (spec § Request shapes read from the
//! 2.1.322 binary; § Access token; § Test fixtures for the base URL).
//!
//! Every call:
//!
//! * validates a session id against `^(?:session|cse)_[A-Za-z0-9_-]+$`
//!   before anything else, so an id is never interpolated unchecked into a
//!   path;
//! * checks the token's `expiresAt` before the request (`login_expired`, no
//!   refresh);
//! * sends exactly `Authorization: Bearer …`, `Content-Type:
//!   application/json`, `anthropic-version: 2023-06-01`,
//!   `anthropic-client-platform: cli` and a `User-Agent` (no
//!   `anthropic-beta`);
//! * does not follow redirects, so the bearer token goes only to the base
//!   URL's origin.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use url::Url;

use crate::api::{
    EventsPage, PostEventsAnswer, Session, SessionListPage, SortOrder, parse_session_answer,
};
use crate::error::{CloudError, truncate_message};
use crate::token::{CloudEnv, LoadedToken, TokenSource, now_ms};

/// The production API origin.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The `anthropic-version` header value.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// The `anthropic-client-platform` header value.
pub const CLIENT_PLATFORM: &str = "cli";
/// The `User-Agent` of every call.
pub const USER_AGENT: &str = concat!("agent-harbor-ah-claude-cloud/", env!("CARGO_PKG_VERSION"));
/// The `limit` of a session-list page, as the CLI sends it.
pub const LIST_PAGE_LIMIT: u32 = 100;
/// The CLI stops following `next_cursor` after this many list pages.
pub const DEFAULT_MAX_LIST_PAGES: usize = 10;
/// Timeout of a list or get call.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout of an events read or a post.
pub const EVENTS_TIMEOUT: Duration = Duration::from_secs(30);

/// Checks a session id against `^(?:session|cse)_[A-Za-z0-9_-]+$`.
pub fn validate_session_id(id: &str) -> Result<(), CloudError> {
    let rest = id.strip_prefix("session_").or_else(|| id.strip_prefix("cse_"));
    match rest {
        Some(rest)
            if !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            Ok(())
        }
        _ => Err(CloudError::InvalidSessionId {
            id: id.chars().take(80).collect(),
        }),
    }
}

/// Checks that `url` is a base URL the client sends a token to: any `https`
/// URL, or `http` only to `127.0.0.1` or `localhost`, so the override cannot
/// send a token in the clear to another host. A base URL carries no
/// credentials, query or fragment.
pub fn validate_base_url(url: &Url) -> Result<(), CloudError> {
    let refuse = |reason: &str| {
        Err(CloudError::InvalidBaseUrl {
            reason: reason.to_owned(),
        })
    };
    if !url.username().is_empty() || url.password().is_some() {
        return refuse("a base URL must not carry credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return refuse("a base URL must not carry a query or fragment");
    }
    match url.scheme() {
        "https" if url.host().is_some() => Ok(()),
        "http" => match url.host() {
            Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST => Ok(()),
            Some(url::Host::Domain("localhost")) => Ok(()),
            _ => refuse("plain http is accepted only for 127.0.0.1 or localhost"),
        },
        _ => refuse("the scheme must be https (or http to 127.0.0.1 / localhost)"),
    }
}

/// The base URL: `AH_CLAUDE_CLOUD_BASE_URL` when given (validated by
/// [`validate_base_url`]), else [`DEFAULT_BASE_URL`].
pub fn base_url_from_override(value: Option<&str>) -> Result<Url, CloudError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Url::parse(DEFAULT_BASE_URL).map_err(|e| CloudError::InvalidBaseUrl {
            reason: e.to_string(),
        });
    };
    let url = Url::parse(value).map_err(|e| CloudError::InvalidBaseUrl {
        reason: format!("not a URL: {e}"),
    })?;
    validate_base_url(&url)?;
    Ok(url)
}

/// The JSON payload of one user message (spec: `{"uuid", "session_id",
/// "type": "user", "parent_tool_use_id": null, "message": {"role": "user",
/// "content": <text>}}`).
pub fn user_message_payload(session_id: &str, text: &str, uuid: &uuid::Uuid) -> Value {
    json!({
        "uuid": uuid.to_string(),
        "session_id": session_id,
        "type": "user",
        "parent_tool_use_id": null,
        "message": {"role": "user", "content": text},
    })
}

/// The answer to a pending `can_use_tool` request.
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalAnswer {
    /// Run the tool with `input` (the request's own input, echoed as
    /// `updatedInput`).
    Allow { input: Value },
    /// Refuse it, telling the agent `message`.
    Deny { message: String },
}

/// The JSON payload of one approval answer (spec § Request shapes,
/// "Answering an approval"): `{"type": "control_response", "response":
/// {"subtype": "success", "request_id", "response": {"behavior", …}}}`.
pub fn control_response_payload(request_id: &str, answer: &ApprovalAnswer) -> Value {
    let behavior = match answer {
        ApprovalAnswer::Allow { input } => json!({"behavior": "allow", "updatedInput": input}),
        ApprovalAnswer::Deny { message } => json!({"behavior": "deny", "message": message}),
    };
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id, "response": behavior},
    })
}

/// Every session of a list walk, deduplicated by id, in first-seen order.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionList {
    pub sessions: Vec<Session>,
    /// `false` when the walk stopped at the page limit with a `next_cursor`
    /// still present.
    pub complete: bool,
}

/// The events of one [`CloudClient::events_walk`].
#[derive(Debug, Clone, PartialEq)]
pub struct EventsWalk {
    /// The events after the floor, ascending, each once.
    pub events: Vec<crate::api::Event>,
    /// Where a later walk of the same session starts: the `next_cursor` the
    /// walk's last page named, else the cursor that read that page (`None`
    /// when it was the first page and named none).
    pub resume_cursor: Option<String>,
}

/// The answer to a posted user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    /// The uuid the message was sent with.
    pub uuid: uuid::Uuid,
    /// The event's sequence number, when the server gives one.
    pub sequence_num: Option<u64>,
    /// `true` when the server already held this uuid.
    pub duplicate: bool,
}

/// The JSON payload asking the worker to stop its current turn: the
/// stream-json control protocol's `interrupt` request, `{"type":
/// "control_request", "request_id", "request": {"subtype": "interrupt"}}`
/// (the subtype the worker's `system/init` lists under `capabilities`). The
/// ACP adapter posts it on `session/cancel`; it is **not verified live**
/// (spec § Design: cloud sessions as an ACP agent, "Cancelling").
pub fn interrupt_payload(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {"subtype": "interrupt"},
    })
}

/// Which call an HTTP answer belongs to, for the status mapping.
#[derive(Clone, Copy)]
enum Call<'a> {
    List,
    SessionRead(&'a str),
    PostEvents(&'a str),
}

/// The answer of [`CloudClient::github_connection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubConnection {
    /// `is_authenticated` was `true`.
    pub is_authenticated: bool,
    /// `auth_source` (`oauth`, `cli_import`), when given.
    pub auth_source: Option<String>,
}

/// One cloud environment of an account (`GET /v1/environment_providers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudEnvironment {
    /// `environment_id` (`env_…`; a self-hosted runner pool has another prefix).
    pub id: String,
    /// `name` (`Default`, or what the account named it).
    pub name: String,
    /// `kind` (`anthropic_cloud`, `byoc`, `bridge`, …).
    pub kind: String,
}

/// The pages [`CloudClient::list_environments`] reads at most (Claude Code
/// 2.1.322's own limit, 10 pages of 100).
const ENVIRONMENT_PAGES: usize = 10;

/// The answer of [`CloudClient::repo_access`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoAccess {
    /// `status.app_installed` is `true`.
    AppInstalled,
    /// `status.app_installed` is not `true`.
    AppNotInstalled,
    /// `status` is null or absent: the install state is undetermined.
    Undetermined,
    /// 401 with `error.details {error_code: auth_required, type: github}`.
    GithubNotConnected,
    /// 404 with `error_code` `github_resource_not_found`.
    RepoNotFound,
    /// Any other answer: its status and message (a 403 policy block, …).
    Refused {
        /// The HTTP status.
        status: u16,
        /// The server's message, truncated, without the token.
        message: String,
    },
}

/// A repository owner or name the client puts in a path.
fn is_plain_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The cloud-session API client. Its `Debug` output names the base URL and
/// never the token.
pub struct CloudClient {
    http: reqwest::Client,
    base: Url,
    token: LoadedToken,
}

impl fmt::Debug for CloudClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudClient")
            .field("base", &self.base.as_str())
            .field("token", &"[redacted]")
            .field("expires_at_ms", &self.token.expires_at_ms)
            .finish()
    }
}

impl CloudClient {
    /// A client for the process: the token source resolved from
    /// `--claude-config-dir` and `env`, and the base URL from
    /// `AH_CLAUDE_CLOUD_BASE_URL` (`env.base_url`).
    pub fn from_env(cli_config_dir: Option<&Path>, env: &CloudEnv) -> Result<Self, CloudError> {
        let base = base_url_from_override(env.base_url.as_deref())?;
        let source = TokenSource::resolve(cli_config_dir, env)?;
        Self::new(base, &source)
    }

    /// A client for an explicit base URL (validated by [`validate_base_url`]).
    /// Reads the token now; an expired one fails with `login_expired` here,
    /// before any request.
    pub fn new(base_url: Url, source: &TokenSource) -> Result<Self, CloudError> {
        Self::with_token(base_url, source.load()?)
    }

    /// A client for an already loaded token.
    pub fn with_token(base_url: Url, token: LoadedToken) -> Result<Self, CloudError> {
        validate_base_url(&base_url)?;
        token.check_not_expired(now_ms())?;
        let mut builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none());
        if matches!(base_url.scheme(), "http") {
            // A loopback base (tests, a local relay) never goes through a proxy.
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(transport)?;
        Ok(Self {
            http,
            base: base_url,
            token,
        })
    }

    /// The base URL this client sends to.
    pub fn base_url(&self) -> &Url {
        &self.base
    }

    /// One page of `GET /v1/code/sessions?limit=100[&statuses=<s>…][&cursor=<c>]`.
    pub async fn list_sessions_page(
        &self,
        cursor: Option<&str>,
        statuses: &[&str],
    ) -> Result<SessionListPage, CloudError> {
        let mut url = self.endpoint(&[])?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("limit", &LIST_PAGE_LIMIT.to_string());
            for status in statuses {
                q.append_pair("statuses", status);
            }
            if let Some(cursor) = cursor {
                q.append_pair("cursor", cursor);
            }
        }
        let body = self.send(Method::GET, url, None, READ_TIMEOUT, Call::List).await?;
        decode(&body)
    }

    /// Follows `next_cursor` for at most `max_pages` pages
    /// ([`DEFAULT_MAX_LIST_PAGES`] is what the CLI uses), dropping an id
    /// already seen.
    pub async fn list_all_sessions(
        &self,
        statuses: &[&str],
        max_pages: usize,
    ) -> Result<SessionList, CloudError> {
        let mut seen = std::collections::HashSet::new();
        let mut sessions = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..max_pages {
            let page = self.list_sessions_page(cursor.as_deref(), statuses).await?;
            for session in page.data {
                if seen.insert(session.id.clone()) {
                    sessions.push(session);
                }
            }
            match non_empty(page.next_cursor) {
                Some(next) => cursor = Some(next),
                None => {
                    return Ok(SessionList {
                        sessions,
                        complete: true,
                    });
                }
            }
        }
        Ok(SessionList {
            sessions,
            complete: false,
        })
    }

    /// `GET /v1/code/sessions/{id}`, accepting the bare, `{"session": …}`
    /// and `{"response_shape": …}` answers.
    pub async fn get_session(&self, id: &str) -> Result<Session, CloudError> {
        validate_session_id(id)?;
        let url = self.endpoint(&[id])?;
        let body = self.send(Method::GET, url, None, READ_TIMEOUT, Call::SessionRead(id)).await?;
        let value = parse_json(&body)?;
        parse_session_answer(&value).map_err(malformed)
    }

    /// One page of `GET …/sessions/{id}/events?sort_order=…[&limit=n][&cursor=c]`.
    pub async fn events_page(
        &self,
        id: &str,
        order: SortOrder,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<EventsPage, CloudError> {
        validate_session_id(id)?;
        let mut url = self.endpoint(&[id, "events"])?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("sort_order", order.as_query());
            if let Some(limit) = limit {
                q.append_pair("limit", &limit.to_string());
            }
            if let Some(cursor) = cursor {
                q.append_pair("cursor", cursor);
            }
        }
        let body = self
            .send(
                Method::GET,
                url,
                None,
                EVENTS_TIMEOUT,
                Call::SessionRead(id),
            )
            .await?;
        decode(&body)
    }

    /// Every event after `after_seq` (all events when `None`), in ascending
    /// order, each once, skipping any event at or below the highest sequence
    /// already returned (or `after_seq`). An event without a `sequence_num`
    /// cannot be placed and is returned only by a walk from the start.
    ///
    /// The walk follows `next_cursor` and ends (spec § Request shapes,
    /// Events) at a page with no `next_cursor`, at a page with empty `data`
    /// whatever its cursor says, and at a page with no event beyond what was
    /// already seen (on a later page, the highest `sequence_num` the walk
    /// read; on the first page of a resumed walk, `after_seq`): the
    /// live `next_cursor` is the page's last `sequence_num`, so the end of a
    /// stream may answer an empty page with the same cursor again. Only a
    /// page that brought newer events and then names a cursor already used is
    /// an error (a looping listing).
    pub async fn events_since(
        &self,
        id: &str,
        after_seq: Option<u64>,
    ) -> Result<Vec<crate::api::Event>, CloudError> {
        Ok(self.events_walk(id, after_seq, None).await?.events)
    }

    /// [`Self::events_since`], starting at `start_cursor` (a
    /// [`EventsWalk::resume_cursor`] of an earlier walk of the same session)
    /// instead of the first page. A repeated poll (`ah cloud log --follow`)
    /// resumes this way, so each poll reads from where the last one ended
    /// rather than the whole stream again; a poll at the end of the stream
    /// returns no events and no error. The cursor stays opaque: it is only
    /// ever one the server named.
    pub async fn events_walk(
        &self,
        id: &str,
        after_seq: Option<u64>,
        start_cursor: Option<&str>,
    ) -> Result<EventsWalk, CloudError> {
        let mut floor = after_seq;
        let mut events = Vec::new();
        let mut cursor: Option<String> = start_cursor.map(str::to_owned);
        let mut used_cursors: std::collections::HashSet<String> = cursor.iter().cloned().collect();
        // The highest `sequence_num` on any page this walk read, whether or
        // not `after_seq` skipped it: a later page must go beyond it, so a
        // `--since` far into a long stream still walks to it.
        let mut highest_read: Option<u64> = None;
        let mut first_page = true;
        loop {
            let page = self.events_page(id, SortOrder::Asc, cursor.as_deref(), None).await?;
            let page_highest = page.data.iter().filter_map(|e| e.sequence_num).max();
            // A first page read from the start always counts; a resumed one
            // (a `--follow` poll) only when it goes beyond `after_seq`.
            let advanced = !page.data.is_empty()
                && if first_page {
                    start_cursor.is_none() || page_highest > after_seq
                } else {
                    page_highest > highest_read
                };
            highest_read = highest_read.max(page_highest);
            first_page = false;
            for event in page.data {
                match (event.sequence_num, floor) {
                    (Some(seq), Some(f)) if seq <= f => {}
                    (Some(seq), _) => {
                        floor = Some(seq);
                        events.push(event);
                    }
                    (None, _) if after_seq.is_none() && start_cursor.is_none() => {
                        events.push(event);
                    }
                    (None, _) => {}
                }
            }
            match non_empty(page.next_cursor) {
                Some(next) if advanced => {
                    if !used_cursors.insert(next.clone()) {
                        return Err(CloudError::Api {
                            status: 0,
                            message: "the events listing repeated a cursor".to_owned(),
                        });
                    }
                    cursor = Some(next);
                }
                // The end: no cursor, an empty page, or a page with nothing
                // beyond what this walk already read. The next walk starts at
                // the cursor this last page named, else at the one that read
                // it; a page read again gives back only what the sequence
                // floor skips.
                next => {
                    return Ok(EventsWalk {
                        events,
                        resume_cursor: next.or(cursor),
                    });
                }
            }
        }
    }

    /// `POST …/sessions/{id}/events` with one user message and a fresh v4
    /// uuid. A 403 is `device_bound_session`: the event is not signed.
    pub async fn post_user_message(&self, id: &str, text: &str) -> Result<SendOutcome, CloudError> {
        validate_session_id(id)?;
        let uuid = uuid::Uuid::new_v4();
        self.post_event(id, user_message_payload(id, text, &uuid), uuid).await
    }

    /// `POST …/sessions/{id}/events` with one `control_response` answering
    /// the `can_use_tool` request `request_id` (spec § Approvals: `ah cloud
    /// approve`). The shape follows the 2.1.322 binary; answering this way is
    /// not yet verified live. The returned `uuid` is a local id only: the
    /// payload carries none.
    pub async fn post_control_response(
        &self,
        id: &str,
        request_id: &str,
        answer: &ApprovalAnswer,
    ) -> Result<SendOutcome, CloudError> {
        validate_session_id(id)?;
        self.post_event(
            id,
            control_response_payload(request_id, answer),
            uuid::Uuid::new_v4(),
        )
        .await
    }

    /// `POST /v1/code/sessions/{id}/archive` with `{}` (read from the
    /// 2.1.322 binary; **not verified live**, so nothing calls it while
    /// [`crate::archive::ARCHIVE_ENDPOINT_VERIFIED`] is false).
    /// Posts an [`interrupt_payload`] (`session/cancel` of the ACP adapter).
    pub async fn post_interrupt(&self, id: &str) -> Result<SendOutcome, CloudError> {
        validate_session_id(id)?;
        let uuid = uuid::Uuid::new_v4();
        self.post_event(id, interrupt_payload(&format!("interrupt-{uuid}")), uuid).await
    }

    pub async fn archive_session(&self, id: &str) -> Result<(), CloudError> {
        validate_session_id(id)?;
        let url = self.endpoint(&[id, "archive"])?;
        self.send(
            Method::POST,
            url,
            Some(json!({})),
            EVENTS_TIMEOUT,
            Call::PostEvents(id),
        )
        .await?;
        Ok(())
    }

    /// `{"events": [{"payload": P}]}`, one event per post.
    async fn post_event(
        &self,
        id: &str,
        payload: Value,
        uuid: uuid::Uuid,
    ) -> Result<SendOutcome, CloudError> {
        let body = json!({"events": [{"payload": payload}]});
        let url = self.endpoint(&[id, "events"])?;
        let answer = self
            .send(
                Method::POST,
                url,
                Some(body),
                EVENTS_TIMEOUT,
                Call::PostEvents(id),
            )
            .await?;
        let answer: PostEventsAnswer = decode(&answer)?;
        let first = answer.results.into_iter().next().ok_or_else(|| CloudError::Api {
            status: 0,
            message: "the post answer has no results".to_owned(),
        })?;
        Ok(SendOutcome {
            uuid,
            sequence_num: first.sequence_num,
            duplicate: first.duplicate,
        })
    }

    /// `ah cloud send`: reads the session, refuses an archived one with
    /// `session_archived` before anything is posted, then posts the message.
    pub async fn send_user_message(&self, id: &str, text: &str) -> Result<SendOutcome, CloudError> {
        let session = self.get_session(id).await?;
        if session.status.as_deref() == Some("archived") {
            return Err(CloudError::SessionArchived {
                session_id: id.to_owned(),
            });
        }
        self.post_user_message(id, text).await
    }

    /// The account's cloud environments: `GET /v1/environment_providers?limit=100
    /// [&after_id=<last_id>]` with `x-organization-uuid`, page by page while
    /// `has_more` (Claude Code 2.1.322's `fetchEnvironments`, read from the
    /// binary on 2026-12-10). An entry without an id is skipped.
    pub async fn list_environments(&self, org: &str) -> Result<Vec<CloudEnvironment>, CloudError> {
        if !crate::login::is_organization_uuid(org) {
            return Err(CloudError::Api {
                status: 0,
                message: "the organization id is not one plain path segment".to_owned(),
            });
        }
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..ENVIRONMENT_PAGES {
            let mut url = self.base.clone();
            url.path_segments_mut()
                .map_err(|()| CloudError::InvalidBaseUrl {
                    reason: "the base URL cannot take a path".to_owned(),
                })?
                .pop_if_empty()
                .extend(["v1", "environment_providers"]);
            url.query_pairs_mut().append_pair("limit", "100");
            if let Some(after) = &after {
                url.query_pairs_mut().append_pair("after_id", after);
            }
            let (status, body) = self.get_org(url, org).await?;
            if status != 200 {
                return Err(CloudError::Api {
                    status,
                    message: self.server_message(&body),
                });
            }
            let value = parse_json(&body)?;
            let Some(Value::Array(items)) = value.get("environments") else {
                return Err(CloudError::Api {
                    status,
                    message: "the environments answer has no environments array".to_owned(),
                });
            };
            let text = |item: &Value, key: &str| {
                item.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
            };
            out.extend(items.iter().filter_map(|item| {
                let id = text(item, "environment_id");
                (!id.is_empty()).then(|| CloudEnvironment {
                    id,
                    name: text(item, "name"),
                    kind: text(item, "kind"),
                })
            }));
            let more = value.get("has_more").and_then(Value::as_bool) == Some(true);
            after = value.get("last_id").and_then(Value::as_str).map(str::to_owned);
            if !more || after.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// `GET /api/oauth/organizations/<org>/sync/github/auth`: whether the
    /// claude.ai account's GitHub connection is made (spec § `ah cloud
    /// preflight`, the `github` check; read from the 2.1.322 binary's
    /// `checkGithubTokenSynced`, not called live).
    pub async fn github_connection(&self, org: &str) -> Result<GithubConnection, CloudError> {
        let url = self.org_endpoint(org, &["sync", "github", "auth"])?;
        let (status, body) = self.get_org(url, org).await?;
        if status != 200 {
            return Err(CloudError::Api {
                status,
                message: self.server_message(&body),
            });
        }
        let value = parse_json(&body)?;
        Ok(GithubConnection {
            is_authenticated: value.get("is_authenticated").and_then(Value::as_bool) == Some(true),
            auth_source: value.get("auth_source").and_then(Value::as_str).map(str::to_owned),
        })
    }

    /// `GET /api/oauth/organizations/<org>/code/repos/<owner>/<name>`: whether
    /// the Claude GitHub app reaches the repository, the call `claude --cloud`
    /// makes before it creates a session (the 2.1.322 binary's
    /// `checkGithubAppInstalled`, not called live). A 4xx answer is a
    /// [`RepoAccess`] value, not an error, except a 401 that is not GitHub's.
    pub async fn repo_access(
        &self,
        org: &str,
        owner: &str,
        name: &str,
    ) -> Result<RepoAccess, CloudError> {
        for segment in [owner, name] {
            if !is_plain_segment(segment) {
                return Err(CloudError::Api {
                    status: 0,
                    message: format!("{segment:?} is not a repository owner or name"),
                });
            }
        }
        let url = self.org_endpoint(org, &["code", "repos", owner, name])?;
        let (status, body) = self.get_org(url, org).await?;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let code = value.pointer("/error/details/error_code").and_then(Value::as_str);
        let kind = value.pointer("/error/details/type").and_then(Value::as_str);
        Ok(match status {
            200 => match value.get("status") {
                Some(Value::Object(s)) => {
                    if s.get("app_installed").and_then(Value::as_bool) == Some(true) {
                        RepoAccess::AppInstalled
                    } else {
                        RepoAccess::AppNotInstalled
                    }
                }
                _ => RepoAccess::Undetermined,
            },
            401 if code == Some("auth_required") && kind == Some("github") => {
                RepoAccess::GithubNotConnected
            }
            401 => {
                return Err(CloudError::LoginExpired {
                    detail: "the API answered 401".to_owned(),
                });
            }
            404 if code == Some("github_resource_not_found") => RepoAccess::RepoNotFound,
            _ => RepoAccess::Refused {
                status,
                message: self.server_message(&body),
            },
        })
    }

    /// `GET /api/oauth/usage[?<query>]` with `anthropic-beta:
    /// oauth-2025-04-20` (spec § Design: banked resets; CLD-M10): the
    /// account's usage body, whose `cedar_ember` member holds its grants.
    /// Answers the body of a 200; a login without `user:profile` is refused
    /// before any request, as Claude Code refuses it (`no_profile_scope`).
    pub async fn oauth_usage(
        &self,
        read: crate::resets::UsageRead,
        scopes: &[String],
    ) -> Result<String, CloudError> {
        if !scopes.iter().any(|scope| scope == crate::resets::PROFILE_SCOPE) {
            return Err(CloudError::Api {
                status: 0,
                message: "no_profile_scope: the login lacks user:profile".to_owned(),
            });
        }
        self.token.check_not_expired(now_ms())?;
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| CloudError::InvalidBaseUrl {
                reason: "the base URL cannot take a path".to_owned(),
            })?
            .pop_if_empty()
            .extend(["api", "oauth", "usage"]);
        url.set_query(read.query());
        let response = self
            .http
            .get(url)
            .timeout(READ_TIMEOUT)
            .bearer_auth(self.token.token.expose_secret())
            .header(header::CONTENT_TYPE, "application/json")
            .header("anthropic-beta", crate::resets::OAUTH_BETA)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let text = response.text().await.map_err(transport)?;
        if status.is_success() {
            return Ok(text);
        }
        Err(self.status_error(status, &text, Call::List))
    }

    /// `POST /api/organizations/<org>/reset_rate_limits` (spec § Design:
    /// banked resets; CLD-M11): one send of a claim. Never retried here and
    /// never called except by the claim state machine, which persisted the
    /// request id first. A transport failure, a timeout, a 408, 429 or 5xx,
    /// or a 2xx that does not read is [`ClaimSend::Unknown`]: the reset may
    /// have been spent.
    ///
    /// [`ClaimSend::Unknown`]: crate::resets::ClaimSend::Unknown
    pub async fn reset_rate_limits(
        &self,
        request: &crate::resets::ResetClaimRequest,
    ) -> crate::resets::ClaimSend {
        use crate::resets::{ClaimAnswer, ClaimSend};
        if let Err(error) = self.token.check_not_expired(now_ms()) {
            // Not sent: nothing can have been spent.
            return ClaimSend::Refused {
                status: 0,
                message: error.to_string(),
            };
        }
        let mut url = self.base.clone();
        match url.path_segments_mut() {
            Ok(mut segments) => {
                segments.pop_if_empty().extend([
                    "api",
                    "organizations",
                    request.organization_uuid(),
                    "reset_rate_limits",
                ]);
            }
            Err(()) => {
                return ClaimSend::Refused {
                    status: 0,
                    message: "the base URL cannot take a path".to_owned(),
                };
            }
        }
        let sent = self
            .http
            .post(url)
            .timeout(Duration::from_millis(crate::resets::CLAIM_TIMEOUT_MS))
            .bearer_auth(self.token.token.expose_secret())
            .header(header::CONTENT_TYPE, "application/json")
            .header("anthropic-beta", crate::resets::OAUTH_BETA)
            .body(request.body().to_string())
            .send()
            .await;
        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                return ClaimSend::Unknown {
                    detail: self.scrub(&transport(error).to_string()),
                };
            }
        };
        let status = response.status().as_u16();
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) => {
                return ClaimSend::Unknown {
                    detail: self.scrub(&format!(
                        "HTTP {status}, the answer was lost: {}",
                        transport(error)
                    )),
                };
            }
        };
        match status {
            200..=299 => match ClaimAnswer::parse(&text) {
                Some(answer) => ClaimSend::Answered(answer),
                None => ClaimSend::Unknown {
                    detail: format!("HTTP {status}, an answer that does not read"),
                },
            },
            408 | 429 | 500..=599 => ClaimSend::Unknown {
                detail: format!("HTTP {status}: {}", self.server_message(&text)),
            },
            _ => ClaimSend::Refused {
                status,
                message: self.server_message(&text),
            },
        }
    }

    /// `text` with the token cut out.
    fn scrub(&self, text: &str) -> String {
        let secret = self.token.token.expose_secret();
        if secret.is_empty() {
            text.to_owned()
        } else {
            text.replace(secret, "[redacted]")
        }
    }

    /// `<base>/api/oauth/organizations/<org>/<segment>…`.
    fn org_endpoint(&self, org: &str, segments: &[&str]) -> Result<Url, CloudError> {
        if !crate::login::is_organization_uuid(org) {
            return Err(CloudError::Api {
                status: 0,
                message: "the organization id is not one plain path segment".to_owned(),
            });
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| CloudError::InvalidBaseUrl {
                reason: "the base URL cannot take a path".to_owned(),
            })?
            .pop_if_empty()
            .extend(["api", "oauth", "organizations", org])
            .extend(segments);
        Ok(url)
    }

    /// A `GET` with the organization header; answers the status and body of
    /// any HTTP answer.
    async fn get_org(&self, url: Url, org: &str) -> Result<(u16, String), CloudError> {
        self.token.check_not_expired(now_ms())?;
        let response = self
            .http
            .get(url)
            .timeout(READ_TIMEOUT)
            .bearer_auth(self.token.token.expose_secret())
            .header(header::CONTENT_TYPE, "application/json")
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("anthropic-client-platform", CLIENT_PLATFORM)
            .header("x-organization-uuid", org)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(transport)?;
        Ok((status, text))
    }

    /// `<base>/v1/code/sessions[/<segment>…]`. Segments are validated ids or
    /// literals, and `path_segments_mut` percent-encodes them anyway.
    fn endpoint(&self, segments: &[&str]) -> Result<Url, CloudError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| CloudError::InvalidBaseUrl {
                reason: "the base URL cannot take a path".to_owned(),
            })?
            .pop_if_empty()
            .extend(["v1", "code", "sessions"])
            .extend(segments);
        Ok(url)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
        timeout: Duration,
        call: Call<'_>,
    ) -> Result<String, CloudError> {
        // A long-lived client (`log --follow`) re-checks the expiry each call.
        self.token.check_not_expired(now_ms())?;
        let mut request = self
            .http
            .request(method, url)
            .timeout(timeout)
            .bearer_auth(self.token.token.expose_secret())
            .header(header::CONTENT_TYPE, "application/json")
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("anthropic-client-platform", CLIENT_PLATFORM);
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let response = request.send().await.map_err(transport)?;
        let status = response.status();
        let text = response.text().await.map_err(transport)?;
        if status.is_success() {
            return Ok(text);
        }
        Err(self.status_error(status, &text, call))
    }

    fn status_error(&self, status: StatusCode, body: &str, call: Call<'_>) -> CloudError {
        // Before the 401 rule: Claude may refuse an untrusted device with a
        // 401, and that is not an expired login.
        if !status.is_success() {
            if let Some(refusal) = crate::error::trusted_device_refusal(body) {
                return CloudError::TrustedDeviceRequired {
                    refusal: refusal.to_owned(),
                };
            }
        }
        match (status.as_u16(), call) {
            (401, _) => CloudError::LoginExpired {
                detail: "the API answered 401".to_owned(),
            },
            (404, Call::SessionRead(id) | Call::PostEvents(id)) => CloudError::NotFound {
                session_id: id.to_owned(),
            },
            (400, Call::SessionRead(id)) => CloudError::InvalidSessionId { id: id.to_owned() },
            (403, Call::PostEvents(id)) => CloudError::DeviceBoundSession {
                session_id: id.to_owned(),
            },
            (code, _) => CloudError::Api {
                status: code,
                message: self.server_message(body),
            },
        }
    }

    /// The server's `error.message` (or `message`, or the raw body), with the
    /// token cut out should the server echo it, truncated.
    fn server_message(&self, body: &str) -> String {
        let parsed: Option<Value> = serde_json::from_str(body).ok();
        let message = parsed
            .as_ref()
            .and_then(|v| {
                v.pointer("/error/message").or_else(|| v.get("message")).and_then(Value::as_str)
            })
            .unwrap_or(body);
        let secret = self.token.token.expose_secret();
        let cleaned = if secret.is_empty() {
            message.to_owned()
        } else {
            message.replace(secret, "[redacted]")
        };
        truncate_message(&cleaned)
    }
}

fn non_empty(cursor: Option<String>) -> Option<String> {
    cursor.filter(|c| !c.is_empty())
}

fn parse_json(body: &str) -> Result<Value, CloudError> {
    serde_json::from_str(body).map_err(malformed)
}

fn decode<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, CloudError> {
    serde_json::from_value(parse_json(body)?).map_err(malformed)
}

fn malformed(e: serde_json::Error) -> CloudError {
    CloudError::Api {
        status: 0,
        message: truncate_message(&format!("malformed answer: {e}")),
    }
}

fn transport(e: reqwest::Error) -> CloudError {
    use std::error::Error as _;
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        message.push_str(": ");
        message.push_str(&s.to_string());
        source = s.source();
    }
    CloudError::Transport {
        message: truncate_message(&message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_validated() {
        for ok in ["session_abc", "cse_A-b_9", "session_0", "session__"] {
            assert!(validate_session_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "session_",
            "cse_",
            "sess_abc",
            "session_a/b",
            "session_a?x=1",
            "session_a b",
            "session_é",
            "../session_a",
            "SESSION_abc",
            "session_a\n",
            "session_a%2F",
        ] {
            let err = validate_session_id(bad).unwrap_err();
            assert_eq!(err.code(), "invalid_session_id", "{bad:?}");
        }
    }

    #[test]
    fn base_url_override_is_validated() {
        assert_eq!(
            base_url_from_override(None).unwrap().as_str(),
            "https://api.anthropic.com/"
        );
        assert_eq!(
            base_url_from_override(Some("  ")).unwrap().as_str(),
            "https://api.anthropic.com/"
        );
        for ok in [
            "http://127.0.0.1:8080",
            "http://localhost:9/",
            "https://relay.example.invalid/prefix",
            "https://api.anthropic.com",
        ] {
            assert!(base_url_from_override(Some(ok)).is_ok(), "{ok}");
        }
        for bad in [
            "http://example.com",
            "http://127.0.0.2:80",
            "http://[::1]:80",
            "http://localhost.example.com",
            "http://0.0.0.0:1",
            "ftp://127.0.0.1",
            "file:///tmp/x",
            "https://user:pw@api.anthropic.com",
            "https://api.anthropic.com/?x=1",
            "not a url",
        ] {
            let err = base_url_from_override(Some(bad)).unwrap_err();
            assert_eq!(err.code(), "invalid_base_url", "{bad}");
        }
    }

    #[test]
    fn endpoints_keep_a_base_prefix() {
        let token = LoadedToken {
            token: crate::token::AccessToken::new("t"),
            expires_at_ms: None,
        };
        let client = CloudClient::with_token(
            Url::parse("https://relay.example.invalid/prefix/").unwrap(),
            token,
        )
        .unwrap();
        assert_eq!(
            client.endpoint(&["session_a", "events"]).unwrap().as_str(),
            "https://relay.example.invalid/prefix/v1/code/sessions/session_a/events"
        );
    }

    #[test]
    fn control_response_has_the_binary_shape() {
        let allow = ApprovalAnswer::Allow {
            input: json!({"command": "cargo test"}),
        };
        assert_eq!(
            control_response_payload("req_1", &allow),
            json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": "req_1",
                "response": {"behavior": "allow", "updatedInput": {"command": "cargo test"}}}})
        );
        let deny = ApprovalAnswer::Deny {
            message: "no".into(),
        };
        assert_eq!(
            control_response_payload("req_1", &deny)["response"]["response"],
            json!({"behavior": "deny", "message": "no"})
        );
    }

    #[test]
    fn user_payload_has_the_binary_shape() {
        let uuid = uuid::Uuid::new_v4();
        let p = user_message_payload("session_a", "hi", &uuid);
        assert_eq!(
            p,
            json!({
                "uuid": uuid.to_string(),
                "session_id": "session_a",
                "type": "user",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": "hi"},
            })
        );
    }
}
