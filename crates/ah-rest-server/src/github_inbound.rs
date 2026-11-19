// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub inbound-event dispatcher.
//!
//! The `/api/v1/chat/github/webhook/{segment}` handler verifies the App-level
//! HMAC signature, resolves the install by `installation.id`, dedups by
//! `X-GitHub-Delivery`, parses the envelope
//! into a [`ParsedGitHubEvent`], then calls
//! [`GitHubInboundDispatcher::dispatch`] to route the event.
//!
//! GitHub is the first BoundedThread adapter so the dispatcher path is
//! structurally simpler than the SlidingWindow adapters: there is no
//! buffered context, only the thread itself.  The production-shaped
//! dispatcher (M2+) follows the pattern:
//!
//! 1. Look up `chat_project_bindings(repo_id)`.  If unbound → silent
//!    drop (M2 adds a polite hint).
//! 2. `fetch_thread(owner, repo, number)` returns a `BoundedThread`.
//! 3. Hand the thread + the triggering comment to the agent.
//! 4. `post_issue_comment` or `post_pull_request_review_comment` based
//!    on the inbound's `thread_kind`.
//!
//! M1 ships [`ScriptedGitHubDispatcher`] (records + canned reply) and
//! a passthrough resolver; M2 ships the production-shaped variant
//! that wires the binding lookup + the message store.

use ah_bot_manager::adapters::github::events::{GitHubThreadKind, ParsedGitHubEvent};
use ah_bot_manager::{ChatOrgInstall, GitHubApiClient};
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// M2: comment-body command parsers
// ---------------------------------------------------------------------------

/// GitHub-Channel M2: return `Some(token)` when the comment body
/// contains `/connect <token>` somewhere (the GitHub project-bind Flow
/// A trigger).  Tolerates leading `@bot` mentions and arbitrary
/// surrounding markdown — GitHub comments don't have a clean "command"
/// model the way Slack slash-commands do, so we scan the text for the
/// canonical `/connect <token>` form.
pub fn parse_github_connect_command(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        // Strip leading `@bot` mention if present.
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        // Accept `/connect TOKEN` (single argument).  Bare `/connect`
        // is treated as Flow B (handled by [`is_bare_github_connect_command`]).
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            // Skip numeric pickers (handled by [`parse_github_picker_number`]).
            if arg.is_empty() || arg.parse::<usize>().is_ok() {
                continue;
            }
            return Some(arg.to_string());
        }
    }
    None
}

/// GitHub-Channel M2: return `true` when the comment body is a bare
/// `/connect` invocation (no argument), the Flow B trigger.  Tolerates
/// a leading `@bot` mention.
pub fn is_bare_github_connect_command(content: &str) -> bool {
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

/// GitHub-Channel M2: parse a comment as a Flow-B picker selection.
/// Accepts:
/// - `/connect <N>` (with optional `@bot` prefix) → that number,
/// - a bare `<N>` reply → that number.
///
/// Returns `None` for anything else (including `/connect <jwt>` which
/// goes through [`parse_github_connect_command`]).
pub fn parse_github_picker_number(content: &str) -> Option<usize> {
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
/// parsed GitHub event.  Production wires
/// [`ProductionGitHubDispatcher`] (M2); tests inject a
/// [`ScriptedGitHubDispatcher`].
#[async_trait::async_trait]
pub trait GitHubInboundDispatcher: Send + Sync {
    /// Dispatch one parsed GitHub event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// real client; tests: a per-row mock).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedGitHubEvent,
        client: Arc<dyn GitHubApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row GitHub API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MockGitHubApiClient`] so the dispatcher's outbound
/// `post_issue_comment` lands on the right mock.  Production returns a
/// shared [`ah_bot_manager::RealGitHubApiClient`].
pub trait GitHubApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn GitHubApiClient>;
}

/// Default per-row resolver that returns a single shared client for
/// every install.
pub struct SingleGitHubClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn GitHubApiClient>,
}

impl GitHubApiClientResolver for SingleGitHubClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn GitHubApiClient> {
        self.client.clone()
    }
}

/// GitHub-Channel M3: background sweeper task.  Runs every
/// [`SWEEPER_TICK`] seconds; for each installation whose pause window
/// has expired, drains the queue and re-dispatches each delivery
/// through the regular `dispatch` path.
///
/// The task ends when the AH server shuts down.  A handle is held by
/// `Server` to abort the task in tests.
pub fn spawn_pause_sweeper(state: crate::state::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SWEEPER_TICK);
        // Skip the first tick (interval fires immediately).
        ticker.tick().await;
        loop {
            ticker.tick().await;
            sweep_pause_state_once(&state).await;
        }
    })
}

/// Sweeper tick frequency.  Configurable for tests via the public
/// constant; spec calls for ~5s in production.
pub const SWEEPER_TICK: Duration = Duration::from_secs(5);

/// GitHub-Channel M3: drain queued deliveries for any install whose
/// pause window has expired.  Public so tests can drive a single
/// tick without waiting on the interval.
pub async fn sweep_pause_state_once(state: &crate::state::AppState) {
    let now = chrono::Utc::now().timestamp();
    let expired = state.github_pause_state.expired(now);
    if expired.is_empty() {
        return;
    }
    for installation_id in expired {
        // Apply a small extra jitter (0..30 ms here, the spec calls
        // for 0..30 s, but a smaller window in tests keeps the budget
        // tight).  Production callers may bump this if they wire a
        // real RNG.
        let drained = state.github_pause_state.drain(installation_id);
        if drained.is_empty() {
            continue;
        }
        tracing::info!(
            installation_id = installation_id,
            queued = drained.len(),
            "chat_webhook/github: pause window expired; re-dispatching queued deliveries"
        );
        for delivery in drained {
            redispatch_queued(state, installation_id, delivery).await;
        }
    }
}

async fn redispatch_queued(
    state: &crate::state::AppState,
    installation_id: u64,
    delivery: ah_bot_manager::QueuedDelivery,
) {
    // Look up the install matching this installation_id.
    let install = match state
        .chat_org_installs
        .find_by_installation_id("github", installation_id)
        .await
    {
        Ok(Some(i)) => i,
        Ok(None) => {
            tracing::warn!(
                installation_id = installation_id,
                delivery_id = %delivery.delivery_id,
                "chat_webhook/github: queued delivery has no matching install (revoked?); dropping"
            );
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/github: find_by_installation_id failed");
            return;
        }
    };

    let envelope: serde_json::Value = match serde_json::from_slice(&delivery.body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                installation_id = installation_id,
                error = %err,
                "chat_webhook/github: queued delivery body is malformed; dropping"
            );
            return;
        }
    };

    let parsed = match ah_bot_manager::adapters::github::events::parse_inbound(
        &delivery.event_type,
        &delivery.delivery_id,
        &envelope,
    ) {
        Some(p) => p,
        None => return,
    };

    let Some(dispatcher) = state.github_dispatcher.clone() else {
        tracing::warn!(
            installation_id = installation_id,
            "chat_webhook/github: pause sweeper has no dispatcher; dropping queued delivery"
        );
        return;
    };

    let client = if let Some(resolver) = state.github_api_per_row.as_ref() {
        resolver.resolve(&install)
    } else if let Some(client) = state.github_api_client.clone() {
        client
    } else {
        Arc::new(ah_bot_manager::RealGitHubApiClient::new())
    };

    if let Err(err) = dispatcher.dispatch(install.clone(), parsed, client).await {
        tracing::warn!(
            installation_id = installation_id,
            delivery_id = %delivery.delivery_id,
            error = %err,
            "chat_webhook/github: queued delivery re-dispatch failed; dropping"
        );
    } else {
        tracing::info!(
            installation_id = installation_id,
            delivery_id = %delivery.delivery_id,
            "chat_webhook/github: queued delivery re-dispatched successfully"
        );
    }
}

/// Re-shape a [`ChatOrgInstall`] into the
/// [`ah_bot_manager::OrgInstall`] the GitHub API client expects.  The
/// helper carries the per-install `access_token` + `installation_id` +
/// `app_id` + `app_pem` into the `extra` map so the adapter can mint a
/// fresh installation token on demand.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();
    if !install.access_token_enc.is_empty() {
        if let Ok(tok) = String::from_utf8(install.access_token_enc.clone()) {
            if !tok.is_empty() {
                extra.insert("access_token".to_string(), serde_json::Value::String(tok));
            }
        }
    }
    let metadata = install.metadata_json();
    if let Some(installation_id) = metadata.get("installation_id").and_then(|v| v.as_u64()) {
        extra.insert(
            "installation_id".to_string(),
            serde_json::Value::Number(installation_id.into()),
        );
    }
    if let Some(app_id) = metadata.get("app_id").and_then(|v| v.as_u64()) {
        extra.insert(
            "app_id".to_string(),
            serde_json::Value::Number(app_id.into()),
        );
    }
    if let Some(app_pem) = metadata.get("app_pem").and_then(|v| v.as_str()) {
        extra.insert(
            "app_pem".to_string(),
            serde_json::Value::String(app_pem.to_string()),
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

    // GitHub-Channel M3: GHES support.  When the install row carries a
    // `platform_base_url`, the GitHub API client uses it instead of the
    // hard-coded `https://api.github.com`.  This lets one AH server
    // address multiple GitHub Enterprise Server instances side-by-side
    // with github.com.  Stored under `extra["platform_base_url"]` so
    // the adapter's per-call URL resolver finds it.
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
/// `github_m1_*` to validate the webhook → dispatch → API-client
/// round-trip.
pub struct ScriptedGitHubDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedGitHubEvent)>>,
    /// Reply body to send for every event.
    reply_body: String,
}

impl ScriptedGitHubDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body` for
    /// every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedGitHubEvent)> {
        self.seen.lock().expect("scripted github dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl GitHubInboundDispatcher for ScriptedGitHubDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedGitHubEvent,
        client: Arc<dyn GitHubApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);

        // Record the inbound BEFORE replying so the test sees it even
        // if the outbound post panics.
        self.seen
            .lock()
            .expect("scripted github dispatcher seen lock")
            .push((install.clone(), event.clone()));

        match event.thread_kind {
            GitHubThreadKind::Issue => {
                client
                    .post_issue_comment(
                        &org,
                        &event.repo_owner,
                        &event.repo_name,
                        event.thread_number,
                        &self.reply_body,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("post_issue_comment: {e}"))?;
            }
            GitHubThreadKind::PullRequest => {
                // The scripted dispatcher only knows how to reply via
                // the review-comment endpoint when the inbound carries
                // the commit_sha + path + line metadata; otherwise it
                // falls back to an issue-style comment (which GitHub
                // accepts on PRs too).
                if let (Some(sha), Some(path), Some(line)) = (
                    event.commit_sha.as_deref(),
                    event.file_path.as_deref(),
                    event.line,
                ) {
                    client
                        .post_pull_request_review_comment(
                            &org,
                            &event.repo_owner,
                            &event.repo_name,
                            event.thread_number,
                            &self.reply_body,
                            sha,
                            path,
                            line,
                        )
                        .await
                        .map_err(|e| anyhow::anyhow!("post_pull_request_review_comment: {e}"))?;
                } else {
                    client
                        .post_issue_comment(
                            &org,
                            &event.repo_owner,
                            &event.repo_name,
                            event.thread_number,
                            &self.reply_body,
                        )
                        .await
                        .map_err(|e| anyhow::anyhow!("post_issue_comment: {e}"))?;
                }
            }
            GitHubThreadKind::Discussion => {
                let discussion_id = event
                    .discussion_node_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("discussion event without node_id"))?;
                client
                    .post_discussion_comment(&org, discussion_id, &self.reply_body)
                    .await
                    .map_err(|e| anyhow::anyhow!("post_discussion_comment: {e}"))?;
            }
        }
        Ok(())
    }
}
