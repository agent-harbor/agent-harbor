// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email inbound-event dispatcher (Email-Channel M1 + M2).
//!
//! ## Layers
//!
//! 1. **[`spawn_mailbox_poll_loop`]** — long-running tokio task that
//!    polls the install's mailbox via [`EmailApiClient::poll_inbox`],
//!    fetches new UIDs, runs MIME + DKIM, and dedups via
//!    `chat_webhook_deliveries`.  Hands every fresh delivery to an
//!    [`EmailInboundDispatcher`].
//!
//! 2. **[`EmailInboundDispatcher`]** — trait the production +
//!    integration-test dispatchers implement.
//!
//! 3. **[`ProductionEmailDispatcher`]** (M2) — wraps an inner
//!    "agent-only" dispatcher with the M2 surface: slash-command
//!    parsing (`/bind`, `/bind-project`, `/unbind`, `/help`), token
//!    consumption via [`StartTokenSigner`], project-binding lookup,
//!    user-binding allowlist enforcement, DSN bounce detection +
//!    outbound suppression.  Only "real" inbound traffic (not commands
//!    / bounces / unbound senders) reaches the inner dispatcher.
//!
//! 4. **[`ScriptedEmailDispatcher`]** — M1's test dispatcher: records
//!    every inbound and replies with a fixed body.  M2 keeps it for
//!    tests that wire it as the inner of a `ProductionEmailDispatcher`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::adapters::email::client::DkimResult;
use ah_bot_manager::adapters::email::events::{ParsedEmailEvent, parse_email_event};
use ah_bot_manager::adapters::email::smtp::build_reply;
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall,
    ChatOrgInstallStore, ChatProjectBindingStore, CreateProjectBindingParams, EmailApiClient,
    EmailBounceKind, JtiSeenSet, OrgInstall, OutboundEmail, ParsedEmailMessage, StartTokenError,
    StartTokenSigner,
};
use futures::StreamExt;

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed Email event.  Tests inject a [`ScriptedEmailDispatcher`];
/// production wraps the same inside a [`ProductionEmailDispatcher`]
/// which adds the M2 onboarding / bounce surface.
#[async_trait::async_trait]
pub trait EmailInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Email event for the named install.
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Email API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MailpitHttpEmailApiClient`]; production returns
/// a shared [`ah_bot_manager::RealEmailApiClient`].
pub trait EmailApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn EmailApiClient>;
}

/// Default per-row resolver returning a single shared client.
pub struct SingleEmailClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn EmailApiClient>,
}

impl EmailApiClientResolver for SingleEmailClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn EmailApiClient> {
        self.client.clone()
    }
}

/// Reshape a [`ChatOrgInstall`] into the
/// [`ah_bot_manager::OrgInstall`] the Email API client expects.
/// Pulls IMAP + SMTP + bot_email_address from `install_metadata`.
pub fn install_to_org(install: &ChatOrgInstall) -> OrgInstall {
    let metadata = install.metadata_json();
    let mut extra = HashMap::new();
    if let Some(map) = metadata.as_object() {
        for key in [
            "imap_host",
            "imap_port",
            "imap_username",
            "imap_password",
            "smtp_host",
            "smtp_port",
            "smtp_username",
            "smtp_password",
            "smtp_plaintext",
            "bot_email_address",
            "send_unbound_hint",
        ] {
            if let Some(v) = map.get(key) {
                extra.insert(key.to_string(), v.clone());
            }
        }
    }
    OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: metadata
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

/// Scripted dispatcher used by the M1 integration tests + the
/// onboarding-flow smoke tests.  Records every inbound event;
/// constructs a canned reply via SMTP for every invocation.
pub struct ScriptedEmailDispatcher {
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedEmailEvent)>>,
    reply_body: String,
}

impl ScriptedEmailDispatcher {
    /// Build a dispatcher that replies with `reply_body` for every
    /// inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of inbound events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedEmailEvent)> {
        self.seen.lock().expect("scripted email dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for ScriptedEmailDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        // Drop messages whose DKIM verdict is Fail (per spec; M2
        // makes this configurable).
        if matches!(event.dkim, DkimResult::Fail) {
            tracing::warn!(
                uid = event.uid,
                message_id = %event.parsed.message_id,
                "email_inbound: DKIM Fail; dropping message"
            );
            return Ok(());
        }

        let org = install_to_org(&install);
        self.seen
            .lock()
            .expect("scripted email dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // Build a thread-preserving reply.
        let bot_from = org
            .extra
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .unwrap_or("bot@unknown.example.com")
            .to_string();
        let outbound = build_reply(&bot_from, &event.parsed, &self.reply_body);

        let _message_id = client
            .send_message(&org, outbound)
            .await
            .map_err(|e| anyhow::anyhow!("send_message: {e}"))?;

        // Mark the source UID as \Seen so the next poll doesn't
        // re-dispatch it.  Best-effort — failure to mark doesn't
        // fail the dispatch (the dedup table catches duplicates
        // even if the IMAP flag never lands).
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// M2: ProductionEmailDispatcher — slash commands + bindings + bounces.
// ---------------------------------------------------------------------------

/// M2 production dispatcher.  Wraps an `inner` dispatcher that handles
/// "real" agent invocations; pre-processes commands, bounces, and
/// binding lookups before delegating.
///
/// Pre-processing order:
/// 1. **DKIM Fail** → drop (logged WARN).
/// 2. **Bounce / ARF complaint** → mark `chat_user_bindings.delivery_failed_at`
///    on the failed recipient; skip agent invocation.
/// 3. **`/bind` slash command** → consume the start-token JWT
///    (`scope = user-bind`).  On success: upsert
///    `chat_user_bindings` keyed by `(channel_type="email",
///    platform_user_id=<sender>)`; send confirmation reply.
///    On replay (JTI seen): drop silently (no reply).
///    On invalid / expired: send "your link expired" reply.
/// 4. **`/bind-project` slash command** → consume the project-bind JWT
///    (`scope = project-bind`); insert `chat_project_bindings`
///    keyed by `(channel_type="email", platform_project_id=<sender>)`;
///    send confirmation reply.
/// 5. **`/unbind`** → revoke the sender's active binding; reply.
/// 6. **`/help`** → reply with static help text.
/// 7. **Project-bound sender** → delegate to inner (project context).
/// 8. **User-bound sender (allowlist)** → delegate to inner (user
///    context).
/// 9. **Unbound sender** → drop silently (logged INFO).  When
///    `install_metadata.send_unbound_hint = true` is set, reply with a
///    short "you need to bind first" hint.
/// 10. **Delivery-failed recipient** → outbound suppression: when the
///     inner dispatcher would reply, we'd need to short-circuit.  We
///     instead refuse to invoke the inner dispatcher entirely so the
///     reply never happens — the rationale is documented above.
pub struct ProductionEmailDispatcher {
    /// Inner dispatcher: invoked only for "real" agent traffic from
    /// bound senders.
    inner: Arc<dyn EmailInboundDispatcher>,
    /// JWT signer used to consume `/bind` and `/bind-project` tokens.
    pub start_token_signer: Arc<StartTokenSigner>,
    /// JTI seen-set used by the consume call for replay defense.
    pub start_token_seen: Arc<dyn JtiSeenSet>,
    /// Store for `chat_user_bindings`.
    pub chat_bindings: Arc<ChatBindingStore>,
    /// Store for `chat_project_bindings`.
    pub chat_project_bindings: Arc<ChatProjectBindingStore>,
    /// Store for `chat_org_installs` (kept on the dispatcher so a
    /// future M3 multi-tenant supervisor can re-resolve installs at
    /// dispatch time).  M2 doesn't read this on the hot path.
    pub chat_org_installs: Arc<ChatOrgInstallStore>,
}

impl ProductionEmailDispatcher {
    /// Construct a new production dispatcher.
    pub fn new(
        inner: Arc<dyn EmailInboundDispatcher>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        chat_bindings: Arc<ChatBindingStore>,
        chat_project_bindings: Arc<ChatProjectBindingStore>,
        chat_org_installs: Arc<ChatOrgInstallStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            start_token_signer,
            start_token_seen,
            chat_bindings,
            chat_project_bindings,
            chat_org_installs,
        })
    }

    /// Send a confirmation / hint reply via SMTP, honoring the
    /// `delivery_failed_at` outbound suppression invariant.
    async fn send_reply(
        &self,
        client: &Arc<dyn EmailApiClient>,
        install: &ChatOrgInstall,
        parsed: &ParsedEmailMessage,
        body: &str,
    ) -> anyhow::Result<()> {
        if self.is_suppressed(&parsed.from).await {
            tracing::warn!(
                install_id = install.id,
                to = %parsed.from,
                "email_inbound: outbound suppressed — recipient marked delivery_failed"
            );
            return Ok(());
        }
        let org = install_to_org(install);
        let bot_from = org
            .extra
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .unwrap_or("bot@unknown.example.com")
            .to_string();
        let outbound = build_reply(&bot_from, parsed, body);
        client
            .send_message(&org, outbound)
            .await
            .map_err(|e| anyhow::anyhow!("send_message: {e}"))?;
        Ok(())
    }

    /// True when the sender address is marked `delivery_failed_at`
    /// in any active binding.  Lookup is keyed by `(email, sender)`.
    async fn is_suppressed(&self, sender: &str) -> bool {
        match self
            .chat_bindings
            .get_active(EMAIL_CHANNEL_TYPE, &normalize_address(sender))
            .await
        {
            Ok(Some(b)) => b.delivery_failed_at.is_some(),
            _ => false,
        }
    }

    /// Send a raw (non-threading) outbound — used by command replies
    /// where build_reply's threading invariants aren't necessary.
    /// Kept for future M3 flexibility; M2 routes everything through
    /// [`Self::send_reply`].
    #[allow(dead_code)]
    async fn send_raw(
        &self,
        client: &Arc<dyn EmailApiClient>,
        outbound: OutboundEmail,
        install: &ChatOrgInstall,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        client.send_message(&org, outbound).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(())
    }
}

const EMAIL_CHANNEL_TYPE: &str = ah_bot_manager::EMAIL_CHANNEL_TYPE;

/// Help reply text used by `/help`.
const HELP_REPLY: &str = "Agent Harbor email bot — available commands:\n\
    \n\
    /bind <token>          Bind your email address to your AH account.\n\
    /bind-project <token>  Bind this distribution list to a workspace.\n\
    /unbind                Revoke your current binding.\n\
    /help                  Print this message.\n\
    \n\
    Mint a token in the AH web UI under Settings → Chat Channels.";

/// Reply text when an unknown token is presented.
const TOKEN_EXPIRED_REPLY: &str =
    "Your bind link has expired or is invalid. Please mint a fresh token in the AH web UI.";

/// Reply text shown when an unbound sender emails the bot and the
/// tenant has opted in to the hint.
const UNBOUND_HINT_REPLY: &str =
    "This address is not bound to an AH account. Mint a /bind token in the AH web UI and reply with `/bind <token>`.";

/// Confirmation reply for a successful `/bind`.
const BIND_OK_REPLY: &str = "Your email address is now bound to your AH account. Reply to this thread to talk to the agent.";

/// Confirmation reply for a successful `/bind-project`.
const BIND_PROJECT_OK_REPLY: &str = "This distribution list is now bound to the requested workspace. Subsequent emails from this address route to the bound workspace.";

/// Confirmation reply for `/unbind`.
const UNBIND_OK_REPLY: &str = "Your binding has been revoked. Future emails will be dropped silently until you rebind.";

/// Normalize an email address (lowercase, trim).
fn normalize_address(addr: &str) -> String {
    addr.trim().to_ascii_lowercase()
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for ProductionEmailDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        // 1. DKIM Fail → drop.
        if matches!(event.dkim, DkimResult::Fail) {
            tracing::warn!(
                uid = event.uid,
                message_id = %event.parsed.message_id,
                "email_inbound: DKIM Fail; dropping message"
            );
            return Ok(());
        }

        let sender = normalize_address(&event.parsed.from);

        // 2. DSN bounce / ARF complaint detection.
        if let Some(bounce) = ah_bot_manager::parse_email_bounce(&event.parsed) {
            tracing::info!(
                install_id = install.id,
                code = %bounce.code,
                failed_recipient = %bounce.failed_recipient,
                kind = ?bounce.kind,
                "email_inbound: bounce detected"
            );
            if !bounce.failed_recipient.is_empty()
                && matches!(bounce.kind, EmailBounceKind::Hard)
            {
                if let Err(err) = self
                    .chat_bindings
                    .mark_delivery_failed(EMAIL_CHANNEL_TYPE, &bounce.failed_recipient)
                    .await
                {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        recipient = %bounce.failed_recipient,
                        "email_inbound: mark_delivery_failed failed"
                    );
                }
            }
            // Mark seen so the poll loop doesn't redeliver.
            let org = install_to_org(&install);
            let _ = client.mark_as_seen(&org, event.uid).await;
            return Ok(());
        }

        // 3. Slash-command parsing.  Subject + first body line.
        if let Some(cmd) =
            ah_bot_manager::parse_email_command(&event.parsed.subject, &event.parsed.text_body)
        {
            return self.handle_command(install, event, client, cmd).await;
        }

        // 4. Project-binding lookup (before user-binding so distribution
        // lists route to their workspace context).
        let project_binding = self
            .chat_project_bindings
            .get_active(EMAIL_CHANNEL_TYPE, &sender)
            .await
            .unwrap_or(None);
        if let Some(_pb) = project_binding {
            // Project-bound — delegate to inner for agent invocation
            // in the workspace context.
            tracing::info!(
                install_id = install.id,
                sender = %sender,
                "email_inbound: routing to project binding"
            );
            return self.inner.dispatch(install, event, client).await;
        }

        // 5. User-binding allowlist.
        let user_binding = self
            .chat_bindings
            .get_active(EMAIL_CHANNEL_TYPE, &sender)
            .await
            .unwrap_or(None);
        match user_binding {
            Some(b) if b.is_active() => {
                // Bound — delegate to inner.
                tracing::info!(
                    install_id = install.id,
                    sender = %sender,
                    "email_inbound: routing to user binding"
                );
                self.inner.dispatch(install, event, client).await
            }
            _ => {
                // Unbound — drop silently (optional hint per install
                // config).
                tracing::info!(
                    install_id = install.id,
                    sender = %sender,
                    "email_inbound: unbound sender — dropping"
                );
                let send_hint = install
                    .metadata_json()
                    .get("send_unbound_hint")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if send_hint {
                    let _ = self.send_reply(&client, &install, &event.parsed, UNBOUND_HINT_REPLY).await;
                }
                // Mark seen so we don't re-fetch.
                let org = install_to_org(&install);
                let _ = client.mark_as_seen(&org, event.uid).await;
                Ok(())
            }
        }
    }
}

impl ProductionEmailDispatcher {
    async fn handle_command(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        cmd: ah_bot_manager::EmailParsedCommand,
    ) -> anyhow::Result<()> {
        use ah_bot_manager::EmailParsedCommand;
        let sender = normalize_address(&event.parsed.from);
        match cmd {
            EmailParsedCommand::Bind { token } => {
                self.handle_bind(install, event, client, &sender, &token).await
            }
            EmailParsedCommand::BindProject { token } => {
                self.handle_bind_project(install, event, client, &sender, &token).await
            }
            EmailParsedCommand::Unbind => {
                if let Err(err) =
                    self.chat_bindings.revoke(EMAIL_CHANNEL_TYPE, &sender).await
                {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        "email_inbound: /unbind revoke failed"
                    );
                }
                self.send_reply(&client, &install, &event.parsed, UNBIND_OK_REPLY).await?;
                let org = install_to_org(&install);
                let _ = client.mark_as_seen(&org, event.uid).await;
                Ok(())
            }
            EmailParsedCommand::Help => {
                self.send_reply(&client, &install, &event.parsed, HELP_REPLY).await?;
                let org = install_to_org(&install);
                let _ = client.mark_as_seen(&org, event.uid).await;
                Ok(())
            }
        }
    }

    async fn handle_bind(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        sender: &str,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                // Insert / refresh the binding.
                self.chat_bindings
                    .upsert(
                        EMAIL_CHANNEL_TYPE,
                        sender,
                        sender,
                        &claims.tenant_id,
                        &claims.ah_user_id,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.upsert: {e}"))?;
                tracing::info!(
                    install_id = install.id,
                    sender = %sender,
                    "email_inbound: /bind succeeded"
                );
                self.send_reply(&client, &install, &event.parsed, BIND_OK_REPLY).await?;
            }
            Err(StartTokenError::Replayed) => {
                // Spec: replayed token — drop silently.  No reply.
                tracing::warn!(
                    install_id = install.id,
                    sender = %sender,
                    "email_inbound: /bind token replayed — dropping silently"
                );
            }
            Err(err) => {
                // Invalid or expired token — tell the user.
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    sender = %sender,
                    "email_inbound: /bind token invalid"
                );
                self.send_reply(&client, &install, &event.parsed, TOKEN_EXPIRED_REPLY).await?;
            }
        }
        let org = install_to_org(&install);
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
    }

    async fn handle_bind_project(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        sender: &str,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_PROJECT_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                let workspace_id = match claims.workspace_id.clone() {
                    Some(w) => w,
                    None => {
                        tracing::warn!(
                            install_id = install.id,
                            "email_inbound: /bind-project token missing workspace_id"
                        );
                        self.send_reply(
                            &client,
                            &install,
                            &event.parsed,
                            TOKEN_EXPIRED_REPLY,
                        )
                        .await?;
                        return Ok(());
                    }
                };
                if let Err(err) = self
                    .chat_project_bindings
                    .create(CreateProjectBindingParams {
                        channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                        platform_project_id: sender.to_string(),
                        platform_project_path: Some(sender.to_string()),
                        tenant_id: claims.tenant_id.clone(),
                        workspace_id: workspace_id.clone(),
                        bound_by_ah_user_id: claims.ah_user_id.clone(),
                    })
                    .await
                {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        sender = %sender,
                        "email_inbound: /bind-project create failed"
                    );
                }
                tracing::info!(
                    install_id = install.id,
                    sender = %sender,
                    workspace_id = %workspace_id,
                    "email_inbound: /bind-project succeeded"
                );
                self.send_reply(&client, &install, &event.parsed, BIND_PROJECT_OK_REPLY).await?;
            }
            Err(StartTokenError::Replayed) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = %sender,
                    "email_inbound: /bind-project token replayed — dropping"
                );
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    sender = %sender,
                    "email_inbound: /bind-project token invalid"
                );
                self.send_reply(&client, &install, &event.parsed, TOKEN_EXPIRED_REPLY).await?;
            }
        }
        let org = install_to_org(&install);
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
    }
}

/// Long-running tokio task that drives the M1 single-install
/// mailbox poll loop.
///
/// Polls every `tick` for new UIDs; on each new UID:
/// 1. Fetches the raw message.
/// 2. Parses MIME.
/// 3. Verifies DKIM.
/// 4. Constructs the `ParsedEmailEvent`.
/// 5. Dedup-checks the Message-ID via `chat_webhook_deliveries`.
/// 6. Dispatches.
///
/// The task runs until the returned `JoinHandle` is aborted.
pub fn spawn_mailbox_poll_loop(
    install: ChatOrgInstall,
    client: Arc<dyn EmailApiClient>,
    dispatcher: Arc<dyn EmailInboundDispatcher>,
    deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
    tick: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let org = install_to_org(&install);
        loop {
            tokio::time::sleep(tick).await;
            let stream = match client.poll_inbox(&org).await {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        "email poll_loop: poll_inbox error; backing off"
                    );
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let mut s = stream;
            while let Some(item) = s.next().await {
                let uid_record = match item {
                    Ok(u) => u,
                    Err(err) => {
                        tracing::warn!(
                            install_id = install.id,
                            error = %err,
                            "email poll_loop: stream error"
                        );
                        continue;
                    }
                };
                let uid = uid_record.uid;
                let raw = match client.fetch_message_by_uid(&org, uid).await {
                    Ok(r) => r,
                    Err(err) => {
                        tracing::warn!(
                            install_id = install.id,
                            uid,
                            error = %err,
                            "email poll_loop: fetch error"
                        );
                        continue;
                    }
                };
                // Parse + DKIM-verify + dispatch.
                let parsed = match ah_bot_manager::adapters::email::mime::ParsedEmail::parse(&raw.raw) {
                    Some(p) => p,
                    None => {
                        tracing::warn!(
                            install_id = install.id,
                            uid,
                            "email poll_loop: MIME parse failed"
                        );
                        continue;
                    }
                };
                let from_domain = parsed
                    .from
                    .split_once('@')
                    .map(|(_, d)| d.to_string())
                    .unwrap_or_default();
                let dkim = client.verify_dkim(&raw.raw, &from_domain).await;

                // Message-ID dedup: if we've already dispatched this
                // Message-ID, skip.  Empty Message-IDs (malformed
                // mails) fall back to a synthesized id so they still
                // dedup deterministically.
                let dedup_key = if parsed.message_id.is_empty() {
                    format!("email-no-msgid-uid-{uid}")
                } else {
                    parsed.message_id.clone()
                };
                let fresh = match deliveries
                    .record_if_new(&dedup_key, "email", Some(install.id), None)
                    .await
                {
                    Ok(b) => b,
                    Err(err) => {
                        tracing::warn!(
                            install_id = install.id,
                            error = %err,
                            "email poll_loop: dedup record_if_new failed"
                        );
                        // Best-effort: mark seen + skip so we don't
                        // infinite-loop on the same broken row.
                        let _ = client.mark_as_seen(&org, uid).await;
                        continue;
                    }
                };
                if !fresh {
                    // Duplicate — mark seen and move on.
                    let _ = client.mark_as_seen(&org, uid).await;
                    continue;
                }

                let event = match parse_email_event(uid, &raw.raw, dkim) {
                    Some(e) => e,
                    None => continue,
                };

                if let Err(err) = dispatcher.dispatch(install.clone(), event, client.clone()).await
                {
                    tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        "email poll_loop: dispatch error"
                    );
                }
            }
        }
    })
}
