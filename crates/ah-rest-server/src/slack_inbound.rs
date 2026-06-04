// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack inbound-event dispatcher (M1 of the Slack-Chat initiative).
//!
//! The `/api/v1/chat/slack/webhook/{secret}` handler verifies the
//! HMAC signature, parses the Slack Events API envelope into a
//! [`ParsedSlackEvent`] via
//! [`ah_bot_manager::adapters::slack::parse_inbound`], then calls
//! [`SlackInboundDispatcher::dispatch`] to route the event to the
//! per-tenant bot worker.
//!
//! M1 ships:
//! - the trait + a [`ScriptedSlackDispatcher`] for tests.
//! - no production wiring — that lands in M2/M3 once OAuth installs
//!   exist and the per-bot supervisor learns to spawn Slack workers.
//!   For M1 the trait is `None` on `AppState` and the webhook handler
//!   short-circuits to a 202 (accepted, not yet routed) for inbound
//!   events when no dispatcher is registered.  Tests inject a
//!   scripted dispatcher.

use ah_bot_manager::adapters::slack::events::ParsedSlackEvent;
use ah_bot_manager::{ChatOrgInstall, SlackApiClient};
use std::sync::Arc;

/// Trait implemented by the per-bot worker that processes Slack
/// inbound events.  M1's scope is the smoke round-trip; in
/// production this is the dispatcher analogue of
/// [`crate::channel_inbound::ChannelInboundDispatcher`].
#[async_trait::async_trait]
pub trait SlackInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Slack event for the named install.
    ///
    /// Implementations:
    /// - persist the event to `channel_messages` (M3+),
    /// - resolve the per-room or per-user binding,
    /// - hand the event to the LLM,
    /// - and send the reply via the supplied
    ///   [`SlackApiClient`].
    ///
    /// `client` is supplied so the dispatcher uses the same per-row
    /// API client the test resolver injected — the production path
    /// shares a single [`ah_bot_manager::RealSlackApiClient`] across
    /// installs because they differ only by per-call `OrgInstall`.
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Slack API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MockSlackApiClient`] so the webhook handler's
/// outbound `chat.postMessage` lands on the right mock.  Production
/// returns a shared [`ah_bot_manager::RealSlackApiClient`].
pub trait SlackApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.  Implementations may
    /// inspect `install.id` or `install.platform_org_id` to pick a
    /// row-specific mock.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn SlackApiClient>;
}

/// Test scripted dispatcher: records every event it sees and emits
/// a fixed reply via the supplied API client.
///
/// Used by `slack_m1_inbound_to_outbound` to validate the
/// webhook → dispatch → API-client round-trip.
pub struct ScriptedSlackDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedSlackEvent)>>,
    /// Reply text to send for every event.  Rendered as a single
    /// `section` block by the test handler.
    reply_text: String,
}

impl ScriptedSlackDispatcher {
    /// Build a scripted dispatcher that replies with `reply_text` for
    /// every inbound event.
    pub fn new(reply_text: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_text: reply_text.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedSlackEvent)> {
        self.seen.lock().expect("scripted dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl SlackInboundDispatcher for ScriptedSlackDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        // Re-shape the install into the OrgInstall the API client
        // contract takes.  M1: the bot token is carried in
        // `install.access_token_enc` as plaintext bytes (the test
        // pre-loads it that way).
        let mut extra = std::collections::HashMap::new();
        // The mock client ignores the token; the real client reads
        // `extra.access_token`.  Decode the bytes as UTF-8 — fall
        // back to a placeholder when invalid (tests don't care).
        let token = String::from_utf8(install.access_token_enc.clone())
            .unwrap_or_else(|_| "xoxb-test-token".to_string());
        extra.insert("access_token".to_string(), serde_json::Value::String(token));
        extra.insert(
            "team_id".to_string(),
            serde_json::Value::String(install.platform_org_id.clone()),
        );
        let org = ah_bot_manager::OrgInstall {
            id: install.id.to_string(),
            channel_type: install.channel_type.clone(),
            bot_handle: String::new(),
            tenant_id: install.tenant_id.clone(),
            extra,
        };

        // Record the inbound for later assertion BEFORE replying so
        // the test sees it even if `post_message` panics.
        self.seen
            .lock()
            .expect("scripted dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // Render the canned reply as a single Block Kit section.
        let blocks =
            ah_bot_manager::adapters::slack::block_kit::render_markdown_to_blocks(&self.reply_text);

        let _ts = client
            .post_message(
                &org,
                &event.channel,
                &blocks,
                Some(&self.reply_text),
                event.thread_ts.as_deref(),
            )
            .await?;
        Ok(())
    }
}

/// Default per-row resolver that returns a single shared mock for
/// every install.  Wraps a single `Arc<dyn SlackApiClient>`.
pub struct SingleSlackClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn SlackApiClient>,
}

impl SlackApiClientResolver for SingleSlackClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn SlackApiClient> {
        self.client.clone()
    }
}
