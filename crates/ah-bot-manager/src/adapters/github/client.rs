// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub REST + GraphQL client (`GitHubApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  The M1 surface — 11 endpoints — is far
//! smaller than `octocrab`'s footprint, and each call is a single
//! HTTPS request (REST POST/GET or one GraphQL POST).  octocrab's
//! "configurable base URL" path is awkward to wire to a per-test
//! wiremock at the type level, and pulling it in for a milestone that
//! only needs `/repos/{o}/{r}/issues/{n}/comments` + GraphQL is
//! overkill.  M3 may revisit when GitHub Enterprise Server's
//! per-tenant base URL knob lands.
//!
//! ## OrgInstall conventions
//!
//! Each call takes an `&OrgInstall`.  This adapter reads:
//!
//! - `install.extra["access_token"]` — when populated, used directly
//!   as the per-call bearer token (skipping the install-token mint).
//!   Tests inject pre-minted tokens this way; production leaves it
//!   absent and lets the cache + JWT machinery mint on demand.
//! - `install.extra["installation_id"]` — numeric GitHub installation
//!   id (`u64` serialized as JSON number).  Required for the mint
//!   path when `access_token` is absent.
//! - `install.extra["app_id"]` — numeric GitHub App id (`u64`).
//!   Required for the JWT mint path.  Production loads this from
//!   server config + propagates per-install.
//! - `install.extra["app_pem"]` — PEM bytes of the App's private key,
//!   serialized as a JSON string.  Used by tests; production loads
//!   from disk at boot.
//!
//! ## Endpoints covered
//!
//! | Method                              | GitHub API URL                                              |
//! |-------------------------------------|-------------------------------------------------------------|
//! | `mint_installation_token`           | `POST /app/installations/{id}/access_tokens`                |
//! | `fetch_issue` / `fetch_pull_request`| `POST /graphql`                                             |
//! | `fetch_discussion`                  | `POST /graphql`                                             |
//! | `list_issue_comments`               | `GET  /repos/{o}/{r}/issues/{n}/comments`                   |
//! | `post_issue_comment`                | `POST /repos/{o}/{r}/issues/{n}/comments`                   |
//! | `post_pull_request_review_comment`  | `POST /repos/{o}/{r}/pulls/{n}/comments`                    |
//! | `post_discussion_comment`           | `POST /graphql` (mutation)                                  |
//! | `get_user`                          | `GET  /users/{login}`                                        |
//! | `get_repo_permission`               | `GET  /repos/{o}/{r}/collaborators/{login}/permission`      |
//! | `search_issues`                     | `GET  /search/issues?q={query}`                              |

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::auth::{
    APP_JWT_TTL, INSTALLATION_TOKEN_TTL, InstallationToken, InstallationTokenCache, mint_app_jwt,
};
use super::events::GitHubThreadKind;
use crate::conversational_channel::{
    AttentionCapability, BodyFormat, BoundedThread, ConversationUnit, ConversationalChannel,
    HeaderMap, InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution,
    OnboardingStrategy, OrgInstall, SecretSource, WebhookSignatureScheme,
};

/// The network identifier for this adapter.
pub const GITHUB_CHANNEL_TYPE: &str = "github";

/// Default GitHub REST + GraphQL base URL.  Tests override via
/// [`RealGitHubApiClient::with_base_url`].
pub const DEFAULT_GITHUB_BASE_URL: &str = "https://api.github.com";

/// Default truncation budget for a [`super::graphql::fetch_thread_query`]
/// response.  When the issue / PR has more than this many comments the
/// truncation policy in [`crate::adapters::github::graphql::apply_truncation`]
/// drops everything except the body, the most-recent N-1 comments, and
/// the triggering comment.
pub const DEFAULT_THREAD_BUDGET: usize = 50;

/// Stub OAuth authorize URL used by M1's `user_onboarding()` impl.
/// Replaced with the real Sign-in-with-GitHub URL in M2.
const GITHUB_OAUTH_AUTHORIZE_STUB: &str = "https://github.com/login/oauth/authorize";

/// Errors returned by the GitHub adapter.
#[derive(Debug, Clone, thiserror::Error)]
pub enum GitHubError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// GitHub returned a non-2xx response.
    #[error("GitHub API error: {status}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// `error.message` from the GitHub response (or "(no body)").
        message: String,
    },
    /// Local protocol violation (missing token, malformed install).
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<reqwest::Error> for GitHubError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// GitHub user record returned by `GET /users/{login}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubUser {
    /// Numeric GitHub user id (stable across renames).
    pub id: u64,
    /// Login handle.
    pub login: String,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `true` for `Bot` / `App` accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_type: Option<String>,
    /// Optional email (only when scopes allow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// Issue / PR row returned by `GET /search/issues`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubIssue {
    /// Numeric issue id.
    pub id: u64,
    /// Issue / PR number within its repo.
    pub number: u32,
    /// Issue title.
    pub title: String,
    /// Author login.
    pub author: String,
    /// State (`"open"` / `"closed"`).
    pub state: String,
}

/// Single comment returned by `GET /repos/{o}/{r}/issues/{n}/comments`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubComment {
    /// Numeric comment id.
    pub id: u64,
    /// Author login.
    pub author: String,
    /// Body (GFM).
    pub body: String,
    /// Unix-seconds timestamp.
    pub created_at: i64,
}

/// Recorded `post_issue_comment` call (used by the mock outbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostIssueCommentCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Repo owner.
    pub owner: String,
    /// Repo name.
    pub repo: String,
    /// Issue / PR number.
    pub issue: u32,
    /// Body text.
    pub body: String,
}

/// Recorded `post_pull_request_review_comment` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostPrReviewCommentCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Repo owner.
    pub owner: String,
    /// Repo name.
    pub repo: String,
    /// PR number.
    pub pr: u32,
    /// Body text.
    pub body: String,
    /// Commit sha the comment anchors to.
    pub commit_sha: String,
    /// File path the comment anchors to.
    pub file_path: String,
    /// Line within the file.
    pub line: u32,
}

/// Recorded `post_discussion_comment` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostDiscussionCommentCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Discussion GraphQL node id.
    pub discussion_id: String,
    /// Body text.
    pub body: String,
}

/// GitHub-Channel M2: installation account metadata returned by
/// `GET /app/installations/{id}`.  Carries the fields the install-callback
/// flow stores in `chat_org_installs.install_metadata`: the account login
/// (used as `platform_org_id`), the account type (User vs Organization),
/// and the repository-selection mode.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubInstallationMetadata {
    /// Installation id (`installation.id`).
    pub installation_id: u64,
    /// Account login (`installation.account.login`).
    pub account_login: String,
    /// Account numeric id (`installation.account.id`).
    pub account_id: u64,
    /// Account type (`"User"` or `"Organization"`).
    pub account_type: String,
    /// Repository selection (`"all"` or `"selected"`).
    pub repository_selection: String,
}

/// GitHub-Channel M2: one repository visible to an installation, as
/// returned by `GET /installation/repositories`.  Cached into the
/// install's metadata JSON so the dispatcher can answer "is this repo
/// in this install's allowlist?" without re-hitting the GitHub API.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubInstallationRepo {
    /// Numeric repository id (durable, never changes on rename).
    pub id: u64,
    /// Display-friendly short name.
    pub name: String,
    /// Display-friendly `owner/name` path.
    pub full_name: String,
}

/// The 11-endpoint GitHub REST + GraphQL surface needed by AH's
/// dispatcher and onboarding flow.  All methods take `&OrgInstall` so
/// the per-install access token + base URL travel together.
#[async_trait]
#[allow(clippy::too_many_arguments)]
pub trait GitHubApiClient: Send + Sync {
    /// Fetch an issue thread (issue body + all comments, paginated).
    /// Returns a [`BoundedThread`] populated with the body, comments,
    /// and per-platform metadata.
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError>;

    /// Fetch a pull-request thread (body + review comments + issue
    /// comments + reviews).  Returns a [`BoundedThread`].
    async fn fetch_pull_request(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError>;

    /// Fetch a discussion thread (GraphQL-only — no REST endpoint).
    async fn fetch_discussion(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError>;

    /// Paginated comment listing for an issue (used when fetch_issue's
    /// GraphQL hit a comment-count limit).
    async fn list_issue_comments(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        page: u32,
    ) -> Result<Vec<GitHubComment>, GitHubError>;

    /// Post a comment on an issue (also used by PRs to add a "review
    /// summary" comment).  Returns the new comment's numeric id.
    async fn post_issue_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        body: &str,
    ) -> Result<u64, GitHubError>;

    /// Post a PR review comment on a specific file + line.  Distinct
    /// from issue comments at the API level.  Returns the new
    /// comment's numeric id.
    async fn post_pull_request_review_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        pr: u32,
        body: &str,
        commit_sha: &str,
        file_path: &str,
        line: u32,
    ) -> Result<u64, GitHubError>;

    /// Post a discussion comment via GraphQL.  Returns the new comment's
    /// GraphQL node id.
    async fn post_discussion_comment(
        &self,
        install: &OrgInstall,
        discussion_id: &str,
        body: &str,
    ) -> Result<String, GitHubError>;

    /// Look up a GitHub user record by login.
    async fn get_user(&self, install: &OrgInstall, login: &str) -> Result<GitHubUser, GitHubError>;

    /// Look up a user's permission on a repo (admin/maintain/write/triage/read).
    async fn get_repo_permission(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        user: &str,
    ) -> Result<String, GitHubError>;

    /// Mint a fresh installation access token (1-hour TTL).  Tests
    /// override via wiremock; production calls api.github.com directly.
    async fn mint_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
    ) -> Result<InstallationToken, GitHubError>;

    /// Search issues (used by the agent's chat_search_messages tool).
    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitHubIssue>, GitHubError>;

    /// GitHub-Channel M2: fetch installation metadata via
    /// `GET /app/installations/{installation_id}`.  Called by the
    /// install-callback handler with an App-JWT (not an install token);
    /// returns the account login / type and repository-selection mode.
    /// `app_jwt` is the bearer token (a fresh App-JWT minted from the
    /// app PEM).
    async fn get_installation(
        &self,
        app_jwt: &str,
        installation_id: u64,
    ) -> Result<GitHubInstallationMetadata, GitHubError>;

    /// GitHub-Channel M2: list every repository this installation can
    /// access via `GET /installation/repositories`.  Called by the
    /// install-callback handler with the freshly-minted installation
    /// token; the result is cached into `install_metadata.repos`.
    /// `install_token` is the bearer token (the installation's access
    /// token returned by [`Self::mint_installation_token`]).
    async fn list_installation_repositories(
        &self,
        install_token: &str,
    ) -> Result<Vec<GitHubInstallationRepo>, GitHubError>;

    /// GitHub-Channel M2: fetch a repository's full record via
    /// `GET /repos/{owner}/{repo}`.  Returns the numeric id and the
    /// display path.  Used by the CLI's `projects bind` flow to
    /// translate a user-typed `owner/repo` into a numeric id before
    /// minting a project-bind token.
    async fn get_repo(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
    ) -> Result<GitHubInstallationRepo, GitHubError>;

    /// Downcast support, mirroring the Telegram + Slack adapter pattern.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`GitHubApiClient`] that talks to `https://api.github.com`.
#[derive(Debug, Clone)]
pub struct RealGitHubApiClient {
    base_url: String,
    client: reqwest::Client,
    token_cache: Arc<InstallationTokenCache>,
    user_agent: String,
}

impl Default for RealGitHubApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealGitHubApiClient {
    /// Construct a new client against the canonical GitHub base URL.
    pub fn new() -> Self {
        Self {
            base_url: DEFAULT_GITHUB_BASE_URL.to_string(),
            client: reqwest::Client::new(),
            token_cache: Arc::new(InstallationTokenCache::new()),
            user_agent: "agent-harbor-github-adapter/1".to_string(),
        }
    }

    /// Override the base URL (used by tests pointing at a wiremock).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Override the User-Agent string sent on every request.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Share a per-process [`InstallationTokenCache`] across multiple
    /// clients.  Production wiring uses
    /// [`super::auth::global_installation_token_cache`].
    pub fn with_token_cache(mut self, cache: Arc<InstallationTokenCache>) -> Self {
        self.token_cache = cache;
        self
    }

    /// Public read access to the token cache; used by tests to assert
    /// that a second call within TTL did NOT round-trip to the network.
    pub fn token_cache(&self) -> Arc<InstallationTokenCache> {
        self.token_cache.clone()
    }

    fn endpoint(&self, path: &str) -> String {
        if path.starts_with("http") {
            return path.to_string();
        }
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }

    /// Resolve the per-call bearer token: prefer an explicit
    /// `install.extra["access_token"]` (the M1 test injection path),
    /// then a cached installation token, then mint a fresh one via
    /// the App JWT.
    async fn resolve_install_token(&self, install: &OrgInstall) -> Result<String, GitHubError> {
        if let Some(tok) = install.extra.get("access_token").and_then(|v| v.as_str()) {
            if !tok.is_empty() {
                return Ok(tok.to_string());
            }
        }

        let app_id = install
            .extra
            .get("app_id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| GitHubError::Invalid("install missing app_id".to_string()))?;
        let installation_id =
            install.extra.get("installation_id").and_then(|v| v.as_u64()).ok_or_else(|| {
                GitHubError::Invalid("install missing installation_id".to_string())
            })?;

        let now = Utc::now().timestamp();
        if let Some(cached) = self.token_cache.get_fresh(app_id, installation_id, now) {
            return Ok(cached.token);
        }

        let pem = install
            .extra
            .get("app_pem")
            .and_then(|v| v.as_str())
            .ok_or_else(|| GitHubError::Invalid("install missing app_pem".to_string()))?;
        let jwt = mint_app_jwt(app_id, pem.as_bytes())?;
        let token = self.mint_installation_token(&jwt, installation_id).await?;
        self.token_cache.put(app_id, installation_id, token.clone());
        Ok(token.token)
    }

    async fn handle_response(&self, resp: reqwest::Response) -> Result<Value, GitHubError> {
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let message: String = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(String::from))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| GitHubError::Http(format!("non-JSON GitHub response: {e}")))
    }
}

#[async_trait]
impl GitHubApiClient for RealGitHubApiClient {
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let body = super::graphql::build_issue_or_pull_request_query(owner, repo, number);
        let resp = self
            .client
            .post(self.endpoint("/graphql"))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&body)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        super::graphql::parse_thread_response(
            &value,
            GitHubThreadKind::Issue,
            None,
            DEFAULT_THREAD_BUDGET,
        )
    }

    async fn fetch_pull_request(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let body = super::graphql::build_issue_or_pull_request_query(owner, repo, number);
        let resp = self
            .client
            .post(self.endpoint("/graphql"))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&body)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        super::graphql::parse_thread_response(
            &value,
            GitHubThreadKind::PullRequest,
            None,
            DEFAULT_THREAD_BUDGET,
        )
    }

    async fn fetch_discussion(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let body = super::graphql::build_discussion_query(owner, repo, number);
        let resp = self
            .client
            .post(self.endpoint("/graphql"))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&body)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        super::graphql::parse_thread_response(
            &value,
            GitHubThreadKind::Discussion,
            None,
            DEFAULT_THREAD_BUDGET,
        )
    }

    async fn list_issue_comments(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        page: u32,
    ) -> Result<Vec<GitHubComment>, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!(
            "/repos/{owner}/{repo}/issues/{issue}/comments?page={page}&per_page=100",
        ));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let arr = value
            .as_array()
            .ok_or_else(|| GitHubError::Http("list_issue_comments: expected array".into()))?;
        Ok(arr.iter().map(parse_rest_comment).collect())
    }

    async fn post_issue_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        body: &str,
    ) -> Result<u64, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!("/repos/{owner}/{repo}/issues/{issue}/comments"));
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&serde_json::json!({ "body": body }))
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("id").and_then(Value::as_u64).unwrap_or(0))
    }

    async fn post_pull_request_review_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        pr: u32,
        body: &str,
        commit_sha: &str,
        file_path: &str,
        line: u32,
    ) -> Result<u64, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!("/repos/{owner}/{repo}/pulls/{pr}/comments"));
        let payload = serde_json::json!({
            "body": body,
            "commit_id": commit_sha,
            "path": file_path,
            "line": line,
            "side": "RIGHT",
        });
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&payload)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("id").and_then(Value::as_u64).unwrap_or(0))
    }

    async fn post_discussion_comment(
        &self,
        install: &OrgInstall,
        discussion_id: &str,
        body: &str,
    ) -> Result<String, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let mutation = format!(
            "mutation {{ addDiscussionComment(input: {{ discussionId: \"{discussion_id}\", body: {body_json} }}) {{ comment {{ id }} }} }}",
            body_json = serde_json::to_string(body).unwrap_or_else(|_| "\"\"".to_string()),
        );
        let resp = self
            .client
            .post(self.endpoint("/graphql"))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .json(&serde_json::json!({ "query": mutation }))
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let id = value
            .pointer("/data/addDiscussionComment/comment/id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GitHubError::Http("post_discussion_comment: missing comment.id".into())
            })?;
        Ok(id.to_string())
    }

    async fn get_user(&self, install: &OrgInstall, login: &str) -> Result<GitHubUser, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!("/users/{login}"));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitHubUser {
            id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
            login: value.get("login").and_then(Value::as_str).unwrap_or(login).to_string(),
            name: value.get("name").and_then(Value::as_str).map(String::from),
            user_type: value.get("type").and_then(Value::as_str).map(String::from),
            email: value.get("email").and_then(Value::as_str).map(String::from),
        })
    }

    async fn get_repo_permission(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        user: &str,
    ) -> Result<String, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!(
            "/repos/{owner}/{repo}/collaborators/{user}/permission"
        ));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("permission").and_then(Value::as_str).unwrap_or("none").to_string())
    }

    async fn mint_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
    ) -> Result<InstallationToken, GitHubError> {
        let url = self.endpoint(&format!(
            "/app/installations/{installation_id}/access_tokens"
        ));
        let resp = self
            .client
            .post(url)
            .bearer_auth(app_jwt)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let token = value
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GitHubError::Http("mint_installation_token: missing `token` in response".into())
            })?
            .to_string();
        let expires_at = match value.get("expires_at").and_then(Value::as_str) {
            Some(s) => {
                chrono::DateTime::parse_from_rfc3339(s).map(|dt| dt.timestamp()).unwrap_or_else(
                    |_| Utc::now().timestamp() + INSTALLATION_TOKEN_TTL.as_secs() as i64,
                )
            }
            None => Utc::now().timestamp() + INSTALLATION_TOKEN_TTL.as_secs() as i64,
        };
        Ok(InstallationToken { token, expires_at })
    }

    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitHubIssue>, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint("/search/issues");
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .query(&[("q", query)])
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let items = value.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(items
            .into_iter()
            .map(|v| GitHubIssue {
                id: v.get("id").and_then(Value::as_u64).unwrap_or(0),
                number: v.get("number").and_then(Value::as_u64).unwrap_or(0) as u32,
                title: v.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                author: v.pointer("/user/login").and_then(Value::as_str).unwrap_or("").to_string(),
                state: v.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
            })
            .collect())
    }

    async fn get_installation(
        &self,
        app_jwt: &str,
        installation_id: u64,
    ) -> Result<GitHubInstallationMetadata, GitHubError> {
        let url = self.endpoint(&format!("/app/installations/{installation_id}"));
        let resp = self
            .client
            .get(url)
            .bearer_auth(app_jwt)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitHubInstallationMetadata {
            installation_id: value.get("id").and_then(Value::as_u64).unwrap_or(installation_id),
            account_login: value
                .pointer("/account/login")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            account_id: value.pointer("/account/id").and_then(Value::as_u64).unwrap_or(0),
            account_type: value
                .pointer("/account/type")
                .and_then(Value::as_str)
                .unwrap_or("Organization")
                .to_string(),
            repository_selection: value
                .get("repository_selection")
                .and_then(Value::as_str)
                .unwrap_or("all")
                .to_string(),
        })
    }

    async fn list_installation_repositories(
        &self,
        install_token: &str,
    ) -> Result<Vec<GitHubInstallationRepo>, GitHubError> {
        let url = self.endpoint("/installation/repositories?per_page=100");
        let resp = self
            .client
            .get(url)
            .bearer_auth(install_token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let items =
            value.get("repositories").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(items.into_iter().map(parse_repo_value).collect())
    }

    async fn get_repo(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
    ) -> Result<GitHubInstallationRepo, GitHubError> {
        let token = self.resolve_install_token(install).await?;
        let url = self.endpoint(&format!("/repos/{owner}/{repo}"));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(parse_repo_value(value))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn parse_repo_value(value: Value) -> GitHubInstallationRepo {
    GitHubInstallationRepo {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        name: value.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        full_name: value.get("full_name").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

fn parse_rest_comment(value: &Value) -> GitHubComment {
    GitHubComment {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        author: value.pointer("/user/login").and_then(Value::as_str).unwrap_or("").to_string(),
        body: value.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        created_at: value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp())
            .unwrap_or(0),
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`GitHubApiClient`] for tests.
///
/// State is `Arc<Mutex<…>>` and the wrapper is cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct MockGitHubApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    threads: Mutex<std::collections::HashMap<String, BoundedThread>>,
    /// Per-issue paginated comments seeded for `list_issue_comments`.
    issue_comments: Mutex<std::collections::HashMap<String, Vec<GitHubComment>>>,
    users: Mutex<std::collections::HashMap<String, GitHubUser>>,
    permissions: Mutex<std::collections::HashMap<String, String>>,
    search_results: Mutex<std::collections::HashMap<String, Vec<GitHubIssue>>>,
    discussion_node_ids: Mutex<std::collections::HashMap<String, String>>,
    issue_outbox: Mutex<Vec<PostIssueCommentCall>>,
    pr_review_outbox: Mutex<Vec<PostPrReviewCommentCall>>,
    discussion_outbox: Mutex<Vec<PostDiscussionCommentCall>>,
    minted_tokens: Mutex<Vec<(String, u64)>>,
    next_comment_id: Mutex<u64>,
    /// GitHub-Channel M2: scripted installation metadata responses
    /// keyed by `installation_id`.
    installations: Mutex<std::collections::HashMap<u64, GitHubInstallationMetadata>>,
    /// GitHub-Channel M2: scripted `/installation/repositories` responses
    /// keyed by the bearer token the call carried.  The install-callback
    /// handler mints a fresh installation token via
    /// [`Self::mint_installation_token`] and then calls
    /// [`Self::list_installation_repositories`] with that token; the
    /// mock keys on the token so multiple installs can be modelled
    /// independently.
    install_repos: Mutex<std::collections::HashMap<String, Vec<GitHubInstallationRepo>>>,
    /// GitHub-Channel M2: scripted `/repos/{owner}/{repo}` responses
    /// keyed by `"owner/repo"`.  Used by the CLI's `projects bind`
    /// flow.
    repos: Mutex<std::collections::HashMap<String, GitHubInstallationRepo>>,
}

impl MockGitHubApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `post_issue_comment` call.
    pub fn outbox(&self) -> Vec<PostIssueCommentCall> {
        self.inner.issue_outbox.lock().expect("mock issue outbox lock").clone()
    }

    /// Snapshot of every `post_pull_request_review_comment` call.
    pub fn pr_review_outbox(&self) -> Vec<PostPrReviewCommentCall> {
        self.inner.pr_review_outbox.lock().expect("mock pr review outbox lock").clone()
    }

    /// Snapshot of every `post_discussion_comment` call.
    pub fn discussion_outbox(&self) -> Vec<PostDiscussionCommentCall> {
        self.inner
            .discussion_outbox
            .lock()
            .expect("mock discussion outbox lock")
            .clone()
    }

    /// Snapshot of every `(app_jwt, installation_id)` seen by
    /// `mint_installation_token` so tests can assert no spurious mints.
    pub fn minted_tokens(&self) -> Vec<(String, u64)> {
        self.inner.minted_tokens.lock().expect("mock minted tokens lock").clone()
    }

    /// Seed a thread response keyed on `(owner, repo, number)`.  The
    /// dispatcher's `fetch_issue` / `fetch_pull_request` /
    /// `fetch_discussion` all look up via this key.
    pub fn set_thread(&self, owner: &str, repo: &str, number: u32, thread: BoundedThread) {
        let key = thread_key(owner, repo, number);
        self.inner.threads.lock().expect("mock threads lock").insert(key, thread);
    }

    /// Seed a paginated comment listing for `(owner, repo, issue)`.
    pub fn set_issue_comments(
        &self,
        owner: &str,
        repo: &str,
        issue: u32,
        comments: Vec<GitHubComment>,
    ) {
        let key = thread_key(owner, repo, issue);
        self.inner
            .issue_comments
            .lock()
            .expect("mock issue comments lock")
            .insert(key, comments);
    }

    /// Seed a user record.
    pub fn set_user(&self, user: GitHubUser) {
        self.inner
            .users
            .lock()
            .expect("mock users lock")
            .insert(user.login.clone(), user);
    }

    /// Seed a per-user repo permission.
    pub fn set_permission(
        &self,
        owner: &str,
        repo: &str,
        user: &str,
        permission: impl Into<String>,
    ) {
        let key = format!("{owner}/{repo}/{user}");
        self.inner
            .permissions
            .lock()
            .expect("mock perms lock")
            .insert(key, permission.into());
    }

    /// Seed a search-issues result.
    pub fn set_search_results(&self, query: &str, results: Vec<GitHubIssue>) {
        self.inner
            .search_results
            .lock()
            .expect("mock search lock")
            .insert(query.to_string(), results);
    }

    /// Seed the discussion node id returned for
    /// `(owner, repo, discussion_number)`.
    pub fn set_discussion_node_id(
        &self,
        owner: &str,
        repo: &str,
        number: u32,
        node_id: impl Into<String>,
    ) {
        self.inner
            .discussion_node_ids
            .lock()
            .expect("mock discussion node ids lock")
            .insert(thread_key(owner, repo, number), node_id.into());
    }

    /// GitHub-Channel M2: seed the `GET /app/installations/{id}` response
    /// for `installation_id`.
    pub fn set_installation(&self, meta: GitHubInstallationMetadata) {
        self.inner
            .installations
            .lock()
            .expect("mock installations lock")
            .insert(meta.installation_id, meta);
    }

    /// GitHub-Channel M2: seed the `GET /installation/repositories` response
    /// for the bearer token that will be carried on the call.  The
    /// install-callback handler uses [`MockGitHubApiClient::mint_installation_token`]'s
    /// canonical mock token form (`ghs_mock_<installation_id>`); seeding
    /// the same string here wires the list response.
    pub fn set_installation_repositories(
        &self,
        install_token: impl Into<String>,
        repos: Vec<GitHubInstallationRepo>,
    ) {
        self.inner
            .install_repos
            .lock()
            .expect("mock install repos lock")
            .insert(install_token.into(), repos);
    }

    /// GitHub-Channel M2: seed a `GET /repos/{owner}/{repo}` response.
    pub fn set_repo(&self, owner: &str, repo: &str, value: GitHubInstallationRepo) {
        let key = format!("{owner}/{repo}");
        self.inner.repos.lock().expect("mock repos lock").insert(key, value);
    }

    fn next_comment_id(&self) -> u64 {
        let mut counter = self.inner.next_comment_id.lock().expect("mock comment id lock");
        *counter += 1;
        1_000_000 + *counter
    }
}

fn thread_key(owner: &str, repo: &str, number: u32) -> String {
    format!("{owner}/{repo}/{number}")
}

#[async_trait]
impl GitHubApiClient for MockGitHubApiClient {
    async fn fetch_issue(
        &self,
        _install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        let key = thread_key(owner, repo, number);
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitHubError::Api {
                status: 404,
                message: format!("no scripted thread for {key}"),
            })
    }

    async fn fetch_pull_request(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        self.fetch_issue(install, owner, repo, number).await
    }

    async fn fetch_discussion(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        number: u32,
    ) -> Result<BoundedThread, GitHubError> {
        self.fetch_issue(install, owner, repo, number).await
    }

    async fn list_issue_comments(
        &self,
        _install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        _page: u32,
    ) -> Result<Vec<GitHubComment>, GitHubError> {
        let key = thread_key(owner, repo, issue);
        Ok(self
            .inner
            .issue_comments
            .lock()
            .expect("mock issue comments lock")
            .get(&key)
            .cloned()
            .unwrap_or_default())
    }

    async fn post_issue_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        issue: u32,
        body: &str,
    ) -> Result<u64, GitHubError> {
        let call = PostIssueCommentCall {
            install_id: install.id.clone(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            issue,
            body: body.to_string(),
        };
        self.inner.issue_outbox.lock().expect("mock issue outbox lock").push(call);
        Ok(self.next_comment_id())
    }

    async fn post_pull_request_review_comment(
        &self,
        install: &OrgInstall,
        owner: &str,
        repo: &str,
        pr: u32,
        body: &str,
        commit_sha: &str,
        file_path: &str,
        line: u32,
    ) -> Result<u64, GitHubError> {
        let call = PostPrReviewCommentCall {
            install_id: install.id.clone(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            pr,
            body: body.to_string(),
            commit_sha: commit_sha.to_string(),
            file_path: file_path.to_string(),
            line,
        };
        self.inner
            .pr_review_outbox
            .lock()
            .expect("mock pr review outbox lock")
            .push(call);
        Ok(self.next_comment_id())
    }

    async fn post_discussion_comment(
        &self,
        install: &OrgInstall,
        discussion_id: &str,
        body: &str,
    ) -> Result<String, GitHubError> {
        let call = PostDiscussionCommentCall {
            install_id: install.id.clone(),
            discussion_id: discussion_id.to_string(),
            body: body.to_string(),
        };
        self.inner
            .discussion_outbox
            .lock()
            .expect("mock discussion outbox lock")
            .push(call);
        let id = self.next_comment_id();
        Ok(format!("DC_kw{id}"))
    }

    async fn get_user(
        &self,
        _install: &OrgInstall,
        login: &str,
    ) -> Result<GitHubUser, GitHubError> {
        self.inner
            .users
            .lock()
            .expect("mock users lock")
            .get(login)
            .cloned()
            .ok_or_else(|| GitHubError::Api {
                status: 404,
                message: format!("no scripted user for {login}"),
            })
    }

    async fn get_repo_permission(
        &self,
        _install: &OrgInstall,
        owner: &str,
        repo: &str,
        user: &str,
    ) -> Result<String, GitHubError> {
        let key = format!("{owner}/{repo}/{user}");
        Ok(self
            .inner
            .permissions
            .lock()
            .expect("mock perms lock")
            .get(&key)
            .cloned()
            .unwrap_or_else(|| "none".to_string()))
    }

    async fn mint_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
    ) -> Result<InstallationToken, GitHubError> {
        self.inner
            .minted_tokens
            .lock()
            .expect("mock minted tokens lock")
            .push((app_jwt.to_string(), installation_id));
        Ok(InstallationToken {
            token: format!("ghs_mock_{installation_id}"),
            expires_at: Utc::now().timestamp() + INSTALLATION_TOKEN_TTL.as_secs() as i64,
        })
    }

    async fn search_issues(
        &self,
        _install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitHubIssue>, GitHubError> {
        Ok(self
            .inner
            .search_results
            .lock()
            .expect("mock search lock")
            .get(query)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_installation(
        &self,
        _app_jwt: &str,
        installation_id: u64,
    ) -> Result<GitHubInstallationMetadata, GitHubError> {
        self.inner
            .installations
            .lock()
            .expect("mock installations lock")
            .get(&installation_id)
            .cloned()
            .ok_or_else(|| GitHubError::Api {
                status: 404,
                message: format!("no scripted installation for id={installation_id}"),
            })
    }

    async fn list_installation_repositories(
        &self,
        install_token: &str,
    ) -> Result<Vec<GitHubInstallationRepo>, GitHubError> {
        Ok(self
            .inner
            .install_repos
            .lock()
            .expect("mock install repos lock")
            .get(install_token)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_repo(
        &self,
        _install: &OrgInstall,
        owner: &str,
        repo: &str,
    ) -> Result<GitHubInstallationRepo, GitHubError> {
        let key = format!("{owner}/{repo}");
        self.inner
            .repos
            .lock()
            .expect("mock repos lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitHubError::Api {
                status: 404,
                message: format!("no scripted repo for {key}"),
            })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impls
// ---------------------------------------------------------------------------

fn github_mention_resolution(install: &OrgInstall) -> MentionResolution {
    let handle = if !install.bot_handle.is_empty() {
        install.bot_handle.clone()
    } else {
        install
            .extra
            .get("bot_handle")
            .and_then(|v| v.as_str())
            .unwrap_or("agent-harbor[bot]")
            .to_string()
    };
    MentionResolution::StringMatch { bot_handle: handle }
}

fn github_auth_model(install: &OrgInstall) -> InstallationAuthModel {
    let path = install
        .extra
        .get("app_pem_path")
        .and_then(|v| v.as_str())
        .unwrap_or("/run/agent-harbor/github-app.pem")
        .to_string();
    InstallationAuthModel::GitHubAppLike {
        app_pem_path: path,
        installation_id_field: "installation.id".to_string(),
    }
}

fn _force_use_jwt_ttl_const() -> Duration {
    APP_JWT_TTL
}

impl ConversationalChannel for RealGitHubApiClient {
    fn channel_type(&self) -> &str {
        GITHUB_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }

    fn body_format(&self) -> BodyFormat {
        BodyFormat::GfmMarkdown
    }

    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }

    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::GitHubAppLike {
            app_pem_path: String::new(),
            installation_id_field: "installation.id".to_string(),
        }
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::GITHUB_SIGNATURE_HEADER.to_string(),
            secret_source: SecretSource::OrgInstall,
        }
    }

    fn bot_handle(&self) -> &str {
        ""
    }

    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::Webhook
    }

    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }

    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M1 stub.  M2 replaces this with the real Sign-in-with-GitHub
        // authorize URL constructed from the App's client_id + scopes
        // + a JTI-keyed state parameter.
        OnboardingStrategy::OAuthRedirect {
            url: format!(
                "{GITHUB_OAUTH_AUTHORIZE_STUB}?client_id=TODO&state={jwt}&scope=read:user,user:email"
            ),
        }
    }

    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let org = install.platform_org_id();
        format!("https://github.com/{org}")
    }

    fn open_room_chat_url(&self, install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        let org = install.platform_org_id();
        if org.is_empty() {
            None
        } else {
            Some(format!("https://github.com/{org}/{platform_chat_id}"))
        }
    }

    fn parse_inbound(&self, _raw: &Value) -> Option<InboundMessage> {
        // GitHub events go through `parse_inbound(event_type, delivery_id,
        // raw)` (in `events.rs`) and a typed `ParsedGitHubEvent`.  The
        // webhook handler translates that into `ChatInboundMessage`
        // directly; we don't need a value-only fallback here.
        None
    }

    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(super::signature::GITHUB_DELIVERY_HEADER))
            .map(|(_, v)| v.clone())
    }
}

impl ConversationalChannel for MockGitHubApiClient {
    fn channel_type(&self) -> &str {
        GITHUB_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::GfmMarkdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::GitHubAppLike {
            app_pem_path: String::new(),
            installation_id_field: "installation.id".to_string(),
        }
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::GITHUB_SIGNATURE_HEADER.to_string(),
            secret_source: SecretSource::OrgInstall,
        }
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::Webhook
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        OnboardingStrategy::OAuthRedirect {
            url: format!(
                "{GITHUB_OAUTH_AUTHORIZE_STUB}?client_id=TODO&state={jwt}&scope=read:user"
            ),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let org = install.platform_org_id();
        format!("https://github.com/{org}")
    }
    fn open_room_chat_url(&self, install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        let org = install.platform_org_id();
        if org.is_empty() {
            None
        } else {
            Some(format!("https://github.com/{org}/{platform_chat_id}"))
        }
    }
    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(super::signature::GITHUB_DELIVERY_HEADER))
            .map(|(_, v)| v.clone())
    }
}

// ---------------------------------------------------------------------------
// Small helpers used by the impls above
// ---------------------------------------------------------------------------

trait OrgInstallExt {
    fn platform_org_id(&self) -> &str;
}

impl OrgInstallExt for OrgInstall {
    fn platform_org_id(&self) -> &str {
        self.extra.get("platform_org_id").and_then(|v| v.as_str()).unwrap_or("")
    }
}

#[allow(dead_code)]
fn ensure_mention_uses_install(install: &OrgInstall) -> MentionResolution {
    github_mention_resolution(install)
}

#[allow(dead_code)]
fn ensure_auth_uses_install(install: &OrgInstall) -> InstallationAuthModel {
    github_auth_model(install)
}
