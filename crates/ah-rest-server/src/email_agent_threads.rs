// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Threads an agent conducts by email, and their dispatch into the
//! conversation path (`specs/Communication-Channels.md` EML-AREQ1;
//! `specs/External-Conversation-Routing.md` § "Conversation dispatch";
//! milestone AQ1 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! Three parts:
//!
//! 1. **[`AgentThreads`]** records every message an agent sends from an agent
//!    mailbox (its `Message-ID`, thread and owner, in `email_agent_messages`),
//!    refuses a send to an address a bounce or complaint suppressed
//!    (EML-AREQ2; [`AgentSendError::Suppressed`]),
//!    and matches an inbound message to a recorded one by its `In-Reply-To`
//!    and `References` headers
//!    (<https://www.rfc-editor.org/rfc/rfc5322#section-3.6.4>). A reply is
//!    matched by the thread, never by the sender's address, so a counterparty
//!    answering from a colleague's address (or a forward) still finds its
//!    thread.
//! 2. **[`ConversationEmailDispatcher`]** is the inner dispatcher of the
//!    production email dispatcher. It hands every message it is given to
//!    [`ConversationTaskHandler`], the path chat uses: the message becomes a
//!    conversation dispatch (ordered, idempotent, with its receipt) and a
//!    task created through admission under the launch settings of the
//!    mailbox's `channels` row. The message text is the task's prompt and
//!    nothing else.
//! 3. **[`EmailReplySink`]** posts a finished conversation's reply by email
//!    from the mailbox, threaded under the message it answers, and records it
//!    as an agent message of the thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_bot_manager::adapters::email::client::DkimResult;
use ah_bot_manager::adapters::email::events::ParsedEmailEvent;
use ah_bot_manager::adapters::email::mime::ParsedEmail;
use ah_bot_manager::adapters::email::smtp::build_reply;
use ah_bot_manager::{
    ChatOrgInstall, EmailApiClient, EmailBounceInfo, EmailBounceKind, EmailDkimResult,
    OutboundEmail,
};
use ah_core::channel_registry::ChannelRegistration;
use ah_core::communication::{ConversationContext, InboundMessage};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageFilter, ChannelMessageRecord, ChannelMessageStore,
    Database, EmailAgentMessages, EmailSuppressions, EmailThreadOwner, EmailThreadOwnerKind,
    EmailThreads, NewAgentMessage, SentOnThread, StoredAgentMessage, StoredDispatch, Suppression,
    SuppressionReason, TenantContext, TenantId,
};
use tracing::{debug, warn};

use crate::channel_inbound::{AbortOnDrop, HandlerContext, MessageHandler};
use crate::conversation_dispatch::{
    ConversationDelivery, ConversationTaskHandler, DeliveryScope, ReplySink,
};
use crate::email_inbound::{EmailInboundDispatcher, install_to_org};
use crate::error::ServerError;
use crate::state::AppState;
use ah_rest_api_contract::SessionLiveness;
use ah_running_agent::SessionDeliverer;

/// The channel type of the Email Channel.
const EMAIL_CHANNEL_TYPE: &str = ah_bot_manager::EMAIL_CHANNEL_TYPE;

/// A thread an agent started or answers, found from a reply to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentThread {
    /// The `Message-ID` of the thread's first message.
    pub thread_id: String,
    /// The subject of the thread.
    pub subject: String,
    /// Who owns the thread: where a reply to it is dispatched.
    pub owner: EmailThreadOwner,
}

impl AgentThread {
    fn of(message: &StoredAgentMessage) -> Self {
        Self {
            thread_id: message.thread_id.clone(),
            subject: message.subject.clone(),
            owner: message.owner.clone(),
        }
    }
}

/// An agent message that was sent and recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentAgentMessage {
    /// The `Message-ID` the mail left with, without angle brackets.
    pub message_id: String,
    /// The thread it belongs to.
    pub thread_id: String,
    /// The row recording the message's text in the thread's transcript
    /// (`channel_messages`, in the conversation of the thread).
    pub transcript_id: i64,
}

/// Why [`AgentThreads::send`] did not (or only partly) succeed. Carried in the
/// returned [`anyhow::Error`]; recover it with `downcast_ref`.
#[derive(Debug, thiserror::Error)]
pub enum AgentSendError {
    /// A recipient is suppressed after a hard bounce or a complaint
    /// (EML-AREQ2). Nothing reached the network: the check precedes the SMTP
    /// conversation.
    #[error("{address} is suppressed ({reason}); nothing was sent")]
    Suppressed {
        /// The suppressed recipient.
        address: String,
        /// `hard_bounce` or `complaint`.
        reason: &'static str,
    },
    /// The mail client refused or failed the send: the message did not leave,
    /// so it may be sent again.
    #[error("send_message: {0}")]
    NotSent(String),
    /// The message left as `message_id` but recording it failed: it must not
    /// be sent again.
    #[error("the message left as <{message_id}> but could not be recorded: {error}")]
    NotRecorded {
        /// The `Message-ID` it left with.
        message_id: String,
        /// Why recording failed.
        error: String,
    },
}

/// What learning of a bounce or complaint did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BounceOutcome {
    /// The address is now suppressed for the organization.
    Suppressed(Suppression),
    /// A soft bounce (RFC 3463 class 4): the address stays usable.
    Soft,
    /// The report names no address.
    NoRecipient,
    /// The report does not name a message this mailbox sent to the address
    /// (it names none, an unknown one, or one sent to someone else); it proves
    /// nothing about the organization's mail and suppresses nothing.
    NotOurs,
    /// The report failed DKIM verification (RFC 6376): it is not the
    /// reporting MTA's and suppresses nothing.
    Unauthenticated,
}

/// The messages agents sent from their mailboxes, and the threads they
/// make. Cheap to clone; shares the database.
#[derive(Clone)]
pub struct AgentThreads {
    db: Arc<Database>,
    /// The server state, when the threads run inside a server: what a reply
    /// needs to withdraw the reminder it made stale (the approval machinery).
    /// Without it a reply still cancels the follow-up and is recorded.
    state: Option<AppState>,
}

/// The tenant of `org_id`.
fn tenant_of(org_id: &str) -> anyhow::Result<TenantContext> {
    Ok(TenantContext::new(TenantId::new(org_id).map_err(
        |error| anyhow::anyhow!("invalid organization {org_id}: {error}"),
    )?))
}

/// The ids a message's `In-Reply-To` and `References` name, nearest first:
/// the message it answers, then the chain from its newest entry to the
/// thread's root.
pub fn referenced_message_ids(parsed: &ParsedEmail) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let candidates = parsed
        .in_reply_to
        .iter()
        .cloned()
        .chain(parsed.references.iter().rev().cloned());
    for candidate in candidates {
        let id = ah_local_db::normalize_message_id(&candidate);
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

impl AgentThreads {
    /// The threads recorded in `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db, state: None }
    }

    /// The threads recorded in `state`'s database, with the server's
    /// approval machinery at hand ([`Self::receive_reply`] uses it).
    pub fn for_state(state: &AppState) -> Self {
        Self {
            db: Arc::clone(&state.db),
            state: Some(state.clone()),
        }
    }

    /// A reply that reached the thread `thread_id` of the mailbox `install`
    /// (EML-AREQ3): it becomes a `new` reply of the thread's record, the
    /// thread is on our turn, and the pending follow-up is cancelled. See
    /// [`crate::email_correspondence::receive_reply`].
    pub async fn receive_reply(
        &self,
        install: &ChatOrgInstall,
        thread_id: &str,
        reply: &ParsedEmail,
    ) -> anyhow::Result<ah_local_db::ReplyReceipt> {
        crate::email_correspondence::receive_reply(
            &self.db,
            self.state.as_ref(),
            &install.org_id,
            thread_id,
            reply,
        )
        .await
    }

    /// The thread an inbound message replies to, when its `In-Reply-To` or
    /// `References` names a message the mailbox `install` sent. A message
    /// that names none, or names only messages other mailboxes sent, is not
    /// a reply to a thread an agent started.
    pub async fn thread_of_reply(
        &self,
        install: &ChatOrgInstall,
        parsed: &ParsedEmail,
    ) -> anyhow::Result<Option<AgentThread>> {
        let candidates = referenced_message_ids(parsed);
        if candidates.is_empty() {
            return Ok(None);
        }
        let mut tx = self.db.begin_tenant_tx(&install.org_id).await?;
        let found = EmailAgentMessages::first_sent(
            tx.as_mut(),
            &install.org_id,
            &install.channel_id,
            &candidates,
        )
        .await?;
        tx.commit().await?;
        Ok(found.as_ref().map(AgentThread::of))
    }

    /// Record a message `install`'s mailbox sent, owned by `owner`. A
    /// message answering a recorded one (`in_reply_to`, or any of
    /// `references`) joins that message's thread and keeps its subject; any
    /// other message starts a thread of its own.
    pub async fn record_sent(
        &self,
        install: &ChatOrgInstall,
        message_id: &str,
        mail: &OutboundEmail,
        owner: &EmailThreadOwner,
    ) -> anyhow::Result<SentAgentMessage> {
        let answered: Vec<String> = mail
            .in_reply_to
            .iter()
            .chain(mail.references.iter().rev())
            .map(|id| ah_local_db::normalize_message_id(id))
            .filter(|id| !id.is_empty())
            .collect();
        let mut tx = self.db.begin_tenant_tx(&install.org_id).await?;
        let thread = EmailAgentMessages::first_sent(
            tx.as_mut(),
            &install.org_id,
            &install.channel_id,
            &answered,
        )
        .await?;
        let subject = thread.as_ref().map_or(mail.subject.as_str(), |t| t.subject.as_str());
        let stored = EmailAgentMessages::record(
            tx.as_mut(),
            &install.org_id,
            &NewAgentMessage {
                message_id,
                channel_id: &install.channel_id,
                thread_id: thread.as_ref().map(|t| t.thread_id.as_str()),
                recipients: &mail.to,
                subject,
                owner,
            },
        )
        .await?;
        // The thread's record (EML-AREQ3): a message that starts a thread opens
        // it, and one in a recorded thread puts it back on the counterparty's
        // turn. A reply to a bound user's chat message (it answers a message
        // no agent sent) is a conversation with a person, not correspondence.
        if thread.is_some() || mail.in_reply_to.is_none() {
            let root = EmailAgentMessages::get(
                tx.as_mut(),
                &install.org_id,
                &install.channel_id,
                &stored.thread_id,
            )
            .await?;
            let counterparty = root
                .as_ref()
                .map(|root| root.recipients.as_str())
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .chain(mail.to.iter().map(String::as_str))
                .find(|address| !address.is_empty())
                .unwrap_or("(unknown)")
                .to_string();
            EmailThreads::record_sent(
                tx.as_mut(),
                &install.org_id,
                &SentOnThread {
                    thread_id: &stored.thread_id,
                    channel_id: &install.channel_id,
                    message_id: &stored.message_id,
                    counterparty: &counterparty,
                    subject: &stored.subject,
                    owner,
                },
                true,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(SentAgentMessage {
            message_id: stored.message_id,
            thread_id: stored.thread_id,
            transcript_id: 0,
        })
    }

    /// The thread `thread_id` of the mailbox `install`, when an agent
    /// started or answered it.
    pub async fn thread(
        &self,
        install: &ChatOrgInstall,
        thread_id: &str,
    ) -> anyhow::Result<Option<AgentThread>> {
        let mut tx = self.db.begin_tenant_tx(&install.org_id).await?;
        let found =
            EmailAgentMessages::get(tx.as_mut(), &install.org_id, &install.channel_id, thread_id)
                .await?;
        tx.commit().await?;
        Ok(found.as_ref().map(AgentThread::of))
    }

    /// The suppression of `address` for the organization of `install`, when
    /// there is one.
    pub async fn suppression(
        &self,
        install: &ChatOrgInstall,
        address: &str,
    ) -> anyhow::Result<Option<Suppression>> {
        let mut tx = self.db.begin_tenant_tx(&install.org_id).await?;
        let found = EmailSuppressions::find(tx.as_mut(), &install.org_id, address).await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Learn from a bounce or complaint that arrived at the mailbox
    /// `install`: a hard bounce (RFC 3464 status 5.x.x,
    /// <https://www.rfc-editor.org/rfc/rfc3464>) or an abuse complaint
    /// (RFC 5965, <https://www.rfc-editor.org/rfc/rfc5965>) suppresses the
    /// failed address for the organization; a soft bounce (status 4.x.x, a
    /// persistent transient failure,
    /// <https://www.rfc-editor.org/rfc/rfc3463#section-3.2>) does not.
    ///
    /// Anyone can mail the mailbox a report that names an address, and an
    /// MTA's report carries no signature the mailbox can verify, so a report
    /// suppresses an address only when (1) its DKIM signature did not fail and
    /// (2) it names the original `Message-ID` of a message this mailbox sent to
    /// that address (RFC 3464 returns the original's headers, RFC 5965 its
    /// identity). The recorded `Message-ID` is the capability: it is known to
    /// the message's recipients, not to a stranger who only knows the address.
    /// What remains: a co-recipient of the same message can forge a report for
    /// another recipient; the effect is one suppression that a person lists
    /// and lifts.
    pub async fn learn_from_bounce(
        &self,
        install: &ChatOrgInstall,
        bounce: &EmailBounceInfo,
        dkim: EmailDkimResult,
    ) -> anyhow::Result<BounceOutcome> {
        // The report is not trusted when its signature failed. An MTA's report
        // is normally unsigned (`None`/`Neutral`), so that is no proof either:
        // what proves it is about the organization's mail is below.
        if matches!(dkim, EmailDkimResult::Fail | EmailDkimResult::TempError) {
            return Ok(BounceOutcome::Unauthenticated);
        }
        if bounce.kind == EmailBounceKind::Soft {
            return Ok(BounceOutcome::Soft);
        }
        let address = ah_local_db::normalize_address(&bounce.failed_recipient);
        if address.is_empty() {
            return Ok(BounceOutcome::NoRecipient);
        }
        let mut tx = self.db.begin_tenant_tx(&install.org_id).await?;
        // A report must name the original message, and that message must be
        // one this mailbox sent to the address. The Message-ID is assigned by
        // the send and seen only by the message's recipients and the MTAs that
        // carry it, so a stranger who merely knows the address (it appears in
        // every thread's headers) cannot forge a report that suppresses it. A
        // report that names no message cannot be tied to the organization's
        // mail and suppresses nothing, even for an address it wrote to.
        let wrote_to_it = if bounce.original_message_id.is_empty() {
            false
        } else {
            EmailAgentMessages::get(
                tx.as_mut(),
                &install.org_id,
                &install.channel_id,
                &bounce.original_message_id,
            )
            .await?
            .is_some_and(|sent| {
                sent.recipients
                    .split(',')
                    .any(|recipient| ah_local_db::normalize_address(recipient) == address)
            })
        };
        if !wrote_to_it {
            tx.commit().await?;
            return Ok(BounceOutcome::NotOurs);
        }
        // A DSN's status code is never empty (the parser needs it); a
        // complaint has none.
        let reason = if bounce.code.is_empty() {
            SuppressionReason::Complaint
        } else {
            SuppressionReason::HardBounce
        };
        let suppression = EmailSuppressions::suppress(
            tx.as_mut(),
            &install.org_id,
            &address,
            reason,
            &bounce.code,
            &install.channel_id,
        )
        .await?;
        tx.commit().await?;
        Ok(BounceOutcome::Suppressed(suppression))
    }

    /// Send `mail` from the agent mailbox `install` through `client` and
    /// record it with its `Message-ID`, thread and `owner`. This is the one
    /// way an agent's message leaves a mailbox, so every one is recorded and
    /// every one is checked against the organization's suppressions first.
    ///
    /// A recipient (`To` or `Cc`) that a bounce or complaint suppressed makes
    /// the send fail with [`AgentSendError::Suppressed`] before any network
    /// traffic. The message is recorded after it is sent, because the
    /// `Message-ID` is assigned by the send. A failure to record is returned as
    /// [`AgentSendError::NotRecorded`], with the message already out: the
    /// caller must not send it again.
    pub async fn send(
        &self,
        install: &ChatOrgInstall,
        client: &Arc<dyn EmailApiClient>,
        owner: &EmailThreadOwner,
        mail: OutboundEmail,
    ) -> anyhow::Result<SentAgentMessage> {
        for recipient in mail.to.iter().chain(mail.cc.iter()) {
            if let Some(suppressed) = self.suppression(install, recipient).await? {
                return Err(AgentSendError::Suppressed {
                    address: suppressed.address,
                    reason: suppressed.reason.as_str(),
                }
                .into());
            }
        }
        let message_id = client
            .send_message(&install_to_org(install), mail.clone())
            .await
            .map_err(|error| AgentSendError::NotSent(error.to_string()))?;
        let recorded = self.record_message(install, &message_id, &mail, owner).await;
        recorded.map_err(|error| {
            AgentSendError::NotRecorded {
                message_id: message_id.clone(),
                error: error.to_string(),
            }
            .into()
        })
    }

    /// Record the message `message_id` that `mail` left as, and its text in the
    /// thread's transcript.
    async fn record_message(
        &self,
        install: &ChatOrgInstall,
        message_id: &str,
        mail: &OutboundEmail,
        owner: &EmailThreadOwner,
    ) -> anyhow::Result<SentAgentMessage> {
        let sent = self.record_sent(install, message_id, mail, owner).await?;
        // The text joins the thread's transcript, so a task started for a
        // reply the owning session cannot receive carries the whole thread.
        let tenant = tenant_of(&install.org_id)?;
        let transcript_id = ChannelMessageStore::new(self.db.pool(), &tenant)
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                conversation_id: sent.thread_id.clone(),
                external_message_id: Some(sent.message_id.clone()),
                timestamp: chrono::Utc::now().timestamp(),
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: mail.text_body.clone(),
                session_id: (owner.kind == EmailThreadOwnerKind::Session).then(|| owner.id.clone()),
                created_at: String::new(),
            })
            .await?;
        Ok(SentAgentMessage {
            transcript_id,
            ..sent
        })
    }

    /// The transcript of the thread `thread_id`: its messages in the order
    /// they were recorded, the agent's and the counterparties'.
    pub async fn transcript(
        &self,
        install: &ChatOrgInstall,
        thread_id: &str,
    ) -> anyhow::Result<Vec<ChannelMessageRecord>> {
        let tenant = tenant_of(&install.org_id)?;
        Ok(ChannelMessageStore::new(self.db.pool(), &tenant)
            .list(&ChannelMessageFilter {
                channel_type: Some(EMAIL_CHANNEL_TYPE.to_string()),
                conversation_id: Some(thread_id.to_string()),
                ..ChannelMessageFilter::default()
            })
            .await?)
    }
}

/// The subject a reply is sent under when no agent recorded its thread (a
/// conversation with a bound user): the subject of an inbound message is not
/// stored, so the reply names none.
const UNRECORDED_THREAD_SUBJECT: &str = "your message";

/// A [`ParsedEmail`] standing for a message whose headers the reply threads
/// under; [`build_reply`] reads only these fields.
fn threading_stub(from: &str, message_id: &str, thread_id: &str, subject: &str) -> ParsedEmail {
    ParsedEmail {
        message_id: message_id.to_string(),
        in_reply_to: None,
        references: if thread_id == message_id {
            Vec::new()
        } else {
            vec![thread_id.to_string()]
        },
        from: from.to_string(),
        to: Vec::new(),
        cc: Vec::new(),
        subject: subject.to_string(),
        text_body: String::new(),
        html_body: None,
        date: String::new(),
        report_text: String::new(),
    }
}

/// The reply sink of one mailbox: posts a conversation's reply by email,
/// from the mailbox, to the sender of the message it answers.
pub struct EmailReplySink {
    state: AppState,
    threads: AgentThreads,
    install_id: i64,
}

impl EmailReplySink {
    /// A sink replying through the install `install_id`.
    pub fn new(state: AppState, threads: AgentThreads, install_id: i64) -> Self {
        Self {
            state,
            threads,
            install_id,
        }
    }

    /// The inbound message `dispatch` answers, as the dispatcher recorded
    /// it (`sender` is its address, `external_message_id` its `Message-ID`).
    async fn inbound_of(
        &self,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
    ) -> anyhow::Result<ChannelMessageRecord> {
        let store = ChannelMessageStore::new(self.state.db.pool(), tenant);
        let messages = store
            .list(&ChannelMessageFilter {
                channel_type: Some(dispatch.channel_type.clone()),
                conversation_id: Some(dispatch.conversation_id.clone()),
                ..ChannelMessageFilter::default()
            })
            .await?;
        messages
            .into_iter()
            .find(|message| Some(message.id) == dispatch.inbound_message_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "the message dispatch {} answers is gone",
                    dispatch.dispatch_id
                )
            })
    }
}

#[async_trait::async_trait]
impl ReplySink for EmailReplySink {
    async fn deliver(
        &self,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
        reply: &str,
    ) -> anyhow::Result<Option<i64>> {
        let install = self
            .state
            .chat_org_installs
            .get_by_id(self.install_id)
            .await
            .map_err(|error| anyhow::anyhow!("read the install: {error}"))?
            .filter(ChatOrgInstall::is_active)
            .ok_or_else(|| anyhow::anyhow!("install {} is gone or revoked", self.install_id))?;
        let client = crate::email_inbound::resolve_email_client(
            self.state.email_api_per_row.as_ref(),
            &install,
        )
        .map_err(|error| anyhow::anyhow!("no email client: {error}"))?;
        let inbound = self.inbound_of(tenant, dispatch).await?;
        let message_id = inbound.external_message_id.clone().unwrap_or_default();
        let thread = self.threads.thread(&install, &dispatch.conversation_id).await?;
        let subject = thread.as_ref().map_or_else(
            || UNRECORDED_THREAD_SUBJECT.to_string(),
            |t| t.subject.clone(),
        );
        let bot_from = install_to_org(&install)
            .extra
            .get("bot_email_address")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let mail = build_reply(
            &bot_from,
            &threading_stub(
                &inbound.sender,
                &message_id,
                &dispatch.conversation_id,
                &subject,
            ),
            reply,
        );
        // A reply on a thread an agent conducts belongs to that thread's
        // owner; a reply to a bound user belongs to the task that wrote it.
        let owner = match (thread, dispatch.task_id.as_ref()) {
            (Some(thread), _) => thread.owner,
            (None, Some(task_id)) => EmailThreadOwner {
                kind: ah_local_db::EmailThreadOwnerKind::Task,
                id: task_id.clone(),
            },
            (None, None) => {
                anyhow::bail!("dispatch {} has no owner to reply as", dispatch.dispatch_id)
            }
        };
        // Sent first: a reply the network refused is not recorded, and the
        // dispatch stays undelivered for the next pass. The send also records
        // the reply in the thread's transcript; that row is the receipt.
        match self.threads.send(&install, &client, &owner, mail).await {
            Ok(sent) => Ok(Some(sent.transcript_id)),
            // A suppressed address is a final answer, not a failure to retry:
            // settle the dispatch with no receipt instead of re-sending (and
            // re-refusing) it on every pass.
            Err(error)
                if matches!(
                    error.downcast_ref::<AgentSendError>(),
                    Some(AgentSendError::Suppressed { .. })
                ) =>
            {
                warn!(
                    dispatch = %dispatch.dispatch_id,
                    %error,
                    "email reply not sent: the recipient is suppressed"
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// Whether a reply reached the session that owns its thread.
enum OwnerDelivery {
    /// The session took the message (pushed to it, or after a resume);
    /// `already` when an earlier delivery of the same message had.
    Delivered { already: bool },
    /// The session certainly did not take it; the reason is for the log.
    Unavailable(String),
}

/// The most of a thread's transcript a task's prompt carries (bytes); the
/// oldest messages are left out first.
const TRANSCRIPT_LIMIT_BYTES: usize = 32 * 1024;

/// What a session reads when a counterparty answers its message: who wrote,
/// on which thread, and the text, framed as received mail rather than as an
/// instruction from the operator.
fn session_reply_message(thread: &AgentThread, reply: &ParsedEmail) -> String {
    format!(
        "A reply arrived by email on the thread \"{}\" you started (from {}, Message-ID <{}>):\n\n{}",
        thread.subject,
        reply.from,
        ah_local_db::normalize_message_id(&reply.message_id),
        reply.text_body,
    )
}

/// The prompt of a task started for a reply its owning session cannot
/// receive: the thread so far, then the reply.
fn thread_task_prompt(
    thread: &AgentThread,
    transcript: &[ChannelMessageRecord],
    reply: &ParsedEmail,
) -> String {
    let mut lines: Vec<String> = transcript
        .iter()
        .filter(|message| message.external_message_id.as_deref() != Some(reply.message_id.as_str()))
        .map(|message| {
            let who = match message.direction {
                ChannelMessageDirection::Outbound => "the agent".to_string(),
                ChannelMessageDirection::Inbound => message.sender.clone(),
            };
            format!("From {who}:\n{}", message.content)
        })
        .collect();
    // Keep the newest messages that fit the limit.
    let mut kept = 0usize;
    let mut first = lines.len();
    for (index, line) in lines.iter().enumerate().rev() {
        kept += line.len();
        if kept > TRANSCRIPT_LIMIT_BYTES {
            break;
        }
        first = index;
    }
    let history = lines.split_off(first).join("\n\n");
    format!(
        "An agent that can no longer be resumed started the email thread \"{}\". The thread so far:\n\n{history}\n\nA new reply arrived (from {}):\n\n{}",
        thread.subject, reply.from, reply.text_body,
    )
}

/// The inner dispatcher of the production email dispatcher: every message it
/// is given goes through the conversation dispatch path chat uses.
///
/// The conversation of a message is its thread: the thread of the agent
/// message it replies to when there is one, else the thread the message
/// belongs to by its own headers. Replies are delivered by one
/// [`ConversationDelivery`] per mailbox, started on the mailbox's first
/// message and stopped with the dispatcher.
pub struct ConversationEmailDispatcher {
    state: AppState,
    threads: AgentThreads,
    handler: ConversationTaskHandler,
    deliveries: Mutex<HashMap<i64, AbortOnDrop>>,
}

impl ConversationEmailDispatcher {
    /// A dispatcher creating tasks on `state`'s server.
    pub fn new(state: AppState, threads: AgentThreads) -> Arc<Self> {
        Arc::new(Self {
            handler: ConversationTaskHandler::new(state.clone()),
            state,
            threads,
            deliveries: Mutex::new(HashMap::new()),
        })
    }

    /// The registration `install`'s messages are dispatched under: its
    /// `channels` row, whose launch settings (`execution_profile`, `agent`,
    /// `model`, `workspace`, `approval`) apply. A mailbox whose row cannot
    /// be read is not dispatched: launch settings come only from
    /// authenticated configuration.
    async fn registration(
        &self,
        tenant: &TenantContext,
        install: &ChatOrgInstall,
    ) -> anyhow::Result<ChannelRegistration> {
        let channel = self
            .state
            .channel_store
            .get(tenant, &install.channel_id)
            .await
            .map_err(|error| anyhow::anyhow!("read channel {}: {error}", install.channel_id))?
            .ok_or_else(|| anyhow::anyhow!("channel {} does not exist", install.channel_id))?;
        Ok(crate::bot_supervisor::build_registration(
            &crate::bot_supervisor::supervisor_row_for_handler(
                &channel.record,
                &install.channel_id,
            ),
        ))
    }

    /// Start the reply delivery of `install`'s mailbox unless it runs.
    fn ensure_delivery(&self, install: &ChatOrgInstall, registration: &ChannelRegistration) {
        let Ok(mut deliveries) = self.deliveries.lock() else {
            return;
        };
        deliveries.entry(install.id).or_insert_with(|| {
            let delivery = ConversationDelivery::new(
                self.state.clone(),
                DeliveryScope::new(&install.org_id),
                [registration.clone()],
                Arc::new(EmailReplySink::new(
                    self.state.clone(),
                    self.threads.clone(),
                    install.id,
                )),
            );
            AbortOnDrop(tokio::spawn(delivery.run()))
        });
    }

    /// The row recording the inbound message `event` in the transcript of
    /// the conversation `conversation_id`, made once: a redelivery of the
    /// message finds its row. The reply sink reads who to answer, and under
    /// which Message-ID, from it.
    async fn record_inbound(
        &self,
        tenant: &TenantContext,
        event: &ParsedEmailEvent,
        conversation_id: &str,
        session_id: Option<&str>,
    ) -> anyhow::Result<i64> {
        let parsed = &event.parsed;
        let store = ChannelMessageStore::new(self.state.db.pool(), tenant);
        let known = store
            .list(&ChannelMessageFilter {
                channel_type: Some(EMAIL_CHANNEL_TYPE.to_string()),
                conversation_id: Some(conversation_id.to_string()),
                ..ChannelMessageFilter::default()
            })
            .await?
            .into_iter()
            .find(|message| {
                message.direction == ChannelMessageDirection::Inbound
                    && message.external_message_id.as_deref() == Some(parsed.message_id.as_str())
            });
        if let Some(known) = known {
            return Ok(known.id);
        }
        Ok(store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                conversation_id: conversation_id.to_string(),
                external_message_id: Some(parsed.message_id.clone()),
                timestamp: chrono::Utc::now().timestamp(),
                direction: ChannelMessageDirection::Inbound,
                sender: parsed.from.clone(),
                content: parsed.text_body.clone(),
                session_id: session_id.map(str::to_string),
                created_at: String::new(),
            })
            .await?)
    }

    /// Dispatch `event` into the conversation `conversation_id` as a new
    /// task. `prompt` is the task's prompt; the message text when `None`.
    async fn dispatch_into(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        conversation_id: &str,
        prompt: Option<String>,
    ) -> anyhow::Result<()> {
        let tenant = tenant_of(&install.org_id)?;
        let registration = self.registration(&tenant, install).await?;
        self.ensure_delivery(install, &registration);
        let parsed = &event.parsed;
        let now = chrono::Utc::now().timestamp();
        let inbound_message_id = self.record_inbound(&tenant, event, conversation_id, None).await?;
        let message = InboundMessage {
            content: prompt.unwrap_or_else(|| parsed.text_body.clone()),
            sender: parsed.from.clone(),
            platform_user_id: Some(parsed.from.clone()),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            conversation: Some(ConversationContext {
                conversation_id: conversation_id.to_string(),
                // The message's own id: its dispatch is keyed by it, so a
                // redelivery launches nothing, and a reply threads off it.
                thread_id: Some(parsed.message_id.clone()),
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp: u64::try_from(now).unwrap_or_default(),
            mentions: Vec::new(),
            reply_to: None,
        };
        let mut context =
            HandlerContext::new(format!("email-{conversation_id}"), registration, tenant);
        context.inbound_message_id = Some(inbound_message_id);
        self.handler.handle(&message, &context).await?;
        Ok(())
    }

    /// Deliver a reply to the session that owns its thread: pushed to it when
    /// it is running, after resuming it when it has stopped, through the
    /// durable session delivery the REST prompt endpoint uses. The delivery is
    /// keyed by the reply's `Message-ID`, so a redelivered message reaches the
    /// session once.
    ///
    /// [`OwnerDelivery::Unavailable`] only when the session certainly did not
    /// take the message: it is gone, belongs to another organization, no
    /// controller can reach it, or it is still dormant after a resume that
    /// failed. Any other failure is returned, because the message may have
    /// reached the session and must not be sent again as a new task.
    async fn deliver_to_owner_session(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        thread: &AgentThread,
        session_id: &str,
    ) -> anyhow::Result<OwnerDelivery> {
        let store = &self.state.session_store;
        let Some(current) = store.get_session(session_id).await? else {
            return Ok(OwnerDelivery::Unavailable(
                "the session is gone".to_string(),
            ));
        };
        let session_org = current
            .session
            .org_id
            .clone()
            .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string());
        if session_org != install.org_id {
            return Ok(OwnerDelivery::Unavailable(
                "the session belongs to another organization".to_string(),
            ));
        }
        let status = current.session.status.clone();
        let message = session_reply_message(thread, &event.parsed);
        let operation_id = ah_local_db::stable_session_delivery_operation_id(
            &install.org_id,
            session_id,
            "email-reply",
            &ah_local_db::normalize_message_id(&event.parsed.message_id),
        );
        // A redelivered message finds its operation: delivered once, never
        // again (the REST prompt endpoint checks the same way before it
        // retries a stable operation).
        let existing = store
            .session_delivery_store(&install.org_id)
            .ok_or_else(|| anyhow::anyhow!("session delivery requires the durable inbox"))?
            .get_for_session(&operation_id, session_id, &install.org_id)
            .await
            .map_err(|error| anyhow::anyhow!("read the delivery operation: {error}"))?;
        if let Some(existing) = &existing {
            use ah_local_db::SessionDeliveryState as State;
            if matches!(
                existing.state,
                State::Acknowledged | State::Delivered | State::Reconciled
            ) {
                return Ok(OwnerDelivery::Delivered { already: true });
            }
        }
        let delivered = crate::session_delivery::deliver_prompt_operation(
            Arc::clone(store),
            self.state.task_controller.clone(),
            crate::session_delivery::PromptDeliveryRequest {
                session_id,
                liveness_status: status.clone(),
                message: &message,
                deliverer: SessionDeliverer::System,
                from: None,
                idempotency_key: operation_id.clone(),
                operation_id,
            },
        )
        .await;
        match delivered {
            Ok(_) => Ok(OwnerDelivery::Delivered { already: false }),
            Err(ServerError::SessionNotFound(_) | ServerError::NotImplemented(_)) => Ok(
                OwnerDelivery::Unavailable("no controller can reach the session".to_string()),
            ),
            Err(error) => {
                let after = store.get_session(session_id).await?.map(|s| s.session.status);
                let still_dormant = status.liveness() == SessionLiveness::Dormant
                    && after.as_ref() == Some(&status);
                if still_dormant {
                    Ok(OwnerDelivery::Unavailable(format!(
                        "it could not be resumed: {error}"
                    )))
                } else {
                    Err(anyhow::anyhow!(
                        "deliver the reply to session {session_id}: {error}"
                    ))
                }
            }
        }
    }

    /// Start a new task for a reply whose owning session cannot receive it,
    /// carrying the thread.
    async fn dispatch_thread_as_task(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        thread: &AgentThread,
    ) -> anyhow::Result<()> {
        let transcript = self.threads.transcript(install, &thread.thread_id).await?;
        let prompt = thread_task_prompt(thread, &transcript, &event.parsed);
        self.dispatch_into(install, event, &thread.thread_id, Some(prompt)).await
    }

    /// Mark the source message read, best effort: the delivery dedup table
    /// catches a redelivery even when the flag never lands.
    async fn mark_seen(
        install: &ChatOrgInstall,
        event: &ParsedEmailEvent,
        client: &Arc<dyn EmailApiClient>,
    ) {
        let _ = client.mark_as_seen(&install_to_org(install), event.uid).await;
    }
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for ConversationEmailDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        if matches!(event.dkim, DkimResult::Fail) {
            debug!(
                uid = event.uid,
                "email conversation dispatch: DKIM Fail; dropping"
            );
            return Ok(());
        }
        let conversation_id = event.thread_id.clone();
        self.dispatch_into(&install, &event, &conversation_id, None).await?;
        Self::mark_seen(&install, &event, &client).await;
        Ok(())
    }

    async fn dispatch_thread_reply(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
        thread: AgentThread,
    ) -> anyhow::Result<()> {
        if matches!(event.dkim, DkimResult::Fail) {
            warn!(
                uid = event.uid,
                "email conversation dispatch: DKIM Fail; dropping a thread reply"
            );
            return Ok(());
        }
        if thread.owner.kind == EmailThreadOwnerKind::Session {
            let tenant = tenant_of(&install.org_id)?;
            match self
                .deliver_to_owner_session(&install, &event, &thread, &thread.owner.id)
                .await?
            {
                OwnerDelivery::Delivered { already } => {
                    debug!(already, session = %thread.owner.id, "email thread reply delivered to its session");
                    self.record_inbound(&tenant, &event, &thread.thread_id, Some(&thread.owner.id))
                        .await?;
                    Self::mark_seen(&install, &event, &client).await;
                    return Ok(());
                }
                OwnerDelivery::Unavailable(reason) => {
                    warn!(
                        session = %thread.owner.id,
                        reason,
                        "email thread reply: the owning session cannot receive it; starting a task that carries the thread"
                    );
                }
            }
        }
        self.dispatch_thread_as_task(&install, &event, &thread).await?;
        Self::mark_seen(&install, &event, &client).await;
        Ok(())
    }
}
