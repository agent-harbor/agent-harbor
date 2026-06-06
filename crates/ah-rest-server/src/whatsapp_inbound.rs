// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp inbound-event dispatcher.
//!
//! The `/api/v1/chat/whatsapp/webhook/{secret}` handler verifies the
//! `X-Hub-Signature-256` HMAC, dedups by `wamid` in
//! `chat_webhook_deliveries`, walks the envelope into one or more
//! [`ParsedWhatsAppEvent`]s, then calls
//! [`WhatsAppInboundDispatcher::dispatch`] for each event.
//!
//! WhatsApp is the seventh `ConversationalChannel` adapter (M1 of the
//! WhatsApp-Channel initiative).  M1 ships a scripted dispatcher that
//! records every event and emits a canned reply via
//! [`WhatsAppApiClient::send_text_message`].  M2's production
//! dispatcher (a) bumps the [`SessionWindowTracker`] on inbound,
//! (b) consults it on outbound, and (c) falls back to a pre-approved
//! template when the 24-hour window has elapsed.

use std::sync::Arc;

use ah_bot_manager::adapters::whatsapp::events::ParsedWhatsAppEvent;
use ah_bot_manager::{ChatOrgInstall, WhatsAppApiClient};

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed WhatsApp event.  Production wires `ProductionWhatsAppDispatcher`
/// (M2); tests inject a [`ScriptedWhatsAppDispatcher`].
#[async_trait::async_trait]
pub trait WhatsAppInboundDispatcher: Send + Sync {
    /// Dispatch one parsed WhatsApp event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// `RealWhatsAppApiClient`; tests: a per-row mock).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedWhatsAppEvent,
        client: Arc<dyn WhatsAppApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row WhatsApp API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated test client (typically a
/// `RealWhatsAppApiClient` whose base URL points at a per-row wiremock
/// server).  Production returns a shared
/// [`ah_bot_manager::RealWhatsAppApiClient`].
pub trait WhatsAppApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn WhatsAppApiClient>;
}

/// Default per-row resolver that returns a single shared client for
/// every install.
pub struct SingleWhatsAppClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn WhatsAppApiClient>,
}

impl WhatsAppApiClientResolver for SingleWhatsAppClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn WhatsAppApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the WhatsApp API client contract takes.  Carries the per-install
/// `access_token`, `phone_number_id`, and `app_secret` into the
/// `extra` map.
///
/// Token handling: M1 stores the access token as plaintext UTF-8 bytes
/// in `access_token_enc` (the test pre-loads it that way).  M2 wires
/// the per-tenant DEK and decrypts before construction.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();
    let token = String::from_utf8(install.access_token_enc.clone())
        .unwrap_or_else(|_| "encrypted".to_string());
    extra.insert("access_token".to_string(), serde_json::Value::String(token));

    let metadata = install.metadata_json();
    if let Some(pni) = metadata.get("phone_number_id").and_then(|v| v.as_str()) {
        extra.insert(
            "phone_number_id".to_string(),
            serde_json::Value::String(pni.to_string()),
        );
    }
    if let Some(secret) = metadata.get("app_secret").and_then(|v| v.as_str()) {
        extra.insert(
            "app_secret".to_string(),
            serde_json::Value::String(secret.to_string()),
        );
    }
    if let Some(business) = metadata.get("business_account_id").and_then(|v| v.as_str()) {
        extra.insert(
            "business_account_id".to_string(),
            serde_json::Value::String(business.to_string()),
        );
    }
    if let Some(display) = metadata.get("display_phone_number").and_then(|v| v.as_str()) {
        extra.insert(
            "display_phone_number".to_string(),
            serde_json::Value::String(display.to_string()),
        );
    }

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: String::new(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

/// Scripted dispatcher for tests: records every event it sees and
/// emits a canned text reply via [`WhatsAppApiClient::send_text_message`].
pub struct ScriptedWhatsAppDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedWhatsAppEvent)>>,
    /// Reply body to send for every event.
    reply_body: String,
}

impl ScriptedWhatsAppDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body` for
    /// every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedWhatsAppEvent)> {
        self.seen.lock().expect("scripted whatsapp dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl WhatsAppInboundDispatcher for ScriptedWhatsAppDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedWhatsAppEvent,
        client: Arc<dyn WhatsAppApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);

        // Record the inbound BEFORE replying so the test sees it even
        // if the outbound send panics.
        self.seen
            .lock()
            .expect("scripted whatsapp dispatcher seen lock")
            .push((install.clone(), event.clone()));

        client
            .send_text_message(&org, &event.sender_phone, &self.reply_body)
            .await
            .map_err(|e| anyhow::anyhow!("send_text_message: {e}"))?;
        Ok(())
    }
}
