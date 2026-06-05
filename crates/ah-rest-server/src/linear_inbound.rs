// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear inbound-event dispatcher.
//!
//! The `/api/v1/chat/linear/webhook/{secret}` handler verifies the
//! `Linear-Signature` HMAC, dedups by `webhookId`, parses the
//! envelope into a [`ParsedLinearEvent`], then calls
//! [`LinearInboundDispatcher::dispatch`] to route the event.
//!
//! Linear is the first `MentionResolution::EventDriven` adapter +
//! the first to exercise the `AgentSessionLifecycle` (10-second
//! `thought` activity deadline).  The dispatcher path therefore:
//!
//! 1. Calls [`acknowledge_invocation`] on the M1 path (within ~100 ms
//!    of receiving the inbound).  This fires `agentSessionCreate` +
//!    the initial `agentActivityCreate` `thought` so Linear's UI
//!    shows the bot "thinking" before the LLM round-trip starts.
//! 2. Kicks off the LLM round-trip in a background task.  When the
//!    round-trip exceeds the user-facing "thinking" expectation,
//!    periodic heartbeat thoughts (~10 s cadence) keep the session
//!    alive in Linear's UI.
//! 3. Once the reply is ready, calls `commentCreate` on the issue,
//!    propagating `parentId` when the triggering comment lived inside
//!    an existing reply tree.
//!
//! M1 ships [`ScriptedLinearDispatcher`] (records inbounds + emits a
//! canned reply via the supplied API client); M2 will ship the
//! production-shaped variant.
//!
//! [`acknowledge_invocation`]: ah_bot_manager::ConversationalChannel::acknowledge_invocation

use ah_bot_manager::adapters::linear::events::ParsedLinearEvent;
use ah_bot_manager::{ChatOrgInstall, LinearApiClient};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Linear-Channel M2: comment-body command parsers
// ---------------------------------------------------------------------------

/// Linear-Channel M2: return `Some(token)` when the comment body
/// contains `/connect <token>` somewhere (the Linear project-bind
/// Flow A trigger).  Tolerates leading `@bot` mentions and arbitrary
/// surrounding markdown — Linear comments don't have a clean
/// "command" model the way Slack slash-commands do, so we scan the
/// text for the canonical `/connect <token>` form.
pub fn parse_linear_connect_command(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        // Strip leading `@bot` mention if present.
        let after_mention = match trimmed.split_once(char::is_whitespace) {
            Some((first, rest)) if first.starts_with('@') => rest.trim_start(),
            _ => trimmed,
        };
        if let Some(rest) = after_mention.strip_prefix("/connect") {
            let arg = rest.trim();
            // Skip numeric pickers (handled by
            // [`parse_linear_picker_number`]).
            if arg.is_empty() || arg.parse::<usize>().is_ok() {
                continue;
            }
            return Some(arg.to_string());
        }
    }
    None
}

/// Linear-Channel M2: return `true` when the comment body is a bare
/// `/connect` invocation (no argument), the Flow B trigger.
pub fn is_bare_linear_connect_command(content: &str) -> bool {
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

/// Linear-Channel M2: parse a comment as a Flow-B picker selection.
/// Accepts `/connect <N>` (with optional `@bot` prefix) or a bare
/// `<N>` reply.  Returns `None` for anything else (including
/// `/connect <jwt>` which routes through
/// [`parse_linear_connect_command`]).
pub fn parse_linear_picker_number(content: &str) -> Option<usize> {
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
/// parsed Linear event.  Production wires the M2+ production
/// variant; tests inject a [`ScriptedLinearDispatcher`].
#[async_trait::async_trait]
pub trait LinearInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Linear event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// real client; tests: a per-row mock).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedLinearEvent,
        client: Arc<dyn LinearApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Linear API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated `MockLinearApiClient`;
/// production returns a shared `RealLinearApiClient`.
pub trait LinearApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn LinearApiClient>;
}

/// Default per-row resolver returning a single shared client.
pub struct SingleLinearClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn LinearApiClient>,
}

impl LinearApiClientResolver for SingleLinearClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn LinearApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the Linear API client expects.  Carries the per-install OAuth
/// access token + bot handle into the `extra` map so the adapter can
/// authenticate.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();
    let metadata = install.metadata_json();

    if let Some(token) = metadata.get("access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
    }
    if let Some(token) = metadata.get("oauth_access_token").and_then(|v| v.as_str()) {
        if !token.is_empty() {
            extra.insert(
                "access_token".to_string(),
                serde_json::Value::String(token.to_string()),
            );
        }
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

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: metadata
            .get("bot_handle")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

/// Tuning knobs for [`ScriptedLinearDispatcher`].  Defaults to a
/// 10-second heartbeat cadence (production semantics); tests inject
/// shorter cadences to keep wall-clock test time bounded.
#[derive(Debug, Clone, Copy)]
pub struct LinearDispatcherTiming {
    /// Inter-heartbeat interval — the dispatcher posts a fresh
    /// `thought` activity every `heartbeat_interval` while the LLM
    /// round-trip is in flight.
    pub heartbeat_interval: std::time::Duration,
}

impl Default for LinearDispatcherTiming {
    fn default() -> Self {
        Self {
            heartbeat_interval: std::time::Duration::from_secs(10),
        }
    }
}

/// Scripted dispatcher for tests: records every event it sees, fires
/// the `acknowledge_invocation` thought activity, runs an optional
/// LLM-simulating delay, and posts a canned `commentCreate` reply.
pub struct ScriptedLinearDispatcher {
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedLinearEvent)>>,
    reply_body: String,
    timing: LinearDispatcherTiming,
    /// Optional artificial round-trip delay between the ack and the
    /// final comment.  Tests use this to drive the heartbeat path.
    llm_delay: std::sync::Mutex<std::time::Duration>,
}

impl ScriptedLinearDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body`
    /// for every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
            timing: LinearDispatcherTiming::default(),
            llm_delay: std::sync::Mutex::new(std::time::Duration::ZERO),
        })
    }

    /// Build a scripted dispatcher with a custom heartbeat cadence.
    /// Tests use a short cadence (e.g. 100 ms) so the heartbeat path
    /// finishes promptly.
    pub fn with_timing(reply_body: impl Into<String>, timing: LinearDispatcherTiming) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
            timing,
            llm_delay: std::sync::Mutex::new(std::time::Duration::ZERO),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedLinearEvent)> {
        self.seen.lock().expect("scripted linear dispatcher seen lock").clone()
    }

    /// Inject an artificial LLM round-trip delay between the ack and
    /// the final `commentCreate`.
    pub fn set_llm_delay(&self, delay: std::time::Duration) {
        *self.llm_delay.lock().expect("llm delay lock") = delay;
    }
}

#[async_trait::async_trait]
impl LinearInboundDispatcher for ScriptedLinearDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedLinearEvent,
        client: Arc<dyn LinearApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);
        self.seen
            .lock()
            .expect("scripted linear dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // Step 1: acknowledge_invocation runs on the main path, so the
        // ack happens before the LLM round-trip kicks off.  Linear's
        // 10-second SLA is measured from the webhook delivery to the
        // first thought; the dispatcher must therefore post the
        // thought before yielding to the LLM future.
        let session_id = client
            .create_agent_session(&org, &event.issue_id)
            .await
            .map_err(|e| anyhow::anyhow!("create_agent_session: {e}"))?;
        client
            .post_thought(&org, &session_id, "Thinking…")
            .await
            .map_err(|e| anyhow::anyhow!("post_thought (ack): {e}"))?;

        // Step 2: kick off the heartbeat task that fires periodic
        // thoughts while the LLM is in flight.
        let llm_delay = *self.llm_delay.lock().expect("llm delay lock");
        let heartbeat_interval = self.timing.heartbeat_interval;
        let hb_client = client.clone();
        let hb_org = org.clone();
        let hb_session = session_id.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(heartbeat_interval).await;
                let _ = hb_client.post_thought(&hb_org, &hb_session, "still thinking…").await;
            }
        });

        // Step 3: simulate the LLM round-trip (M1 just sleeps; M2+
        // hands the inbound to the agent).
        if !llm_delay.is_zero() {
            tokio::time::sleep(llm_delay).await;
        }

        // Step 4: post the canned reply.  Preserve parent threading
        // when the triggering comment lived inside an existing reply
        // tree (Linear's threaded UX).
        let parent_id = event.comment_parent_id.as_deref().or(event.comment_id.as_deref());
        let _ = client
            .post_comment(
                &org,
                &event.issue_id,
                &self.reply_body,
                parent_id,
                Some(&session_id),
            )
            .await
            .map_err(|e| anyhow::anyhow!("post_comment: {e}"))?;

        heartbeat.abort();
        let _ = heartbeat.await;
        Ok(())
    }
}
