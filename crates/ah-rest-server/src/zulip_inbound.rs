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
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall,
    ChatOrgInstallStore, ChatRoomBindingStore, JtiSeenSet, StartTokenError, StartTokenSigner,
    ZULIP_CHANNEL_TYPE, ZulipApiClient, ZulipError, ZulipEventQueueRegistration,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::channel_inbound::{
    EmptyWorkspaceList, PickerState, WorkspaceListLookup,
};
use crate::irc_inbound::PickerStateExt;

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

// ---------------------------------------------------------------------------
// Production dispatcher (M2)
// ---------------------------------------------------------------------------

/// Confirmation text DM'd back after a successful `/bind`.
pub const ZULIP_BIND_SUCCESS_PREFIX: &str = "Bound. (Your Zulip user id is";

/// Reply text posted in-stream after a successful Flow-A `/connect`.
pub const ZULIP_CONNECT_SUCCESS_PREFIX: &str = "Stream bound to workspace";

/// Hint reply DM'd to an unbound Zulip user when they DM the bot
/// without first running `/bind <token>`.
pub const ZULIP_BIND_HINT: &str =
    "This Zulip account is not yet bound to an AH user. Mint a `/bind` token in the AH WebUI (Settings -> Chat networks -> Zulip) and DM me: /bind <token>";

/// Picker-state channel-type label used to namespace Zulip's bare
/// `/connect` Flow B pickers within the shared [`PickerState`].
pub const ZULIP_PICKER_LABEL: &str = "zulip-picker";

/// Production [`ZulipInboundDispatcher`] (M2): implements the `/bind`
/// (DM), `/connect <token>` (Flow A, in-stream), and bare `/connect`
/// picker (Flow B, in-stream → DM picker → DM `/connect <N>`) flows.
/// Plus per-topic binding-override lookup when
/// `install_metadata.allow_per_topic_bindings = true`.
///
/// The dispatcher delegates ordinary inbound (bound sender + mention,
/// or DM-and-bound) to `inner` so the agent-handler invocation path
/// can be swapped per-deployment.
pub struct ProductionZulipDispatcher {
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    start_token_signer: Arc<StartTokenSigner>,
    start_token_seen: Arc<dyn JtiSeenSet>,
    workspace_list: Option<Arc<dyn WorkspaceListLookup>>,
    picker_state: PickerState,
    inner: Arc<dyn ZulipInboundDispatcher>,
}

impl ProductionZulipDispatcher {
    /// Construct a production dispatcher.  `inner` runs the
    /// bound-sender path (typically a scripted handler in tests; a
    /// real agent dispatcher in production).
    pub fn new(
        chat_bindings: Arc<ChatBindingStore>,
        chat_room_bindings: Arc<ChatRoomBindingStore>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        picker_state: PickerState,
        inner: Arc<dyn ZulipInboundDispatcher>,
    ) -> Self {
        Self {
            chat_bindings,
            chat_room_bindings,
            start_token_signer,
            start_token_seen,
            workspace_list: None,
            picker_state,
            inner,
        }
    }

    /// Install a [`WorkspaceListLookup`] consulted on the bare
    /// `/connect` (Flow B) path.  `None` falls back to
    /// [`EmptyWorkspaceList`] which renders a polite "no workspaces"
    /// DM.
    pub fn with_workspace_list(mut self, list: Arc<dyn WorkspaceListLookup>) -> Self {
        self.workspace_list = Some(list);
        self
    }

    /// Wrap the constructed dispatcher in an Arc for installation into
    /// `AppState::zulip_dispatcher`.
    pub fn into_arc(self) -> Arc<Self> {
        Arc::new(self)
    }

    /// Strip a Zulip `@**bot full name**` mention from `body`,
    /// returning the remainder trimmed of leading whitespace + an
    /// optional separator (`:` or `,`).  When the body doesn't start
    /// with a mention, returns the body unchanged.
    fn strip_bot_mention<'a>(body: &'a str, bot_full_name: &str) -> &'a str {
        if bot_full_name.is_empty() {
            return body;
        }
        let trimmed = body.trim_start();
        let prefix = format!("@**{bot_full_name}**");
        let rest = match trimmed.strip_prefix(prefix.as_str()) {
            Some(r) => r,
            None => return body,
        };
        let stripped = match rest.chars().next() {
            None => "",
            Some(':') | Some(',') => &rest[1..],
            Some(c) if c.is_whitespace() => rest,
            _ => return body,
        };
        stripped.trim_start()
    }

    /// Try to parse `/bind <token>` from the body.  Tolerates leading
    /// whitespace.
    fn parse_bind_command(text: &str) -> Option<&str> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("/bind")?;
        let after = rest.strip_prefix(|c: char| c.is_whitespace())?;
        let token = after.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }

    /// Try to parse `/connect <token>` from a body that has already
    /// had the bot's mention stripped.  Returns:
    /// - `Some(token)` when a non-empty token follows
    /// - `Some("")` when the command is bare (`/connect` with no arg)
    /// - `None` when the body is not a `/connect` command at all
    fn parse_connect_command(text: &str) -> Option<String> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("/connect")?;
        match rest.chars().next() {
            None => Some(String::new()),
            Some(c) if c.is_whitespace() => Some(rest.trim().to_string()),
            _ => None,
        }
    }

    /// True when this install opts in to topic-specific binding
    /// overrides (the dispatcher tries `<stream_id>:<topic>` BEFORE
    /// falling back to `<stream_id>`).
    fn allow_per_topic(install: &ChatOrgInstall) -> bool {
        install
            .metadata_json()
            .get("allow_per_topic_bindings")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// Resolve the most-specific active room binding for the
    /// `(stream_id, topic)` combination.  When the install opts in to
    /// per-topic overrides, tries `<stream_id>:<topic>` first; in all
    /// cases falls back to the stream-level `<stream_id>` binding.
    ///
    /// Returns the matched binding when found, else `None`.
    pub async fn resolve_room_binding(
        chat_room_bindings: &ChatRoomBindingStore,
        install: &ChatOrgInstall,
        stream_id: u64,
        topic: &str,
    ) -> Option<ah_bot_manager::ChatRoomBinding> {
        if Self::allow_per_topic(install) && !topic.is_empty() {
            let topic_key = format!("{stream_id}:{topic}");
            if let Ok(Some(b)) =
                chat_room_bindings.get_active(ZULIP_CHANNEL_TYPE, &topic_key).await
            {
                if b.is_active() {
                    return Some(b);
                }
            }
        }
        let stream_key = stream_id.to_string();
        match chat_room_bindings.get_active(ZULIP_CHANNEL_TYPE, &stream_key).await {
            Ok(Some(b)) if b.is_active() => Some(b),
            _ => None,
        }
    }

    async fn send_dm(
        client: &Arc<dyn ZulipApiClient>,
        install: &ChatOrgInstall,
        to_user_id: u64,
        body: &str,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        client
            .send_message_dm(&org, &[to_user_id], body)
            .await
            .map_err(|e| anyhow::anyhow!("send_message_dm: {e}"))?;
        Ok(())
    }

    async fn send_stream(
        client: &Arc<dyn ZulipApiClient>,
        install: &ChatOrgInstall,
        stream: &str,
        topic: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        client
            .send_message_stream(&org, stream, topic, body)
            .await
            .map_err(|e| anyhow::anyhow!("send_message_stream: {e}"))?;
        Ok(())
    }

    async fn handle_user_bind(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                let key = event.sender_id.to_string();
                self.chat_bindings
                    .upsert(
                        ZULIP_CHANNEL_TYPE,
                        &key,
                        &event.sender_email,
                        &claims.tenant_id,
                        &claims.ah_user_id,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.upsert: {e}"))?;
                let msg = format!("{ZULIP_BIND_SUCCESS_PREFIX} `{key}`.)");
                Self::send_dm(&client, &install, event.sender_id, &msg).await?;
                Ok(())
            }
            Err(StartTokenError::Replayed) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = event.sender_id,
                    "zulip_inbound: /bind token replayed — dropping silently"
                );
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = event.sender_id,
                    error = %err,
                    "zulip_inbound: /bind token invalid"
                );
                Self::send_dm(
                    &client,
                    &install,
                    event.sender_id,
                    "Your bind token was invalid or expired. Mint a fresh token in the AH WebUI.",
                )
                .await?;
                Ok(())
            }
        }
    }

    async fn handle_stream_connect_token(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        let claims = match self.start_token_signer.consume(
            token,
            CHAT_PROJECT_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(StartTokenError::Replayed) => {
                Self::send_stream(
                    &client,
                    &install,
                    &event.stream_name,
                    &event.topic,
                    "This /connect token has already been used. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "zulip_inbound: /connect token invalid"
                );
                Self::send_stream(
                    &client,
                    &install,
                    &event.stream_name,
                    &event.topic,
                    "This /connect token is invalid or expired. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
        };
        let Some(workspace_id) = claims.workspace_id.clone() else {
            tracing::warn!(
                install_id = install.id,
                "zulip_inbound: /connect token missing workspace_id claim"
            );
            return Ok(());
        };
        let Some(stream_id) = event.stream_id else {
            tracing::warn!(
                install_id = install.id,
                "zulip_inbound: /connect token consumed but inbound has no stream_id"
            );
            return Ok(());
        };

        // Choose the binding key based on whether the install opts in
        // to per-topic overrides AND the inbound carries a topic.
        let platform_chat_id = if Self::allow_per_topic(&install) && !event.topic.is_empty() {
            format!("{stream_id}:{}", event.topic)
        } else {
            stream_id.to_string()
        };

        self.chat_room_bindings
            .upsert(
                ZULIP_CHANNEL_TYPE,
                &platform_chat_id,
                &claims.tenant_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!("{ZULIP_CONNECT_SUCCESS_PREFIX} `{workspace_id}`.");
        Self::send_stream(&client, &install, &event.stream_name, &event.topic, &reply).await?;
        Ok(())
    }

    async fn handle_bare_connect(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
    ) -> anyhow::Result<()> {
        let key = event.sender_id.to_string();
        let binding = self
            .chat_bindings
            .get_active(ZULIP_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?
            .filter(|b| b.is_active());
        let Some(binding) = binding else {
            // Unbound user — drop silently in-stream (sender allowlist).
            tracing::info!(
                install_id = install.id,
                sender = event.sender_id,
                "zulip_inbound: bare /connect from unbound sender; dropping"
            );
            return Ok(());
        };

        let lookup: Arc<dyn WorkspaceListLookup> = self
            .workspace_list
            .clone()
            .unwrap_or_else(|| Arc::new(EmptyWorkspaceList) as Arc<dyn WorkspaceListLookup>);
        let choices = lookup
            .list_workspaces(&binding.ah_user_id, ZULIP_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("workspace_list.list_workspaces: {e}"))?;

        if choices.is_empty() {
            Self::send_dm(
                &client,
                &install,
                event.sender_id,
                "No workspaces available to bind this stream to. Ask a workspace admin to mint a project-bind token in the AH WebUI.",
            )
            .await?;
            return Ok(());
        }

        let Some(stream_id) = event.stream_id else {
            return Ok(());
        };

        // Stash the picker keyed by (channel_type label,
        // platform_chat_id=<stream_id>, platform_user_id=<sender_id>).
        let pending_room_id = if Self::allow_per_topic(&install) && !event.topic.is_empty() {
            format!("{stream_id}:{}", event.topic)
        } else {
            stream_id.to_string()
        };
        self.picker_state.insert(
            ZULIP_PICKER_LABEL,
            &pending_room_id,
            &key,
            &binding.ah_user_id,
            &binding.tenant_id,
            choices.clone(),
        );

        let mut text = String::from("Pick a workspace to bind this stream to:\n");
        for (i, ch) in choices.iter().enumerate() {
            text.push_str(&format!("{}. {}\n", i + 1, ch.display_name));
        }
        text.push_str("DM me back with: /connect <N>");
        Self::send_dm(&client, &install, event.sender_id, &text).await?;
        Ok(())
    }

    async fn handle_dm_pick(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
        n: usize,
    ) -> anyhow::Result<()> {
        let key = event.sender_id.to_string();
        let Some(consumed) = self.picker_state.consume_for_user(ZULIP_PICKER_LABEL, &key, n)
        else {
            Self::send_dm(
                &client,
                &install,
                event.sender_id,
                "No pending workspace picker for you, or the number is out of range. Open a picker first: in your stream, say `@**<bot>** /connect`.",
            )
            .await?;
            return Ok(());
        };

        let platform_chat_id = consumed.room_key.clone();
        self.chat_room_bindings
            .upsert(
                ZULIP_CHANNEL_TYPE,
                &platform_chat_id,
                &consumed.pick.tenant_id,
                &consumed.pick.choice.workspace_id,
                &consumed.pick.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!(
            "{ZULIP_CONNECT_SUCCESS_PREFIX} `{}`.",
            consumed.pick.choice.workspace_id
        );
        Self::send_dm(&client, &install, event.sender_id, &reply).await?;
        Ok(())
    }
}

/// Parse `/connect <N>` from a DM body — returns the picker number on
/// match.  Mirrors `channel_inbound::parse_picker_number` but takes the
/// `/connect ` prefix into account (Zulip DMs carry the literal command
/// the same way IRC PMs do).
fn parse_dm_pick_number(text: &str) -> Option<usize> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("/connect")?;
    let after = rest.strip_prefix(|c: char| c.is_whitespace())?;
    after.trim().parse().ok()
}

#[async_trait::async_trait]
impl ZulipInboundDispatcher for ProductionZulipDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedZulipEvent,
        client: Arc<dyn ZulipApiClient>,
    ) -> anyhow::Result<()> {
        // Self-echo guard: ignore messages the bot itself sent.
        let bot_user_id = install
            .metadata_json()
            .get("bot_user_id")
            .and_then(|v| v.as_u64());
        if bot_user_id == Some(event.sender_id) {
            return Ok(());
        }
        let bot_full_name = install
            .metadata_json()
            .get("bot_full_name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        match event.chat_kind {
            ParsedZulipChatKind::Stream => {
                // Strip the bot's `@**bot**` mention from the body to
                // surface the command (if any).
                let cmd_body =
                    Self::strip_bot_mention(&event.content, &bot_full_name).to_string();
                if let Some(token) = Self::parse_connect_command(&cmd_body) {
                    if token.is_empty() {
                        return self
                            .handle_bare_connect(install, event, client)
                            .await;
                    }
                    return self
                        .handle_stream_connect_token(install, event, client, &token)
                        .await;
                }

                // Not a command — check the room binding (with topic
                // override) and route to inner only if the stream (or
                // stream:topic) is bound.
                let Some(stream_id) = event.stream_id else {
                    return Ok(());
                };
                let bound = Self::resolve_room_binding(
                    &self.chat_room_bindings,
                    &install,
                    stream_id,
                    &event.topic,
                )
                .await;
                if bound.is_none() {
                    tracing::info!(
                        install_id = install.id,
                        stream_id,
                        topic = %event.topic,
                        "zulip_inbound: stream message in unbound stream/topic; dropping"
                    );
                    return Ok(());
                }
                // Forward to inner with the cleaned body (mention
                // stripped) so the agent sees the prompt directly.
                let forwarded = ParsedZulipEvent {
                    content: cmd_body,
                    ..event
                };
                self.inner.dispatch(install, forwarded, client).await
            }
            ParsedZulipChatKind::Private => {
                let body_trim = event.content.trim().to_string();
                if let Some(token) = Self::parse_bind_command(&body_trim) {
                    let token = token.to_string();
                    return self
                        .handle_user_bind(install, event, client, &token)
                        .await;
                }
                if let Some(n) = parse_dm_pick_number(&body_trim) {
                    return self.handle_dm_pick(install, event, client, n).await;
                }

                // Non-command DM.  Sender allowlist: unbound users get
                // the hint, bound users get forwarded to inner.
                let key = event.sender_id.to_string();
                let binding = self
                    .chat_bindings
                    .get_active(ZULIP_CHANNEL_TYPE, &key)
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
                let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
                if !bound {
                    Self::send_dm(&client, &install, event.sender_id, ZULIP_BIND_HINT).await?;
                    return Ok(());
                }
                self.inner.dispatch(install, event, client).await
            }
        }
    }
}

// ---------------------------------------------------------------------------
// M3: ZulipEventQueueSupervisor (long-poll multi-realm)
// ---------------------------------------------------------------------------

/// Default global cap on concurrent EventQueue long-polls across all
/// installs.  Mirrors `ServerConfig::zulip_max_concurrent_polls`.
pub const DEFAULT_ZULIP_MAX_CONCURRENT_POLLS: usize = 50;

/// Install-metadata transport selector that opts an install in to the
/// EventQueue long-poll path.  Installs whose metadata's `transport`
/// field is anything else (including unset) are skipped by the
/// supervisor — those installs are served by the webhook handler.
pub const ZULIP_TRANSPORT_EVENT_QUEUE: &str = "event_queue";

/// Initial backoff between EventQueue reconnect attempts (after a
/// transport failure).
const ZULIP_INITIAL_BACKOFF: Duration = Duration::from_millis(500);

/// Cap on the exponential reconnect backoff.
const ZULIP_MAX_BACKOFF: Duration = Duration::from_secs(60);

/// One spawned per-install EventQueue worker handle.  Drop the
/// supervisor to abort every worker.
pub struct ZulipEventQueueWorker {
    /// `chat_org_installs.id` of the install this worker drives.
    pub install_id: i64,
    /// Cancellation token; signal it to stop the worker.
    pub cancel: tokio_util::sync::CancellationToken,
    /// Join handle for the spawned task.
    pub handle: tokio::task::JoinHandle<()>,
}

/// Multi-realm supervisor for `chat_org_installs` rows whose
/// `install_metadata.transport == "event_queue"`.  On boot the
/// supervisor enumerates all active Zulip installs and spawns one
/// [`ZulipEventQueueWorker`] per such install.  A global semaphore
/// caps the number of in-flight long-polls (default
/// [`DEFAULT_ZULIP_MAX_CONCURRENT_POLLS`]).
///
/// Workers are independent — no shared state besides the dispatcher's
/// in-memory routing tables, which key by `tenant_id`.  This is the
/// multi-realm-isolation invariant: messages from realm A reach only
/// realm A's tenant dispatcher path.
pub struct ZulipEventQueueSupervisor {
    /// One worker per install_id.
    workers: tokio::sync::Mutex<HashMap<i64, ZulipEventQueueWorker>>,
    /// Global concurrency limiter for in-flight `/events` long-polls.
    semaphore: Arc<tokio::sync::Semaphore>,
    /// Resolver used to pick the API client per install.
    resolver: Arc<dyn ZulipApiClientResolver>,
    /// Dispatcher shared across all workers.
    dispatcher: Arc<dyn ZulipInboundDispatcher>,
    /// Installs store used to persist `(queue_id, last_event_id)` in
    /// `install_metadata` so a restart can resume.
    install_store: Arc<ChatOrgInstallStore>,
}

impl ZulipEventQueueSupervisor {
    /// Construct a supervisor.  The caller spawns workers via
    /// [`Self::start_all`] (or [`Self::spawn_for_install`] for a
    /// single install).
    pub fn new(
        resolver: Arc<dyn ZulipApiClientResolver>,
        dispatcher: Arc<dyn ZulipInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
        max_concurrent: usize,
    ) -> Arc<Self> {
        let max = max_concurrent.max(1);
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            semaphore: Arc::new(tokio::sync::Semaphore::new(max)),
            resolver,
            dispatcher,
            install_store,
        })
    }

    /// Spawn workers for every active EventQueue-mode Zulip install.
    /// Webhook-mode installs (the default) are skipped — those are
    /// served by `/api/v1/chat/zulip/webhook/{secret}`.
    pub async fn start_all(self: &Arc<Self>) -> anyhow::Result<()> {
        let installs = self
            .install_store
            .list_active_by_channel_type(ZULIP_CHANNEL_TYPE)
            .await
            .map_err(|e| anyhow::anyhow!("list zulip installs: {e}"))?;
        for install in installs {
            if !is_event_queue_install(&install) {
                continue;
            }
            self.spawn_for_install(install).await;
        }
        Ok(())
    }

    /// Spawn one worker for a specific install.  Idempotent: a
    /// pre-existing worker for the same install id is left in place.
    pub async fn spawn_for_install(self: &Arc<Self>, install: ChatOrgInstall) {
        let mut guard = self.workers.lock().await;
        if guard.contains_key(&install.id) {
            return;
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_clone = cancel.clone();
        let install_id = install.id;
        let resolver = self.resolver.clone();
        let dispatcher = self.dispatcher.clone();
        let install_store = self.install_store.clone();
        let semaphore = self.semaphore.clone();
        let handle = tokio::spawn(async move {
            run_event_queue_worker(
                install,
                resolver,
                dispatcher,
                install_store,
                semaphore,
                cancel_clone,
            )
            .await;
        });
        guard.insert(
            install_id,
            ZulipEventQueueWorker {
                install_id,
                cancel,
                handle,
            },
        );
    }

    /// Stop a single install's worker (used by the revoke handler).
    pub async fn stop_install(&self, install_id: i64) {
        let mut guard = self.workers.lock().await;
        if let Some(worker) = guard.remove(&install_id) {
            worker.cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(1), worker.handle).await;
        }
    }

    /// Number of running workers.
    pub async fn worker_count(&self) -> usize {
        self.workers.lock().await.len()
    }

    /// Shut down every worker (best-effort).  Returns once all signal
    /// futures complete or the 5s deadline elapses.
    pub async fn shutdown(&self) {
        let mut guard = self.workers.lock().await;
        let workers: Vec<ZulipEventQueueWorker> = guard.drain().map(|(_, w)| w).collect();
        drop(guard);
        for w in &workers {
            w.cancel.cancel();
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), async move {
            for w in workers {
                let _ = w.handle.await;
            }
        })
        .await;
    }
}

/// True when this install opts in to the EventQueue long-poll
/// transport via `install_metadata.transport == "event_queue"`.
pub fn is_event_queue_install(install: &ChatOrgInstall) -> bool {
    install
        .metadata_json()
        .get("transport")
        .and_then(|v| v.as_str())
        .map(|s| s == ZULIP_TRANSPORT_EVENT_QUEUE)
        .unwrap_or(false)
}

/// Per-install EventQueue long-poll worker.
///
/// Lifecycle per iteration:
///   1. Acquire (or recover) `(queue_id, last_event_id)` — either from
///      `install_metadata` (restart-recovery) or by calling
///      `register_event_queue`.
///   2. Persist `(queue_id, last_event_id)` to `install_metadata`.
///   3. Acquire a permit on the global semaphore.
///   4. Long-poll `get_events`.
///   5. For every `type=message` event, build a synthetic
///      [`ParsedZulipEvent`] envelope and dispatch via the shared
///      [`ZulipInboundDispatcher`].
///   6. Advance `last_event_id`; persist; loop.
///   7. On `BAD_EVENT_QUEUE_ID`: re-register transparently; loop.
///   8. On other transport errors: exponential backoff reconnect.
async fn run_event_queue_worker(
    install: ChatOrgInstall,
    resolver: Arc<dyn ZulipApiClientResolver>,
    dispatcher: Arc<dyn ZulipInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
    semaphore: Arc<tokio::sync::Semaphore>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let client = resolver.resolve(&install);
    let mut install = install;
    let mut backoff = ZULIP_INITIAL_BACKOFF;

    // Seed cursor: try the cached `(queue_id, last_event_id)` from
    // `install_metadata` first (restart-recovery).  When absent, fall
    // through to `register_event_queue`.
    let (mut queue_id, mut last_event_id) = read_cursor(&install);

    loop {
        if cancel.is_cancelled() {
            break;
        }

        // (Re-)register when the cursor is empty.
        if queue_id.is_empty() {
            match register(&install, client.clone()).await {
                Ok(reg) => {
                    queue_id = reg.queue_id.clone();
                    last_event_id = reg.last_event_id;
                    if let Err(e) =
                        persist_cursor(&install_store, &mut install, &queue_id, last_event_id)
                            .await
                    {
                        tracing::warn!(
                            install_id = install.id,
                            error = %e,
                            "zulip event-queue: persist register cursor failed"
                        );
                    }
                    tracing::info!(
                        install_id = install.id,
                        queue_id = %queue_id,
                        last_event_id,
                        "zulip event-queue: registered"
                    );
                    backoff = ZULIP_INITIAL_BACKOFF;
                }
                Err(err) => {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        "zulip event-queue: register failed; backing off"
                    );
                    if sleep_with_cancel(backoff, &cancel).await {
                        break;
                    }
                    backoff = (backoff * 2).min(ZULIP_MAX_BACKOFF);
                    continue;
                }
            }
        }

        // Acquire a permit on the global semaphore so we cap the total
        // concurrent long-polls.
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            p = semaphore.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            }
        };

        // Long-poll `/events`.
        let org = install_to_org(&install);
        let poll = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(permit);
                break;
            }
            r = client.get_events(&org, &queue_id, last_event_id) => r,
        };
        drop(permit);

        match poll {
            Ok(events) => {
                backoff = ZULIP_INITIAL_BACKOFF;
                let mut max_seen = last_event_id;
                for ev in events {
                    if ev.id > max_seen {
                        max_seen = ev.id;
                    }
                    if ev.r#type != "message" {
                        continue;
                    }
                    let Some(message) = ev.message else { continue };
                    let parsed = match build_parsed_event(&message) {
                        Some(p) => p,
                        None => continue,
                    };
                    if let Err(e) = dispatcher
                        .dispatch(install.clone(), parsed, client.clone())
                        .await
                    {
                        tracing::warn!(
                            install_id = install.id,
                            error = %e,
                            "zulip event-queue: dispatcher returned error"
                        );
                    }
                }
                if max_seen != last_event_id {
                    last_event_id = max_seen;
                    if let Err(e) =
                        persist_cursor(&install_store, &mut install, &queue_id, last_event_id)
                            .await
                    {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "zulip event-queue: persist last_event_id failed"
                        );
                    }
                }
            }
            Err(err) => {
                if is_bad_queue_id_error(&err) {
                    tracing::info!(
                        install_id = install.id,
                        stale_queue_id = %queue_id,
                        "zulip event-queue: BAD_EVENT_QUEUE_ID — re-registering"
                    );
                    queue_id.clear();
                    last_event_id = 0;
                    if let Err(e) =
                        persist_cursor(&install_store, &mut install, "", 0).await
                    {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "zulip event-queue: clear cursor failed"
                        );
                    }
                    // Loop straight back to the register branch.
                    continue;
                }
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "zulip event-queue: get_events failed; backing off"
                );
                if sleep_with_cancel(backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(ZULIP_MAX_BACKOFF);
            }
        }
    }
}

async fn register(
    install: &ChatOrgInstall,
    client: Arc<dyn ZulipApiClient>,
) -> Result<ZulipEventQueueRegistration, ZulipError> {
    let org = install_to_org(install);
    client.register_event_queue(&org, &["message"]).await
}

/// True when an error is Zulip's `BAD_EVENT_QUEUE_ID` (queue expired
/// after ~10 minutes of inactivity, or because the server restarted).
fn is_bad_queue_id_error(err: &ZulipError) -> bool {
    match err {
        ZulipError::Api { code, .. } => {
            code.as_deref() == Some("BAD_EVENT_QUEUE_ID")
        }
        _ => false,
    }
}

fn read_cursor(install: &ChatOrgInstall) -> (String, i64) {
    let metadata = install.metadata_json();
    let queue_id = metadata
        .get("event_queue_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let last_event_id = metadata
        .get("event_queue_last_event_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    (queue_id, last_event_id)
}

/// Persist `(queue_id, last_event_id)` into `install_metadata` so a
/// restart can resume the long-poll without re-registering.  Performs a
/// read-modify-write on the JSON object so other metadata keys
/// (`webhook_secret`, `bot_email`, ...) survive untouched.
async fn persist_cursor(
    store: &ChatOrgInstallStore,
    install: &mut ChatOrgInstall,
    queue_id: &str,
    last_event_id: i64,
) -> Result<(), String> {
    let mut metadata = install.metadata_json();
    if !metadata.is_object() {
        metadata = serde_json::json!({});
    }
    if let serde_json::Value::Object(map) = &mut metadata {
        if queue_id.is_empty() {
            map.remove("event_queue_id");
            map.remove("event_queue_last_event_id");
        } else {
            map.insert(
                "event_queue_id".to_string(),
                serde_json::Value::String(queue_id.to_string()),
            );
            map.insert(
                "event_queue_last_event_id".to_string(),
                serde_json::Value::Number(serde_json::Number::from(last_event_id)),
            );
        }
    }
    store
        .update_install_metadata(install.id, &metadata)
        .await
        .map_err(|e| e.to_string())?;
    install.install_metadata = Some(metadata.to_string());
    Ok(())
}

/// Sleep `dur` honoring the cancel token.  Returns `true` when the
/// worker should exit because cancel fired.
async fn sleep_with_cancel(
    dur: Duration,
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(dur) => false,
    }
}

/// Build a [`ParsedZulipEvent`] from a [`ah_bot_manager::ZulipMessage`].
/// The mapping mirrors the webhook envelope parser
/// [`ah_bot_manager::adapters::zulip::events::parse_inbound`] so the
/// downstream dispatcher cannot tell webhook events apart from
/// EventQueue events.
fn build_parsed_event(
    msg: &ah_bot_manager::ZulipMessage,
) -> Option<ParsedZulipEvent> {
    let (chat_kind, stream_id, stream_name, topic, dm_user_ids) = match msg.r#type.as_str() {
        "stream" => (
            ParsedZulipChatKind::Stream,
            msg.stream_id,
            // EventQueue events don't carry a per-message
            // `display_recipient` string the way Generic webhook
            // envelopes do.  The stream name is recoverable via
            // `get_streams` but the dispatcher only needs it for
            // outbound replies (and the production path resolves the
            // stream name via the API client when needed).  Leaving it
            // empty matches the M1 invariant: the dispatcher prefers
            // stream_id when present.
            String::new(),
            msg.subject.clone(),
            Vec::new(),
        ),
        "private" => (
            ParsedZulipChatKind::Private,
            None,
            String::new(),
            String::new(),
            Vec::new(),
        ),
        _ => return None,
    };
    Some(ParsedZulipEvent {
        message_id: msg.id,
        sender_id: msg.sender_id,
        sender_email: String::new(),
        sender_full_name: String::new(),
        stream_id,
        stream_name,
        topic,
        dm_user_ids,
        content: msg.content.clone(),
        chat_kind,
        timestamp: msg.timestamp,
        channel_type: ZULIP_CHANNEL_TYPE,
    })
}
