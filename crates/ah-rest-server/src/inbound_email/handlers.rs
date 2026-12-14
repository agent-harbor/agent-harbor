// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production purpose handlers behind [`InboundMailDispatcher`]:
//!
//! * [`LoginLinkHandler`] — `login-<token>` mailboxes, into the `email_link`
//!   correlation engine through [`LoginMailboxes`] (the CM4 inbound bridge of
//!   `specs/Email-Login-Link-Forwarding.md`);
//! * [`EmailChannelHandler`] — named purposes (`manager`, and the feedback
//!   replies and inbound work a named mailbox receives), into the Email
//!   Channel install whose bot address is that mailbox.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;

use ah_bot_manager::adapters::email::DkimResult;
use ah_bot_manager::adapters::email::mime::ParsedEmail;
use ah_bot_manager::{
    ChatOrgInstallStore, ChatWebhookDeliveryStore, EMAIL_CHANNEL_TYPE, InboundMailAuthenticator,
};
use ah_credentials::email_imap_source::parse_inbound_email;
use ah_credentials::inbound_address::ParsedInboundAddress;
use ah_credentials::login_mailboxes::{LoginDeliveryError, LoginMailboxes};
use ah_local_db::{Database, DatabaseBackend, LoginMailKey};

use super::audit::DbDispatchAudit;
use super::dispatch::{
    HandlerError, HandlerOutcome, InboundMailDispatcher, MailboxDelivery, PurposeHandler,
};
use crate::email_inbound::{
    EmailApiClientResolver, EmailInboundDispatcher, VerifiedEmail, dispatch_verified_email,
    raw_email_dedup_keys, resolve_email_client,
};
use crate::state::AppState;

/// The dispatcher a server runs: login mailboxes from
/// [`AppState::inbound_login_mailboxes`], named purposes into the Email
/// Channel wiring of `state`, audit records into the serving database.
pub fn production_dispatcher(state: &AppState) -> InboundMailDispatcher {
    InboundMailDispatcher::new(
        Arc::new(LoginLinkHandler::new(Arc::clone(
            &state.inbound_login_mailboxes,
        ))),
        Arc::new(EmailChannelHandler {
            installs: Arc::clone(&state.chat_org_installs),
            dispatcher: state.email_dispatcher.clone(),
            clients: state.email_api_per_row.clone(),
            deliveries: Arc::clone(&state.chat_webhook_deliveries),
            sender_verifier: state.inbound_email.authenticator().clone(),
        }),
        Arc::new(DbDispatchAudit::new(Arc::clone(&state.db))),
    )
}

/// The login mailboxes a server runs, over its serving database `db` (shared
/// by every replica of a hosted deployment): sealed under
/// `configured_key` (`AH_INBOUND_LOGIN_MAIL_KEY`) when one is configured.
/// Without one, a server on PostgreSQL that has inbound mailboxes
/// (`has_inbound_mailboxes`) is refused — its replicas could not open each
/// other's held mail — and any other server seals under a key of its own
/// process, which serves one process (held mail does not outlive a restart;
/// its login expires). See Communication-Channels.md, "Held mail is
/// encrypted".
pub fn build_login_mailboxes(
    db: Arc<Database>,
    configured_key: Option<LoginMailKey>,
    has_inbound_mailboxes: bool,
) -> Result<LoginMailboxes, String> {
    let key = match configured_key {
        Some(key) => key,
        None if db.backend() == DatabaseBackend::Postgres && has_inbound_mailboxes => {
            return Err(format!(
                "a server on PostgreSQL with inbound mailboxes requires {} (exactly 32 bytes, \
                 hex or base64, shared by every replica) to seal held login mail",
                ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV
            ));
        }
        None => {
            if has_inbound_mailboxes {
                // Only worth an operator's attention when login mail can
                // actually arrive: held mail is then lost on restart and
                // unreadable to any other process sharing the database.
                tracing::warn!(
                    "{} is not set: held login mail is sealed under a key of this process only; \
                     it does not survive a restart and no other server sharing this database \
                     can consume it",
                    ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV
                );
            }
            LoginMailKey::generate_for_process()
        }
    };
    Ok(LoginMailboxes::new(db, key))
}

/// Hands `login-<token>` mail to the login mailboxes, which accept it only
/// for a registered address with a pending login expecting this sender
/// ([`LoginMailboxes::deliver`]).
#[derive(Debug, Clone)]
pub struct LoginLinkHandler {
    mailboxes: Arc<LoginMailboxes>,
}

impl LoginLinkHandler {
    /// A handler delivering into `mailboxes`.
    pub fn new(mailboxes: Arc<LoginMailboxes>) -> Self {
        Self { mailboxes }
    }
}

#[async_trait]
impl PurposeHandler for LoginLinkHandler {
    async fn handle(&self, delivery: &MailboxDelivery<'_>) -> Result<HandlerOutcome, HandlerError> {
        // The extracted text (the one-time link) is the only copy kept, and
        // only when a pending login takes it: sealed in the shared database
        // until consumed, closed or expired; in memory it is wiped when
        // dropped.
        let Some(email) = parse_inbound_email(
            delivery.raw,
            Some(delivery.authenticated_domain.to_string()),
            delivery.received_at,
        ) else {
            return Ok(HandlerOutcome::Dropped("unparseable"));
        };
        // Correlation windows are measured against when Agent Harbor sees the
        // mail, so a delivery retried late cannot reopen an expired login.
        match self.mailboxes.deliver(delivery.mailbox, email, Utc::now()).await {
            Ok(_) => Ok(HandlerOutcome::Delivered),
            // The store failed: the mail could not be evaluated, which is the
            // handler failing (audited as handler_failed), not a drop reason.
            Err(LoginDeliveryError::Store(error)) => Err(HandlerError(error.to_string())),
            Err(refusal) => Ok(HandlerOutcome::Dropped(refusal.as_str())),
        }
    }

    async fn unauthenticated(
        &self,
        mailbox: &ParsedInboundAddress,
        from_domain: &str,
        reason: &'static str,
    ) {
        // The arrival record of a registered mailbox only; nothing else of
        // the message is kept.
        if let Err(error) = self
            .mailboxes
            .record_unauthenticated(mailbox, from_domain, reason, Utc::now())
            .await
        {
            tracing::warn!(%error, "inbound email: could not record an unauthenticated arrival");
        }
    }
}

/// Hands named-purpose mail to the Email Channel: the active `email` install
/// whose `install_metadata.bot_email_address` is the envelope recipient
/// receives it through its dispatcher (slash commands, sender bindings,
/// thread replies), exactly as mail fetched from its own mailbox would.
///
/// The lookup spans every tenant: the recipient address is the only routing
/// key, and the install found decides which tenant receives the mail. That is
/// safe only because tenants cannot claim agent mailboxes of the deployment's
/// mail domain — the IMAP install endpoint refuses them
/// (`handlers::email_oauth::install`) — and two installs claiming one mailbox
/// are refused as ambiguous rather than delivered to either. There is no
/// tenant-facing provisioning of named-purpose mailboxes yet; when it lands it
/// must bind the slug to its tenant.
///
/// The purpose gate admitted the message on its authenticated `From:` domain
/// ([`MailboxDelivery::authenticated_domain`]), which the dispatcher does not
/// act on: it acts for the `From:` mailbox it reads with `mail-parser`. So the
/// handler verifies that sender itself, by the rules of every other path into
/// the Email Channel ([`InboundMailAuthenticator::verify_sender`]), and hands
/// the dispatcher that verdict, never a `Pass` taken from the gate: a message
/// whose `From:` the two parsers read as different mailboxes is not a pass
/// for either. It deduplicates as the relay webhook does
/// ([`raw_email_dedup_keys`]).
pub struct EmailChannelHandler {
    /// Where installs are looked up.
    pub installs: Arc<ChatOrgInstallStore>,
    /// The Email Channel dispatcher, when the server wires one.
    pub dispatcher: Option<Arc<dyn EmailInboundDispatcher>>,
    /// The per-install API clients, when the server wires a resolver.
    pub clients: Option<Arc<dyn EmailApiClientResolver>>,
    /// The delivery dedup store shared with the other Email Channel paths.
    pub deliveries: Arc<ChatWebhookDeliveryStore>,
    /// Verifies the sender the dispatcher acts on, over the inbound-mail
    /// authenticator's DNS.
    pub sender_verifier: InboundMailAuthenticator,
}

#[async_trait]
impl PurposeHandler for EmailChannelHandler {
    async fn handle(&self, delivery: &MailboxDelivery<'_>) -> Result<HandlerOutcome, HandlerError> {
        // The number of email installs is small (one per bot mailbox), so a
        // scan is simpler than an index over the JSON metadata.
        let installs = self
            .installs
            .list_active_by_channel_type(EMAIL_CHANNEL_TYPE)
            .await
            .map_err(|e| HandlerError(format!("listing email installs: {e}")))?;
        let mut matching = installs.into_iter().filter(|install| {
            install
                .metadata_json()
                .get("bot_email_address")
                .and_then(|v| v.as_str())
                .is_some_and(|bot| bot.trim().eq_ignore_ascii_case(delivery.address))
        });
        let Some(install) = matching.next() else {
            return Ok(HandlerOutcome::Dropped("unknown_mailbox"));
        };
        if matching.next().is_some() {
            // Two installs claiming one mailbox: delivering to either could
            // hand one tenant's mail to another.
            return Ok(HandlerOutcome::Dropped("ambiguous_mailbox"));
        }
        let Some(dispatcher) = self.dispatcher.clone() else {
            return Ok(HandlerOutcome::Dropped("no_channel_dispatcher"));
        };
        let client = resolve_email_client(self.clients.as_ref(), &install)
            .map_err(|e| HandlerError(format!("email client: {e}")))?;

        // The sender the dispatcher will act on, verified as every other path
        // into the Email Channel verifies it (type documentation).
        let Some(parsed) = ParsedEmail::parse(delivery.raw) else {
            return Ok(HandlerOutcome::Dropped("unparseable"));
        };
        let verification = self.sender_verifier.verify_sender(delivery.raw, &parsed.from).await;
        if verification.result == DkimResult::TempError {
            // The gate's lookups succeeded moments ago; the message has been
            // accepted, so it cannot be retried from here.
            return Err(HandlerError(
                "the sender's DKIM key could not be fetched (transient failure)".to_string(),
            ));
        }
        let dedup_keys = raw_email_dedup_keys(install.id, delivery.raw, &verification);
        dispatch_verified_email(
            VerifiedEmail {
                install,
                client,
                dispatcher,
                deliveries: Arc::clone(&self.deliveries),
                raw: delivery.raw,
                // Mail from the inbound message API has no mailbox UID.
                uid: 0,
                dkim: verification.result,
                subject_signed: verification.subject_signed,
                body_structure_signed: verification.body_structure_signed,
            },
            &dedup_keys,
        )
        .await
        .map_err(|e| HandlerError(format!("email channel dispatch: {e}")))?;
        Ok(HandlerOutcome::Delivered)
    }
}
