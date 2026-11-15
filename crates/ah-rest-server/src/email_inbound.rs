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

use crate::state::AppState;
use ah_bot_manager::adapters::email::client::DkimResult;
use ah_bot_manager::adapters::email::events::{ParsedEmailEvent, parse_email_event};
use ah_bot_manager::adapters::email::smtp::build_reply;
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall,
    ChatOrgInstallStore, ChatProjectBindingStore, CreateProjectBindingParams, DmarcOverride,
    DmarcPolicy, DmarcVerdict, EmailApiClient, EmailBounceKind, JtiSeenSet, OrgInstall,
    OutboundEmail, ParsedEmailMessage, StartTokenError, StartTokenSigner, evaluate_dmarc_verdict,
};
use futures::StreamExt;
use std::str::FromStr;

use crate::email_agent_threads::{AgentThread, AgentThreads, ConversationEmailDispatcher};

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

    /// Dispatch a reply to a thread an agent started
    /// ([`crate::email_agent_threads`], EML-AREQ1) to the thread's owner.
    /// The sender has no binding: the thread, not the address, is what
    /// admits the message. The default hands it to [`Self::dispatch`], which
    /// is right for a dispatcher with no notion of an owner.
    async fn dispatch_thread_reply(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        thread: AgentThread,
    ) -> anyhow::Result<()> {
        let _ = thread;
        self.dispatch(install, event, client).await
    }
}

/// Per-row Email API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MailpitHttpEmailApiClient`]; production returns
/// a shared [`ah_bot_manager::RealEmailApiClient`].
pub trait EmailApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn EmailApiClient>;
}

// ---------------------------------------------------------------------------
// M3: DMARC policy resolver (test seam)
// ---------------------------------------------------------------------------

/// Per-domain DMARC policy resolver.  Production wires a resolver
/// that runs a `trust_dns_resolver::TokioAsyncResolver` against the
/// system DNS config; tests inject a [`StaticDmarcResolver`] that
/// returns a fixed policy per domain.
#[async_trait::async_trait]
pub trait DmarcPolicyResolver: Send + Sync {
    /// Resolve the DMARC policy for `sender_domain`.  Returns
    /// [`DmarcPolicy::none()`] when no record is published.
    async fn resolve(&self, sender_domain: &str) -> DmarcPolicy;
}

/// Static resolver used by the M3 integration tests.  Maps a domain
/// to a fixed policy.  Domains absent from the map resolve to
/// [`DmarcPolicy::none()`].
pub struct StaticDmarcResolver {
    map: std::sync::Mutex<HashMap<String, DmarcPolicy>>,
}

impl Default for StaticDmarcResolver {
    fn default() -> Self {
        Self {
            map: std::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl StaticDmarcResolver {
    /// Construct an empty resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the policy for `domain`.
    pub fn set(&self, domain: &str, policy: DmarcPolicy) {
        self.map
            .lock()
            .expect("dmarc resolver mutex")
            .insert(domain.to_ascii_lowercase(), policy);
    }
}

#[async_trait::async_trait]
impl DmarcPolicyResolver for StaticDmarcResolver {
    async fn resolve(&self, sender_domain: &str) -> DmarcPolicy {
        self.map
            .lock()
            .expect("dmarc resolver mutex")
            .get(&sender_domain.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(DmarcPolicy::none)
    }
}

// ---------------------------------------------------------------------------
// M3: in-memory quarantine store
// ---------------------------------------------------------------------------

/// A single quarantined message.  M3 stores these in memory; a
/// follow-up milestone adds a `chat_quarantined_messages` schema
/// migration if persistence is required.
#[derive(Debug, Clone)]
pub struct QuarantinedEmail {
    /// Tenant the install belongs to.
    pub org_id: String,
    /// `chat_org_installs.id` the message came in through.
    pub install_id: i64,
    /// Sender address.
    pub from: String,
    /// Recipient address (the bot's mailbox).
    pub to: String,
    /// Subject.
    pub subject: String,
    /// Message-ID.
    pub message_id: String,
    /// Reason for the quarantine.
    pub reason: String,
    /// Time the message was buffered.
    pub quarantined_at: chrono::DateTime<chrono::Utc>,
}

/// In-memory FIFO + per-tenant index for quarantined messages.
#[derive(Default)]
pub struct QuarantineStore {
    inner: tokio::sync::Mutex<Vec<QuarantinedEmail>>,
}

impl QuarantineStore {
    /// Construct an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a quarantined message.
    pub async fn push(&self, msg: QuarantinedEmail) {
        self.inner.lock().await.push(msg);
    }

    /// List quarantined messages for `org_id`.  Returns most-recent
    /// first.
    pub async fn list_for_tenant(&self, org_id: &str) -> Vec<QuarantinedEmail> {
        let guard = self.inner.lock().await;
        guard.iter().rev().filter(|m| m.org_id == org_id).cloned().collect()
    }

    /// Total entries currently held.
    pub async fn len(&self) -> usize {
        self.inner.lock().await.len()
    }

    /// Whether the quarantine store has any entries.
    pub async fn is_empty(&self) -> bool {
        self.inner.lock().await.is_empty()
    }
}

/// The Email API client of `install`: `per_row`'s when a per-row resolver is
/// wired, otherwise the production client over the system DNS configuration
/// (tests always wire a per-row resolver, so the fallback is the production
/// cutover path).
pub fn resolve_email_client(
    per_row: Option<&Arc<dyn EmailApiClientResolver>>,
    install: &ChatOrgInstall,
) -> Result<Arc<dyn EmailApiClient>, ah_bot_manager::EmailError> {
    match per_row {
        Some(resolver) => Ok(resolver.resolve(install)),
        None => Ok(Arc::new(
            ah_bot_manager::RealEmailApiClient::with_system_dns_resolver()?,
        )),
    }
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
        org_id: install.org_id.clone(),
        extra,
    }
}

/// Scripted dispatcher used by the M1 integration tests + the
/// onboarding-flow smoke tests.  Records every inbound event;
/// constructs a canned reply via SMTP for every invocation.
pub struct ScriptedEmailDispatcher {
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedEmailEvent)>>,
    thread_replies: std::sync::Mutex<Vec<(String, AgentThread)>>,
    reply_body: String,
}

impl ScriptedEmailDispatcher {
    /// Build a dispatcher that replies with `reply_body` for every
    /// inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            thread_replies: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of inbound events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedEmailEvent)> {
        self.seen.lock().expect("scripted email dispatcher seen lock").clone()
    }

    /// The replies to agent threads dispatched so far: the `Message-ID` of
    /// each reply and the thread (with its owner) it was dispatched to.
    pub fn thread_replies(&self) -> Vec<(String, AgentThread)> {
        self.thread_replies
            .lock()
            .expect("scripted email dispatcher thread lock")
            .clone()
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

    async fn dispatch_thread_reply(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        thread: AgentThread,
    ) -> anyhow::Result<()> {
        self.thread_replies
            .lock()
            .expect("scripted email dispatcher thread lock")
            .push((event.parsed.message_id.clone(), thread));
        self.dispatch(install, event, client).await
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
/// 9. **Unbound sender replying to an agent thread** (AQ1) → delegate to
///    the inner dispatcher's `dispatch_thread_reply`, for the thread's
///    owner.  Requires a DKIM-authenticated message.
/// 10. **Other unbound sender** → drop silently (logged INFO).  When
///     `install_metadata.send_unbound_hint = true` is set, reply with a
///     short "you need to bind first" hint.
/// 11. **Delivery-failed recipient** → outbound suppression: when the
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
    /// dispatch time).
    pub chat_org_installs: Arc<ChatOrgInstallStore>,
    /// M3: DMARC policy resolver.  When `None`, DMARC enforcement
    /// is skipped (matches M2 behavior).
    pub dmarc_resolver: Option<Arc<dyn DmarcPolicyResolver>>,
    /// M3: quarantine store — buffers messages that DMARC says to
    /// `quarantine` without invoking the agent.
    pub quarantine: Arc<QuarantineStore>,
    /// M3: optional webhook-delivery store for recording DMARC drops.
    /// When `None`, drops are only logged.
    pub deliveries: Option<Arc<ah_bot_manager::ChatWebhookDeliveryStore>>,
    /// AQ1: the messages agents sent from their mailboxes. Attached
    /// ([`Self::attach_agent_threads`]) where agents send mail; without it a
    /// message from an unbound sender is always dropped (the M2 behavior).
    agent_threads: std::sync::OnceLock<AgentThreads>,
}

impl ProductionEmailDispatcher {
    /// Construct a new production dispatcher (without DMARC enforcement).
    /// This matches the M2 surface; M3 wires DMARC via
    /// [`Self::with_dmarc`] when a resolver is available.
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
            dmarc_resolver: None,
            quarantine: Arc::new(QuarantineStore::new()),
            deliveries: None,
            agent_threads: std::sync::OnceLock::new(),
        })
    }

    /// AQ1 (EML-AREQ1): let a message from an unbound sender through when it
    /// replies to a thread an agent started, found in `threads`. Takes
    /// effect once; returns whether `threads` was the one attached.
    pub fn attach_agent_threads(&self, threads: AgentThreads) -> bool {
        self.agent_threads.set(threads).is_ok()
    }

    /// The agent thread an unbound sender's message replies to, when it may
    /// be dispatched: the message must be authenticated (its DKIM signature
    /// for the sender's domain verified), because the thread's headers are
    /// visible to everyone the agent wrote to, and a forged reply would
    /// otherwise put text in front of the agent. A message failing the
    /// gate never reaches here (see the DKIM/DMARC step of `dispatch`).
    async fn agent_thread_of(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
    ) -> Option<AgentThread> {
        let threads = self.agent_threads.get()?;
        if !matches!(event.dkim, DkimResult::Pass) {
            tracing::info!(
                install_id = install.id,
                sender = %event.parsed.from,
                dkim = ?event.dkim,
                "email_inbound: unbound sender not authenticated; not matching it to a thread"
            );
            return None;
        }
        match threads.thread_of_reply(install, &event.parsed).await {
            Ok(thread) => thread,
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "email_inbound: agent thread lookup failed; dropping"
                );
                None
            }
        }
    }

    /// M3: construct with DMARC enforcement + quarantine store +
    /// optional webhook-delivery audit.  Drop-recording uses
    /// `deliveries.record_if_new` with `reason="dmarc_reject"` when
    /// supplied.
    // reason: this is a builder-style assembly point that pulls together
    // the M3 wiring; collapsing args into a struct would just shift the
    // arity onto the caller without simplifying anything.
    #[allow(clippy::too_many_arguments)]
    pub fn with_dmarc(
        inner: Arc<dyn EmailInboundDispatcher>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        chat_bindings: Arc<ChatBindingStore>,
        chat_project_bindings: Arc<ChatProjectBindingStore>,
        chat_org_installs: Arc<ChatOrgInstallStore>,
        dmarc_resolver: Arc<dyn DmarcPolicyResolver>,
        quarantine: Arc<QuarantineStore>,
        deliveries: Option<Arc<ah_bot_manager::ChatWebhookDeliveryStore>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            start_token_signer,
            start_token_seen,
            chat_bindings,
            chat_project_bindings,
            chat_org_installs,
            dmarc_resolver: Some(dmarc_resolver),
            quarantine,
            deliveries,
            agent_threads: std::sync::OnceLock::new(),
        })
    }

    /// M3: compute the DMARC verdict for `event` under the install's
    /// per-tenant override.  Returns `Pass` when no resolver is wired
    /// (i.e. M2 mode) so the caller falls through to the legacy
    /// drop-on-Fail behavior.
    async fn dmarc_verdict_for(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
    ) -> DmarcVerdict {
        let Some(resolver) = self.dmarc_resolver.as_ref() else {
            return DmarcVerdict::Pass;
        };
        // Per-tenant override.
        let override_str = install
            .metadata_json()
            .get("dmarc_policy_override")
            .and_then(|v| v.as_str())
            .unwrap_or("enforce")
            .to_string();
        let override_ = DmarcOverride::from_str(&override_str).unwrap_or_default();
        if matches!(override_, DmarcOverride::Off) {
            return DmarcVerdict::Pass;
        }
        // Resolve the policy for the sender's domain.
        let domain = event
            .parsed
            .from
            .rsplit_once('@')
            .map(|(_, d)| d.trim_matches('>').to_string())
            .unwrap_or_default();
        if domain.is_empty() {
            return DmarcVerdict::Pass;
        }
        let policy = resolver.resolve(&domain).await;
        let dkim_passed = matches!(
            event.dkim,
            DkimResult::Pass | DkimResult::Neutral | DkimResult::None
        );
        let verdict = evaluate_dmarc_verdict(dkim_passed, &policy, override_);
        if matches!(override_, DmarcOverride::Monitor) {
            tracing::info!(
                install_id = install.id,
                domain = %domain,
                policy = ?policy.p,
                verdict = ?verdict,
                "email_inbound: DMARC monitor mode"
            );
            return DmarcVerdict::Pass;
        }
        verdict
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
const UNBOUND_HINT_REPLY: &str = "This address is not bound to an AH account. Mint a /bind token in the AH web UI and reply with `/bind <token>`.";

/// Confirmation reply for a successful `/bind`.
const BIND_OK_REPLY: &str = "Your email address is now bound to your AH account. Reply to this thread to talk to the agent.";

/// Confirmation reply for a successful `/bind-project`.
const BIND_PROJECT_OK_REPLY: &str = "This distribution list is now bound to the requested workspace. Subsequent emails from this address route to the bound workspace.";

/// Confirmation reply for `/unbind`.
const UNBIND_OK_REPLY: &str =
    "Your binding has been revoked. Future emails will be dropped silently until you rebind.";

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
        // 1. DKIM Fail → consult DMARC policy.  When the dispatcher
        //    has no DMARC resolver wired, fall back to M1/M2 behavior
        //    (drop on Fail).  Otherwise the policy gates the action.
        if matches!(event.dkim, DkimResult::Fail) {
            let verdict = self.dmarc_verdict_for(&install, &event).await;
            match verdict {
                DmarcVerdict::Reject => {
                    tracing::warn!(
                        uid = event.uid,
                        message_id = %event.parsed.message_id,
                        sender = %event.parsed.from,
                        "email_inbound: DKIM Fail + DMARC p=reject; dropping"
                    );
                    if let Some(deliveries) = &self.deliveries {
                        let key = if event.parsed.message_id.is_empty() {
                            format!("email-dmarc-reject-{}", event.uid)
                        } else {
                            format!("dmarc-reject:{}", event.parsed.message_id)
                        };
                        let _ =
                            deliveries.record_if_new(&key, "email", Some(install.id), None).await;
                    }
                    let org = install_to_org(&install);
                    let _ = client.mark_as_seen(&org, event.uid).await;
                    return Ok(());
                }
                DmarcVerdict::Quarantine => {
                    tracing::warn!(
                        uid = event.uid,
                        message_id = %event.parsed.message_id,
                        sender = %event.parsed.from,
                        "email_inbound: DKIM Fail + DMARC p=quarantine; buffering"
                    );
                    self.quarantine
                        .push(QuarantinedEmail {
                            org_id: install.org_id.clone(),
                            install_id: install.id,
                            from: event.parsed.from.clone(),
                            to: event.parsed.to.join(","),
                            subject: event.parsed.subject.clone(),
                            message_id: event.parsed.message_id.clone(),
                            reason: "dmarc_quarantine".to_string(),
                            quarantined_at: chrono::Utc::now(),
                        })
                        .await;
                    let org = install_to_org(&install);
                    let _ = client.mark_as_seen(&org, event.uid).await;
                    return Ok(());
                }
                DmarcVerdict::Pass => {
                    // No DMARC verdict (or override=off/monitor; or
                    // p=none).  Fall through to M2 behavior — DKIM
                    // Fail still drops when there's no DMARC resolver.
                    if self.dmarc_resolver.is_none() {
                        tracing::warn!(
                            uid = event.uid,
                            message_id = %event.parsed.message_id,
                            "email_inbound: DKIM Fail; dropping message (no DMARC resolver)"
                        );
                        return Ok(());
                    }
                    // DMARC said pass → proceed.
                }
            }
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
            if !bounce.failed_recipient.is_empty() && matches!(bounce.kind, EmailBounceKind::Hard) {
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
            // An address an agent wrote to (EML-AREQ2) is suppressed for the
            // organization, bound or not: a later send to it is refused before
            // any SMTP traffic.
            if let Some(threads) = self.agent_threads.get() {
                match threads.learn_from_bounce(&install, &bounce, event.dkim).await {
                    Ok(outcome) => tracing::info!(
                        install_id = install.id,
                        recipient = %bounce.failed_recipient,
                        outcome = ?outcome,
                        "email_inbound: bounce applied to the organization's suppressions"
                    ),
                    Err(err) => tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        recipient = %bounce.failed_recipient,
                        "email_inbound: recording the suppression failed"
                    ),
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
        let user_binding =
            self.chat_bindings.get_active(EMAIL_CHANNEL_TYPE, &sender).await.unwrap_or(None);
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
                // Unbound.  A reply to a thread an agent started is
                // dispatched to the thread's owner (EML-AREQ1), matched by
                // its headers and not by the address.
                if let Some(thread) = self.agent_thread_of(&install, &event).await {
                    tracing::info!(
                        install_id = install.id,
                        sender = %sender,
                        thread = %thread.thread_id,
                        "email_inbound: reply to an agent thread — routing to its owner"
                    );
                    // The reply is recorded on the thread (new until its content
                    // is recorded) before it is dispatched: a failure here is
                    // the dispatch's failure, so the message is fetched again
                    // and recorded then (recording is idempotent per message).
                    if let Some(threads) = self.agent_threads.get() {
                        threads.receive_reply(&install, &thread.thread_id, &event.parsed).await?;
                    }
                    return self.inner.dispatch_thread_reply(install, event, client, thread).await;
                }
                // Otherwise drop silently (optional hint per install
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
                    let _ =
                        self.send_reply(&client, &install, &event.parsed, UNBOUND_HINT_REPLY).await;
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
                if let Err(err) = self.chat_bindings.revoke(EMAIL_CHANNEL_TYPE, &sender).await {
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
                        &claims.org_id,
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
                        self.send_reply(&client, &install, &event.parsed, TOKEN_EXPIRED_REPLY)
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
                        org_id: claims.org_id.clone(),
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

/// The production email dispatcher of `state`: the M2 surface (commands,
/// bindings, bounces) over [`ConversationEmailDispatcher`], which dispatches
/// through the conversation path chat uses, with the agent threads of
/// `state`'s database attached so replies to threads an agent started reach
/// their owner (EML-AREQ1).
pub fn production_email_dispatcher(state: &AppState) -> Arc<ProductionEmailDispatcher> {
    let threads = AgentThreads::for_state(state);
    let inner = ConversationEmailDispatcher::new(state.clone(), threads.clone());
    let dispatcher = ProductionEmailDispatcher::new(
        inner,
        Arc::clone(&state.start_token_signer),
        state.start_token_seen.clone(),
        Arc::clone(&state.chat_bindings),
        Arc::clone(&state.chat_project_bindings),
        Arc::clone(&state.chat_org_installs),
    );
    dispatcher.attach_agent_threads(threads);
    dispatcher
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
                let parsed =
                    match ah_bot_manager::adapters::email::mime::ParsedEmail::parse(&raw.raw) {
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
                let from_domain =
                    parsed.from.split_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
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

// ---------------------------------------------------------------------------
// M3: MailboxPollSupervisor (multi-tenant)
// ---------------------------------------------------------------------------

/// Default global cap on concurrent IMAP connections across all
/// installs.  Mirrors `ServerConfig::email_max_concurrent_polls`.
pub const DEFAULT_EMAIL_MAX_CONCURRENT_POLLS: usize = 50;

/// Threshold above which a per-install poll task updates
/// `chat_org_installs.last_error` to `"mailbox degraded"`.
const DEGRADED_FAILURE_THRESHOLD: u32 = 3;

/// Threshold above which a per-install poll task updates
/// `chat_org_installs.last_error` to `"mailbox unreachable"`.
const UNREACHABLE_FAILURE_THRESHOLD: u32 = 30;

/// Initial backoff between IMAP reconnect attempts.
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_secs(1);

/// Cap on the exponential reconnect backoff.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(300);

/// One spawned per-install worker handle.  Drop the supervisor to
/// abort every worker.
pub struct MailboxPollWorker {
    /// `chat_org_installs.id` of the install this worker drives.
    pub install_id: i64,
    /// Cancellation token; signal it to stop the worker.
    pub cancel: tokio_util::sync::CancellationToken,
    /// Join handle for the spawned task.
    pub handle: tokio::task::JoinHandle<()>,
}

/// Multi-tenant supervisor for `chat_org_installs` rows whose
/// `install_metadata.transport` selects IMAP-pull.  On boot the
/// supervisor enumerates all active email installs and spawns one
/// [`MailboxPollWorker`] per install.  A global semaphore caps
/// concurrent IMAP connections.
pub struct MailboxPollSupervisor {
    /// One worker per install_id.
    workers: tokio::sync::Mutex<HashMap<i64, MailboxPollWorker>>,
    /// Global concurrency limiter.
    semaphore: Arc<tokio::sync::Semaphore>,
    /// Resolver used to pick the API client per install.
    resolver: Arc<dyn EmailApiClientResolver>,
    /// Dispatcher shared across all workers.
    dispatcher: Arc<dyn EmailInboundDispatcher>,
    /// Deliveries store used for dedup.
    deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
    /// Installs store used to update `last_error`.
    install_store: Arc<ChatOrgInstallStore>,
    /// Poll tick used when IDLE is unavailable.
    poll_tick: Duration,
}

impl MailboxPollSupervisor {
    /// Construct a supervisor.  The caller spawns workers via
    /// [`Self::start_all`] (or [`Self::spawn_for_install`] for a
    /// single install).
    pub fn new(
        resolver: Arc<dyn EmailApiClientResolver>,
        dispatcher: Arc<dyn EmailInboundDispatcher>,
        deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
        install_store: Arc<ChatOrgInstallStore>,
        max_concurrent: usize,
        poll_tick: Duration,
    ) -> Arc<Self> {
        let max = max_concurrent.max(1);
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            semaphore: Arc::new(tokio::sync::Semaphore::new(max)),
            resolver,
            dispatcher,
            deliveries,
            install_store,
            poll_tick,
        })
    }

    /// Spawn workers for every active IMAP-pull email install.  Relay
    /// installs (transport = sendgrid/mailgun/postmark) are skipped —
    /// they're served by the webhook handler.
    pub async fn start_all(self: &Arc<Self>) -> anyhow::Result<()> {
        let installs = self
            .install_store
            .list_active_by_channel_type(ah_bot_manager::EMAIL_CHANNEL_TYPE)
            .await
            .map_err(|e| anyhow::anyhow!("list installs: {e}"))?;
        for install in installs {
            // Skip relay-mode installs — those have no poll loop.
            let transport = install
                .metadata_json()
                .get("transport")
                .and_then(|v| v.as_str())
                .unwrap_or("imap")
                .to_string();
            if transport != "imap" {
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
        let deliveries = self.deliveries.clone();
        let install_store = self.install_store.clone();
        let semaphore = self.semaphore.clone();
        let tick = self.poll_tick;
        let handle = tokio::spawn(async move {
            run_install_worker(
                install,
                resolver,
                dispatcher,
                deliveries,
                install_store,
                semaphore,
                tick,
                cancel_clone,
            )
            .await;
        });
        guard.insert(
            install_id,
            MailboxPollWorker {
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
            // Best-effort: wait briefly for the worker to exit; if it
            // doesn't (it's stuck in IDLE), the abort fallback covers.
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
        let workers: Vec<MailboxPollWorker> = guard.drain().map(|(_, w)| w).collect();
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

/// Per-install poll worker.  Owns the IMAP IDLE wait + poll-cycle
/// loop; runs until `cancel` fires.
#[allow(clippy::too_many_arguments)]
async fn run_install_worker(
    install: ChatOrgInstall,
    resolver: Arc<dyn EmailApiClientResolver>,
    dispatcher: Arc<dyn EmailInboundDispatcher>,
    deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
    install_store: Arc<ChatOrgInstallStore>,
    semaphore: Arc<tokio::sync::Semaphore>,
    tick: Duration,
    cancel: tokio_util::sync::CancellationToken,
) {
    let mut consecutive_failures: u32 = 0;
    let mut backoff = INITIAL_RECONNECT_BACKOFF;
    let client = resolver.resolve(&install);
    let org = install_to_org(&install);
    loop {
        if cancel.is_cancelled() {
            break;
        }

        // Acquire a permit on the global semaphore so we cap the total
        // concurrent IMAP connections.  Drop the permit at the end of
        // one cycle (after the poll + dispatch fan-out) so other
        // installs can advance.
        let _permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            p = semaphore.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            }
        };

        let poll_result = run_one_poll_cycle(
            &install,
            &org,
            client.clone(),
            dispatcher.clone(),
            deliveries.clone(),
        )
        .await;

        match poll_result {
            Ok(()) => {
                if consecutive_failures > 0 {
                    // Clear the last_error column on recovery.
                    if let Err(e) = install_store.update_last_error(install.id, None).await {
                        tracing::debug!(install_id = install.id, error = %e, "clear last_error");
                    }
                }
                consecutive_failures = 0;
                backoff = INITIAL_RECONNECT_BACKOFF;
            }
            Err(err) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    consecutive_failures,
                    "email supervisor: poll cycle error; backing off"
                );
                let status = if consecutive_failures >= UNREACHABLE_FAILURE_THRESHOLD {
                    Some("mailbox unreachable")
                } else if consecutive_failures >= DEGRADED_FAILURE_THRESHOLD {
                    Some("mailbox degraded")
                } else {
                    None
                };
                if let Some(s) = status {
                    if let Err(e) =
                        install_store.update_last_error(install.id, Some(s.to_string())).await
                    {
                        tracing::debug!(install_id = install.id, error = %e, "set last_error");
                    }
                    if consecutive_failures >= UNREACHABLE_FAILURE_THRESHOLD {
                        tracing::error!(
                            install_id = install.id,
                            "email supervisor: mailbox unreachable; {consecutive_failures} consecutive failures"
                        );
                    }
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(backoff + jitter(backoff)) => {}
                }
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                continue;
            }
        }

        // Wait `tick` between cycles (or until cancelled).
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(tick) => {}
        }
    }
}

/// Run one poll cycle: open the inbox stream, fetch + dispatch every
/// new UID.  Returns Err on transport errors so the supervisor can
/// apply the failure-count + backoff policy.
async fn run_one_poll_cycle(
    install: &ChatOrgInstall,
    org: &OrgInstall,
    client: Arc<dyn EmailApiClient>,
    dispatcher: Arc<dyn EmailInboundDispatcher>,
    deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
) -> Result<(), String> {
    let stream = client.poll_inbox(org).await.map_err(|e| e.to_string())?;
    let mut s = stream;
    while let Some(item) = s.next().await {
        let uid_record = match item {
            Ok(u) => u,
            Err(err) => {
                tracing::warn!(install_id = install.id, error = %err, "email supervisor: stream error");
                continue;
            }
        };
        let uid = uid_record.uid;
        let raw = match client.fetch_message_by_uid(org, uid).await {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(install_id = install.id, uid, error = %err, "email supervisor: fetch error");
                continue;
            }
        };
        let parsed = match ah_bot_manager::adapters::email::mime::ParsedEmail::parse(&raw.raw) {
            Some(p) => p,
            None => {
                tracing::warn!(
                    install_id = install.id,
                    uid,
                    "email supervisor: MIME parse failed"
                );
                continue;
            }
        };
        let from_domain =
            parsed.from.split_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
        let dkim = client.verify_dkim(&raw.raw, &from_domain).await;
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
                tracing::warn!(install_id = install.id, error = %err, "email supervisor: dedup error");
                let _ = client.mark_as_seen(org, uid).await;
                continue;
            }
        };
        if !fresh {
            let _ = client.mark_as_seen(org, uid).await;
            continue;
        }
        let event = match parse_email_event(uid, &raw.raw, dkim) {
            Some(e) => e,
            None => continue,
        };
        if let Err(err) = dispatcher.dispatch(install.clone(), event, client.clone()).await {
            tracing::warn!(install_id = install.id, error = %err, "email supervisor: dispatch error");
        }
    }
    Ok(())
}

/// Random jitter ±30s applied on top of the configured backoff.
fn jitter(backoff: Duration) -> Duration {
    use std::time::{SystemTime, UNIX_EPOCH};
    let max = backoff.as_millis().min(30_000) as u64;
    let raw = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let signed_delta = (raw % (2 * max + 1)) as i64 - max as i64;
    if signed_delta < 0 {
        Duration::from_millis(0)
    } else {
        Duration::from_millis(signed_delta as u64)
    }
}

// ---------------------------------------------------------------------------
// M3: Dispatch a raw email (used by the relay-mode webhook handler).
// ---------------------------------------------------------------------------

/// Process a raw MIME blob received via a relay-mode webhook.  The
/// pipeline mirrors the IMAP-pull worker's: parse → DKIM verify →
/// dedup → dispatch.  The caller passes a synthetic `uid` for the
/// audit trail.
pub async fn dispatch_raw_email(
    install: ChatOrgInstall,
    client: Arc<dyn EmailApiClient>,
    dispatcher: Arc<dyn EmailInboundDispatcher>,
    deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
    raw_bytes: Vec<u8>,
    synthetic_uid: u32,
) -> anyhow::Result<()> {
    let parsed = match ah_bot_manager::adapters::email::mime::ParsedEmail::parse(&raw_bytes) {
        Some(p) => p,
        None => {
            anyhow::bail!("MIME parse failed");
        }
    };
    let from_domain = parsed.from.split_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
    let dkim = client.verify_dkim(&raw_bytes, &from_domain).await;
    let dedup_key = if parsed.message_id.is_empty() {
        format!("email-relay-uid-{synthetic_uid}")
    } else {
        parsed.message_id.clone()
    };
    dispatch_verified_email(
        VerifiedEmail {
            install,
            client,
            dispatcher,
            deliveries,
            raw: &raw_bytes,
            uid: synthetic_uid,
            dkim,
        },
        &dedup_key,
    )
    .await
}

/// A raw message whose DKIM verdict is already known, bound for one install.
pub struct VerifiedEmail<'a> {
    /// The install the message is for.
    pub install: ChatOrgInstall,
    /// The install's API client (replies go out through it).
    pub client: Arc<dyn EmailApiClient>,
    /// The install's dispatcher.
    pub dispatcher: Arc<dyn EmailInboundDispatcher>,
    /// The delivery dedup store.
    pub deliveries: Arc<ah_bot_manager::ChatWebhookDeliveryStore>,
    /// The raw RFC 5322 message.
    pub raw: &'a [u8],
    /// The UID recorded on the event (a synthetic one off IMAP).
    pub uid: u32,
    /// The DKIM verdict.
    pub dkim: DkimResult,
}

/// The shared tail of every raw-message path into the Email Channel: claim
/// `dedup_key` (a delivery seen before is acknowledged without dispatch), then
/// parse the event and hand it to the install's dispatcher.
pub async fn dispatch_verified_email(
    email: VerifiedEmail<'_>,
    dedup_key: &str,
) -> anyhow::Result<()> {
    let fresh = email
        .deliveries
        .record_if_new(dedup_key, "email", Some(email.install.id), None)
        .await
        .map_err(|e| anyhow::anyhow!("dedup: {e}"))?;
    if !fresh {
        return Ok(());
    }
    let event = match parse_email_event(email.uid, email.raw, email.dkim) {
        Some(e) => e,
        None => anyhow::bail!("parse_email_event returned None"),
    };
    email.dispatcher.dispatch(email.install, event, email.client).await
}
