// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP client of Cursor's Cloud Agents API, v1
//! (<https://cursor.com/docs-static/cloud-agents-openapi.yaml>, read
//! 2026-12-17; `specs/3rd-Party-Agents/Cursor-Cloud.md`).
//!
//! Only the calls Agent Harbor makes are here: environments (list, get,
//! create, update, start a build) and agents (create, get, list, runs,
//! follow-ups). Every call:
//!
//! * authenticates with the dashboard API key as `Authorization: Bearer`
//!   (the spec's `bearerAuth`, equivalent to its Basic scheme);
//! * goes only to the validated base URL, follows no redirect (a redirect
//!   would carry the key to another host) and has a timeout;
//! * maps Cursor's error body (`{"error": {"code", "message"}}`, or the
//!   `401` form `{"code", "message"}`) onto a [`CursorError`] whose text
//!   never holds the key.

use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

/// Cursor's API host.
pub const DEFAULT_BASE_URL: &str = "https://api.cursor.com";
/// Overrides [`DEFAULT_BASE_URL`] (tests and a local relay): any `https`
/// URL, or `http` to `127.0.0.1` / `localhost` only.
pub const BASE_URL_ENV: &str = "AH_CURSOR_API_BASE_URL";
/// The dashboard API key (`cursor.com/dashboard` → API keys). The
/// `grok login` bearer is not one: the API answers it 401 (Cursor-Cloud.md,
/// 2026-12-15).
pub const API_KEY_ENV: &str = "CURSOR_API_KEY";
/// The `User-Agent` of every call.
pub const USER_AGENT: &str = concat!("agent-harbor-ah-cloud-sessions/", env!("CARGO_PKG_VERSION"));
/// Timeout of every call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How many list pages a walk follows before it stops.
pub const MAX_LIST_PAGES: usize = 20;
/// The longest text of a service answer an error repeats.
const MAX_ERROR_TEXT: usize = 300;

/// Why a Cursor call failed. Its text never holds the API key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CursorError {
    /// No API key is configured.
    #[error("no Cursor API key: set {API_KEY_ENV} to a key from the Cursor dashboard")]
    LoginMissing,
    /// The base URL override was refused.
    #[error("{BASE_URL_ENV} is refused: {reason}")]
    InvalidBaseUrl {
        /// Why.
        reason: String,
    },
    /// An id that cannot be one of Cursor's (refused before any call).
    #[error("{what} {id:?} is not a valid Cursor id")]
    InvalidId {
        /// What it should have been (`agent`, `run`, `environment`).
        what: &'static str,
        /// The id, cut to 80 characters.
        id: String,
    },
    /// Cursor answered an error status.
    #[error("Cursor answered {status} {api_code}: {message}")]
    Api {
        /// The HTTP status.
        status: u16,
        /// Cursor's own code (`agent_busy`, `environment_name_conflict`, …;
        /// `error` for the `401` form).
        api_code: String,
        /// Cursor's message, cut and with the key removed.
        message: String,
        /// The existing environment's id of an
        /// `environment_name_conflict`.
        environment_id: Option<String>,
    },
    /// The request did not complete (connection, timeout, TLS).
    #[error("Cursor could not be reached: {reason}")]
    Transport {
        /// Why.
        reason: String,
    },
    /// Cursor answered success with a body this client cannot read.
    #[error("Cursor's answer to {call} could not be read: {reason}")]
    Decode {
        /// The call.
        call: String,
        /// Why.
        reason: String,
    },
}

impl CursorError {
    /// The stable code `ah cloud` reports (and maps to an exit status).
    pub fn code(&self) -> &'static str {
        match self {
            Self::LoginMissing => "login_missing",
            Self::InvalidBaseUrl { .. } => "invalid_base_url",
            Self::InvalidId { .. } => "invalid_session_id",
            Self::Api {
                status, api_code, ..
            } => match (*status, api_code.as_str()) {
                (401, _) => "login_expired",
                (404, _) => "not_found",
                (409, "agent_archived") => "session_archived",
                (409, "agent_busy") => "agent_busy",
                (409, "environment_name_conflict") => "environment_name_conflict",
                (429, _) => "rate_limited",
                (400..=499, _) => "service_refused",
                _ => "service_error",
            },
            Self::Transport { .. } => "transport",
            Self::Decode { .. } => "invalid_response",
        }
    }

    /// Whether Cursor answered `status` with `api_code`.
    pub fn is_api(&self, status: u16, api_code: &str) -> bool {
        matches!(self, Self::Api { status: s, api_code: c, .. } if *s == status && c == api_code)
    }

    /// Whether Cursor answered 404.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Api { status: 404, .. })
    }
}

/// Checks that `url` is a base URL the client may send the key to: any
/// `https` URL with a host, or `http` only to `127.0.0.1` or `localhost`; no
/// credentials, query or fragment.
pub fn validate_base_url(url: &Url) -> Result<(), CursorError> {
    let refuse = |reason: &str| {
        Err(CursorError::InvalidBaseUrl {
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

/// The base URL: `value` (the [`BASE_URL_ENV`] override) when given and
/// valid, else [`DEFAULT_BASE_URL`].
pub fn base_url_from_override(value: Option<&str>) -> Result<Url, CursorError> {
    let text = value.map(str::trim).filter(|v| !v.is_empty()).unwrap_or(DEFAULT_BASE_URL);
    let url = Url::parse(text).map_err(|e| CursorError::InvalidBaseUrl {
        reason: format!("not a URL: {e}"),
    })?;
    validate_base_url(&url)?;
    Ok(url)
}

/// Whether `id` can be one of Cursor's ids (`bc-<uuid>`, `run-<uuid>`, an
/// environment uuid, a build id): 1 to 128 letters, digits, `-` and `_`.
/// Checked before an id becomes a path segment.
pub fn is_cursor_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn checked_id<'a>(what: &'static str, id: &'a str) -> Result<&'a str, CursorError> {
    if is_cursor_id(id) {
        Ok(id)
    } else {
        Err(CursorError::InvalidId {
            what,
            id: id.chars().take(80).collect(),
        })
    }
}

/// The API key. Its `Debug` never prints it.
#[derive(Clone)]
pub struct ApiKey(String);

impl ApiKey {
    /// The key `value`, when it is not blank.
    pub fn new(value: &str) -> Result<Self, CursorError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(CursorError::LoginMissing);
        }
        Ok(Self(value.to_owned()))
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

// ---------------------------------------------------------------------------
// The API's objects (only the fields Agent Harbor reads; unknown fields are
// ignored, so a new field never breaks a read).

/// An environment (`Environment` / `GetEnvironmentResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiEnvironment {
    /// Its uuid.
    pub id: String,
    /// Its display name (omitted when it has none).
    #[serde(default)]
    pub name: Option<String>,
    /// `personal` or `team`.
    #[serde(default)]
    pub owner: Option<String>,
    /// Its saved `environment.json`, as a JSON-encoded string (`get` only).
    #[serde(default)]
    pub environment_json: Option<String>,
}

/// An agent (`AgentSummary` / `Agent`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiAgent {
    /// `bc-<uuid>`.
    pub id: String,
    /// Its display name.
    #[serde(default)]
    pub name: Option<String>,
    /// `ACTIVE` or `ARCHIVED` (execution status lives on runs).
    #[serde(default)]
    pub status: String,
    /// Its page on cursor.com.
    #[serde(default)]
    pub url: Option<String>,
    /// RFC 3339.
    #[serde(default)]
    pub created_at: Option<String>,
    /// RFC 3339.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// The newest run.
    #[serde(default)]
    pub latest_run_id: Option<String>,
    /// Its repositories (empty for a named environment's agent).
    #[serde(default)]
    pub repos: Vec<ApiRepo>,
}

/// One repository of an agent (`RepoConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRepo {
    /// The repository URL.
    pub url: String,
    /// The branch or commit it started from.
    #[serde(default)]
    pub starting_ref: Option<String>,
}

/// One run of an agent (`Run`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRun {
    /// `run-<uuid>`.
    pub id: String,
    /// The agent.
    #[serde(default)]
    pub agent_id: String,
    /// `CREATING`, `RUNNING`, `WAITING_FOR_BACKGROUND_WORK`, `FINISHED`,
    /// `ERROR`, `CANCELLED` or `EXPIRED`.
    pub status: String,
    /// RFC 3339.
    #[serde(default)]
    pub created_at: Option<String>,
    /// RFC 3339.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// The final assistant reply, once the run ended.
    #[serde(default)]
    pub result: Option<String>,
    /// The agent's pushed branches and pull requests (per agent, not per
    /// run).
    #[serde(default)]
    pub git: Option<ApiRunGit>,
}

/// `RunGit`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApiRunGit {
    /// The branches the agent pushed.
    #[serde(default)]
    pub branches: Vec<ApiRunBranch>,
}

/// `RunGitBranch`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRunBranch {
    /// The repository, without its scheme (`github.com/org/repo`).
    pub repo_url: String,
    /// The branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// The pull request, when Cursor opened one.
    #[serde(default)]
    pub pr_url: Option<String>,
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    #[serde(default, rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Created {
    agent: ApiAgent,
    run: ApiRun,
}

#[derive(Deserialize)]
struct RunCreated {
    run: ApiRun,
}

#[derive(Deserialize)]
struct BuildStarted {
    id: String,
}

/// What a follow-up did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "delivery", rename_all = "kebab-case")]
pub enum FollowUp {
    /// A new run started.
    Run {
        /// Its id.
        run_id: String,
    },
    /// The running turn took the prompt (`steered`) or it becomes the next
    /// follow-up (`queued`).
    Steered {
        /// Cursor's `delivery`.
        outcome: String,
        /// The run that took it, when Cursor names one.
        run_id: Option<String>,
    },
}

/// One account's client of the Cursor API.
#[derive(Clone, Debug)]
pub struct CursorClient {
    http: reqwest::Client,
    base: Url,
    key: ApiKey,
}

impl CursorClient {
    /// A client sending `key` to `base`.
    pub fn new(base: Url, key: ApiKey) -> Result<Self, CursorError> {
        validate_base_url(&base)?;
        let mut builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(CALL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if base.scheme() == "http" {
            // A loopback base (tests, a local relay) never goes through a proxy.
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|e| CursorError::Transport {
            reason: e.to_string(),
        })?;
        Ok(Self { http, base, key })
    }

    /// The client of `get(API_KEY_ENV)` and `get(BASE_URL_ENV)`.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, CursorError> {
        let base = base_url_from_override(get(BASE_URL_ENV).as_deref())?;
        let key = ApiKey::new(&get(API_KEY_ENV).unwrap_or_default())?;
        Self::new(base, key)
    }

    /// The base URL.
    pub fn base_url(&self) -> &Url {
        &self.base
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        {
            // A base URL is never a cannot-be-a-base URL (validated https/http).
            if let Ok(mut path) = url.path_segments_mut() {
                path.pop_if_empty();
                for segment in segments {
                    path.push(segment);
                }
            }
        }
        url
    }

    /// Removes the key from `text` and cuts it to [`MAX_ERROR_TEXT`].
    fn scrub(&self, text: &str) -> String {
        let text = text.replace(&self.key.0, "<redacted>");
        let mut cut: String =
            text.chars().filter(|c| !c.is_control()).take(MAX_ERROR_TEXT).collect();
        if text.chars().count() > MAX_ERROR_TEXT {
            cut.push('…');
        }
        cut
    }

    async fn call(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<(StatusCode, String), CursorError> {
        let what = format!("{method} {}", url.path());
        let mut request = self.http.request(method, url).bearer_auth(&self.key.0);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| CursorError::Transport {
            reason: self.scrub(&format!("{what}: {}", e.without_url())),
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|e| CursorError::Transport {
            reason: self.scrub(&format!("{what}: {}", e.without_url())),
        })?;
        if status.is_success() {
            return Ok((status, text));
        }
        Err(self.api_error(status, &text))
    }

    fn api_error(&self, status: StatusCode, text: &str) -> CursorError {
        let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        // `{"error": {"code", "message", "environmentId"?}}`, or the 401
        // form `{"code", "message"}`.
        let inner = body.get("error").filter(|e| e.is_object()).unwrap_or(&body);
        let field = |name: &str| inner.get(name).and_then(Value::as_str).map(str::to_owned);
        let api_code = field("code").unwrap_or_else(|| "unknown".to_owned());
        let message = field("message").unwrap_or_else(|| {
            if text.trim().is_empty() {
                status.canonical_reason().unwrap_or("no message").to_owned()
            } else {
                text.to_owned()
            }
        });
        CursorError::Api {
            status: status.as_u16(),
            api_code: self.scrub(&api_code),
            message: self.scrub(&message),
            environment_id: field("environmentId").filter(|id| is_cursor_id(id)),
        }
    }

    async fn read<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<T, CursorError> {
        let call = format!("{method} {}", url.path());
        let (_, text) = self.call(method, url, body).await?;
        serde_json::from_str(&text).map_err(|e| CursorError::Decode {
            call,
            reason: e.to_string(),
        })
    }

    async fn walk<T: DeserializeOwned>(
        &self,
        mut url: Url,
        max_pages: usize,
    ) -> Result<(Vec<T>, bool), CursorError> {
        let mut items = Vec::new();
        let base_query: Vec<(String, String)> =
            url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        let mut cursor: Option<String> = None;
        for _ in 0..max_pages.max(1) {
            {
                let mut query = url.query_pairs_mut();
                query.clear();
                for (k, v) in &base_query {
                    query.append_pair(k, v);
                }
                if let Some(c) = &cursor {
                    query.append_pair("cursor", c);
                }
            }
            let page: Page<T> = self.read(Method::GET, url.clone(), None).await?;
            items.extend(page.items);
            match page.next_cursor.filter(|c| !c.is_empty()) {
                Some(next) => cursor = Some(next),
                None => return Ok((items, true)),
            }
        }
        Ok((items, false))
    }

    /// `GET /v1/me`: the key's own description (a cheap check that the key
    /// works).
    pub async fn me(&self) -> Result<Value, CursorError> {
        self.read(Method::GET, self.url(&["v1", "me"]), None).await
    }

    /// `GET /v1/environments`, every page up to [`MAX_LIST_PAGES`];
    /// `query` keeps only names containing it. The flag says whether the walk
    /// reached the end.
    pub async fn list_environments(
        &self,
        query: Option<&str>,
    ) -> Result<(Vec<ApiEnvironment>, bool), CursorError> {
        let mut url = self.url(&["v1", "environments"]);
        url.query_pairs_mut().append_pair("limit", "100");
        if let Some(q) = query {
            url.query_pairs_mut().append_pair("query", q);
        }
        self.walk(url, MAX_LIST_PAGES).await
    }

    /// `GET /v1/environments/{id}`.
    pub async fn get_environment(&self, id: &str) -> Result<ApiEnvironment, CursorError> {
        let id = checked_id("environment", id)?;
        self.read(Method::GET, self.url(&["v1", "environments", id]), None).await
    }

    /// `POST /v1/environments` with `environmentJson`.
    pub async fn create_environment(
        &self,
        owner: &str,
        name: &str,
        repos: &[String],
        environment_json: &str,
    ) -> Result<ApiEnvironment, CursorError> {
        let repos: Vec<Value> = repos.iter().map(|r| json!({ "url": r })).collect();
        let body = json!({
            "owner": owner,
            "name": name,
            "repos": repos,
            "environmentJson": environment_json,
        });
        self.read(Method::POST, self.url(&["v1", "environments"]), Some(&body)).await
    }

    /// `PATCH /v1/environments/{id}` replacing its `environmentJson`.
    pub async fn update_environment_json(
        &self,
        id: &str,
        environment_json: &str,
    ) -> Result<(), CursorError> {
        let id = checked_id("environment", id)?;
        let body = json!({ "environmentJson": environment_json });
        self.call(
            Method::PATCH,
            self.url(&["v1", "environments", id]),
            Some(&body),
        )
        .await?;
        Ok(())
    }

    /// `POST /v1/environments/{id}/builds` (`{}`: a non-draft build of every
    /// repository's default branch). Answers the build id.
    pub async fn start_build(&self, id: &str) -> Result<String, CursorError> {
        let id = checked_id("environment", id)?;
        let started: BuildStarted = self
            .read(
                Method::POST,
                self.url(&["v1", "environments", id, "builds"]),
                Some(&json!({})),
            )
            .await?;
        Ok(started.id)
    }

    /// `POST /v1/agents`: create an agent and its first run.
    pub async fn create_agent(&self, body: &Value) -> Result<(ApiAgent, ApiRun), CursorError> {
        let created: Created =
            self.read(Method::POST, self.url(&["v1", "agents"]), Some(body)).await?;
        Ok((created.agent, created.run))
    }

    /// `GET /v1/agents?limit=` (the newest page only).
    pub async fn list_agents(&self, limit: u32) -> Result<Vec<ApiAgent>, CursorError> {
        let mut url = self.url(&["v1", "agents"]);
        url.query_pairs_mut().append_pair("limit", &limit.clamp(1, 100).to_string());
        let page: Page<ApiAgent> = self.read(Method::GET, url, None).await?;
        Ok(page.items)
    }

    /// `GET /v1/agents/{id}`.
    pub async fn get_agent(&self, id: &str) -> Result<ApiAgent, CursorError> {
        let id = checked_id("agent", id)?;
        self.read(Method::GET, self.url(&["v1", "agents", id]), None).await
    }

    /// `GET /v1/agents/{id}/runs/{runId}`.
    pub async fn get_run(&self, agent: &str, run: &str) -> Result<ApiRun, CursorError> {
        let agent = checked_id("agent", agent)?;
        let run = checked_id("run", run)?;
        self.read(
            Method::GET,
            self.url(&["v1", "agents", agent, "runs", run]),
            None,
        )
        .await
    }

    /// `GET /v1/agents/{id}/runs`, newest first (one page of `limit`).
    pub async fn list_runs(&self, agent: &str, limit: u32) -> Result<Vec<ApiRun>, CursorError> {
        let agent = checked_id("agent", agent)?;
        let mut url = self.url(&["v1", "agents", agent, "runs"]);
        url.query_pairs_mut().append_pair("limit", &limit.clamp(1, 100).to_string());
        let page: Page<ApiRun> = self.read(Method::GET, url, None).await?;
        Ok(page.items)
    }

    /// `POST /v1/agents/{id}/runs`: a follow-up, or with `steer` a prompt
    /// into the running turn (`delivery: steer`).
    pub async fn create_run(
        &self,
        agent: &str,
        text: &str,
        steer: bool,
    ) -> Result<FollowUp, CursorError> {
        let agent = checked_id("agent", agent)?;
        let url = self.url(&["v1", "agents", agent, "runs"]);
        if steer {
            let body = json!({ "prompt": { "text": text }, "delivery": "steer" });
            let answer: Value = self.read(Method::POST, url, Some(&body)).await?;
            return Ok(FollowUp::Steered {
                outcome: answer
                    .get("delivery")
                    .and_then(Value::as_str)
                    .unwrap_or("queued")
                    .to_owned(),
                run_id: answer.get("runId").and_then(Value::as_str).map(str::to_owned),
            });
        }
        let body = json!({ "prompt": { "text": text } });
        let created: RunCreated = self.read(Method::POST, url, Some(&body)).await?;
        Ok(FollowUp::Run {
            run_id: created.run.id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_override_is_validated() {
        assert_eq!(
            base_url_from_override(None).unwrap().as_str(),
            "https://api.cursor.com/"
        );
        assert!(base_url_from_override(Some("http://127.0.0.1:9/")).is_ok());
        assert!(base_url_from_override(Some("http://localhost:9")).is_ok());
        for bad in [
            "http://api.cursor.com",
            "https://u:p@api.cursor.com",
            "https://api.cursor.com/?x=1",
            "ftp://api.cursor.com",
            "not a url",
        ] {
            let err = base_url_from_override(Some(bad)).unwrap_err();
            assert_eq!(err.code(), "invalid_base_url", "{bad}");
        }
    }

    #[test]
    fn ids_are_checked_before_they_become_path_segments() {
        assert!(is_cursor_id("bc-00000000-0000-0000-0000-000000000001"));
        assert!(is_cursor_id("run-00000000-0000-0000-0000-000000000001"));
        assert!(is_cursor_id("8f14e45f-ceea-4e6b-9c3a-1d2e3f4a5b6c"));
        for bad in ["", "../x", "a/b", "bc 1", "bc-?", &"a".repeat(129)] {
            assert!(!is_cursor_id(bad), "{bad}");
        }
    }

    #[test]
    fn error_codes_follow_the_status_and_cursors_code() {
        let api = |status, code: &str| CursorError::Api {
            status,
            api_code: code.to_owned(),
            message: String::new(),
            environment_id: None,
        };
        assert_eq!(api(401, "error").code(), "login_expired");
        assert_eq!(api(404, "agent_not_found").code(), "not_found");
        assert_eq!(api(409, "agent_archived").code(), "session_archived");
        assert_eq!(api(409, "agent_busy").code(), "agent_busy");
        assert_eq!(
            api(409, "environment_name_conflict").code(),
            "environment_name_conflict"
        );
        assert_eq!(api(429, "rate_limit_exceeded").code(), "rate_limited");
        assert_eq!(api(403, "plan_required").code(), "service_refused");
        assert_eq!(api(500, "internal_error").code(), "service_error");
        assert_eq!(CursorError::LoginMissing.code(), "login_missing");
    }

    #[test]
    fn the_key_is_never_in_debug_text() {
        let key = ApiKey::new("key_SECRET_123").unwrap();
        assert!(!format!("{key:?}").contains("SECRET"));
        assert_eq!(ApiKey::new("  ").unwrap_err(), CursorError::LoginMissing);
    }
}
