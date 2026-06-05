// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear GraphQL client (`LinearApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  All requests POST to a single
//! GraphQL endpoint, by default `https://api.linear.app/graphql`.
//! Production code never overrides the base URL; tests do via
//! [`RealLinearApiClient::with_base_url`].
//!
//! ## OrgInstall conventions
//!
//! Each call takes an `&OrgInstall`.  This adapter reads:
//!
//! - `install.extra["access_token"]` — the OAuth bearer used in the
//!   `Authorization: Bearer ...` header on every GraphQL call.  Tests
//!   inject any non-empty string; production code populates this from
//!   the per-install `chat_org_installs.access_token_enc` envelope-
//!   decrypted at runtime.
//! - `install.extra["bot_handle"]` — the bot's display handle (used
//!   by [`ConversationalChannel::bot_handle`]).

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::complexity::{LinearComplexityTracker, parse_complexity_header};

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, BoundedThread, ChatError, ConversationUnit,
    ConversationalChannel, HeaderMap, InboundMessage, InboundTransport, InstallationAuthModel,
    MentionResolution, OnboardingStrategy, OrgInstall, SecretSource, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const LINEAR_CHANNEL_TYPE: &str = "linear";

/// Canonical Linear GraphQL endpoint.  Production never overrides
/// this; tests use [`RealLinearApiClient::with_base_url`].
pub const DEFAULT_LINEAR_BASE_URL: &str = "https://api.linear.app/graphql";

/// Default authorize endpoint for the OAuth user-bind flow (M2 wires
/// this up; M1 just declares the auth model so the trait compiles).
pub const LINEAR_OAUTH_AUTHORIZE_URL: &str = "https://linear.app/oauth/authorize";

/// Default token endpoint for the OAuth user-bind flow.
pub const LINEAR_OAUTH_TOKEN_URL: &str = "https://api.linear.app/oauth/token";

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Errors returned by [`LinearApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum LinearError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Linear's GraphQL response carried `errors`.
    #[error("Linear API error: {message}")]
    Api {
        /// First error message from Linear's response.
        message: String,
    },
    /// Local protocol violation (missing token, malformed install).
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<reqwest::Error> for LinearError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Linear-Channel M3: response from `POST /oauth/token` (refresh-token
/// grant).  Mirrors the GitLab/GitHub shape so the call-site looks
/// uniform across adapters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearRefreshedToken {
    /// New bearer access token.
    pub access_token: String,
    /// New refresh token (some Linear OAuth configurations rotate, some
    /// don't — the field is always populated from the response when
    /// present and falls back to the input when Linear omits it).
    pub refresh_token: String,
    /// Absolute Unix-seconds expiry.  Computed as `now() + expires_in`.
    pub expires_at: i64,
    /// Seconds-from-now form the OAuth response carried (informational).
    pub expires_in: i64,
}

/// Linear user record.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearUser {
    /// User UUID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Email (optional — depends on scope).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// `displayName` field from Linear's API.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
}

/// Linear comment.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearComment {
    /// Comment UUID.
    pub id: String,
    /// Body in Markdown.
    pub body: String,
    /// Author.
    pub user: LinearUser,
    /// Created-at RFC 3339 string.
    pub created_at: String,
    /// Parent comment UUID (for threaded replies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// Linear issue summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearIssue {
    /// Issue UUID.
    pub id: String,
    /// Display identifier (`"ENG-123"`).
    pub identifier: String,
    /// Title.
    pub title: String,
    /// State name.
    pub state: String,
}

/// Linear team.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearTeam {
    /// Team UUID.
    pub id: String,
    /// Team key (e.g. `"ENG"`).
    pub key: String,
    /// Display name.
    pub name: String,
}

/// Linear workspace membership.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearWorkspaceMembership {
    /// Workspace UUID.
    pub workspace_id: String,
    /// User's role in the workspace.
    pub role: String,
}

/// Recorded `post_comment` / `post_thought` call (used by the mock
/// outbox).  Each variant carries a timestamp so tests can assert
/// the relative ordering of the ack and the final reply.
#[derive(Debug, Clone)]
pub enum LinearCallRecord {
    /// A `commentCreate` mutation.
    PostComment {
        /// Issue UUID.
        issue_id: String,
        /// Body posted.
        body: String,
        /// Parent comment id (for threaded replies).
        parent_id: Option<String>,
        /// Agent session UUID carried with the comment, when known.
        agent_session_id: Option<String>,
        /// Monotonic instant the mock recorded the call.
        recorded_at: std::time::Instant,
    },
    /// An `agentSessionCreate` mutation.
    CreateAgentSession {
        /// Issue UUID.
        issue_id: String,
        /// Recorded session id.
        agent_session_id: String,
        /// Monotonic instant.
        recorded_at: std::time::Instant,
    },
    /// An `agentActivityCreate` mutation with type `thought`.
    PostThought {
        /// Agent session UUID.
        agent_session_id: String,
        /// Thought body.
        body: String,
        /// Monotonic instant.
        recorded_at: std::time::Instant,
    },
}

impl LinearCallRecord {
    /// Monotonic timestamp the mock recorded this call.
    pub fn recorded_at(&self) -> std::time::Instant {
        match self {
            Self::PostComment { recorded_at, .. }
            | Self::CreateAgentSession { recorded_at, .. }
            | Self::PostThought { recorded_at, .. } => *recorded_at,
        }
    }
}

// ---------------------------------------------------------------------------
// LinearApiClient trait
// ---------------------------------------------------------------------------

/// The Linear GraphQL surface AH M1 needs.
#[async_trait]
pub trait LinearApiClient: Send + Sync {
    /// Fetch an issue + its comment tree as a [`BoundedThread`].
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<BoundedThread, LinearError>;

    /// List the comments on an issue (lighter than [`Self::fetch_issue`];
    /// returns the raw comment list, not a `BoundedThread`).
    async fn list_issue_comments(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<Vec<LinearComment>, LinearError>;

    /// Post a comment via the `commentCreate` mutation.  Returns the
    /// new comment's UUID.
    async fn post_comment(
        &self,
        install: &OrgInstall,
        issue_id: &str,
        body: &str,
        parent_id: Option<&str>,
        agent_session_id: Option<&str>,
    ) -> Result<String, LinearError>;

    /// Post a `thought` agent-session activity.
    async fn post_thought(
        &self,
        install: &OrgInstall,
        agent_session_id: &str,
        body: &str,
    ) -> Result<(), LinearError>;

    /// Create an agent session for an issue.  Returns the session
    /// UUID; the dispatcher records it on subsequent `post_comment`
    /// calls so Linear's UI attributes the reply to the session.
    async fn create_agent_session(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<String, LinearError>;

    /// Look up a user record by UUID.
    async fn get_user(
        &self,
        install: &OrgInstall,
        user_id: &str,
    ) -> Result<LinearUser, LinearError>;

    /// List the OAuthed user's workspace memberships.
    async fn get_workspace_memberships(
        &self,
        install: &OrgInstall,
    ) -> Result<Vec<LinearWorkspaceMembership>, LinearError>;

    /// Search issues.
    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<LinearIssue>, LinearError>;

    /// List teams in the OAuthed workspace.
    async fn list_teams(&self, install: &OrgInstall) -> Result<Vec<LinearTeam>, LinearError>;

    /// Linear-Channel M3: refresh the install's OAuth tokens against
    /// Linear's `/oauth/token` endpoint.  Trait-default returns
    /// `Invalid("refresh not supported")` so test mocks that don't
    /// exercise refresh can leave the default.  Real impl uses the
    /// install's stored `oauth_client_id`, `oauth_client_secret`, and
    /// `oauth_refresh_token`.
    async fn refresh_oauth_token(
        &self,
        _install: &OrgInstall,
    ) -> Result<LinearRefreshedToken, LinearError> {
        Err(LinearError::Invalid(
            "refresh_oauth_token not supported".into(),
        ))
    }

    /// Downcast support.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`LinearApiClient`] talking to
/// `https://api.linear.app/graphql`.
#[derive(Debug, Clone)]
pub struct RealLinearApiClient {
    base_url: String,
    oauth_token_url: String,
    client: reqwest::Client,
    user_agent: String,
    /// Linear-Channel M3: optional shared complexity tracker.  When set,
    /// every GraphQL response's `X-RateLimit-Complexity-Used` header is
    /// recorded against the install id; the supervisor consults the
    /// tracker before dispatching new webhook deliveries.
    complexity_tracker: Option<Arc<LinearComplexityTracker>>,
}

impl Default for RealLinearApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealLinearApiClient {
    /// Construct a new client against the canonical Linear endpoint.
    pub fn new() -> Self {
        Self {
            base_url: DEFAULT_LINEAR_BASE_URL.to_string(),
            oauth_token_url: LINEAR_OAUTH_TOKEN_URL.to_string(),
            client: reqwest::Client::new(),
            user_agent: "agent-harbor-linear-adapter/1".to_string(),
            complexity_tracker: None,
        }
    }

    /// Override the GraphQL endpoint URL (tests inject wiremock here).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Override the OAuth `/oauth/token` endpoint (tests inject
    /// wiremock here).
    pub fn with_oauth_token_url(mut self, url: impl Into<String>) -> Self {
        self.oauth_token_url = url.into();
        self
    }

    /// Override the `User-Agent` header.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Linear-Channel M3: attach a shared complexity tracker.  Every
    /// subsequent GraphQL response's complexity-used header records
    /// against the per-install rolling-hour window.  Clones share the
    /// same tracker via [`Arc`].
    pub fn with_complexity_tracker(mut self, tracker: Arc<LinearComplexityTracker>) -> Self {
        self.complexity_tracker = Some(tracker);
        self
    }

    fn access_token(install: &OrgInstall) -> Result<String, LinearError> {
        install
            .extra
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(|| {
                LinearError::Invalid("install missing access_token in extra metadata".to_string())
            })
    }

    async fn graphql(&self, install: &OrgInstall, body: Value) -> Result<Value, LinearError> {
        let token = Self::access_token(install)?;
        let resp = self
            .client
            .post(&self.base_url)
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        // Linear-Channel M3: snapshot rate-limit headers BEFORE
        // consuming the response body so we can record complexity
        // points regardless of whether the response is a success or an
        // error.  This is the only seam where the adapter sees Linear's
        // per-request complexity-points usage.
        let complexity_used: Option<u64> = {
            let mut hmap: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for (k, v) in resp.headers().iter() {
                if let Ok(vs) = v.to_str() {
                    hmap.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                }
            }
            parse_complexity_header(&hmap)
        };
        let bytes = resp.bytes().await?;
        if let (Some(tracker), Some(points)) = (self.complexity_tracker.as_ref(), complexity_used) {
            tracker.record_request(&install.id, points);
        }
        if !status.is_success() {
            let message: String = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str().map(String::from)))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(LinearError::Api { message });
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| LinearError::Http(format!("non-JSON Linear response: {e}")))?;
        if let Some(errors) = value.get("errors").and_then(Value::as_array) {
            if !errors.is_empty() {
                let msg = errors
                    .iter()
                    .filter_map(|e| e.get("message").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(LinearError::Api {
                    message: format!("GraphQL errors: {msg}"),
                });
            }
        }
        Ok(value)
    }

    /// Linear-Channel M3: low-level refresh-token grant against the
    /// configured OAuth `/oauth/token` endpoint.  Reads
    /// `install.extra["oauth_client_id"]`,
    /// `install.extra["oauth_client_secret"]`, and
    /// `install.extra["oauth_refresh_token"]`; on success returns the
    /// rotated `(access_token, refresh_token, expires_at)` triple.
    async fn refresh_oauth_token_inner(
        &self,
        install: &OrgInstall,
    ) -> Result<LinearRefreshedToken, LinearError> {
        let client_id = install
            .extra
            .get("oauth_client_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| LinearError::Invalid("install missing oauth_client_id in extra".into()))?
            .to_string();
        let client_secret = install
            .extra
            .get("oauth_client_secret")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                LinearError::Invalid("install missing oauth_client_secret in extra".into())
            })?
            .to_string();
        let refresh_token = install
            .extra
            .get("oauth_refresh_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                LinearError::Invalid("install missing oauth_refresh_token in extra".into())
            })?
            .to_string();

        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
        ];
        let resp = self
            .client
            .post(&self.oauth_token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .await
            .map_err(|e| LinearError::Http(e.to_string()))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| LinearError::Http(e.to_string()))?;
        if !status.is_success() {
            let message: String = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("error_description")
                        .or_else(|| v.get("error"))
                        .and_then(|m| m.as_str().map(String::from))
                })
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(LinearError::Api { message });
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| LinearError::Http(format!("non-JSON refresh response: {e}")))?;
        let access_token = value
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| LinearError::Http("refresh response missing access_token".into()))?
            .to_string();
        let new_refresh = value
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or(refresh_token);
        let expires_in =
            value.get("expires_in").and_then(Value::as_i64).unwrap_or(60 * 60 * 24 * 7);
        let expires_at = Utc::now().timestamp() + expires_in;
        Ok(LinearRefreshedToken {
            access_token,
            refresh_token: new_refresh,
            expires_at,
            expires_in,
        })
    }
}

#[async_trait]
impl LinearApiClient for RealLinearApiClient {
    async fn fetch_issue(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<BoundedThread, LinearError> {
        let body = super::graphql::build_issue_query(issue_id);
        let value = self.graphql(install, body).await?;
        super::graphql::parse_thread_response(&value, super::graphql::DEFAULT_THREAD_BUDGET, None)
    }

    async fn list_issue_comments(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<Vec<LinearComment>, LinearError> {
        let body = super::graphql::build_issue_query(issue_id);
        let value = self.graphql(install, body).await?;
        let nodes = value
            .pointer("/data/issue/comments/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(nodes.into_iter().map(parse_linear_comment).collect())
    }

    async fn post_comment(
        &self,
        install: &OrgInstall,
        issue_id: &str,
        body: &str,
        parent_id: Option<&str>,
        _agent_session_id: Option<&str>,
    ) -> Result<String, LinearError> {
        let mut input = serde_json::json!({
            "issueId": issue_id,
            "body": body,
        });
        if let Some(pid) = parent_id {
            input.as_object_mut().unwrap().insert(
                "parentId".to_string(),
                serde_json::Value::String(pid.to_string()),
            );
        }
        let query = serde_json::json!({
            "query": "mutation CommentCreate($input: CommentCreateInput!) { commentCreate(input: $input) { success comment { id } } }",
            "variables": { "input": input },
        });
        let value = self.graphql(install, query).await?;
        let id = value
            .pointer("/data/commentCreate/comment/id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(id)
    }

    async fn post_thought(
        &self,
        install: &OrgInstall,
        agent_session_id: &str,
        body: &str,
    ) -> Result<(), LinearError> {
        let query = serde_json::json!({
            "query": "mutation AgentActivityCreate($input: AgentActivityCreateInput!) { agentActivityCreate(input: $input) { success } }",
            "variables": {
                "input": {
                    "agentSessionId": agent_session_id,
                    "type": "thought",
                    "body": body,
                }
            },
        });
        let _ = self.graphql(install, query).await?;
        Ok(())
    }

    async fn create_agent_session(
        &self,
        install: &OrgInstall,
        issue_id: &str,
    ) -> Result<String, LinearError> {
        let query = serde_json::json!({
            "query": "mutation AgentSessionCreate($input: AgentSessionCreateInput!) { agentSessionCreate(input: $input) { success agentSession { id } } }",
            "variables": {
                "input": { "issueId": issue_id }
            },
        });
        let value = self.graphql(install, query).await?;
        let id = value
            .pointer("/data/agentSessionCreate/agentSession/id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(id)
    }

    async fn get_user(
        &self,
        install: &OrgInstall,
        user_id: &str,
    ) -> Result<LinearUser, LinearError> {
        let query = serde_json::json!({
            "query": "query User($id: String!) { user(id: $id) { id name email displayName } }",
            "variables": { "id": user_id },
        });
        let value = self.graphql(install, query).await?;
        let node = value
            .pointer("/data/user")
            .cloned()
            .ok_or_else(|| LinearError::Http("missing data.user node".to_string()))?;
        Ok(parse_linear_user(&node))
    }

    async fn get_workspace_memberships(
        &self,
        install: &OrgInstall,
    ) -> Result<Vec<LinearWorkspaceMembership>, LinearError> {
        let query = serde_json::json!({
            "query": "query Viewer { viewer { id organizationMemberships { nodes { id organization { id } } } } }",
            "variables": {},
        });
        let value = self.graphql(install, query).await?;
        let nodes = value
            .pointer("/data/viewer/organizationMemberships/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(nodes
            .into_iter()
            .map(|n| LinearWorkspaceMembership {
                workspace_id: n
                    .pointer("/organization/id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                role: n.get("role").and_then(Value::as_str).unwrap_or("member").to_string(),
            })
            .collect())
    }

    async fn search_issues(
        &self,
        install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<LinearIssue>, LinearError> {
        let body = serde_json::json!({
            "query": "query SearchIssues($q: String!) { issues(filter: { title: { contains: $q } }, first: 20) { nodes { id identifier title state { name } } } }",
            "variables": { "q": query },
        });
        let value = self.graphql(install, body).await?;
        let nodes = value
            .pointer("/data/issues/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(nodes
            .into_iter()
            .map(|n| LinearIssue {
                id: n.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                identifier: n.get("identifier").and_then(Value::as_str).unwrap_or("").to_string(),
                title: n.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                state: n.pointer("/state/name").and_then(Value::as_str).unwrap_or("").to_string(),
            })
            .collect())
    }

    async fn list_teams(&self, install: &OrgInstall) -> Result<Vec<LinearTeam>, LinearError> {
        let query = serde_json::json!({
            "query": "query Teams { teams(first: 100) { nodes { id key name } } }",
            "variables": {},
        });
        let value = self.graphql(install, query).await?;
        let nodes = value
            .pointer("/data/teams/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(nodes
            .into_iter()
            .map(|n| LinearTeam {
                id: n.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                key: n.get("key").and_then(Value::as_str).unwrap_or("").to_string(),
                name: n.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            })
            .collect())
    }

    async fn refresh_oauth_token(
        &self,
        install: &OrgInstall,
    ) -> Result<LinearRefreshedToken, LinearError> {
        self.refresh_oauth_token_inner(install).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn parse_linear_user(value: &Value) -> LinearUser {
    LinearUser {
        id: value.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        name: value.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        email: value.get("email").and_then(Value::as_str).map(String::from),
        display_name: value.get("displayName").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

fn parse_linear_comment(value: Value) -> LinearComment {
    LinearComment {
        id: value.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        body: value.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        user: value.get("user").map(parse_linear_user).unwrap_or_default(),
        created_at: value.get("createdAt").and_then(Value::as_str).unwrap_or("").to_string(),
        parent_id: value
            .pointer("/parent/id")
            .and_then(Value::as_str)
            .map(String::from)
            .filter(|s| !s.is_empty()),
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`LinearApiClient`] for tests.
#[derive(Debug, Clone, Default)]
pub struct MockLinearApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    threads: Mutex<std::collections::HashMap<String, BoundedThread>>,
    users: Mutex<std::collections::HashMap<String, LinearUser>>,
    issues: Mutex<std::collections::HashMap<String, LinearIssue>>,
    teams: Mutex<Vec<LinearTeam>>,
    memberships: Mutex<Vec<LinearWorkspaceMembership>>,
    comments: Mutex<std::collections::HashMap<String, Vec<LinearComment>>>,
    outbox: Mutex<Vec<LinearCallRecord>>,
    next_comment_seq: Mutex<u64>,
    next_thought_seq: Mutex<u64>,
    agent_session_id: Mutex<Option<String>>,
    post_comment_delay: Mutex<Duration>,
    post_thought_delay: Mutex<Duration>,
    refresh_response: Mutex<Option<Result<LinearRefreshedToken, LinearError>>>,
}

impl MockLinearApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `post_comment`, `create_agent_session`,
    /// `post_thought` call.
    pub fn outbox(&self) -> Vec<LinearCallRecord> {
        self.inner.outbox.lock().expect("mock outbox lock").clone()
    }

    /// Convenience: snapshot of just the `post_thought` records.
    pub fn recorded_thoughts(&self) -> Vec<LinearCallRecord> {
        self.outbox()
            .into_iter()
            .filter(|r| matches!(r, LinearCallRecord::PostThought { .. }))
            .collect()
    }

    /// Convenience: snapshot of just the `post_comment` records.
    pub fn recorded_comments(&self) -> Vec<LinearCallRecord> {
        self.outbox()
            .into_iter()
            .filter(|r| matches!(r, LinearCallRecord::PostComment { .. }))
            .collect()
    }

    /// Seed the [`BoundedThread`] [`Self::fetch_issue`] returns for
    /// `issue_id`.
    pub fn set_thread(&self, issue_id: &str, thread: BoundedThread) {
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .insert(issue_id.to_string(), thread);
    }

    /// Seed the agent session id [`Self::create_agent_session`]
    /// returns.  When unset the mock synthesizes a fresh UUID-ish id
    /// per call.
    pub fn set_agent_session_id(&self, id: String) {
        *self.inner.agent_session_id.lock().expect("mock session id lock") = Some(id);
    }

    /// Inject an artificial delay in front of [`Self::post_comment`].
    /// Used by the heartbeat test to simulate slow LLM round-trips.
    pub fn set_post_comment_delay(&self, delay: Duration) {
        *self.inner.post_comment_delay.lock().expect("mock comment delay lock") = delay;
    }

    /// Inject an artificial delay in front of [`Self::post_thought`].
    pub fn set_post_thought_delay(&self, delay: Duration) {
        *self.inner.post_thought_delay.lock().expect("mock thought delay lock") = delay;
    }

    /// Seed a user record.
    pub fn set_user(&self, user: LinearUser) {
        self.inner.users.lock().expect("mock users lock").insert(user.id.clone(), user);
    }

    /// Seed an issue record (used by `search_issues` callers).
    pub fn set_issue(&self, issue: LinearIssue) {
        self.inner
            .issues
            .lock()
            .expect("mock issues lock")
            .insert(issue.id.clone(), issue);
    }

    /// Seed the teams list.
    pub fn set_teams(&self, teams: Vec<LinearTeam>) {
        *self.inner.teams.lock().expect("mock teams lock") = teams;
    }

    /// Seed the workspace memberships list.
    pub fn set_workspace_memberships(&self, list: Vec<LinearWorkspaceMembership>) {
        *self.inner.memberships.lock().expect("mock memberships lock") = list;
    }

    /// Seed the response [`Self::refresh_oauth_token`] returns.
    /// Tests inject either a success ([`LinearRefreshedToken`]) or a
    /// failure ([`LinearError`]) to exercise the M3 refresh path.
    pub fn set_refresh_response(&self, response: Result<LinearRefreshedToken, LinearError>) {
        *self.inner.refresh_response.lock().expect("mock refresh response lock") = Some(response);
    }

    /// Seed the comments list (for [`Self::list_issue_comments`]).
    pub fn set_comments(&self, issue_id: &str, comments: Vec<LinearComment>) {
        self.inner
            .comments
            .lock()
            .expect("mock comments lock")
            .insert(issue_id.to_string(), comments);
    }

    fn next_comment_id(&self) -> String {
        let mut seq = self.inner.next_comment_seq.lock().expect("comment seq lock");
        *seq += 1;
        format!("comment-mock-{:06}", *seq)
    }

    fn next_session_id(&self) -> String {
        if let Some(id) = self.inner.agent_session_id.lock().expect("session id lock").clone() {
            return id;
        }
        let mut seq = self.inner.next_thought_seq.lock().expect("session seq lock");
        *seq += 1;
        format!("agent-session-mock-{:06}", *seq)
    }
}

#[async_trait]
impl LinearApiClient for MockLinearApiClient {
    async fn fetch_issue(
        &self,
        _install: &OrgInstall,
        issue_id: &str,
    ) -> Result<BoundedThread, LinearError> {
        self.inner
            .threads
            .lock()
            .expect("mock threads lock")
            .get(issue_id)
            .cloned()
            .ok_or_else(|| LinearError::Api {
                message: format!("no scripted thread for {issue_id}"),
            })
    }

    async fn list_issue_comments(
        &self,
        _install: &OrgInstall,
        issue_id: &str,
    ) -> Result<Vec<LinearComment>, LinearError> {
        Ok(self
            .inner
            .comments
            .lock()
            .expect("mock comments lock")
            .get(issue_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn post_comment(
        &self,
        _install: &OrgInstall,
        issue_id: &str,
        body: &str,
        parent_id: Option<&str>,
        agent_session_id: Option<&str>,
    ) -> Result<String, LinearError> {
        let delay = *self.inner.post_comment_delay.lock().expect("mock comment delay lock");
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let id = self.next_comment_id();
        let record = LinearCallRecord::PostComment {
            issue_id: issue_id.to_string(),
            body: body.to_string(),
            parent_id: parent_id.map(String::from),
            agent_session_id: agent_session_id.map(String::from),
            recorded_at: std::time::Instant::now(),
        };
        self.inner.outbox.lock().expect("mock outbox lock").push(record);
        Ok(id)
    }

    async fn post_thought(
        &self,
        _install: &OrgInstall,
        agent_session_id: &str,
        body: &str,
    ) -> Result<(), LinearError> {
        let delay = *self.inner.post_thought_delay.lock().expect("mock thought delay lock");
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let record = LinearCallRecord::PostThought {
            agent_session_id: agent_session_id.to_string(),
            body: body.to_string(),
            recorded_at: std::time::Instant::now(),
        };
        self.inner.outbox.lock().expect("mock outbox lock").push(record);
        Ok(())
    }

    async fn create_agent_session(
        &self,
        _install: &OrgInstall,
        issue_id: &str,
    ) -> Result<String, LinearError> {
        let id = self.next_session_id();
        let record = LinearCallRecord::CreateAgentSession {
            issue_id: issue_id.to_string(),
            agent_session_id: id.clone(),
            recorded_at: std::time::Instant::now(),
        };
        self.inner.outbox.lock().expect("mock outbox lock").push(record);
        Ok(id)
    }

    async fn get_user(
        &self,
        _install: &OrgInstall,
        user_id: &str,
    ) -> Result<LinearUser, LinearError> {
        self.inner
            .users
            .lock()
            .expect("mock users lock")
            .get(user_id)
            .cloned()
            .ok_or_else(|| LinearError::Api {
                message: format!("no scripted user for {user_id}"),
            })
    }

    async fn get_workspace_memberships(
        &self,
        _install: &OrgInstall,
    ) -> Result<Vec<LinearWorkspaceMembership>, LinearError> {
        Ok(self.inner.memberships.lock().expect("mock memberships lock").clone())
    }

    async fn search_issues(
        &self,
        _install: &OrgInstall,
        query: &str,
    ) -> Result<Vec<LinearIssue>, LinearError> {
        let map = self.inner.issues.lock().expect("mock issues lock");
        Ok(map
            .values()
            .filter(|i| query.is_empty() || i.title.contains(query) || i.identifier.contains(query))
            .cloned()
            .collect())
    }

    async fn list_teams(&self, _install: &OrgInstall) -> Result<Vec<LinearTeam>, LinearError> {
        Ok(self.inner.teams.lock().expect("mock teams lock").clone())
    }

    async fn refresh_oauth_token(
        &self,
        _install: &OrgInstall,
    ) -> Result<LinearRefreshedToken, LinearError> {
        let scripted =
            self.inner.refresh_response.lock().expect("mock refresh response lock").clone();
        match scripted {
            Some(r) => r,
            None => Err(LinearError::Invalid(
                "MockLinearApiClient::refresh_oauth_token: no scripted response".into(),
            )),
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

fn linear_auth_model() -> InstallationAuthModel {
    InstallationAuthModel::OAuthWithRefresh {
        authorize_url: LINEAR_OAUTH_AUTHORIZE_URL.to_string(),
        token_url: LINEAR_OAUTH_TOKEN_URL.to_string(),
        scopes: vec![
            "read".to_string(),
            "write".to_string(),
            "issues:create".to_string(),
            "comments:create".to_string(),
            "app:mentionable".to_string(),
            "app:assignable".to_string(),
        ],
    }
}

fn linear_webhook_scheme() -> WebhookSignatureScheme {
    WebhookSignatureScheme::HmacSha256 {
        header: super::signature::LINEAR_SIGNATURE_HEADER.to_string(),
        secret_source: SecretSource::OrgInstall,
    }
}

/// Helper: derive the "thinking…" thought body the adapter posts on
/// invocation ack.
const ACK_THOUGHT_BODY: &str = "Thinking…";

impl ConversationalChannel for RealLinearApiClient {
    fn channel_type(&self) -> &str {
        LINEAR_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }

    fn body_format(&self) -> BodyFormat {
        BodyFormat::GfmMarkdown
    }

    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::EventDriven
    }

    fn auth_model(&self) -> InstallationAuthModel {
        linear_auth_model()
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        linear_webhook_scheme()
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
                "{LINEAR_OAUTH_AUTHORIZE_URL}?client_id=TODO&state={jwt}&scope=read+write"
            ),
        }
    }

    fn open_user_chat_url(&self, _install: &OrgInstall) -> String {
        "https://linear.app".to_string()
    }

    fn open_room_chat_url(&self, _install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        Some(format!("https://linear.app/issue/{platform_chat_id}"))
    }

    fn parse_inbound(&self, _raw: &Value) -> Option<InboundMessage> {
        // Linear events flow through `parse_inbound(raw)` in `events.rs`
        // and a typed `ParsedLinearEvent`; the webhook handler does the
        // translation.
        None
    }

    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        // Linear publishes its idempotency key as `webhookId` in the
        // body, not in a header.  The webhook handler reads it from
        // the parsed envelope.
        None
    }

    fn acknowledge_invocation<'a>(
        &'a self,
        install: &'a OrgInstall,
        inbound: &'a InboundMessage,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<String>, ChatError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let issue_id =
                inbound.thread_ref.clone().unwrap_or_else(|| inbound.platform_chat_id.clone());
            if issue_id.is_empty() {
                return Ok(None);
            }
            let session_id = LinearApiClient::create_agent_session(self, install, &issue_id)
                .await
                .map_err(|e| ChatError::Transport(e.to_string()))?;
            LinearApiClient::post_thought(self, install, &session_id, ACK_THOUGHT_BODY)
                .await
                .map_err(|e| ChatError::Transport(e.to_string()))?;
            Ok(Some(session_id))
        })
    }
}

impl ConversationalChannel for MockLinearApiClient {
    fn channel_type(&self) -> &str {
        LINEAR_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::BoundedThread
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::GfmMarkdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::EventDriven
    }
    fn auth_model(&self) -> InstallationAuthModel {
        linear_auth_model()
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        linear_webhook_scheme()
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
                "{LINEAR_OAUTH_AUTHORIZE_URL}?client_id=TODO&state={jwt}&scope=read+write"
            ),
        }
    }
    fn open_user_chat_url(&self, _install: &OrgInstall) -> String {
        "https://linear.app".to_string()
    }
    fn open_room_chat_url(&self, _install: &OrgInstall, platform_chat_id: &str) -> Option<String> {
        Some(format!("https://linear.app/issue/{platform_chat_id}"))
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }
    fn acknowledge_invocation<'a>(
        &'a self,
        install: &'a OrgInstall,
        inbound: &'a InboundMessage,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<String>, ChatError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let issue_id =
                inbound.thread_ref.clone().unwrap_or_else(|| inbound.platform_chat_id.clone());
            if issue_id.is_empty() {
                return Ok(None);
            }
            let session_id = LinearApiClient::create_agent_session(self, install, &issue_id)
                .await
                .map_err(|e| ChatError::Transport(e.to_string()))?;
            LinearApiClient::post_thought(self, install, &session_id, ACK_THOUGHT_BODY)
                .await
                .map_err(|e| ChatError::Transport(e.to_string()))?;
            Ok(Some(session_id))
        })
    }
}
