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
//!
//! M2 adds [`ProductionWhatsAppDispatcher`], which wraps an inner
//! "scripted" dispatcher (the agent-reply path) with:
//!
//!   * `/bind <token>` slash-command parsing → consume the start-token
//!     JWT, insert a `chat_user_bindings` row keyed by the sender's
//!     E.164 phone, send a confirmation reply.
//!   * Sender-allowlist enforcement: unbound senders either receive a
//!     friendly hint reply (when `install_metadata.send_unbound_hint`
//!     is set) or are dropped silently.
//!   * Outbound session-window enforcement: each agent reply checks
//!     [`SessionWindowTracker::is_in_session`] before calling
//!     `send_text_message`.  Outside the window, the dispatcher falls
//!     back to the pre-approved template named in
//!     `install_metadata.agent_reply_template` (or logs a WARN +
//!     drops the message when no template is configured).

use std::sync::Arc;

use ah_bot_manager::adapters::whatsapp::events::ParsedWhatsAppEvent;
use ah_bot_manager::adapters::whatsapp::TemplateParameter as WhatsAppTemplateParameter;
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall, ChatOrgInstallStore, JtiSeenSet,
    SessionWindowTracker, StartTokenError, StartTokenSigner, WhatsAppApiClient, WhatsAppTemplate,
};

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

// ---------------------------------------------------------------------------
// M2 ProductionWhatsAppDispatcher
// ---------------------------------------------------------------------------

/// Production WhatsApp dispatcher.  Wraps an inner "agent reply"
/// dispatcher (which fires the user-facing model invocation) with the
/// M2 policy layer:
///
/// 1. **`/bind <token>` slash command**: parses the message text,
///    consumes the start-token JWT against the
///    [`StartTokenSigner`] + [`JtiSeenSet`], inserts the binding row
///    keyed by the sender's E.164 phone, and sends a confirmation
///    reply.  Replayed tokens drop silently (no reply, no insert).
///
/// 2. **Sender-allowlist enforcement**: when the message is not a
///    `/bind` command, look up the binding by `(channel_type="whatsapp",
///    platform_user_id=<sender_phone>)`.  Unbound senders either
///    receive a hint reply (when `install_metadata.send_unbound_hint`
///    is true) or are dropped silently.
///
/// 3. **24-hour session-window enforcement on outbound**: every reply
///    the production dispatcher emits — confirmation, hint, or inner
///    agent reply — first checks
///    [`SessionWindowTracker::is_in_session`].  Out-of-window replies
///    fall back to the pre-approved template named in
///    `install_metadata.agent_reply_template` (or are dropped with a
///    WARN log when no template is configured).
pub struct ProductionWhatsAppDispatcher {
    inner: Arc<dyn WhatsAppInboundDispatcher>,
    start_token_signer: Arc<StartTokenSigner>,
    start_token_seen: Arc<dyn JtiSeenSet>,
    chat_bindings: Arc<ChatBindingStore>,
    chat_org_installs: Arc<ChatOrgInstallStore>,
    session_tracker: Arc<SessionWindowTracker>,
    /// Optional clock for tests; production uses `chrono::Utc::now()`.
    now_fn: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl ProductionWhatsAppDispatcher {
    /// Construct the production dispatcher.  `inner` is the agent-
    /// reply path (typically a scripted-or-real dispatcher that fires
    /// the model invocation).  The remaining handles come from
    /// `AppState`.
    pub fn new(
        inner: Arc<dyn WhatsAppInboundDispatcher>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        chat_bindings: Arc<ChatBindingStore>,
        chat_org_installs: Arc<ChatOrgInstallStore>,
        session_tracker: Arc<SessionWindowTracker>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            start_token_signer,
            start_token_seen,
            chat_bindings,
            chat_org_installs,
            session_tracker,
            now_fn: Arc::new(|| chrono::Utc::now().timestamp()),
        })
    }

    /// Inject a fake clock for tests.
    pub fn with_clock(
        self: Arc<Self>,
        now_fn: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: self.inner.clone(),
            start_token_signer: self.start_token_signer.clone(),
            start_token_seen: self.start_token_seen.clone(),
            chat_bindings: self.chat_bindings.clone(),
            chat_org_installs: self.chat_org_installs.clone(),
            session_tracker: self.session_tracker.clone(),
            now_fn,
        })
    }

    fn now(&self) -> i64 {
        (self.now_fn)()
    }

    /// Attempt to parse a `/bind <token>` slash command (with or
    /// without the leading slash).  Returns the bare token when
    /// present, `None` otherwise.
    pub fn parse_bind_command(text: &str) -> Option<&str> {
        let trimmed = text.trim();
        let body = trimmed.strip_prefix('/').unwrap_or(trimmed);
        let rest = body.strip_prefix("bind")?;
        let after_bind = rest.strip_prefix(|c: char| c.is_whitespace())?;
        let token = after_bind.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }

    /// Send `body` to `to` honoring the 24-hour session-window rule.
    /// Inside the window we send a free-form text; outside, we fall
    /// back to the install's configured `agent_reply_template`.  When
    /// no template is configured outside the window, log a WARN and
    /// drop the message.
    async fn send_outbound(
        &self,
        client: Arc<dyn WhatsAppApiClient>,
        install: &ChatOrgInstall,
        to: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        let now = self.now();
        if self.session_tracker.is_in_session(to, now) {
            client
                .send_text_message(&org, to, body)
                .await
                .map_err(|e| anyhow::anyhow!("send_text_message: {e}"))?;
            return Ok(());
        }

        let metadata = install.metadata_json();
        let template_name = metadata
            .get("agent_reply_template")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let language_code = metadata
            .get("agent_reply_template_language")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("en_US")
            .to_string();
        let Some(template_name) = template_name else {
            tracing::warn!(
                install_id = install.id,
                to = %to,
                "whatsapp_inbound: outside 24h window AND no agent_reply_template configured; dropping reply"
            );
            return Ok(());
        };
        let template = WhatsAppTemplate::new(
            template_name.to_string(),
            language_code,
            vec![WhatsAppTemplateParameter::text(body.to_string())],
        );
        client
            .send_template_message(&org, to, &template)
            .await
            .map_err(|e| anyhow::anyhow!("send_template_message: {e}"))?;
        Ok(())
    }

    async fn handle_bind(
        &self,
        install: ChatOrgInstall,
        event: ParsedWhatsAppEvent,
        client: Arc<dyn WhatsAppApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                self.chat_bindings
                    .upsert(
                        "whatsapp",
                        &event.sender_phone,
                        &event.sender_phone,
                        &claims.tenant_id,
                        &claims.ah_user_id,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.upsert: {e}"))?;
                tracing::info!(
                    install_id = install.id,
                    sender = %event.sender_phone,
                    "whatsapp_inbound: /bind succeeded"
                );
                self.send_outbound(
                    client,
                    &install,
                    &event.sender_phone,
                    "Your WhatsApp number is now bound to your AH account.",
                )
                .await?;
                Ok(())
            }
            Err(StartTokenError::Replayed) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = %event.sender_phone,
                    "whatsapp_inbound: /bind token replayed — dropping silently"
                );
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = %event.sender_phone,
                    error = %err,
                    "whatsapp_inbound: /bind token invalid"
                );
                self.send_outbound(
                    client,
                    &install,
                    &event.sender_phone,
                    "Your bind token was invalid or expired. Mint a fresh token in the AH WebUI.",
                )
                .await?;
                Ok(())
            }
        }
    }

    async fn handle_unbound(
        &self,
        install: ChatOrgInstall,
        event: ParsedWhatsAppEvent,
        client: Arc<dyn WhatsAppApiClient>,
    ) -> anyhow::Result<()> {
        let metadata = install.metadata_json();
        let send_hint = metadata
            .get("send_unbound_hint")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if send_hint {
            let hint = "This number is not yet bound to an AH account. Mint a /bind \
                        token in the AH WebUI and reply with `/bind <token>`.";
            self.send_outbound(client, &install, &event.sender_phone, hint).await?;
        } else {
            tracing::info!(
                install_id = install.id,
                sender = %event.sender_phone,
                "whatsapp_inbound: unbound sender; dropping silently"
            );
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl WhatsAppInboundDispatcher for ProductionWhatsAppDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedWhatsAppEvent,
        client: Arc<dyn WhatsAppApiClient>,
    ) -> anyhow::Result<()> {
        // 1. Detect /bind command.
        let bind_token: Option<String> = event
            .text
            .as_deref()
            .and_then(Self::parse_bind_command)
            .map(|s| s.to_string());
        if let Some(token) = bind_token {
            return self.handle_bind(install, event, client, &token).await;
        }

        // 2. Sender allowlist.
        let binding = self
            .chat_bindings
            .get_active("whatsapp", &event.sender_phone)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
        let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
        if !bound {
            return self.handle_unbound(install, event, client).await;
        }

        // 3. Bound sender — delegate to inner with a session-window-
        // aware client wrapper so any free-form send the inner makes
        // gets template-routed when outside the window.
        let session_aware: Arc<dyn WhatsAppApiClient> =
            Arc::new(SessionWindowAwareClient {
                inner: client.clone(),
                session_tracker: self.session_tracker.clone(),
                install: install.clone(),
                now_fn: self.now_fn.clone(),
            });
        self.inner.dispatch(install, event, session_aware).await
    }
}

// ---------------------------------------------------------------------------
// Session-window wrapper around WhatsAppApiClient
// ---------------------------------------------------------------------------

/// Wrap a [`WhatsAppApiClient`] so that every `send_text_message` call
/// the inner dispatcher makes is first gated through the 24-hour
/// session window.  Outside the window, the wrapper rewrites the call
/// to a `send_template_message` against the install's configured
/// `agent_reply_template` (or drops the message with a WARN when no
/// template is set).
struct SessionWindowAwareClient {
    inner: Arc<dyn WhatsAppApiClient>,
    session_tracker: Arc<SessionWindowTracker>,
    install: ChatOrgInstall,
    now_fn: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl SessionWindowAwareClient {
    fn now(&self) -> i64 {
        (self.now_fn)()
    }

    fn template_for_install(&self, body: &str) -> Option<WhatsAppTemplate> {
        let metadata = self.install.metadata_json();
        let template_name = metadata
            .get("agent_reply_template")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())?
            .to_string();
        let language_code = metadata
            .get("agent_reply_template_language")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("en_US")
            .to_string();
        Some(WhatsAppTemplate::new(
            template_name,
            language_code,
            vec![WhatsAppTemplateParameter::text(body.to_string())],
        ))
    }
}

#[async_trait::async_trait]
impl WhatsAppApiClient for SessionWindowAwareClient {
    async fn send_text_message(
        &self,
        install: &ah_bot_manager::OrgInstall,
        to: &str,
        body: &str,
    ) -> Result<String, ah_bot_manager::WhatsAppError> {
        let now = self.now();
        if self.session_tracker.is_in_session(to, now) {
            return self.inner.send_text_message(install, to, body).await;
        }
        match self.template_for_install(body) {
            Some(template) => self.inner.send_template_message(install, to, &template).await,
            None => {
                tracing::warn!(
                    install_id = self.install.id,
                    to = %to,
                    "whatsapp_inbound: outside 24h window AND no agent_reply_template; dropping reply"
                );
                Ok(String::new())
            }
        }
    }

    async fn send_template_message(
        &self,
        install: &ah_bot_manager::OrgInstall,
        to: &str,
        template: &WhatsAppTemplate,
    ) -> Result<String, ah_bot_manager::WhatsAppError> {
        self.inner.send_template_message(install, to, template).await
    }

    async fn send_interactive_message(
        &self,
        install: &ah_bot_manager::OrgInstall,
        to: &str,
        interactive: &ah_bot_manager::WhatsAppInteractivePayload,
    ) -> Result<String, ah_bot_manager::WhatsAppError> {
        self.inner.send_interactive_message(install, to, interactive).await
    }

    async fn mark_as_read(
        &self,
        install: &ah_bot_manager::OrgInstall,
        message_id: &str,
    ) -> Result<(), ah_bot_manager::WhatsAppError> {
        self.inner.mark_as_read(install, message_id).await
    }

    async fn upload_media(
        &self,
        install: &ah_bot_manager::OrgInstall,
        file_bytes: &[u8],
        mime: &str,
    ) -> Result<String, ah_bot_manager::WhatsAppError> {
        self.inner.upload_media(install, file_bytes, mime).await
    }

    async fn download_media(
        &self,
        install: &ah_bot_manager::OrgInstall,
        media_id: &str,
    ) -> Result<Vec<u8>, ah_bot_manager::WhatsAppError> {
        self.inner.download_media(install, media_id).await
    }

    async fn get_business_profile(
        &self,
        install: &ah_bot_manager::OrgInstall,
    ) -> Result<ah_bot_manager::WhatsAppBusinessProfile, ah_bot_manager::WhatsAppError> {
        self.inner.get_business_profile(install).await
    }
}
