// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab REST + GraphQL client (`GitLabApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  The M1 surface — ~12 endpoints — is
//! more than fits in any maintained Rust GitLab SDK; the `gitlab`
//! crate on crates.io covers a sparse subset and doesn't expose a
//! per-call base URL the way our per-tenant `platform_base_url`
//! requires.  A hand-rolled client mirrors the GitHub adapter and
//! makes wiremock-driven tests straightforward.
//!
//! ## OrgInstall conventions
//!
//! Each call takes an `&OrgInstall`.  This adapter reads:
//!
//! - `install.extra["group_access_token"]` — the long-lived Group
//!   Access Token used for ALL service calls (most M1 endpoints).
//!   Set by the tenant admin via the install onboarding (M2); for
//!   M1 tests, injected directly.
//! - `install.extra["oauth_access_token"]` — the short-lived OAuth
//!   access token (used for user-context calls; only the refresh
//!   path needs the OAuth side in M1).
//! - `install.extra["oauth_refresh_token"]` — the refresh token used
//!   by [`GitLabApiClient::refresh_oauth_token`].
//! - `install.extra["oauth_client_id"]` / `["oauth_client_secret"]` —
//!   the OAuth application's client credentials (needed for the
//!   refresh grant).
//! - `install.extra["oauth_expires_at"]` — Unix-seconds expiry of
//!   the OAuth access token (used to drive proactive refresh in
//!   M2+).
//! - `install.extra["platform_base_url"]` — per-tenant base URL
//!   (mandatory for self-hosted instances; defaults to
//!   `https://gitlab.com`).
//!
//! ## Endpoints covered
//!
//! | Method                              | GitLab API URL                                                      |
//! |-------------------------------------|---------------------------------------------------------------------|
//! | `refresh_oauth_token`               | `POST /oauth/token` (grant_type=refresh_token)                       |
//! | `fetch_issue` / `fetch_merge_request` / `fetch_epic` | `POST /api/graphql`                                |
//! | `list_discussions`                  | `GET  /api/v4/projects/{id}/issues/{iid}/discussions`               |
//! | `post_note`                         | `POST /api/v4/projects/{id}/issues/{iid}/notes` (or `/merge_requests/` or `/groups/.../epics/`) |
//! | `post_discussion_note`              | `POST /api/v4/projects/{id}/issues/{iid}/discussions/{did}/notes`   |
//! | `get_user`                          | `GET  /api/v4/users/{id}`                                            |
//! | `get_project_member`                | `GET  /api/v4/projects/{id}/members/all/{user_id}`                  |
//! | `get_project`                       | `GET  /api/v4/projects/{id}`                                         |
//! | `search_issues`                     | `GET  /api/v4/search?scope=issues&search=...`                       |
//! | `search_merge_requests`             | `GET  /api/v4/search?scope=merge_requests&search=...`               |
//!
//! All service calls send `Authorization: Bearer <gat>` from
//! `install.extra["group_access_token"]`.  Only `refresh_oauth_token`
//! deviates: it sends the OAuth refresh-token grant as
//! `application/x-www-form-urlencoded` to `/oauth/token` (no bearer
//! auth — the client_id + client_secret authenticate the grant).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};

use super::auth::{GitLabRefreshedToken, refresh_oauth_token_against};
use super::events::GitLabThreadKind;
use crate::conversational_channel::{
    AttentionCapability, BodyFormat, BoundedThread, ConversationUnit, ConversationalChannel,
    HeaderMap, InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution,
    OnboardingStrategy, OrgInstall, SecretSource, WebhookSignatureScheme,
};

/// The network identifier for this adapter.
pub const GITLAB_CHANNEL_TYPE: &str = "gitlab";

/// Default GitLab base URL.  Tests + self-hosted installs override
/// via [`OrgInstall::extra`]`["platform_base_url"]`.
pub const DEFAULT_GITLAB_BASE_URL: &str = "https://gitlab.com";

/// Default truncation budget for [`super::graphql::parse_thread_response`].
/// When the issue / MR has more than this many notes across its
/// discussions, the truncation policy drops everything except the
/// body + the most-recent N notes.
pub const DEFAULT_THREAD_BUDGET: usize = 50;

/// GitLab API errors surfaced by [`GitLabApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum GitLabError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// GitLab returned a non-2xx response.
    #[error("GitLab API error: {status}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// `error_description` / `error` / `message` (or "(no body)").
        message: String,
    },
    /// Local protocol violation (missing token, malformed install).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// GitLab-Channel M3: OAuth refresh failed with a 401 (expired or
    /// revoked refresh token).  The webhook handler interprets this
    /// as a signal to flip `install_metadata.needs_reauth = true` and
    /// queue subsequent deliveries until the admin re-runs the
    /// install flow.
    #[error("OAuth refresh token rejected; install needs re-authentication")]
    NeedsReauth,
}

impl From<reqwest::Error> for GitLabError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// GitLab user record returned by `GET /users/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabUser {
    /// Numeric user id (stable per instance — but NOT cross-instance).
    pub id: u64,
    /// Username handle.
    pub username: String,
    /// Display name.
    pub name: String,
    /// Email (only when scopes allow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// User profile URL.
    pub web_url: String,
}

/// Project member record returned by `GET /projects/{id}/members/all/{user_id}`.
///
/// `access_level` is the GitLab permission tier:
///
/// | Value | Role        |
/// |-------|-------------|
/// |  10   | Guest       |
/// |  20   | Reporter    |
/// |  30   | Developer   |
/// |  40   | Maintainer  |
/// |  50   | Owner       |
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabProjectMember {
    /// Member's numeric user id.
    pub user_id: u64,
    /// Numeric access level (10/20/30/40/50).
    pub access_level: u32,
}

/// Issue row returned by `GET /search?scope=issues`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabIssue {
    /// Numeric global id.
    pub id: u64,
    /// Project-internal id.
    pub iid: u32,
    /// Owning project's numeric id.
    pub project_id: u64,
    /// Issue title.
    pub title: String,
    /// Author username.
    pub author: String,
    /// State (`"opened"` / `"closed"`).
    pub state: String,
}

/// Merge request row returned by `GET /search?scope=merge_requests`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabMergeRequest {
    /// Numeric global id.
    pub id: u64,
    /// Project-internal id.
    pub iid: u32,
    /// Owning project's numeric id.
    pub project_id: u64,
    /// MR title.
    pub title: String,
    /// Author username.
    pub author: String,
    /// State (`"opened"` / `"merged"` / `"closed"`).
    pub state: String,
}

/// Project record returned by `GET /projects/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabProject {
    /// Numeric project id (durable).
    pub id: u64,
    /// Display-friendly `group/subgroup/name` path.
    pub path_with_namespace: String,
    /// Default branch name.
    pub default_branch: String,
}

/// GitLab-Channel M3: group record returned by `GET /groups/{id}`.
/// Used by the GAT tier-gating UX: gitlab.com tenants on the Free
/// plan see `plan == "free"` here and the install handler returns a
/// documented Premium+ message + PAT workaround.  Self-hosted
/// instances generally don't expose the `plan` field at all, so the
/// tier check is gitlab.com-only.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabGroup {
    /// Numeric group id.
    pub id: u64,
    /// Display-friendly path (e.g. `acme/eng`).
    pub full_path: String,
    /// Display name.
    pub name: String,
    /// Subscription plan name on gitlab.com (`"free"`, `"premium"`,
    /// `"ultimate"`, ...).  `None` on self-hosted instances which
    /// don't surface the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// Single note inside a discussion.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabNote {
    /// Numeric note id.
    pub id: u64,
    /// Note body in Markdown.
    pub body: String,
    /// Author username.
    pub author: String,
    /// Created-at RFC 3339 string.
    pub created_at: String,
    /// Whether the note may be resolved.
    pub resolvable: bool,
    /// Whether the note is currently resolved.
    pub resolved: bool,
}

/// One discussion (possibly multi-note thread) inside an issue or MR.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabDiscussion {
    /// Discussion handle (string id, opaque).
    pub id: String,
    /// Whether the discussion is a single-note one (top-level comment)
    /// vs. a multi-note resolvable thread.
    pub individual_note: bool,
    /// Notes in order of creation.
    pub notes: Vec<GitLabNote>,
}

/// Which sub-resource a note targets.  Routes the right URL fragment
/// in [`GitLabApiClient::post_note`] /
/// [`GitLabApiClient::post_discussion_note`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitLabIssuableKind {
    /// Issue.
    Issue,
    /// Merge Request.
    MergeRequest,
    /// Epic (group-level).
    Epic,
}

impl GitLabIssuableKind {
    /// REST URL fragment for a project-scoped issuable
    /// (`"issues"` / `"merge_requests"`).  Returns `None` for
    /// [`Self::Epic`] (epics live under `/groups/{id}/epics`, not
    /// under projects).
    pub fn rest_path_fragment(self) -> Option<&'static str> {
        match self {
            Self::Issue => Some("issues"),
            Self::MergeRequest => Some("merge_requests"),
            Self::Epic => None,
        }
    }

    /// String form used in metadata composite ids.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::MergeRequest => "merge_request",
            Self::Epic => "epic",
        }
    }
}

impl From<GitLabThreadKind> for GitLabIssuableKind {
    fn from(value: GitLabThreadKind) -> Self {
        match value {
            GitLabThreadKind::Issue => Self::Issue,
            GitLabThreadKind::MergeRequest => Self::MergeRequest,
            GitLabThreadKind::Epic => Self::Epic,
        }
    }
}

/// Recorded `post_note` / `post_discussion_note` call (used by the
/// mock outbox).  Carries every field a test needs to assert the
/// outbound shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostNoteCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Numeric project id (`0` for Epic).
    pub project_id: u64,
    /// Numeric group id (`0` for non-Epic).
    pub group_id: u64,
    /// Issuable iid (issue / MR / epic iid).
    pub issuable_iid: u32,
    /// Which issuable.
    pub kind: GitLabIssuableKind,
    /// When set, the call targeted
    /// `/discussions/{discussion_id}/notes` (the threaded variant);
    /// when `None`, the call targeted the top-level `/notes` endpoint.
    pub discussion_id: Option<String>,
    /// Body text the note was posted with.
    pub body: String,
    /// Base URL the call targeted (post-resolve).  Lets multi-base-
    /// URL tests assert the right install hit the right wiremock.
    pub base_url: String,
}

/// The ~12-endpoint GitLab REST + GraphQL surface AH M1 needs.
#[async_trait]
pub trait GitLabApiClient: Send + Sync {
    /// Fetch an issue thread (body + discussions).  Returns a
    /// [`BoundedThread`] populated with the body, discussion-flattened
    /// comments, and per-discussion grouping in `metadata`.
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<BoundedThread, GitLabError>;

    /// Fetch a merge request thread (body + discussions).
    async fn fetch_merge_request(
        &self,
        install: &OrgInstall,
        project_id: u64,
        mr_iid: u32,
    ) -> Result<BoundedThread, GitLabError>;

    /// Fetch a group-level epic thread.
    async fn fetch_epic(
        &self,
        install: &OrgInstall,
        group_id: u64,
        epic_iid: u32,
    ) -> Result<BoundedThread, GitLabError>;

    /// List the discussions of an issue.  Used by the dispatcher when
    /// it needs the typed discussion list (not the flattened
    /// comments).
    async fn list_discussions(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<Vec<GitLabDiscussion>, GitLabError>;

    /// Post a top-level note on an issue / MR / epic.  Returns the
    /// new note's numeric id.
    async fn post_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError>;

    /// Post a discussion-threaded reply.  When the inbound note
    /// fired inside an existing discussion, the dispatcher routes
    /// through this method so the outbound reply preserves the
    /// threaded UX in the GitLab web UI.
    async fn post_discussion_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        discussion_id: &str,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError>;

    /// Look up a user record by id.
    async fn get_user(&self, install: &OrgInstall, user_id: u64)
    -> Result<GitLabUser, GitLabError>;

    /// Look up a project member's access level.
    async fn get_project_member(
        &self,
        install: &OrgInstall,
        project_id: u64,
        user_id: u64,
    ) -> Result<GitLabProjectMember, GitLabError>;

    /// Search issues across the install's reachable projects.
    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabIssue>, GitLabError>;

    /// Search merge requests across the install's reachable
    /// projects.
    async fn search_merge_requests(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabMergeRequest>, GitLabError>;

    /// Get a project's metadata.
    async fn get_project(
        &self,
        install: &OrgInstall,
        project_id: u64,
    ) -> Result<GitLabProject, GitLabError>;

    /// Refresh the install's OAuth access + refresh token via the
    /// refresh-token grant.  Returns the rotated tokens; the caller
    /// is responsible for persisting them back to the install row.
    async fn refresh_oauth_token(
        &self,
        install: &OrgInstall,
    ) -> Result<GitLabRefreshedToken, GitLabError>;

    /// GitLab-Channel M3: fetch a group's metadata.  Used by the GAT
    /// tier-gating UX to detect the tenant's subscription plan on
    /// gitlab.com.  `group_id_or_path` accepts either the numeric id
    /// or the URL-encoded full path.
    async fn get_group(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
    ) -> Result<GitLabGroup, GitLabError>;

    /// GitLab-Channel M3: delete the group-level webhook identified by
    /// `hook_id`.  Used by the webhook-rescue endpoint as the first
    /// step of the rotate-secret + re-register sequence.
    async fn delete_group_webhook(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
        hook_id: u64,
    ) -> Result<(), GitLabError>;

    /// GitLab-Channel M3: create a fresh group-level webhook against
    /// `webhook_url` signed by `signing_secret`.  Used by the
    /// webhook-rescue endpoint after the matching
    /// [`Self::delete_group_webhook`] call.  Returns the new hook's
    /// numeric id.
    async fn create_group_webhook(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
        webhook_url: &str,
        signing_secret: &str,
    ) -> Result<u64, GitLabError>;

    /// Downcast support, mirroring the GitHub + Slack adapter
    /// pattern.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`GitLabApiClient`] talking to `https://gitlab.com` by
/// default; per-install `platform_base_url` overrides the URL prefix
/// for self-hosted installs.
#[derive(Debug, Clone)]
pub struct RealGitLabApiClient {
    base_url: String,
    client: reqwest::Client,
    user_agent: String,
}

impl Default for RealGitLabApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealGitLabApiClient {
    /// Construct a new client against the canonical GitLab base URL.
    pub fn new() -> Self {
        Self {
            base_url: DEFAULT_GITLAB_BASE_URL.to_string(),
            client: reqwest::Client::new(),
            user_agent: "agent-harbor-gitlab-adapter/1".to_string(),
        }
    }

    /// Override the base URL (used by tests pointing at a wiremock,
    /// and by self-hosted installs that don't carry a per-install
    /// override).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Override the User-Agent string sent on every request.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Resolve the per-call base URL.  When the install carries a
    /// `platform_base_url` (self-hosted), it wins over the client's
    /// default.  Returns the URL without a trailing slash.
    fn resolve_base_url(&self, install: &OrgInstall) -> String {
        if let Some(url) = install.extra.get("platform_base_url").and_then(|v| v.as_str()) {
            if !url.is_empty() {
                return url.trim_end_matches('/').to_string();
            }
        }
        self.base_url.trim_end_matches('/').to_string()
    }

    /// Compose a REST endpoint URL against the install's resolved
    /// base URL.
    fn rest_endpoint(&self, install: &OrgInstall, path: &str) -> String {
        format!("{}/api/v4{}", self.resolve_base_url(install), path)
    }

    /// Compose the GraphQL endpoint URL against the install's
    /// resolved base URL.
    fn graphql_endpoint(&self, install: &OrgInstall) -> String {
        format!("{}/api/graphql", self.resolve_base_url(install))
    }

    /// Compose the OAuth token endpoint URL against the install's
    /// resolved base URL.
    fn oauth_token_endpoint(&self, install: &OrgInstall) -> String {
        format!("{}/oauth/token", self.resolve_base_url(install))
    }

    /// Extract the Group Access Token used for "service" calls.
    fn group_access_token(install: &OrgInstall) -> Result<String, GitLabError> {
        install
            .extra
            .get("group_access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(|| {
                GitLabError::Invalid(
                    "install missing group_access_token in extra metadata".to_string(),
                )
            })
    }

    async fn handle_response(&self, resp: reqwest::Response) -> Result<Value, GitLabError> {
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let message: String = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error"))
                        .or_else(|| v.get("error_description"))
                        .and_then(|m| m.as_str().map(String::from))
                })
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(GitLabError::Api {
                status: status.as_u16(),
                message,
            });
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| GitLabError::Http(format!("non-JSON GitLab response: {e}")))
    }
}

#[async_trait]
impl GitLabApiClient for RealGitLabApiClient {
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        // The GraphQL fetch requires a project full_path, not the
        // numeric id.  Resolve via REST first, then issue the GraphQL
        // query.
        let token = Self::group_access_token(install)?;
        let project = self.get_project(install, project_id).await?;
        let body = super::graphql::build_issue_query(&project.path_with_namespace, issue_iid);
        let resp = self
            .client
            .post(self.graphql_endpoint(install))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        super::graphql::parse_thread_response(&value, DEFAULT_THREAD_BUDGET)
    }

    async fn fetch_merge_request(
        &self,
        install: &OrgInstall,
        project_id: u64,
        mr_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        // M1: the MR fetch reuses the issue query shape because
        // GitLab's GraphQL union (`workItem`) is still in beta; the
        // production code path (M3+) will switch to a dedicated MR
        // query.  Tests drive `fetch_issue` for both shapes.
        self.fetch_issue(install, project_id, mr_iid).await
    }

    async fn fetch_epic(
        &self,
        install: &OrgInstall,
        _group_id: u64,
        epic_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        // M1 stub: epics fetched via GraphQL too, but they're group-
        // scoped.  The M1 contract just round-trips; M2 wires the
        // dedicated `group(fullPath: $groupPath) { epic(iid: $iid) }`
        // query.  For now, reuse the issue path with the epic_iid as
        // the placeholder; tests cover the post path.
        let token = Self::group_access_token(install)?;
        let body = serde_json::json!({
            "query": "query Epic($groupPath: ID!, $iid: ID!) { group(fullPath: $groupPath) { epic(iid: $iid) { title description } } }",
            "variables": { "groupPath": "", "iid": epic_iid.to_string() },
        });
        let resp = self
            .client
            .post(self.graphql_endpoint(install))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body)
            .send()
            .await?;
        let _value = self.handle_response(resp).await?;
        Ok(BoundedThread {
            title: String::new(),
            body: String::new(),
            comments: Vec::new(),
            metadata: std::collections::HashMap::new(),
            latest_message: None,
        })
    }

    async fn list_discussions(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<Vec<GitLabDiscussion>, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(
            install,
            &format!("/projects/{project_id}/issues/{issue_iid}/discussions"),
        );
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let arr = value
            .as_array()
            .ok_or_else(|| GitLabError::Http("list_discussions: expected array".into()))?;
        Ok(arr.iter().map(parse_rest_discussion).collect())
    }

    async fn post_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = match kind {
            GitLabIssuableKind::Issue | GitLabIssuableKind::MergeRequest => {
                let fragment = kind.rest_path_fragment().expect("non-epic kind has fragment");
                self.rest_endpoint(
                    install,
                    &format!("/projects/{project_id}/{fragment}/{issuable_iid}/notes"),
                )
            }
            GitLabIssuableKind::Epic => {
                // Epics: project_id is reused as group_id at this
                // surface (the dispatcher passes the group id under
                // the project_id parameter).
                self.rest_endpoint(
                    install,
                    &format!("/groups/{project_id}/epics/{issuable_iid}/notes"),
                )
            }
        };
        let payload = serde_json::json!({ "body": body });
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("id").and_then(Value::as_u64).unwrap_or(0))
    }

    async fn post_discussion_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        discussion_id: &str,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = match kind {
            GitLabIssuableKind::Issue | GitLabIssuableKind::MergeRequest => {
                let fragment = kind.rest_path_fragment().expect("non-epic kind has fragment");
                self.rest_endpoint(
                    install,
                    &format!(
                        "/projects/{project_id}/{fragment}/{issuable_iid}/discussions/{discussion_id}/notes"
                    ),
                )
            }
            GitLabIssuableKind::Epic => self.rest_endpoint(
                install,
                &format!(
                    "/groups/{project_id}/epics/{issuable_iid}/discussions/{discussion_id}/notes"
                ),
            ),
        };
        let payload = serde_json::json!({ "body": body });
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("id").and_then(Value::as_u64).unwrap_or(0))
    }

    async fn get_user(
        &self,
        install: &OrgInstall,
        user_id: u64,
    ) -> Result<GitLabUser, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(install, &format!("/users/{user_id}"));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitLabUser {
            id: value.get("id").and_then(Value::as_u64).unwrap_or(user_id),
            username: value.get("username").and_then(Value::as_str).unwrap_or("").to_string(),
            name: value.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            email: value.get("email").and_then(Value::as_str).map(String::from),
            web_url: value.get("web_url").and_then(Value::as_str).unwrap_or("").to_string(),
        })
    }

    async fn get_project_member(
        &self,
        install: &OrgInstall,
        project_id: u64,
        user_id: u64,
    ) -> Result<GitLabProjectMember, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(
            install,
            &format!("/projects/{project_id}/members/all/{user_id}"),
        );
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitLabProjectMember {
            user_id: value.get("id").and_then(Value::as_u64).unwrap_or(user_id),
            access_level: value.get("access_level").and_then(Value::as_u64).unwrap_or(0) as u32,
        })
    }

    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabIssue>, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(install, "/search");
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .query(&[("scope", "issues"), ("search", query)])
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let items = value.as_array().cloned().unwrap_or_default();
        Ok(items.into_iter().map(parse_rest_issue).collect())
    }

    async fn search_merge_requests(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabMergeRequest>, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(install, "/search");
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .query(&[("scope", "merge_requests"), ("search", query)])
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        let items = value.as_array().cloned().unwrap_or_default();
        Ok(items.into_iter().map(parse_rest_merge_request).collect())
    }

    async fn get_project(
        &self,
        install: &OrgInstall,
        project_id: u64,
    ) -> Result<GitLabProject, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(install, &format!("/projects/{project_id}"));
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitLabProject {
            id: value.get("id").and_then(Value::as_u64).unwrap_or(project_id),
            path_with_namespace: value
                .get("path_with_namespace")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            default_branch: value
                .get("default_branch")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
    }

    async fn refresh_oauth_token(
        &self,
        install: &OrgInstall,
    ) -> Result<GitLabRefreshedToken, GitLabError> {
        let client_id = install
            .extra
            .get("oauth_client_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| GitLabError::Invalid("install missing oauth_client_id".to_string()))?;
        let client_secret = install
            .extra
            .get("oauth_client_secret")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GitLabError::Invalid("install missing oauth_client_secret".to_string())
            })?;
        let refresh_token = install
            .extra
            .get("oauth_refresh_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GitLabError::Invalid("install missing oauth_refresh_token".to_string())
            })?;
        let result = refresh_oauth_token_against(
            &self.client,
            &self.oauth_token_endpoint(install),
            client_id,
            client_secret,
            refresh_token,
        )
        .await;
        // GitLab-Channel M3: 401 means the refresh token was rejected
        // (expired or revoked).  Translate to `NeedsReauth` so the
        // webhook handler can flip `install_metadata.needs_reauth`
        // and queue subsequent deliveries.
        if let Err(GitLabError::Api { status: 401, .. }) = &result {
            return Err(GitLabError::NeedsReauth);
        }
        result
    }

    async fn get_group(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
    ) -> Result<GitLabGroup, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(
            install,
            &format!("/groups/{}", urlencoding::encode(group_id_or_path)),
        );
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(GitLabGroup {
            id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
            full_path: value
                .get("full_path")
                .and_then(Value::as_str)
                .or_else(|| value.get("path").and_then(Value::as_str))
                .unwrap_or("")
                .to_string(),
            name: value.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            plan: value.get("plan").and_then(Value::as_str).map(String::from),
        })
    }

    async fn delete_group_webhook(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
        hook_id: u64,
    ) -> Result<(), GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(
            install,
            &format!(
                "/groups/{}/hooks/{hook_id}",
                urlencoding::encode(group_id_or_path)
            ),
        );
        let resp = self
            .client
            .delete(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let status = resp.status();
        // 404 is acceptable — the hook may already have been deleted
        // on the GitLab side (auto-disable removes it).  Other non-
        // success statuses are propagated as Api errors.
        if status.is_success() || status.as_u16() == 404 {
            let _ = resp.bytes().await;
            return Ok(());
        }
        let _ = self.handle_response(resp).await?;
        Ok(())
    }

    async fn create_group_webhook(
        &self,
        install: &OrgInstall,
        group_id_or_path: &str,
        webhook_url: &str,
        signing_secret: &str,
    ) -> Result<u64, GitLabError> {
        let token = Self::group_access_token(install)?;
        let url = self.rest_endpoint(
            install,
            &format!("/groups/{}/hooks", urlencoding::encode(group_id_or_path)),
        );
        let payload = serde_json::json!({
            "url": webhook_url,
            "token": signing_secret,
            "push_events": false,
            "issues_events": true,
            "merge_requests_events": true,
            "note_events": true,
            "confidential_note_events": true,
            "tag_push_events": false,
            "enable_ssl_verification": true,
        });
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await?;
        let value = self.handle_response(resp).await?;
        Ok(value.get("id").and_then(Value::as_u64).unwrap_or(0))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn parse_rest_discussion(value: &Value) -> GitLabDiscussion {
    let id = value.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let individual_note = value.get("individual_note").and_then(Value::as_bool).unwrap_or(false);
    let notes = value
        .get("notes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(parse_rest_note)
        .collect();
    GitLabDiscussion {
        id,
        individual_note,
        notes,
    }
}

fn parse_rest_note(value: &Value) -> GitLabNote {
    GitLabNote {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        body: value.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        author: value
            .pointer("/author/username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        created_at: value.get("created_at").and_then(Value::as_str).unwrap_or("").to_string(),
        resolvable: value.get("resolvable").and_then(Value::as_bool).unwrap_or(false),
        resolved: value.get("resolved").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn parse_rest_issue(value: Value) -> GitLabIssue {
    GitLabIssue {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        iid: value.get("iid").and_then(Value::as_u64).unwrap_or(0) as u32,
        project_id: value.get("project_id").and_then(Value::as_u64).unwrap_or(0),
        title: value.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        author: value
            .pointer("/author/username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        state: value.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

fn parse_rest_merge_request(value: Value) -> GitLabMergeRequest {
    GitLabMergeRequest {
        id: value.get("id").and_then(Value::as_u64).unwrap_or(0),
        iid: value.get("iid").and_then(Value::as_u64).unwrap_or(0) as u32,
        project_id: value.get("project_id").and_then(Value::as_u64).unwrap_or(0),
        title: value.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        author: value
            .pointer("/author/username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        state: value.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`GitLabApiClient`] for tests.
#[derive(Debug, Clone, Default)]
pub struct MockGitLabApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    threads: Mutex<std::collections::HashMap<String, BoundedThread>>,
    discussions: Mutex<std::collections::HashMap<String, Vec<GitLabDiscussion>>>,
    users: Mutex<std::collections::HashMap<u64, GitLabUser>>,
    members: Mutex<std::collections::HashMap<String, GitLabProjectMember>>,
    projects: Mutex<std::collections::HashMap<u64, GitLabProject>>,
    issues_search: Mutex<std::collections::HashMap<String, Vec<GitLabIssue>>>,
    mrs_search: Mutex<std::collections::HashMap<String, Vec<GitLabMergeRequest>>>,
    outbox: Mutex<Vec<PostNoteCall>>,
    next_note_id: Mutex<u64>,
    refresh_result: Mutex<Option<GitLabRefreshedToken>>,
    // GitLab-Channel M3 seeding surface.
    groups: Mutex<std::collections::HashMap<String, GitLabGroup>>,
    deleted_group_hooks: Mutex<Vec<(String, u64)>>,
    created_group_hooks: Mutex<Vec<(String, u64, String, String)>>,
}

fn thread_key(project_id: u64, iid: u32, kind: GitLabIssuableKind) -> String {
    format!("{}/{}/{}", kind.as_str(), project_id, iid)
}

impl MockGitLabApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `post_note` / `post_discussion_note` call.
    pub fn outbox(&self) -> Vec<PostNoteCall> {
        self.inner.outbox.lock().expect("mock outbox lock").clone()
    }

    /// Seed a user record.
    pub fn set_user(&self, user: GitLabUser) {
        self.inner.users.lock().expect("mock users lock").insert(user.id, user);
    }

    /// Seed a project record.
    pub fn set_project(&self, project: GitLabProject) {
        self.inner
            .projects
            .lock()
            .expect("mock projects lock")
            .insert(project.id, project);
    }

    /// Seed a project-member record.
    pub fn set_project_member(&self, project_id: u64, member: GitLabProjectMember) {
        let key = format!("{}/{}", project_id, member.user_id);
        self.inner.members.lock().expect("mock members lock").insert(key, member);
    }

    /// Seed a thread (issue / MR / epic) keyed on
    /// `(project_id, iid, kind)`.  `fetch_issue` / `fetch_merge_request`
    /// / `fetch_epic` all look up via this key.
    pub fn set_thread(
        &self,
        project_id: u64,
        iid: u32,
        kind: GitLabIssuableKind,
        thread: BoundedThread,
    ) {
        let key = thread_key(project_id, iid, kind);
        self.inner.threads.lock().expect("mock threads lock").insert(key, thread);
    }

    /// Seed a list of discussions for `(project_id, iid)`.
    pub fn set_discussions(&self, project_id: u64, iid: u32, discussions: Vec<GitLabDiscussion>) {
        let key = format!("{}/{}", project_id, iid);
        self.inner
            .discussions
            .lock()
            .expect("mock discussions lock")
            .insert(key, discussions);
    }

    /// Seed a search-issues result.
    pub fn set_search_issues(&self, query: &str, results: Vec<GitLabIssue>) {
        self.inner
            .issues_search
            .lock()
            .expect("mock issues_search lock")
            .insert(query.to_string(), results);
    }

    /// Seed a search-merge-requests result.
    pub fn set_search_merge_requests(&self, query: &str, results: Vec<GitLabMergeRequest>) {
        self.inner
            .mrs_search
            .lock()
            .expect("mock mrs_search lock")
            .insert(query.to_string(), results);
    }

    /// Seed the response [`Self::refresh_oauth_token`] returns.
    pub fn set_refresh_result(&self, result: GitLabRefreshedToken) {
        *self.inner.refresh_result.lock().expect("mock refresh lock") = Some(result);
    }

    /// GitLab-Channel M3: seed a group record keyed by id-or-path
    /// string.  Looked up by [`Self::get_group`].
    pub fn set_group(&self, group_id_or_path: &str, group: GitLabGroup) {
        self.inner
            .groups
            .lock()
            .expect("mock groups lock")
            .insert(group_id_or_path.to_string(), group);
    }

    /// GitLab-Channel M3: snapshot of every
    /// `delete_group_webhook` call (group, hook_id).
    pub fn deleted_group_hooks(&self) -> Vec<(String, u64)> {
        self.inner
            .deleted_group_hooks
            .lock()
            .expect("mock deleted_group_hooks lock")
            .clone()
    }

    /// GitLab-Channel M3: snapshot of every `create_group_webhook` call
    /// (group, hook_id, webhook_url, signing_secret).
    pub fn created_group_hooks(&self) -> Vec<(String, u64, String, String)> {
        self.inner
            .created_group_hooks
            .lock()
            .expect("mock created_group_hooks lock")
            .clone()
    }

    fn next_id(&self) -> u64 {
        let mut counter = self.inner.next_note_id.lock().expect("mock note id lock");
        *counter += 1;
        2_000_000 + *counter
    }

    fn resolve_base_url(install: &OrgInstall) -> String {
        install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITLAB_BASE_URL)
            .trim_end_matches('/')
            .to_string()
    }
}

#[async_trait]
impl GitLabApiClient for MockGitLabApiClient {
    async fn fetch_issue(
        &self,
        _install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        let key = thread_key(project_id, issue_iid, GitLabIssuableKind::Issue);
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted thread for {key}"),
            })
    }

    async fn fetch_merge_request(
        &self,
        _install: &OrgInstall,
        project_id: u64,
        mr_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        let key = thread_key(project_id, mr_iid, GitLabIssuableKind::MergeRequest);
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted thread for {key}"),
            })
    }

    async fn fetch_epic(
        &self,
        _install: &OrgInstall,
        group_id: u64,
        epic_iid: u32,
    ) -> Result<BoundedThread, GitLabError> {
        let key = thread_key(group_id, epic_iid, GitLabIssuableKind::Epic);
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted thread for {key}"),
            })
    }

    async fn list_discussions(
        &self,
        _install: &OrgInstall,
        project_id: u64,
        issue_iid: u32,
    ) -> Result<Vec<GitLabDiscussion>, GitLabError> {
        let key = format!("{}/{}", project_id, issue_iid);
        Ok(self
            .inner
            .discussions
            .lock()
            .expect("mock discussions lock")
            .get(&key)
            .cloned()
            .unwrap_or_default())
    }

    async fn post_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError> {
        let call = PostNoteCall {
            install_id: install.id.clone(),
            project_id: if matches!(kind, GitLabIssuableKind::Epic) {
                0
            } else {
                project_id
            },
            group_id: if matches!(kind, GitLabIssuableKind::Epic) {
                project_id
            } else {
                0
            },
            issuable_iid,
            kind,
            discussion_id: None,
            body: body.to_string(),
            base_url: Self::resolve_base_url(install),
        };
        self.inner.outbox.lock().expect("mock outbox lock").push(call);
        Ok(self.next_id())
    }

    async fn post_discussion_note(
        &self,
        install: &OrgInstall,
        project_id: u64,
        issuable_iid: u32,
        discussion_id: &str,
        body: &str,
        kind: GitLabIssuableKind,
    ) -> Result<u64, GitLabError> {
        let call = PostNoteCall {
            install_id: install.id.clone(),
            project_id: if matches!(kind, GitLabIssuableKind::Epic) {
                0
            } else {
                project_id
            },
            group_id: if matches!(kind, GitLabIssuableKind::Epic) {
                project_id
            } else {
                0
            },
            issuable_iid,
            kind,
            discussion_id: Some(discussion_id.to_string()),
            body: body.to_string(),
            base_url: Self::resolve_base_url(install),
        };
        self.inner.outbox.lock().expect("mock outbox lock").push(call);
        Ok(self.next_id())
    }

    async fn get_user(
        &self,
        _install: &OrgInstall,
        user_id: u64,
    ) -> Result<GitLabUser, GitLabError> {
        self.inner
            .users
            .lock()
            .expect("mock users lock")
            .get(&user_id)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted user for id={user_id}"),
            })
    }

    async fn get_project_member(
        &self,
        _install: &OrgInstall,
        project_id: u64,
        user_id: u64,
    ) -> Result<GitLabProjectMember, GitLabError> {
        let key = format!("{}/{}", project_id, user_id);
        self.inner
            .members
            .lock()
            .expect("mock members lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted member for {key}"),
            })
    }

    async fn search_issues(
        &self,
        _install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabIssue>, GitLabError> {
        Ok(self
            .inner
            .issues_search
            .lock()
            .expect("mock issues_search lock")
            .get(query)
            .cloned()
            .unwrap_or_default())
    }

    async fn search_merge_requests(
        &self,
        _install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<GitLabMergeRequest>, GitLabError> {
        Ok(self
            .inner
            .mrs_search
            .lock()
            .expect("mock mrs_search lock")
            .get(query)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_project(
        &self,
        _install: &OrgInstall,
        project_id: u64,
    ) -> Result<GitLabProject, GitLabError> {
        self.inner
            .projects
            .lock()
            .expect("mock projects lock")
            .get(&project_id)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted project for id={project_id}"),
            })
    }

    async fn refresh_oauth_token(
        &self,
        _install: &OrgInstall,
    ) -> Result<GitLabRefreshedToken, GitLabError> {
        self.inner
            .refresh_result
            .lock()
            .expect("mock refresh lock")
            .clone()
            .ok_or_else(|| GitLabError::Api {
                status: 500,
                message: "no scripted refresh_result".to_string(),
            })
    }

    async fn get_group(
        &self,
        _install: &OrgInstall,
        group_id_or_path: &str,
    ) -> Result<GitLabGroup, GitLabError> {
        self.inner
            .groups
            .lock()
            .expect("mock groups lock")
            .get(group_id_or_path)
            .cloned()
            .ok_or_else(|| GitLabError::Api {
                status: 404,
                message: format!("no scripted group for id={group_id_or_path}"),
            })
    }

    async fn delete_group_webhook(
        &self,
        _install: &OrgInstall,
        group_id_or_path: &str,
        hook_id: u64,
    ) -> Result<(), GitLabError> {
        self.inner
            .deleted_group_hooks
            .lock()
            .expect("mock deleted_group_hooks lock")
            .push((group_id_or_path.to_string(), hook_id));
        Ok(())
    }

    async fn create_group_webhook(
        &self,
        _install: &OrgInstall,
        group_id_or_path: &str,
        webhook_url: &str,
        signing_secret: &str,
    ) -> Result<u64, GitLabError> {
        let mut counter = self.inner.next_note_id.lock().expect("mock note id lock");
        *counter += 1;
        let hook_id = 700_000 + *counter;
        self.inner
            .created_group_hooks
            .lock()
            .expect("mock created_group_hooks lock")
            .push((
                group_id_or_path.to_string(),
                hook_id,
                webhook_url.to_string(),
                signing_secret.to_string(),
            ));
        Ok(hook_id)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

/// Default authorize endpoint for the OAuth user-bind flow.  Self-
/// hosted installs override via `install.extra["platform_base_url"]`
/// at runtime; the trait method here returns the fallback gitlab.com
/// authorize URL.
pub const GITLAB_OAUTH_AUTHORIZE_URL: &str = "https://gitlab.com/oauth/authorize";

/// Default token endpoint for the OAuth user-bind flow.
pub const GITLAB_OAUTH_TOKEN_URL: &str = "https://gitlab.com/oauth/token";

fn gitlab_auth_model() -> InstallationAuthModel {
    InstallationAuthModel::OAuthWithRefresh {
        authorize_url: GITLAB_OAUTH_AUTHORIZE_URL.to_string(),
        token_url: GITLAB_OAUTH_TOKEN_URL.to_string(),
        scopes: vec![
            "openid".to_string(),
            "profile".to_string(),
            "email".to_string(),
        ],
    }
}

impl ConversationalChannel for RealGitLabApiClient {
    fn channel_type(&self) -> &str {
        GITLAB_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }

    fn body_format(&self) -> BodyFormat {
        // GitLab Flavored Markdown is a superset of CommonMark; reuse
        // the existing GfmMarkdown variant since the renderer's
        // CommonMark passthrough is compatible.
        BodyFormat::GfmMarkdown
    }

    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }

    fn auth_model(&self) -> InstallationAuthModel {
        gitlab_auth_model()
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::GITLAB_SIGNATURE_HEADER.to_string(),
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
        // M1 stub.  M2 replaces this with the real Sign-in-with-GitLab
        // authorize URL constructed from the OAuth application's
        // client_id + scopes + a JTI-keyed state parameter.
        OnboardingStrategy::OAuthRedirect {
            url: format!(
                "{GITLAB_OAUTH_AUTHORIZE_URL}?client_id=TODO&state={jwt}&scope=openid+profile+email"
            ),
        }
    }

    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let base = install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITLAB_BASE_URL)
            .trim_end_matches('/');
        base.to_string()
    }

    fn open_room_chat_url(&self, install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        let base = install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITLAB_BASE_URL)
            .trim_end_matches('/');
        Some(format!("{base}/{platform_chat_id}"))
    }

    fn parse_inbound(&self, _raw: &Value) -> Option<InboundMessage> {
        // GitLab events go through `parse_inbound(delivery_id, raw)`
        // (in `events.rs`) and a typed `ParsedGitLabEvent`.  The
        // webhook handler translates that into `ChatInboundMessage`
        // directly.
        None
    }

    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(super::signature::GITLAB_DELIVERY_HEADER))
            .map(|(_, v)| v.clone())
    }
}

impl ConversationalChannel for MockGitLabApiClient {
    fn channel_type(&self) -> &str {
        GITLAB_CHANNEL_TYPE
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
        gitlab_auth_model()
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::GITLAB_SIGNATURE_HEADER.to_string(),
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
                "{GITLAB_OAUTH_AUTHORIZE_URL}?client_id=TODO&state={jwt}&scope=openid+profile+email"
            ),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let base = install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITLAB_BASE_URL)
            .trim_end_matches('/');
        base.to_string()
    }
    fn open_room_chat_url(&self, install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        let base = install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITLAB_BASE_URL)
            .trim_end_matches('/');
        Some(format!("{base}/{platform_chat_id}"))
    }
    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(super::signature::GITLAB_DELIVERY_HEADER))
            .map(|(_, v)| v.clone())
    }
}
