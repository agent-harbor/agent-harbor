// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip inbound-event dispatcher.
//!
//! The `/api/v1/chat/zulip/webhook/{secret}` handler verifies the URL
//! shared-secret against `install_metadata.webhook_secret`, dedups by
//! `message.id` in `chat_webhook_deliveries`, parses the Zulip Generic
//! webhook envelope into a [`ParsedZulipEvent`] via
//! [`ah_bot_manager::adapters::zulip::parse_inbound`], then calls
//! [`ZulipInboundDispatcher::dispatch`] to route the event.
//!
//! Zulip is the ninth `ConversationalChannel` adapter (M1 of the
//! Zulip-Channel initiative).  M1 ships a scripted dispatcher that
//! records every event and emits a canned reply via either
//! [`ZulipApiClient::send_message_stream`] (preserving the inbound's
//! `subject`/topic so the reply threads correctly) or
//! [`ZulipApiClient::send_message_dm`] (for private-message inbounds).

use ah_bot_manager::adapters::zulip::events::{ParsedZulipChatKind, ParsedZulipEvent};
use ah_bot_manager::{ChatOrgInstall, ZulipApiClient};
use std::sync::Arc;

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed Zulip event.  M1's scope is the smoke round-trip; M2 wires
/// the production-shaped dispatcher (binding lookup + classifier).
#[async_trait::async_trait]
pub trait ZulipInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Zulip event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// `RealZulipApiClient`; tests: a per-row client pointed at a
    /// wiremock instance).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Zulip API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated test client (typically a
/// `RealZulipApiClient` whose base URL points at a per-row wiremock
/// server).  Production returns a shared
/// [`ah_bot_manager::RealZulipApiClient`].
pub trait ZulipApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn ZulipApiClient>;
}

/// Default per-row resolver that returns a single shared client for
/// every install.
pub struct SingleZulipClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn ZulipApiClient>,
}

impl ZulipApiClientResolver for SingleZulipClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn ZulipApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the Zulip API client contract takes.  Carries the per-install
/// `platform_base_url`, `bot_email`, `bot_api_key`, and `bot_full_name`
/// into the `extra` map.
///
/// Token handling: M1 stores the API key as plaintext UTF-8 bytes in
/// `access_token_enc` (the test pre-loads it that way).  M2 wires the
/// per-tenant DEK and decrypts before construction.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();

    // Per-install base URL is REQUIRED for Zulip — the URL prefix is
    // per-realm (`https://<org>.zulipchat.com` or self-hosted).
    if let Some(base_url) = install.platform_base_url.as_deref() {
        if !base_url.is_empty() {
            extra.insert(
                "platform_base_url".to_string(),
                serde_json::Value::String(base_url.to_string()),
            );
        }
    }

    // The API key (carried as plaintext UTF-8 in M1).
    let api_key = String::from_utf8(install.access_token_enc.clone())
        .unwrap_or_else(|_| "encrypted".to_string());
    extra.insert(
        "bot_api_key".to_string(),
        serde_json::Value::String(api_key),
    );

    let metadata = install.metadata_json();
    if let Some(email) = metadata.get("bot_email").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_email".to_string(),
            serde_json::Value::String(email.to_string()),
        );
    }
    if let Some(full_name) = metadata.get("bot_full_name").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_full_name".to_string(),
            serde_json::Value::String(full_name.to_string()),
        );
    }

    let bot_handle = metadata
        .get("bot_full_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle,
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

/// Test scripted dispatcher: records every event it sees and emits a
/// canned reply via the supplied API client.  Stream messages reply
/// via `send_message_stream` preserving the inbound's `subject` (so
/// the reply threads in the same topic).  DMs reply via
/// `send_message_dm` to the original sender.
///
/// Used by `zulip_m1_wiremock_inbound_to_outbound` to validate the
/// webhook → dispatch → API-client round-trip.
pub struct ScriptedZulipDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedZulipEvent)>>,
    /// Reply body to send for every event.
    reply_body: String,
}

impl ScriptedZulipDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body` for
    /// every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedZulipEvent)> {
        self.seen
            .lock()
            .expect("scripted zulip dispatcher seen lock")
            .clone()
    }
}

#[async_trait::async_trait]
impl ZulipInboundDispatcher for ScriptedZulipDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);

        // Record the inbound BEFORE replying so the test sees it even
        // if the outbound send panics.
        self.seen
            .lock()
            .expect("scripted zulip dispatcher seen lock")
            .push((install.clone(), event.clone()));

        match event.chat_kind {
            ParsedZulipChatKind::Stream => {
                // Stream message: reply preserving the inbound's
                // `subject` / topic.  This is the M1 verification's
                // central invariant — the reply threads correctly.
                client
                    .send_message_stream(
                        &org,
                        &event.stream_name,
                        &event.topic,
                        &self.reply_body,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("send_message_stream: {e}"))?;
            }
            ParsedZulipChatKind::Private => {
                // DM: reply directly to the sender.  For group DMs the
                // recipient list would include every participant minus
                // the bot — M1 keeps it simple and replies to the
                // single inbound sender.
                client
                    .send_message_dm(&org, &[event.sender_id], &self.reply_body)
                    .await
                    .map_err(|e| anyhow::anyhow!("send_message_dm: {e}"))?;
            }
        }
        Ok(())
    }
}
