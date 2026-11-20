// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab inbound-event dispatcher.
//!
//! The `/api/v1/chat/gitlab/webhook/{install_id}/{secret}` handler verifies the
//! HMAC signature (modern `webhook-signature` or legacy
//! `X-Gitlab-Token`), dedups by `webhook-id`, parses the envelope
//! into a [`ParsedGitLabEvent`], then calls
//! [`GitLabInboundDispatcher::dispatch`] to route the event.
//!
//! GitLab is the second BoundedThread adapter (after GitHub) so the
//! dispatcher path mirrors the GitHub one:
//!
//! 1. Look up `chat_project_bindings(project_id)`.  If unbound →
//!    silent drop (M2 adds a polite hint).
//! 2. `fetch_issue` / `fetch_merge_request` / `fetch_epic` returns a
//!    `BoundedThread`.
//! 3. Hand the thread + the triggering note to the agent.
//! 4. `post_note` (top-level) or `post_discussion_note` (when
//!    threaded inside an existing discussion) based on the inbound's
//!    `discussion_id`.
//!
//! M1 ships [`ScriptedGitLabDispatcher`] (records + canned reply) and
//! a passthrough resolver; M2 will ship the production-shaped variant.

use ah_bot_manager::adapters::gitlab::events::ParsedGitLabEvent;
use ah_bot_manager::{
    ChatOrgInstall, ChatOrgInstallStore, GitLabApiClient, GitLabError, GitLabIssuableKind,
    GitLabRefreshedToken,
};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// M3: needs_reauth queue + per-install OAuth refresh locks
// ---------------------------------------------------------------------------

/// GitLab-Channel M3: one delivery queued behind an install whose
/// OAuth refresh has failed (`install_metadata.needs_reauth == true`).
/// Stored verbatim so the drain after re-auth can re-dispatch via the
/// regular webhook path.
#[derive(Debug, Clone)]
pub struct QueuedGitLabDelivery {
    /// `webhook-id` header value.  Used for the dedup-table lookup the
    /// drain repeats on re-dispatch.
    pub delivery_id: String,
    /// Raw webhook body bytes.  Re-parsed at drain time.
    pub body: Vec<u8>,
}

/// GitLab-Channel M3: shared per-install reauth queue.  When the
/// adapter detects an expired/revoked OAuth refresh token (401 from
/// `/oauth/token`), the install row's `install_metadata.needs_reauth`
/// flag flips to `true` and inbound webhooks are queued here instead
/// of being dispatched.  The admin re-runs the install flow; on
/// success, the queue is drained.
#[derive(Debug, Default)]
pub struct GitLabReauthQueue {
    queues: Mutex<HashMap<i64, VecDeque<QueuedGitLabDelivery>>>,
}

impl GitLabReauthQueue {
    /// Construct an empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue a delivery for `install_id`.
    pub fn enqueue(&self, install_id: i64, delivery: QueuedGitLabDelivery) {
        let mut queues = self.queues.lock().expect("gitlab reauth queue lock");
        queues.entry(install_id).or_default().push_back(delivery);
    }

    /// Drain (and clear) the queue for `install_id`.
    pub fn drain(&self, install_id: i64) -> Vec<QueuedGitLabDelivery> {
        let mut queues = self.queues.lock().expect("gitlab reauth queue lock");
        queues
            .remove(&install_id)
            .map(|q| q.into_iter().collect::<Vec<_>>())
            .unwrap_or_default()
    }

    /// Current queue depth for `install_id` (test-only).
    pub fn queue_len(&self, install_id: i64) -> usize {
        let queues = self.queues.lock().expect("gitlab reauth queue lock");
        queues.get(&install_id).map(|q| q.len()).unwrap_or(0)
    }
}

/// GitLab-Channel M3: per-install Mutex registry used to coalesce
/// concurrent OAuth `refresh_oauth_token` attempts.  When two webhook
/// dispatches both notice the access token is about to expire and try
/// to refresh, only one actually hits `/oauth/token`; the other waits
/// on the per-install mutex and then reads the already-rotated tokens
/// from the install row.
#[derive(Debug, Default)]
pub struct GitLabRefreshLocks {
    inner: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
}

impl GitLabRefreshLocks {
    /// Construct an empty lock registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get-or-lazily-insert the mutex for `install_id`.  Held by the
    /// caller across the refresh round-trip + the metadata persist
    /// call.
    pub fn lock_for(&self, install_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut inner = self.inner.lock().expect("gitlab refresh locks");
        inner
            .entry(install_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

// ---------------------------------------------------------------------------
// M2: comment-body command parsers
// ---------------------------------------------------------------------------

/// GitLab-Channel M2: return `Some(token)` when the comment body
/// contains `/connect <token>` somewhere (Flow A trigger).  Tolerates
/// leading `@bot` mentions and arbitrary surrounding markdown.
/// Numeric arguments (`/connect 1`) are treated as Flow B picker
/// selections and return `None` here.
pub fn parse_gitlab_connect_command(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            // Skip numeric picker selections (handled by
            // [`parse_gitlab_picker_number`]).
            if arg.is_empty() || arg.parse::<usize>().is_ok() {
                continue;
            }
            return Some(arg.to_string());
        }
    }
    None
}

/// GitLab-Channel M2: return `true` when the note body is a bare
/// `/connect` invocation (no argument), the Flow B trigger.
/// Tolerates a leading `@bot` mention.
pub fn is_bare_gitlab_connect_command(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let tail = rest.trim();
            if tail.is_empty() {
                return true;
            }
        }
    }
    false
}

/// GitLab-Channel M2: parse a note as a Flow-B picker selection.
/// Accepts `/connect <N>` (with optional `@bot` prefix) or a bare
/// `<N>` reply.  Returns `None` for anything else.
pub fn parse_gitlab_picker_number(content: &str) -> Option<usize> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Ok(n) = trimmed.parse::<usize>() {
            return Some(n);
        }
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            if let Ok(n) = arg.parse::<usize>() {
                return Some(n);
            }
        }
    }
    None
}

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed GitLab event.  Production wires the M2+ production variant;
/// tests inject a [`ScriptedGitLabDispatcher`].
#[async_trait::async_trait]
pub trait GitLabInboundDispatcher: Send + Sync {
    /// Dispatch one parsed GitLab event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// real client; tests: a per-row mock).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedGitLabEvent,
        client: Arc<dyn GitLabApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row GitLab API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MockGitLabApiClient`] so the dispatcher's
/// outbound `post_note` lands on the right mock.  Production returns
/// a shared [`ah_bot_manager::RealGitLabApiClient`].
pub trait GitLabApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn GitLabApiClient>;
}

/// Default per-row resolver that returns a single shared client for
/// every install.
pub struct SingleGitLabClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn GitLabApiClient>,
}

impl GitLabApiClientResolver for SingleGitLabClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn GitLabApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the GitLab API client expects.  The helper carries the per-install
/// `group_access_token` + OAuth credentials + `platform_base_url`
/// override into the `extra` map so the adapter can authenticate +
/// route requests correctly.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let metadata = install.metadata_json();
    install_to_org_with_metadata(install, &metadata)
}

/// Same as [`install_to_org`] but accepts an already-decoded metadata
/// JSON.  Used by the decrypt-on-read dispatch path which decrypts the
/// envelope-encrypted OAuth tokens into the plaintext field names this
/// helper reads, before constructing the [`ah_bot_manager::OrgInstall`].
pub fn install_to_org_with_metadata(
    install: &ChatOrgInstall,
    metadata: &serde_json::Value,
) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();

    if let Some(token) = metadata.get("group_access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "group_access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(token) = metadata.get("oauth_access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "oauth_access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(token) = metadata.get("oauth_refresh_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "oauth_refresh_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(id) = metadata.get("oauth_client_id").and_then(|v| v.as_str()) {
        if !id.is_empty() {
            extra.insert(
                "oauth_client_id".to_string(),
                serde_json::Value::String(id.to_string()),
            );
        }
    }
    if let Some(secret) = metadata.get("oauth_client_secret").and_then(|v| v.as_str()) {
        if !secret.is_empty() {
            extra.insert(
                "oauth_client_secret".to_string(),
                serde_json::Value::String(secret.to_string()),
            );
        }
    }
    if let Some(expires_at) = metadata.get("oauth_expires_at").and_then(|v| v.as_i64()) {
        extra.insert(
            "oauth_expires_at".to_string(),
            serde_json::Value::Number(expires_at.into()),
        );
    }
    if let Some(handle) = metadata.get("bot_handle").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_handle".to_string(),
            serde_json::Value::String(handle.to_string()),
        );
    }
    extra.insert(
        "platform_org_id".to_string(),
        serde_json::Value::String(install.platform_org_id.clone()),
    );

    // GitLab-Channel M1: per-tenant base URL is MANDATORY for self-
    // hosted installs and overrides the adapter's default
    // `https://gitlab.com`.  Stored under `extra["platform_base_url"]`
    // so the adapter's per-call URL resolver finds it.
    if let Some(base_url) = install.platform_base_url.as_deref() {
        if !base_url.is_empty() {
            extra.insert(
                "platform_base_url".to_string(),
                serde_json::Value::String(base_url.to_string()),
            );
        }
    }

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: metadata
            .get("bot_handle")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        org_id: install.org_id.clone(),
        extra,
    }
}

/// Scripted dispatcher for tests: records every event it sees and
/// emits a canned reply via the supplied API client.  Used by
/// `gitlab_m1_*` to validate the webhook → dispatch → API-client
/// round-trip.
pub struct ScriptedGitLabDispatcher {
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedGitLabEvent)>>,
    reply_body: String,
    /// GitLab-Channel M3: when set, every `dispatch` call returns
    /// `Err` so the webhook handler exercises the
    /// auto-disable-monitoring path.  Set via
    /// [`Self::set_always_fail`].
    always_fail: std::sync::Mutex<bool>,
}

impl ScriptedGitLabDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body` for
    /// every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
            always_fail: std::sync::Mutex::new(false),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedGitLabEvent)> {
        self.seen.lock().expect("scripted gitlab dispatcher seen lock").clone()
    }

    /// GitLab-Channel M3: flip the dispatcher's "always fail" mode so
    /// every subsequent `dispatch` returns `Err`.  Used by
    /// `gitlab_webhook_auto_disable_alert` to drive the
    /// consecutive-failure counter past the degraded and
    /// permanent-disable thresholds.
    pub fn set_always_fail(&self, fail: bool) {
        *self.always_fail.lock().expect("always_fail lock") = fail;
    }
}

#[async_trait::async_trait]
impl GitLabInboundDispatcher for ScriptedGitLabDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedGitLabEvent,
        client: Arc<dyn GitLabApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);

        // Record the inbound BEFORE replying so the test sees it even
        // if the outbound post panics.
        self.seen
            .lock()
            .expect("scripted gitlab dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // GitLab-Channel M3: synthetic-failure mode for the
        // auto-disable-monitoring test.
        if *self.always_fail.lock().expect("always_fail lock") {
            return Err(anyhow::anyhow!("scripted dispatcher: always_fail mode"));
        }

        let kind: GitLabIssuableKind = event.thread_kind.into();
        // Epics route under group_id; issue/MR under project_id.
        let owner_id = match kind {
            GitLabIssuableKind::Epic => event.group_id,
            _ => event.project_id,
        };

        if let Some(discussion_id) = event.discussion_id.as_deref() {
            client
                .post_discussion_note(
                    &org,
                    owner_id,
                    event.thread_iid,
                    discussion_id,
                    &self.reply_body,
                    kind,
                )
                .await
                .map_err(|e| anyhow::anyhow!("post_discussion_note: {e}"))?;
        } else {
            client
                .post_note(&org, owner_id, event.thread_iid, &self.reply_body, kind)
                .await
                .map_err(|e| anyhow::anyhow!("post_note: {e}"))?;
        }
        Ok(())
    }
}

/// GitLab-Channel M3: refresh an install's OAuth tokens with
/// concurrency-coalescing + persistence.
///
/// The function acquires the per-install Mutex from `locks` so
/// concurrent callers for the same install coalesce into a single
/// network round-trip.  The winning caller hits `/oauth/token` via
/// `client.refresh_oauth_token`, persists the rotated
/// `(access_token, refresh_token, expires_at)` triple atomically to
/// `install_metadata` via `installs.update_install_metadata`, then
/// releases the lock.  The losing caller re-reads the install row
/// after the lock releases and returns the already-rotated tokens
/// from metadata.
///
/// On a `GitLabError::NeedsReauth` from the refresh round-trip the
/// install row's metadata is updated with `needs_reauth = true` so
/// the webhook handler queues subsequent deliveries.
pub async fn refresh_oauth_token_with_persistence(
    client: &Arc<dyn GitLabApiClient>,
    installs: &ChatOrgInstallStore,
    locks: &GitLabRefreshLocks,
    install_id: i64,
) -> Result<GitLabRefreshedToken, GitLabError> {
    let lock = locks.lock_for(install_id);
    let _guard = lock.lock().await;

    // Re-read the install AFTER acquiring the lock so the losing
    // caller sees the rotated tokens written by the winner.
    let install = installs
        .get_by_id(install_id)
        .await
        .map_err(|e| GitLabError::Http(format!("get_by_id: {e}")))?
        .ok_or_else(|| GitLabError::Invalid(format!("install {install_id} not found")))?;
    let metadata = install.metadata_json();

    // Coalesce: if a recent refresh already rotated the tokens
    // (within ~5 s, well inside the OAuth refresh buffer), reuse them.
    let cached_expires_at = metadata.get("oauth_expires_at").and_then(|v| v.as_i64()).unwrap_or(0);
    let cached_access = metadata
        .get("oauth_access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let cached_refresh = metadata
        .get("oauth_refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let now = chrono::Utc::now().timestamp();
    if !cached_access.is_empty()
        && cached_expires_at
            > now + ah_bot_manager::adapters::gitlab::auth::OAUTH_REFRESH_BUFFER_SECS
    {
        return Ok(GitLabRefreshedToken {
            access_token: cached_access,
            refresh_token: cached_refresh,
            expires_at: cached_expires_at,
            expires_in: cached_expires_at - now,
        });
    }

    let org = install_to_org(&install);
    let result = client.refresh_oauth_token(&org).await;
    match result {
        Ok(refreshed) => {
            // Persist the rotated tokens atomically.
            let mut map = match metadata {
                serde_json::Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            map.insert(
                "oauth_access_token".to_string(),
                serde_json::Value::String(refreshed.access_token.clone()),
            );
            map.insert(
                "oauth_refresh_token".to_string(),
                serde_json::Value::String(refreshed.refresh_token.clone()),
            );
            map.insert(
                "oauth_expires_at".to_string(),
                serde_json::Value::Number(refreshed.expires_at.into()),
            );
            // Clear any prior reauth flag — we just successfully
            // refreshed.
            map.remove("needs_reauth");
            installs
                .update_install_metadata(install_id, &serde_json::Value::Object(map))
                .await
                .map_err(|e| GitLabError::Http(format!("update_install_metadata: {e}")))?;
            Ok(refreshed)
        }
        Err(GitLabError::NeedsReauth) => {
            // Flip the install's needs_reauth flag so the webhook
            // handler queues subsequent deliveries.
            let mut map = match metadata {
                serde_json::Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            map.insert("needs_reauth".to_string(), serde_json::Value::Bool(true));
            map.insert(
                "last_error".to_string(),
                serde_json::Value::String("oauth_refresh_token rejected".to_string()),
            );
            installs
                .update_install_metadata(install_id, &serde_json::Value::Object(map))
                .await
                .map_err(|e| GitLabError::Http(format!("update_install_metadata: {e}")))?;
            Err(GitLabError::NeedsReauth)
        }
        Err(e) => Err(e),
    }
}
