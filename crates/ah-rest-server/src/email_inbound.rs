// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email inbound-event dispatcher (Email-Channel M1).
//!
//! Mirrors `linear_inbound.rs` in shape — Email is `BoundedThread` +
//! `MentionResolution::Addressed`, so every inbound that passes
//! recipient-match is invoke-worthy.
//!
//! ## M1 lifecycle
//!
//! 1. At server boot, the `MailboxPollLoop` background task opens
//!    the install's mailbox via [`EmailApiClient::poll_inbox`] +
//!    starts a polling tick (every 250 ms in the M1 single-install
//!    path; M3's supervisor will run one task per install, sharing a
//!    global concurrency semaphore).
//! 2. Each newly-arrived UID is fetched via
//!    [`EmailApiClient::fetch_message_by_uid`], parsed via
//!    [`ah_bot_manager::adapters::email::events::parse_email_event`],
//!    DKIM-verified, and handed to the dispatcher.
//! 3. The dispatcher dedup-keys on `Message-ID` via
//!    `chat_webhook_deliveries` so re-injection of the same message
//!    is a no-op (the M1 verification entry
//!    `email_m1_idempotency_message_id_dedup`).
//! 4. Scripted dispatcher constructs a Markdown reply via
//!    [`ah_bot_manager::adapters::email::smtp::build_reply`] and
//!    sends it via [`EmailApiClient::send_message`].
//!
//! M1 supports a **single install** per server boot (the test
//! seeds one row).  M3's `OrgInstallSupervisor` adds multi-install
//! orchestration with backoff + alerting.

use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::adapters::email::client::DkimResult;
use ah_bot_manager::adapters::email::events::{ParsedEmailEvent, parse_email_event};
use ah_bot_manager::adapters::email::smtp::build_reply;
use ah_bot_manager::{ChatOrgInstall, EmailApiClient, OrgInstall};
use futures::StreamExt;
use std::collections::HashMap;

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed Email event.  Tests inject a [`ScriptedEmailDispatcher`];
/// M2 will ship the production variant.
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
