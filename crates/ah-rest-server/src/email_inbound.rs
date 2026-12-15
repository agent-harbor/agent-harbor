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
use ah_bot_manager::adapters::email::bound_sender::{
    BoundSenderDkimDecision, BoundSenderDkimPolicy,
};
use ah_bot_manager::adapters::email::client::DkimResult;
use ah_bot_manager::adapters::email::events::{ParsedEmailEvent, parse_email_event};
use ah_bot_manager::adapters::email::smtp::build_reply;
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall,
    ChatOrgInstallStore, ChatProjectBindingStore, ClaimToken, CreateProjectBindingParams,
    DeliveryClaim, DmarcOverride, DmarcPolicy, DmarcVerdict, EmailApiClient, EmailBounceKind,
    JtiSeenSet, OrgInstall, OutboundEmail, ParsedEmailMessage, StartTokenError, StartTokenSigner,
    evaluate_dmarc_verdict,
};
use futures::StreamExt;
use std::str::FromStr;

use crate::email_agent_threads::{
    AgentThread, AgentThreads, BounceOutcome, ConversationEmailDispatcher,
};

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
/// 3. **`/bind` slash command** → only with DKIM `Pass` (below); consume
///    the start-token JWT (`scope = user-bind`).  On success: upsert
///    `chat_user_bindings` keyed by `(channel_type="email",
///    platform_user_id=<sender>)`; send confirmation reply.
///    On replay (JTI seen): drop silently (no reply).
///    On invalid / expired: send "your link expired" reply.
/// 4. **`/bind-project` slash command** → only with DKIM `Pass`; consume
///    the project-bind JWT (`scope = project-bind`); insert
///    `chat_project_bindings` keyed by `(channel_type="email",
///    platform_project_id=<sender>)`; send confirmation reply.
/// 5. **`/unbind`** → only past the bound-sender DKIM gate (below); revoke
///    the sender's active binding; reply.
/// 6. **`/help`** → reply with static help text.
/// 7. **Project-bound sender** → past the bound-sender DKIM gate, delegate
///    to inner (project context).
/// 8. **User-bound sender (allowlist)** → past the bound-sender DKIM gate,
///    delegate to inner (user context).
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
///
/// **The bound-sender DKIM gate** (`specs/Communication-Channels.md`
/// § "Inbound authentication", "Bound senders"). `From:` is whatever the
/// sender typed, so a message acts for a bound address only with an aligned
/// DKIM pass ([`DkimResult::Pass`]). Unsigned (`None`), `Neutral` and `Fail`
/// mail from a bound address — and a `/unbind` the gate refuses — is
/// dropped: logged at WARN, marked seen, not dispatched and not answered (a
/// reply would go to an address the message may have forged). The install's
/// `install_metadata.dkim_unsigned_opt_out` is parsed but not honoured until
/// binding lookups are scoped by organization
/// ([`Self::bound_sender_decision`]). `/bind` and `/bind-project` change who
/// an address acts for, so they need `Pass` whatever the opt-out says
/// (decided 2026-12-11, pending operator review);
/// a refused one burns its token and is logged with [`bind_refusal_notice`].
/// A hard bounce marks a binding delivery-failed only when proven to concern
/// mail sent to that address ([`bounce_from_reporting_mta`], or the agent
/// threads' recorded `Message-ID`). A
/// [`DkimResult::TempError`] verdict is returned as
/// [`DkimTemporarilyUnavailable`], so the caller retries the message.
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
    /// The installs whose `dkim_unsigned_opt_out` has been reported as
    /// ignored ([`Self::bound_sender_decision`]): once per install.
    opt_out_ignored_reported: std::sync::Mutex<std::collections::HashSet<i64>>,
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
            opt_out_ignored_reported: std::sync::Mutex::default(),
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
            opt_out_ignored_reported: std::sync::Mutex::default(),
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
        if self.is_suppressed(&install.org_id, &parsed.from).await {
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

    /// True when the sender address is marked `delivery_failed_at` in
    /// the active binding of the tenant `org_id` (the tenant whose mailbox
    /// would reply): a bounce is evidence about that tenant's mail only.
    async fn is_suppressed(&self, org_id: &str, sender: &str) -> bool {
        match self
            .chat_bindings
            .get_active_for_tenant(EMAIL_CHANNEL_TYPE, &normalize_address(sender), org_id)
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

/// Whether a bounce comes from a reporting MTA that can speak for mail to
/// `failed_recipient`: its DKIM verdict is a pass (so its `From:` domain is
/// genuine), its `From:` is a domain's bounce mailbox (`MAILER-DAEMON` or
/// `postmaster`, RFC 5321 §4.5.1 and RFC 3464 practice — reserved names an
/// ordinary user of a shared mail provider cannot register), and that domain
/// is aligned (equal, parent or child) with the failed recipient's domain or
/// the bot's own domain (`install_metadata.bot_email_address`), whose MTA
/// reports failed deliveries of the bot's replies.
fn bounce_from_reporting_mta(
    install: &ChatOrgInstall,
    event: &ParsedEmailEvent,
    failed_recipient: &str,
) -> bool {
    if event.dkim != DkimResult::Pass {
        return false;
    }
    let sender = normalize_address(&event.parsed.from);
    let Some((local, sender_domain)) = sender.rsplit_once('@') else {
        return false;
    };
    if !matches!(local, "mailer-daemon" | "postmaster") {
        return false;
    }
    let domain_of = |address: &str| {
        normalize_address(address)
            .rsplit_once('@')
            .map(|(_, domain)| domain.to_string())
    };
    let bot_address = install
        .metadata_json()
        .get("bot_email_address")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    [
        domain_of(failed_recipient),
        bot_address.as_deref().and_then(domain_of),
    ]
    .iter()
    .flatten()
    .any(|domain| domains_aligned(sender_domain, domain))
}

/// Whether two domains are equal, or one is a subdomain of the other; both
/// must have at least two labels, so a bare top-level domain aligns with
/// nothing.
fn domains_aligned(a: &str, b: &str) -> bool {
    let a = a.trim_end_matches('.');
    let b = b.trim_end_matches('.');
    if !a.contains('.') || !b.contains('.') {
        return false;
    }
    a == b
        || a.strip_suffix(b).is_some_and(|prefix| prefix.ends_with('.'))
        || b.strip_suffix(a).is_some_and(|prefix| prefix.ends_with('.'))
}

/// The operator-facing notice of a refused `/bind` or `/bind-project`
/// (`command`) from `address`, naming its DKIM verdict `dkim`; `token_owner`
/// is the AH user who minted the token, when it was valid (it is now spent).
/// Logged, never mailed: a reply would go to the unauthenticated `From:`.
pub fn bind_refusal_notice(
    command: &str,
    address: &str,
    dkim: DkimResult,
    token_owner: Option<&str>,
) -> String {
    let domain = address.rsplit_once('@').map_or(address, |(_, domain)| domain);
    let token = match token_owner {
        Some(owner) => format!("its token, minted by AH user {owner}, is now spent"),
        None => "its token was not valid".to_string(),
    };
    // What the verdict means for the sender, in the operator's words.
    let verdict = match dkim {
        DkimResult::Pass => "a pass",
        DkimResult::None => "unsigned",
        DkimResult::Neutral => "signed by other domains only",
        DkimResult::Fail => "a failing signature, or one covering only part of the body (l=)",
        DkimResult::TempError => "not verifiable for now (the key lookup failed)",
    };
    format!(
        "email_inbound: refused {command} for {address}: binding an address by email needs \
         a DKIM signature aligned with {domain} that covers the whole message, and this \
         message's verdict is {verdict}; {token}. To bind it, enable DKIM signing for \
         {domain} at its mail provider, mint a new token and send {command} again; there is \
         no non-email bind path yet"
    )
}

/// Normalize an email address (lowercase, trim).
fn normalize_address(addr: &str) -> String {
    addr.trim().to_ascii_lowercase()
}

/// The slash command of `event` ([`ah_bot_manager::parse_email_command`]:
/// its `Subject:`, then the first line of its body).
///
/// The `Subject:` of a message with a DKIM `Pass` counts only when the
/// passing signature covers it ([`ParsedEmailEvent::subject_signed`]): a
/// signature that leaves `Subject` out of its `h=` tag lets anyone holding
/// the message put a `Subject: /unbind` (or a `/bind` with their own token)
/// on it without failing the signature, and the command would then act for
/// the signed sender.
///
/// The body of a message with a DKIM `Pass` counts only when the passing
/// signature covers how it is read as MIME
/// ([`ParsedEmailEvent::body_structure_signed`]): the signature covers the
/// body's bytes, but a `Content-Type:` or `Content-Transfer-Encoding:` it
/// leaves out of `h=` lets anyone holding the message re-split it (a
/// top-level `multipart/mixed` whose boundary matches a line of the signed
/// text) or re-encode it, so that the first body line is whatever they
/// choose; under a `relaxed` body canonicalization, whitespace the signature
/// ignores can likewise move where a nested part's body starts, so the body
/// must also read the same with that whitespace canonicalized. Such a
/// message is still handled as the sender's ordinary mail (its text reaches
/// the agent as it would without a command), but no command is taken from
/// its body.
///
/// A message without a pass acts for nobody — its binding commands are
/// refused and their tokens burned, its `/unbind` is dropped — so its
/// `Subject:` and body are read as before.
fn email_command(event: &ParsedEmailEvent) -> Option<ah_bot_manager::EmailParsedCommand> {
    let subject = if event.dkim != DkimResult::Pass || event.subject_signed {
        event.parsed.subject.as_str()
    } else {
        ""
    };
    let body = if event.dkim != DkimResult::Pass || event.body_structure_signed {
        event.parsed.text_body.as_str()
    } else {
        ""
    };
    ah_bot_manager::parse_email_command(subject, body)
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for ProductionEmailDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        // A verdict that may change on retry is neither trusted nor dropped:
        // the receiving paths retry such a message before it gets here, and
        // the error makes any other caller do the same.
        if event.dkim == DkimResult::TempError {
            return Err(DkimTemporarilyUnavailable.into());
        }
        // A binding command without a DKIM pass goes to its refusal before
        // the DMARC handling below drops failing mail, so every refused
        // `/bind` or `/bind-project` burns its token and logs its notice,
        // whatever its verdict.
        if event.dkim != DkimResult::Pass {
            if let Some(cmd) = email_command(&event) {
                if matches!(
                    cmd,
                    ah_bot_manager::EmailParsedCommand::Bind { .. }
                        | ah_bot_manager::EmailParsedCommand::BindProject { .. }
                ) {
                    return self.handle_command(install, event, client, cmd).await;
                }
            }
        }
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
            // An address an agent wrote to (EML-AREQ2) is suppressed for the
            // organization, bound or not: a later send to it is refused before
            // any SMTP traffic.
            let mut proven_by_threads = false;
            if let Some(threads) = self.agent_threads.get() {
                match threads.learn_from_bounce(&install, &bounce, event.dkim).await {
                    Ok(outcome) => {
                        proven_by_threads = matches!(outcome, BounceOutcome::Suppressed(_));
                        tracing::info!(
                            install_id = install.id,
                            recipient = %bounce.failed_recipient,
                            outcome = ?outcome,
                            "email_inbound: bounce applied to the organization's suppressions"
                        )
                    }
                    Err(err) => tracing::warn!(
                        install_id = install.id,
                        error = %err,
                        recipient = %bounce.failed_recipient,
                        "email_inbound: recording the suppression failed"
                    ),
                }
            }
            // Marking a binding delivery-failed stops every reply to it, so a
            // report must prove it is about mail sent to that address: either
            // it names a message this mailbox sent there (the agent-thread
            // proof above), or it comes, DKIM-signed, from the bounce mailbox
            // of the recipient's own mail domain or of the bot's
            // ([`bounce_from_reporting_mta`]). A DKIM pass alone proves only
            // the sender's domain: anyone with a mailbox that signs can send
            // a report naming any address.
            if !bounce.failed_recipient.is_empty() && matches!(bounce.kind, EmailBounceKind::Hard) {
                if proven_by_threads
                    || bounce_from_reporting_mta(&install, &event, &bounce.failed_recipient)
                {
                    if let Err(err) = self
                        .chat_bindings
                        .mark_delivery_failed(
                            EMAIL_CHANNEL_TYPE,
                            &bounce.failed_recipient,
                            &install.org_id,
                        )
                        .await
                    {
                        tracing::warn!(
                            install_id = install.id,
                            error = %err,
                            recipient = %bounce.failed_recipient,
                            "email_inbound: mark_delivery_failed failed"
                        );
                    }
                } else {
                    tracing::warn!(
                        install_id = install.id,
                        dkim = ?event.dkim,
                        sender = %sender,
                        recipient = %bounce.failed_recipient,
                        "email_inbound: hard bounce not proven to concern mail sent to the recipient; not marking the binding delivery-failed"
                    );
                }
            }
            // Mark seen so the poll loop doesn't redeliver.
            let org = install_to_org(&install);
            let _ = client.mark_as_seen(&org, event.uid).await;
            return Ok(());
        }

        // 3. Slash-command parsing.  Subject (when it counts, see
        //    `email_command`) + first body line.
        if let Some(cmd) = email_command(&event) {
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
            if !self.bound_sender_decision(&install, &sender, event.dkim).is_accepted() {
                return self
                    .drop_unauthenticated(&install, &event, &client, &sender, "project_binding")
                    .await;
            }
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
                if !self.bound_sender_decision(&install, &sender, event.dkim).is_accepted() {
                    return self
                        .drop_unauthenticated(&install, &event, &client, &sender, "user_binding")
                        .await;
                }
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
            // Binding an address needs proof that the message came from it:
            // a DKIM pass, which the unsigned-mail opt-out does not replace.
            // Otherwise anyone could bind any address to their own account
            // with their own token.
            EmailParsedCommand::Bind { token } if !matches!(event.dkim, DkimResult::Pass) => {
                self.refuse_unauthenticated_bind(
                    &install,
                    &event,
                    &client,
                    &sender,
                    &token,
                    CHAT_USER_BIND_SCOPE,
                    "/bind",
                )
                .await
            }
            EmailParsedCommand::BindProject { token }
                if !matches!(event.dkim, DkimResult::Pass) =>
            {
                self.refuse_unauthenticated_bind(
                    &install,
                    &event,
                    &client,
                    &sender,
                    &token,
                    CHAT_PROJECT_BIND_SCOPE,
                    "/bind-project",
                )
                .await
            }
            EmailParsedCommand::Bind { token } => {
                self.handle_bind(install, event, client, &sender, &token).await
            }
            EmailParsedCommand::BindProject { token } => {
                self.handle_bind_project(install, event, client, &sender, &token).await
            }
            EmailParsedCommand::Unbind
                if !self.bound_sender_decision(&install, &sender, event.dkim).is_accepted() =>
            {
                self.drop_unauthenticated(&install, &event, &client, &sender, "unbind_command")
                    .await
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

    /// The bound-sender DKIM gate's decision for a message from `sender`
    /// whose DKIM verdict is `dkim`: every bound sender needs a DKIM `Pass`.
    ///
    /// `install_metadata.dkim_unsigned_opt_out` is still parsed — a
    /// malformed one is reported, and a configuration carrying one keeps
    /// loading — but is **not honoured**: binding lookups and `/unbind` are
    /// not yet scoped by organization, so an opt-out configured on one
    /// organization's install would let unsigned mail act on the binding an
    /// address has in another organization
    /// (`issues/2026-12-11-the-email-dkim-opt-out-is-disabled-until-binding-lookups-are-organization-scoped.org`).
    /// An install that lists addresses is reported once, at warn level.
    fn bound_sender_decision(
        &self,
        install: &ChatOrgInstall,
        sender: &str,
        dkim: DkimResult,
    ) -> BoundSenderDkimDecision {
        let policy = BoundSenderDkimPolicy::from_install_metadata(&install.metadata_json())
            .unwrap_or_else(|err| {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "email_inbound: ignoring a malformed DKIM opt-out; bound senders need a DKIM pass"
                );
                BoundSenderDkimPolicy::require_pass()
            });
        if policy != BoundSenderDkimPolicy::require_pass() {
            self.report_opt_out_ignored(install.id);
        }
        BoundSenderDkimPolicy::require_pass().decide(sender, dkim)
    }

    /// Log, once per install, that its `dkim_unsigned_opt_out` is ignored
    /// ([`Self::bound_sender_decision`]).
    fn report_opt_out_ignored(&self, install_id: i64) {
        let first = match self.opt_out_ignored_reported.lock() {
            Ok(mut reported) => reported.insert(install_id),
            // A poisoned set only repeats the warning.
            Err(poisoned) => poisoned.into_inner().insert(install_id),
        };
        if first {
            tracing::warn!(
                install_id,
                "email_inbound: install_metadata.dkim_unsigned_opt_out is ignored until binding \
                 lookups are scoped by organization; every bound sender needs a DKIM pass \
                 (issues/2026-12-11-the-email-dkim-opt-out-is-disabled-until-binding-lookups-are-organization-scoped.org)"
            );
        }
    }

    /// Refuse a `/bind` or `/bind-project` (`command`) whose message has no
    /// DKIM pass. The token is burned — consumed without binding — because
    /// the message may be a forgery carrying a leaked or guessed-at token,
    /// and a token that survived a refusal could still be spent by whoever
    /// holds it. Nothing is answered: the only address to answer is the
    /// unauthenticated `From:`. The refusal is logged at WARN with
    /// [`bind_refusal_notice`], which says what happened and what to do.
    #[allow(clippy::too_many_arguments)]
    async fn refuse_unauthenticated_bind(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        client: &Arc<dyn EmailApiClient>,
        sender: &str,
        token: &str,
        scope: &str,
        command: &'static str,
    ) -> anyhow::Result<()> {
        let token_owner = self
            .start_token_signer
            .consume(token, scope, self.start_token_seen.as_ref())
            .ok()
            .map(|claims| claims.ah_user_id);
        let notice = bind_refusal_notice(command, sender, event.dkim, token_owner.as_deref());
        tracing::warn!(
            install_id = install.id,
            sender = %sender,
            dkim = ?event.dkim,
            message_id = %event.parsed.message_id,
            "{notice}"
        );
        let org = install_to_org(install);
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
    }

    /// Drop a message the bound-sender DKIM gate refused (`action` names
    /// what it would have done): logged at WARN, marked seen so it is not
    /// fetched again, not dispatched, and not answered.
    async fn drop_unauthenticated(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        client: &Arc<dyn EmailApiClient>,
        sender: &str,
        action: &'static str,
    ) -> anyhow::Result<()> {
        tracing::warn!(
            install_id = install.id,
            sender = %sender,
            dkim = ?event.dkim,
            message_id = %event.parsed.message_id,
            action,
            "email_inbound: no DKIM pass from the sender's domain; not acting for the address, dropping"
        );
        let org = install_to_org(install);
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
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
        let mut temp_errors = TempErrorRetries::default();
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
                let parsed = match ah_bot_manager::adapters::email::mime::ParsedEmail::parse(
                    &raw.raw,
                ) {
                    Some(p) => p,
                    None => {
                        // `BODY.PEEK[]` left it unseen: without marking
                        // it, every pass would fetch it again, forever.
                        tracing::warn!(
                            install_id = install.id,
                            uid,
                            "email poll_loop: MIME parse failed; marking the message seen, not processing it"
                        );
                        let _ = client.mark_as_seen(&org, uid).await;
                        continue;
                    }
                };
                let retry_key = TempErrorRetries::key_of(&raw.raw);
                if !temp_errors.should_verify(retry_key, std::time::Instant::now()) {
                    // Waiting out its backoff after a transient verdict.
                    continue;
                }
                let verified = client.verify_dkim_detailed(&raw.raw, &parsed.from).await;
                let dkim = temp_errors.verdict(retry_key, verified.result);
                if dkim == DkimResult::TempError {
                    // Left unseen and unclaimed: the next poll verifies it
                    // again, when the key may be reachable.
                    tracing::warn!(
                        install_id = install.id,
                        uid,
                        "email poll_loop: DKIM key lookup failed transiently; retrying later"
                    );
                    continue;
                }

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
                    Some(e) => e
                        .with_subject_signed(verified.subject_signed)
                        .with_body_structure_signed(verified.body_structure_signed),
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
            temp_errors.end_pass();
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
    let mut temp_errors = TempErrorRetries::default();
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
            &mut temp_errors,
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
    temp_errors: &mut TempErrorRetries,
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
                // `BODY.PEEK[]` left it unseen: without marking it, every
                // cycle would fetch it again, forever.
                tracing::warn!(
                    install_id = install.id,
                    uid,
                    "email supervisor: MIME parse failed; marking the message seen, not processing it"
                );
                let _ = client.mark_as_seen(org, uid).await;
                continue;
            }
        };
        let retry_key = TempErrorRetries::key_of(&raw.raw);
        if !temp_errors.should_verify(retry_key, std::time::Instant::now()) {
            // Waiting out its backoff after a transient verdict.
            continue;
        }
        let verified = client.verify_dkim_detailed(&raw.raw, &parsed.from).await;
        let dkim = temp_errors.verdict(retry_key, verified.result);
        if dkim == DkimResult::TempError {
            // Left unseen and unclaimed: the next cycle verifies it again.
            tracing::warn!(
                install_id = install.id,
                uid,
                "email supervisor: DKIM key lookup failed transiently; retrying later"
            );
            continue;
        }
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
            Some(e) => e
                .with_subject_signed(verified.subject_signed)
                .with_body_structure_signed(verified.body_structure_signed),
            None => continue,
        };
        if let Err(err) = dispatcher.dispatch(install.clone(), event, client.clone()).await {
            tracing::warn!(install_id = install.id, error = %err, "email supervisor: dispatch error");
        }
    }
    temp_errors.end_pass();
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

/// How long the mailbox poll leaves a message whose DKIM key lookup keeps
/// failing transiently ([`DkimResult::TempError`]) for later passes before it
/// processes the message as failing DKIM: a key that has not come back in an
/// hour is not a passing outage, and the message must not wait forever. The
/// relay webhooks need no such bound: the provider stops retrying.
pub const DKIM_TEMP_ERROR_GIVE_UP: Duration = Duration::from_secs(60 * 60);

/// How long the mailbox poll waits before verifying a message again after
/// its first transient DKIM verdict. The wait doubles after each further
/// transient verdict (1, 2, 4, … minutes), so a message is verified about
/// seven times before [`DKIM_TEMP_ERROR_GIVE_UP`], not on every pass.
pub const DKIM_TEMP_ERROR_FIRST_RETRY: Duration = Duration::from_secs(60);

/// The most messages one mailbox pass verifies again after a transient DKIM
/// verdict. The others that are due wait for a later pass, so a mailbox full
/// of messages whose sender's DNS fails cannot make every pass a burst of key
/// lookups.
pub const DKIM_TEMP_ERROR_RETRIES_PER_PASS: usize = 16;

/// One message waiting in [`TempErrorRetries`].
#[derive(Debug, Clone, Copy)]
struct PendingRetry {
    /// When its first transient verdict was met.
    first_seen: std::time::Instant,
    /// When it may be verified again.
    next_retry: std::time::Instant,
    /// The wait before `next_retry`, doubled after each transient verdict.
    delay: Duration,
}

/// One mailbox's memory of the messages left for a later pass because their
/// DKIM key lookup failed transiently, keyed by the SHA-256 of the message
/// (not its UID, which a mailbox whose UIDVALIDITY changes reuses). It is
/// held in memory by the poll task: a restart starts every message's hour
/// again. A message no longer in the mailbox is forgotten at the end of the
/// next pass ([`Self::end_pass`]).
///
/// A waiting message is verified again only once its backoff has passed
/// ([`DKIM_TEMP_ERROR_FIRST_RETRY`], doubling), and at most
/// [`DKIM_TEMP_ERROR_RETRIES_PER_PASS`] waiting messages are verified again
/// in one pass ([`Self::should_verify`]).
#[derive(Debug, Default)]
pub(crate) struct TempErrorRetries {
    pending: HashMap<[u8; 32], PendingRetry>,
    seen_this_pass: std::collections::HashSet<[u8; 32]>,
    retried_this_pass: usize,
}

impl TempErrorRetries {
    /// The key a message is remembered by: the SHA-256 of its raw bytes.
    fn key_of(raw: &[u8]) -> [u8; 32] {
        use sha2::{Digest as _, Sha256};
        Sha256::digest(raw).into()
    }

    /// Whether to verify the message `key` in this pass. A message not
    /// waiting is always verified. A waiting one is verified when its
    /// backoff has passed and this pass has verified fewer than
    /// [`DKIM_TEMP_ERROR_RETRIES_PER_PASS`] waiting messages; otherwise the
    /// caller leaves it unseen for a later pass, and it stays remembered.
    fn should_verify(&mut self, key: [u8; 32], now: std::time::Instant) -> bool {
        let Some(pending) = self.pending.get(&key) else {
            return true;
        };
        self.seen_this_pass.insert(key);
        if now < pending.next_retry || self.retried_this_pass >= DKIM_TEMP_ERROR_RETRIES_PER_PASS {
            return false;
        }
        self.retried_this_pass += 1;
        true
    }

    /// The verdict to act on for the message `key` whose verification gave
    /// `dkim`: a definite verdict as it is (forgetting the message);
    /// `TempError` while the message has kept failing transiently for less
    /// than [`DKIM_TEMP_ERROR_GIVE_UP`], so the caller leaves it for a later
    /// pass; `Fail` once it has kept failing for longer.
    fn verdict(&mut self, key: [u8; 32], dkim: DkimResult) -> DkimResult {
        self.verdict_at(
            key,
            dkim,
            std::time::Instant::now(),
            DKIM_TEMP_ERROR_GIVE_UP,
        )
    }

    fn verdict_at(
        &mut self,
        key: [u8; 32],
        dkim: DkimResult,
        now: std::time::Instant,
        give_up: Duration,
    ) -> DkimResult {
        if dkim != DkimResult::TempError {
            self.pending.remove(&key);
            return dkim;
        }
        self.seen_this_pass.insert(key);
        let pending = self.pending.entry(key).or_insert(PendingRetry {
            first_seen: now,
            next_retry: now,
            delay: Duration::ZERO,
        });
        if now.saturating_duration_since(pending.first_seen) >= give_up {
            self.pending.remove(&key);
            tracing::warn!(
                "email: DKIM key lookup kept failing transiently; processing the message as failing DKIM"
            );
            return DkimResult::Fail;
        }
        pending.delay = if pending.delay.is_zero() {
            DKIM_TEMP_ERROR_FIRST_RETRY
        } else {
            pending.delay.saturating_mul(2)
        };
        // The last retry falls on the give-up time, not past it.
        pending.next_retry = (now + pending.delay).min(pending.first_seen + give_up);
        DkimResult::TempError
    }

    /// End a pass over the mailbox: forget the messages that were not met
    /// with a transient verdict during it (gone from the mailbox, or
    /// resolved), so the memory holds only messages still waiting, and
    /// reset the pass's retry count.
    fn end_pass(&mut self) {
        let seen = std::mem::take(&mut self.seen_this_pass);
        self.pending.retain(|key, _| seen.contains(key));
        self.retried_this_pass = 0;
    }
}

/// A message's DKIM verdict could not be reached because a key lookup failed
/// transiently ([`DkimResult::TempError`]). The message was neither acted on
/// nor recorded as delivered, so the sender's retry is processed afresh; the
/// relay webhook answers it `503`.
#[derive(Debug, thiserror::Error)]
#[error("the sender's DKIM key could not be fetched (transient failure); retry later")]
pub struct DkimTemporarilyUnavailable;

/// Another dispatch of the same delivery is in progress
/// ([`dispatch_verified_email`]); the sender should retry, and the relay
/// webhook answers `503`.
#[derive(Debug, thiserror::Error)]
#[error("this delivery is being dispatched; retry later")]
pub struct DeliveryInProgress;

/// The delivery-dedup key of a raw message delivered to one install — by the
/// relay webhook, or to an agent mailbox
/// (`inbound_email::handlers::EmailChannelHandler`): the SHA-256 of the raw
/// message, scoped by install. A provider's retry carries
/// the same bytes and is deduplicated; a different message is never taken
/// for it, whatever its `Message-ID` (which the sender chooses: a forged
/// message reusing a legitimate one's id must not swallow it), and the same
/// message delivered to two installs reaches both.
fn relay_dedup_key(install_id: i64, raw: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    format!(
        "email-relay:{install_id}:sha256:{}",
        hex::encode(Sha256::digest(raw))
    )
}

/// The second delivery-dedup key of a raw message (as [`relay_dedup_key`])
/// whose `Message-ID` its sender's domain signed
/// ([`ah_bot_manager::EmailDkimVerification::signed_message_id`]): the
/// `Message-ID`, scoped by install and by the verified `From:` mailbox
/// ([`ah_bot_manager::EmailDkimVerification::from_mailbox`]). The byte key
/// alone lets anyone holding a signed message replay it with a header added
/// (or a `Received:` line, as every relay adds): DKIM still passes and the
/// bytes differ. A message carrying a signed `Message-ID` again under the
/// same verified sender is that message again, unless the sender's own
/// domain signed another message with it — the replay of a `/unbind`
/// revokes nothing a second time. Scoped by the sender's mailbox, not only
/// its domain, so that nobody else — another domain, or another user of a
/// shared domain whose mail that domain signs — can claim the key first by
/// sending their own message with a copied `Message-ID`; unsigned mail has
/// the byte key only.
fn relay_message_id_dedup_key(install_id: i64, sender: &str, message_id: &str) -> String {
    use sha2::{Digest as _, Sha256};
    // Hashed: both parts come from the message, and the delivery id has a
    // fixed shape whatever they hold.
    let identity = format!(
        "{}\n{}",
        sender.trim().to_ascii_lowercase(),
        message_id.trim()
    );
    format!(
        "email-relay:{install_id}:message-id:{}",
        hex::encode(Sha256::digest(identity.as_bytes()))
    )
}

/// The delivery-dedup keys of the raw message `raw` for the install
/// `install_id`, given its verification by the verifier the Email Channel acts
/// on ([`ah_bot_manager::EmailDkimVerification`]): the byte key
/// ([`relay_dedup_key`]) and, when its sender's domain signed its
/// `Message-ID`, also that, scoped by the verified sender
/// ([`relay_message_id_dedup_key`]). It is a duplicate when either key was
/// dispatched before. Shared by the relay webhook ([`dispatch_raw_email`]) and
/// the agent-mailbox handoff (`inbound_email::handlers::EmailChannelHandler`).
pub fn raw_email_dedup_keys(
    install_id: i64,
    raw: &[u8],
    verification: &ah_bot_manager::EmailDkimVerification,
) -> Vec<String> {
    let mut dedup_keys = vec![relay_dedup_key(install_id, raw)];
    // Both from the verifier's own parse of the message: the `From:`
    // mailbox it matched against the sender, and the `Message-ID` field its
    // signature covers — never `mail-parser`'s readings of them.
    if let (Some(sender), Some(message_id)) = (
        verification.from_mailbox.as_deref(),
        verification.signed_message_id.as_deref(),
    ) {
        dedup_keys.push(relay_message_id_dedup_key(install_id, sender, message_id));
    }
    dedup_keys
}

/// The longest the dispatch of a claimed delivery may run
/// ([`dispatch_verified_email`]): below the claim's takeover time
/// ([`ah_bot_manager::webhook_deliveries::PENDING_CLAIM_TTL_SECS`]), with
/// two minutes to settle, so a claim is never taken over — and the message
/// dispatched a second time — while its first dispatch still runs. A
/// dispatch that outlasts it is cancelled at its next `.await` and its claim
/// released, so the sender's retry dispatches it again; whatever the
/// cancelled dispatch had already done (a reply sent) may then be done
/// twice.
pub const CLAIMED_DISPATCH_TIMEOUT: Duration =
    Duration::from_secs((ah_bot_manager::webhook_deliveries::PENDING_CLAIM_TTL_SECS - 120) as u64);

// The dispatch bound must stay below the claim TTL (above).
const _: () = assert!(
    CLAIMED_DISPATCH_TIMEOUT.as_secs()
        < ah_bot_manager::webhook_deliveries::PENDING_CLAIM_TTL_SECS as u64
);

/// Process a raw MIME blob received via a relay-mode webhook.  The
/// pipeline mirrors the IMAP-pull worker's: parse → DKIM verify →
/// dedup → dispatch.  The caller passes a synthetic `uid` for the
/// audit trail. A transient DKIM verdict is returned as
/// [`DkimTemporarilyUnavailable`] before anything is recorded.
///
/// The delivery is deduplicated by [`raw_email_dedup_keys`]: by its bytes
/// and, when its sender's domain signed its `Message-ID`, also by that,
/// scoped by the verified sender.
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
    let verification = client.verify_dkim_detailed(&raw_bytes, &parsed.from).await;
    let dkim = verification.result;
    if dkim == DkimResult::TempError {
        return Err(DkimTemporarilyUnavailable.into());
    }
    let dedup_keys = raw_email_dedup_keys(install.id, &raw_bytes, &verification);
    dispatch_verified_email_within(
        VerifiedEmail {
            install,
            client,
            dispatcher,
            deliveries,
            raw: &raw_bytes,
            uid: synthetic_uid,
            dkim,
            subject_signed: verification.subject_signed,
            body_structure_signed: verification.body_structure_signed,
        },
        &dedup_keys,
        CLAIMED_DISPATCH_TIMEOUT,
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
    /// Whether the verdict's passing signature covers the message's one
    /// `Subject:` ([`ah_bot_manager::EmailDkimVerification::subject_signed`]);
    /// a command is taken from the `Subject:` of a passing message only then.
    pub subject_signed: bool,
    /// Whether the verdict's passing signature covers how the body is read as
    /// MIME
    /// ([`ah_bot_manager::EmailDkimVerification::body_structure_signed`]); a
    /// command is taken from the body of a passing message only then.
    pub body_structure_signed: bool,
}

/// The shared tail of every raw-message path into the Email Channel: claim
/// `dedup_keys` ([`raw_email_dedup_keys`]; a delivery dispatched before under
/// any of them is acknowledged without dispatch), then parse the event and
/// hand it to the install's dispatcher.
/// The claim is pending while the message is dispatched: a concurrent
/// duplicate gets [`DeliveryInProgress`] (the relay answers it `503`, so the
/// provider retries) — never an acknowledgement of a dispatch that may still
/// fail. The claim is completed when the dispatch succeeds and released when
/// it fails, so the sender's retry is processed. A dispatch that failed after
/// sending a command's reply (`/help`, `/unbind`) sends it again on the
/// retry. The dispatch is bounded by [`CLAIMED_DISPATCH_TIMEOUT`].
pub async fn dispatch_verified_email(
    email: VerifiedEmail<'_>,
    dedup_keys: &[String],
) -> anyhow::Result<()> {
    dispatch_verified_email_within(email, dedup_keys, CLAIMED_DISPATCH_TIMEOUT).await
}

/// [`dispatch_verified_email`] under several dedup keys, with the dispatch
/// bounded by `timeout`. Every key is claimed before the dispatch: a key
/// already dispatched makes the message a duplicate (the keys this call
/// claimed are completed, so a later copy under them is one too), and a key
/// whose dispatch is in progress makes it [`DeliveryInProgress`] (the keys
/// this call claimed are released). The keys are settled together.
async fn dispatch_verified_email_within(
    email: VerifiedEmail<'_>,
    dedup_keys: &[String],
    timeout: Duration,
) -> anyhow::Result<()> {
    let deliveries = Arc::clone(&email.deliveries);
    let install_id = email.install.id;
    let mut held: Vec<(&str, ClaimToken)> = Vec::with_capacity(dedup_keys.len());
    for key in dedup_keys {
        let claim = match deliveries.claim(key, "email", Some(install_id)).await {
            Ok(claim) => claim,
            Err(err) => {
                settle_claims(&deliveries, &held, false).await;
                return Err(anyhow::anyhow!("dedup: {err}"));
            }
        };
        match claim {
            DeliveryClaim::Claimed(token) => held.push((key.as_str(), token)),
            DeliveryClaim::Done => {
                settle_claims(&deliveries, &held, true).await;
                return Ok(());
            }
            DeliveryClaim::InProgress => {
                settle_claims(&deliveries, &held, false).await;
                return Err(DeliveryInProgress.into());
            }
        }
    }
    let outcome = match parse_email_event(email.uid, email.raw, email.dkim) {
        Some(event) => {
            let event = event
                .with_subject_signed(email.subject_signed)
                .with_body_structure_signed(email.body_structure_signed);
            let dispatch = email.dispatcher.dispatch(email.install, event, email.client);
            match tokio::time::timeout(timeout, dispatch).await {
                Ok(outcome) => outcome,
                Err(_) => Err(anyhow::anyhow!(
                    "the dispatch did not finish within {timeout:?}; cancelled, claim released"
                )),
            }
        }
        None => Err(anyhow::anyhow!("parse_email_event returned None")),
    };
    settle_claims(&deliveries, &held, outcome.is_ok()).await;
    outcome
}

/// Complete (`dispatched`) or release the claims `held`. A claim that cannot
/// be settled is logged: a retry then waits for it to expire.
async fn settle_claims(
    deliveries: &ah_bot_manager::ChatWebhookDeliveryStore,
    held: &[(&str, ClaimToken)],
    dispatched: bool,
) {
    for (key, token) in held {
        let settled = if dispatched {
            deliveries.complete(key, token).await
        } else {
            deliveries.release(key, token).await
        };
        if let Err(err) = settled {
            tracing::warn!(
                error = %err,
                dispatched,
                "email: settling the delivery claim failed; a retry waits for the claim to expire"
            );
        }
    }
}

#[cfg(test)]
mod temp_error_tests {
    use super::*;

    /// A transient verdict is retried within the give-up window and becomes
    /// `Fail` after it; a definite verdict ends the retries for its message,
    /// and a message not met during a pass is forgotten at its end.
    ///
    /// Falsifying mutations: `verdict_at` returning `TempError` forever — the
    /// message past the window is never processed; `end_pass` keeping every
    /// entry — the memory grows with messages long gone.
    #[test]
    fn transient_dkim_verdict_is_retried_then_given_up() {
        let mut retries = TempErrorRetries::default();
        let start = std::time::Instant::now();
        let window = Duration::from_secs(60);
        let (a, b, gone) = ([7u8; 32], [8u8; 32], [9u8; 32]);
        assert_eq!(
            retries.verdict_at(a, DkimResult::TempError, start, window),
            DkimResult::TempError
        );
        assert_eq!(
            retries.verdict_at(a, DkimResult::TempError, start + window / 2, window),
            DkimResult::TempError
        );
        assert_eq!(
            retries.verdict_at(a, DkimResult::TempError, start + window, window),
            DkimResult::Fail,
            "past the window the message is processed as failing DKIM"
        );
        assert_eq!(
            retries.verdict_at(b, DkimResult::TempError, start, window),
            DkimResult::TempError
        );
        assert_eq!(
            retries.verdict_at(b, DkimResult::Pass, start + window / 2, window),
            DkimResult::Pass
        );
        assert!(
            retries.pending.is_empty(),
            "resolved messages are forgotten"
        );

        retries.verdict_at(gone, DkimResult::TempError, start, window);
        retries.end_pass();
        assert_eq!(retries.pending.len(), 1, "met during the pass: kept");
        retries.end_pass();
        assert!(
            retries.pending.is_empty(),
            "not met during a pass: forgotten"
        );
    }

    /// A message with a transient verdict is not verified again on every
    /// pass: it waits `DKIM_TEMP_ERROR_FIRST_RETRY`, then twice as long after
    /// each further transient verdict, so it is verified a handful of times
    /// before the hour is up — the last time at the give-up time, which makes
    /// it `Fail`. A message waiting out its backoff is still remembered at
    /// the end of the pass.
    ///
    /// Falsifying mutations in `TempErrorRetries`: `should_verify` ignoring
    /// `next_retry` — the message is verified again 30 seconds after its
    /// first transient verdict; the delay not doubling (always
    /// `DKIM_TEMP_ERROR_FIRST_RETRY`) — it is verified again a minute after
    /// its second, and about sixty times in the hour.
    #[test]
    fn transient_dkim_verdict_backs_off_exponentially() {
        let mut retries = TempErrorRetries::default();
        let t0 = std::time::Instant::now();
        let key = [1u8; 32];
        let first = DKIM_TEMP_ERROR_FIRST_RETRY;
        let give_up = DKIM_TEMP_ERROR_GIVE_UP;

        assert!(retries.should_verify(key, t0), "a new message is verified");
        assert_eq!(
            retries.verdict_at(key, DkimResult::TempError, t0, give_up),
            DkimResult::TempError
        );
        assert!(
            !retries.should_verify(key, t0 + first / 2),
            "not before its first retry time"
        );
        retries.end_pass();
        assert_eq!(
            retries.pending.len(),
            1,
            "a message waiting out its backoff is kept"
        );

        assert!(retries.should_verify(key, t0 + first));
        assert_eq!(
            retries.verdict_at(key, DkimResult::TempError, t0 + first, give_up),
            DkimResult::TempError
        );
        retries.end_pass();
        assert!(
            !retries.should_verify(key, t0 + first + first),
            "the wait doubled: not one minute after the second verdict"
        );
        retries.end_pass();
        assert!(retries.should_verify(key, t0 + first * 3));

        // Verify it whenever it is due until it is given up.
        let mut now = t0 + first * 3;
        let mut verifications = 2;
        loop {
            verifications += 1;
            let verdict = retries.verdict_at(key, DkimResult::TempError, now, give_up);
            if verdict == DkimResult::Fail {
                break;
            }
            assert_eq!(verdict, DkimResult::TempError);
            now = retries.pending[&key].next_retry;
            retries.end_pass();
            assert!(retries.should_verify(key, now), "due at its retry time");
        }
        assert_eq!(
            now,
            t0 + give_up,
            "the last retry falls on the give-up time"
        );
        assert!(
            verifications <= 8,
            "verified {verifications} times in the hour, not on every pass"
        );
    }

    /// One pass verifies at most `DKIM_TEMP_ERROR_RETRIES_PER_PASS` waiting
    /// messages again; the others that are due wait for the next pass, and
    /// are remembered meanwhile. Messages not waiting are always verified.
    ///
    /// Falsifying mutation: `should_verify` without its per-pass cap — every
    /// due message is verified in the same pass.
    #[test]
    fn transient_dkim_retries_are_capped_per_pass() {
        let mut retries = TempErrorRetries::default();
        let t0 = std::time::Instant::now();
        let give_up = DKIM_TEMP_ERROR_GIVE_UP;
        let keys: Vec<[u8; 32]> =
            (0..=DKIM_TEMP_ERROR_RETRIES_PER_PASS).map(|i| [i as u8; 32]).collect();
        for key in &keys {
            retries.verdict_at(*key, DkimResult::TempError, t0, give_up);
        }
        retries.end_pass();

        let due = t0 + DKIM_TEMP_ERROR_FIRST_RETRY;
        let verified: Vec<bool> = keys.iter().map(|key| retries.should_verify(*key, due)).collect();
        assert_eq!(
            verified.iter().filter(|v| **v).count(),
            DKIM_TEMP_ERROR_RETRIES_PER_PASS,
            "one pass verifies at most the cap"
        );
        assert!(
            !verified[DKIM_TEMP_ERROR_RETRIES_PER_PASS],
            "the last one waits"
        );
        assert!(
            retries.should_verify([0xEE; 32], due),
            "a new message is verified"
        );
        retries.end_pass();
        assert_eq!(
            retries.pending.len(),
            keys.len(),
            "the deferred one is kept"
        );
        assert!(
            retries.should_verify(keys[DKIM_TEMP_ERROR_RETRIES_PER_PASS], due),
            "and verified in the next pass"
        );
    }
}

#[cfg(test)]
mod claimed_dispatch_tests {
    use super::*;

    /// A dispatcher that never finishes, as one stuck on a hung agent.
    struct Hung;

    #[async_trait::async_trait]
    impl EmailInboundDispatcher for Hung {
        async fn dispatch(
            &self,
            _install: ChatOrgInstall,
            _event: ParsedEmailEvent,
            _client: Arc<dyn EmailApiClient>,
        ) -> anyhow::Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    fn install() -> ChatOrgInstall {
        ChatOrgInstall {
            id: 7,
            channel_id: "channel".to_string(),
            channel_type: "email".to_string(),
            platform_org_id: "bot@acme.com".to_string(),
            platform_base_url: None,
            access_token_enc: Vec::new(),
            org_id: "tenant".to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            installed_at: "2026-12-11T00:00:00Z".to_string(),
            revoked_at: None,
            install_metadata: None,
            enterprise_id: None,
        }
    }

    /// A claimed delivery's dispatch is bounded: one that does not finish is
    /// cancelled and its claim released, before the claim could be taken
    /// over, so the sender's retry dispatches it — never two dispatches at
    /// once.
    ///
    /// Falsifying mutation: `dispatch_verified_email_within` awaiting the
    /// dispatch without `tokio::time::timeout` — the dispatch never returns
    /// and the claim stays pending.
    #[tokio::test]
    async fn a_claimed_dispatch_that_outlasts_its_bound_releases_the_claim() {
        let db = ah_local_db::Database::open_in_memory().await.expect("open the database");
        let deliveries = Arc::new(ah_bot_manager::ChatWebhookDeliveryStore::new(Arc::new(db)));
        let resolver = Arc::new(ah_bot_manager::StaticDkimResolver::new());
        let raw = b"From: alice@example.com\r\nTo: bot@acme.com\r\nSubject: hi\r\n\
                    Message-ID: <hung@example.com>\r\n\r\nbody\r\n";
        let email = VerifiedEmail {
            install: install(),
            client: Arc::new(ah_bot_manager::RealEmailApiClient::new(resolver)),
            dispatcher: Arc::new(Hung),
            deliveries: Arc::clone(&deliveries),
            raw: &raw[..],
            uid: 1,
            dkim: DkimResult::Pass,
            subject_signed: false,
            body_structure_signed: false,
        };
        let keys = ["hung-delivery".to_string()];
        let bounded = tokio::time::timeout(
            Duration::from_secs(30),
            dispatch_verified_email_within(email, &keys, Duration::from_millis(100)),
        )
        .await;
        let outcome = bounded.expect("the dispatch is bounded");
        assert!(outcome.is_err(), "a dispatch cut off is a failure");
        assert!(
            matches!(
                deliveries.claim("hung-delivery", "email", Some(7)).await,
                Ok(DeliveryClaim::Claimed(_))
            ),
            "the claim was released"
        );
    }
}
