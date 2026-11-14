// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first message an agent sends from an agent mailbox to an address it has
//! no thread with (`specs/Communication-Channels.md` EML-AREQ2; milestone AQ3
//! of `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! The mailbox is an organization's own IMAP/SMTP install of the Email Channel
//! (Email Channel M2), so the counterparty sees the organization's address as
//! the sender.
//!
//! # Flow
//!
//! 1. **[`start`]** validates the request, refuses a recipient the
//!    organization's mailboxes may no longer write to (a hard bounce or
//!    complaint, [`ah_local_db::EmailSuppressions`]) and raises an *approval
//!    request* (`publication.approve`, APR-AREQ1) carrying the message's exact
//!    recipient, subject and text. A capability grant of the session that
//!    covers the step (APR-AREQ4) decides it without a person, exactly as for
//!    any other approval request. The message is recorded in
//!    `email_outbound_messages` under the request.
//! 2. **[`deliver`]** sends the message once the request is `Completed` with an
//!    approval: the text is the approved one (the person's edit, if any), the
//!    recipient and subject the stored ones. It goes through
//!    [`AgentThreads::send`], the one recorded send path, so the message is
//!    recorded as in EML-AREQ1 (its `Message-ID`, thread and owner) and a
//!    reply reaches the owner. A rejected, expired or withdrawn request sends
//!    nothing, and the caller reads the reason. A claim in the database makes
//!    the send happen once however many callers deliver.
//! 3. **[`status`]** reads where the message is without sending it.
//!
//! The agent never supplies text at send time: whatever it sent when it raised
//! the request is what the person saw, and only the approved text can leave.

use ah_bot_manager::{ChatOrgInstall, EmailApiClient, OutboundEmail};
use ah_local_db::{
    EmailOutbound, EmailThreadOwner, EmailThreadOwnerKind, EmailThreads, LoginRequestRecord,
    LoginRequestStore, LoginStatus as DbStatus, NewOutbound, OutboundState, ReplyTarget,
    StoredOutbound, StoredThread, TenantContext, ThreadTurn,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalDetail, ApprovalOutcome, ApprovalStep, ApprovalStepKind,
    CreateApprovalRequest, FirstEmailState, FirstEmailStatus, MAX_EMAIL_EVIDENCE,
    MAX_EMAIL_SUBJECT_CHARS, MAX_EMAIL_TEXT_BYTES, SendFirstEmailRequest, SentEmailIds,
};
use std::sync::Arc;
use tracing::warn;

use crate::email_agent_threads::{AgentSendError, AgentThreads};
use crate::email_inbound::{install_to_org, resolve_email_client};
use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{
    Caller, approval_document, audit_entry, load_request, push_audit, raise_approval,
    request_response,
};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// How long an approval request for a first message lives when the agent names
/// no expiry.
const DEFAULT_REQUEST_LIFETIME: chrono::Duration = chrono::Duration::hours(24);

/// The longest address (RFC 5321 § 4.5.3.1.3).
const MAX_ADDRESS_LEN: usize = ah_local_db::MAX_ADDRESS_LEN;
/// The longest local part (RFC 5321 § 4.5.3.1.1).
const MAX_LOCAL_PART_LEN: usize = 64;
/// The longest domain (RFC 5321 § 4.5.3.1.2).
const MAX_DOMAIN_LEN: usize = 253;
/// The longest domain label (RFC 1035 § 2.3.4).
const MAX_LABEL_LEN: usize = 63;

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate `raw` as the one plain recipient address of a first message and
/// return it normalized (lowercase).
///
/// The address becomes an SMTP `RCPT TO` and a `To:` header, so it is held to
/// a conservative subset of RFC 5321 / RFC 5322
/// (<https://www.rfc-editor.org/rfc/rfc5322#section-3.4.1>): ASCII only
/// (an internationalized domain is given in its punycode form), a local part of
/// RFC 5322 `atext` characters and dots, a hostname-shaped domain with at least
/// two labels. A display name, a quoted local part, an address list, an IP
/// literal and every control character (CR, LF, NUL: header injection) are
/// refused.
pub fn validate_recipient(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("the recipient carries a control character".to_string());
    }
    let address = raw.trim();
    if address.is_empty() {
        return Err("the recipient is empty".to_string());
    }
    if address.len() > MAX_ADDRESS_LEN {
        return Err(format!(
            "the recipient is longer than {MAX_ADDRESS_LEN} characters"
        ));
    }
    if !address.is_ascii() {
        return Err(
            "the recipient must be ASCII (give an internationalized domain in punycode)"
                .to_string(),
        );
    }
    let (local, domain) = address
        .split_once('@')
        .filter(|(_, domain)| !domain.contains('@'))
        .ok_or_else(|| "the recipient must be one plain address, local@domain".to_string())?;
    if local.is_empty() || local.len() > MAX_LOCAL_PART_LEN {
        return Err(format!(
            "the local part must be 1 to {MAX_LOCAL_PART_LEN} characters"
        ));
    }
    // RFC 5322 atext; the dot only between atoms.
    const ATEXT_SPECIALS: &str = "!#$%&'*+-/=?^_`{|}~";
    if !local
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || ATEXT_SPECIALS.contains(c))
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return Err("the local part uses a character a plain address cannot".to_string());
    }
    if domain.len() > MAX_DOMAIN_LEN || !domain.contains('.') {
        return Err("the domain must be a hostname with at least two labels".to_string());
    }
    let labels_ok = domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= MAX_LABEL_LEN
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    let top_level = domain.rsplit('.').next().unwrap_or_default();
    if !labels_ok || top_level.chars().all(|c| c.is_ascii_digit()) {
        return Err("the domain is not a valid hostname".to_string());
    }
    Ok(address.to_ascii_lowercase())
}

/// Validate a subject the agent wrote: one line, bounded, no control
/// character (a CR or LF would start another header line). Returns it trimmed.
pub fn validate_subject(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("the subject carries a control character".to_string());
    }
    let subject = raw.trim();
    if subject.is_empty() {
        return Err("the subject is empty".to_string());
    }
    if subject.chars().count() > MAX_EMAIL_SUBJECT_CHARS {
        return Err(format!(
            "the subject is longer than {MAX_EMAIL_SUBJECT_CHARS} characters"
        ));
    }
    Ok(subject.to_string())
}

/// Validate message text: non-empty, at most [`MAX_EMAIL_TEXT_BYTES`], and no
/// control character other than line breaks and tabs (a NUL could truncate the
/// text in a mail transfer agent that treats it as a terminator).
pub fn validate_text(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("the text is empty".to_string());
    }
    if raw.len() > MAX_EMAIL_TEXT_BYTES {
        return Err(format!(
            "the text is longer than {MAX_EMAIL_TEXT_BYTES} bytes"
        ));
    }
    if raw.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err("the text carries a control character".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The mailbox
// ---------------------------------------------------------------------------

/// A mailbox of the organization: its install and its address.
struct Mailbox {
    install: ChatOrgInstall,
    address: String,
}

fn mailbox_of(install: ChatOrgInstall) -> ServerResult<Mailbox> {
    let address = install_to_org(&install)
        .extra
        .get("bot_email_address")
        .and_then(|value| value.as_str())
        .map(ah_local_db::normalize_address)
        .filter(|address| !address.is_empty())
        .ok_or_else(|| {
            ServerError::Conflict(format!(
                "mailbox {} has no sender address configured",
                install.channel_id
            ))
        })?;
    Ok(Mailbox { install, address })
}

/// The active email install of `org_id` named by `channel_id`, or its only one
/// when none is named. Only installs of the caller's organization are ever
/// considered.
async fn resolve_mailbox(
    state: &AppState,
    org_id: &str,
    channel_id: Option<&str>,
) -> ServerResult<Mailbox> {
    let installs = state
        .chat_org_installs
        .list_active_for_tenant(ah_bot_manager::EMAIL_CHANNEL_TYPE, org_id)
        .await
        .map_err(|error| ServerError::Internal(format!("list the mailboxes: {error}")))?;
    let mut matching: Vec<ChatOrgInstall> = installs
        .into_iter()
        .filter(|install| channel_id.is_none_or(|wanted| install.channel_id == wanted))
        .collect();
    match (matching.len(), channel_id) {
        (0, Some(wanted)) => Err(ServerError::NotFound(format!(
            "no active mailbox '{wanted}' in this organization"
        ))),
        (0, None) => Err(ServerError::NotFound(
            "this organization has no email mailbox".to_string(),
        )),
        (1, _) => mailbox_of(matching.remove(0)),
        _ => Err(ServerError::BadRequest(
            "the organization has several mailboxes: name one (channelId)".to_string(),
        )),
    }
}

fn client_of(state: &AppState, install: &ChatOrgInstall) -> ServerResult<Arc<dyn EmailApiClient>> {
    resolve_email_client(state.email_api_per_row.as_ref(), install)
        .map_err(|error| ServerError::ServiceUnavailable(format!("no email client: {error}")))
}

// ---------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------

/// The text and subject of the message, and the step an approver reads.
struct Prepared {
    subject: String,
    step: ApprovalStep,
}

/// Validate the request and build the approval step from it. A message
/// rendered from a template takes its subject and text from the template (the
/// server renders both, and the agent supplies neither); free text is the
/// agent's own.
async fn prepare(
    state: &AppState,
    tenant: &TenantContext,
    mailbox: &Mailbox,
    to: &str,
    request: &SendFirstEmailRequest,
) -> ServerResult<Prepared> {
    let bad = ServerError::BadRequest;
    let (subject, text, template_fields) = match (&request.template, &request.template_fields) {
        (Some(name), fields) => {
            if request.text.is_some() || request.subject.is_some() {
                return Err(bad(
                    "a message rendered from a template carries no text or subject of the agent's"
                        .to_string(),
                ));
            }
            let fields = fields.clone().ok_or_else(|| {
                bad("a template needs its field values (templateFields)".to_string())
            })?;
            let template =
                crate::handlers::session_capabilities::workspace_template(state, tenant, name)
                    .await?
                    .ok_or_else(|| {
                        bad(format!(
                            "'{name}' is not an approved template of the workspace policy"
                        ))
                    })?;
            let subject = template.render_subject(&fields).map_err(bad)?;
            (subject, None, Some(fields))
        }
        (None, Some(_)) => {
            return Err(bad(
                "templateFields need the template's name (template)".to_string()
            ));
        }
        (None, None) => {
            let subject =
                validate_subject(request.subject.as_deref().unwrap_or_default()).map_err(bad)?;
            let text = request.text.clone().unwrap_or_default();
            validate_text(&text).map_err(bad)?;
            (subject, Some(text), None)
        }
    };
    let summary: String = format!("Email to {to}: {subject}").chars().take(250).collect();
    Ok(Prepared {
        subject: subject.clone(),
        step: ApprovalStep {
            kind: ApprovalStepKind::Message,
            summary,
            counterparty: Some(to.to_string()),
            template: request.template.clone(),
            template_fields,
            rendered_from_template: false,
            text,
            details: vec![
                ApprovalDetail {
                    label: "from".to_string(),
                    value: mailbox.address.clone(),
                },
                ApprovalDetail {
                    label: "subject".to_string(),
                    value: subject,
                },
            ],
            site: None,
            amount_minor: None,
            currency: None,
        },
    })
}

/// The session an SDK caller's request is made for: the token's own, or the one
/// the body names when it is a session of the token's task. A session the
/// caller does not own is refused, so an agent cannot ride another session's
/// capability grants.
async fn effective_session(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    requested: Option<&String>,
) -> ServerResult<Option<String>> {
    let (Some(task), Some(sdk)) = (&caller.task_scope, sdk) else {
        // An agent's credential that is not task-scoped has no task its
        // session could be checked against, so it cannot name a session (and
        // spend that session's grants). A person may: the decision is theirs.
        if caller.kind == ah_rest_api_contract::ApprovalActorKind::Agent && requested.is_some() {
            return Err(ServerError::Forbidden(
                "an agent credential not scoped to a task cannot name a session".to_string(),
            ));
        }
        return Ok(requested.cloned());
    };
    let Some(session) = sdk.session_id.as_ref().or(requested).filter(|id| !id.trim().is_empty())
    else {
        return Ok(None);
    };
    if !crate::sdk_auth::session_belongs_to_task(state, tenant, session, task).await? {
        return Err(ServerError::Forbidden(
            "the session is not a session of this task".to_string(),
        ));
    }
    Ok(Some(session.clone()))
}

/// Start a first message: validate it, refuse a suppressed recipient, raise
/// its approval request and record it. Returns where it is (sent at once when
/// a grant with no cancel window covers it and the message is due).
pub async fn start(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    request: SendFirstEmailRequest,
) -> ServerResult<FirstEmailStatus> {
    let org_id = tenant.org_id().as_str().to_string();
    let to = validate_recipient(&request.to).map_err(ServerError::BadRequest)?;
    if request.evidence.len() > MAX_EMAIL_EVIDENCE {
        return Err(ServerError::BadRequest(format!(
            "at most {MAX_EMAIL_EVIDENCE} pieces of evidence"
        )));
    }
    let mailbox = resolve_mailbox(state, &org_id, request.channel_id.as_deref()).await?;
    if to == mailbox.address {
        return Err(ServerError::BadRequest(
            "the recipient is the mailbox itself".to_string(),
        ));
    }
    // A bound user is reached through the chat conversation, not by a first
    // message to a stranger.
    if state
        .chat_bindings
        .get_active(ah_bot_manager::EMAIL_CHANNEL_TYPE, &to)
        .await
        .ok()
        .flatten()
        .is_some()
    {
        return Err(ServerError::Conflict(format!(
            "{to} is bound to a user: reply to them in their conversation"
        )));
    }
    let threads = AgentThreads::new(Arc::clone(&state.db));
    if let Some(suppressed) = threads.suppression(&mailbox.install, &to).await.map_err(internal)? {
        return Err(ServerError::Conflict(format!(
            "{to} is suppressed ({}): a bounce or complaint means the organization no longer writes to it",
            suppressed.reason.as_str()
        )));
    }

    let prepared = prepare(state, tenant, &mailbox, &to, &request).await?;
    let session_id =
        effective_session(state, tenant, caller, sdk, request.session_id.as_ref()).await?;
    let expires_at = match &request.expires_at {
        Some(at) => at.clone(),
        None => (chrono::Utc::now() + DEFAULT_REQUEST_LIFETIME)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    };
    let request_id = raise_and_record(
        state,
        tenant,
        caller,
        sdk,
        &mailbox,
        &to,
        prepared,
        RaiseParams {
            evidence: request.evidence.clone(),
            task_id: request.task_id.clone(),
            session_id,
            expires_at,
            reply_to: None,
        },
    )
    .await?;
    // A covered step with no cancel window is already decided: send it now.
    progress(state, tenant, caller, &request_id, true).await
}

/// What [`raise_and_record`] needs beyond the prepared message.
struct RaiseParams {
    evidence: Vec<ah_rest_api_contract::ApprovalEvidence>,
    task_id: Option<String>,
    session_id: Option<String>,
    expires_at: String,
    /// For a reminder: the thread and message it replies to.
    reply_to: Option<ReplyTarget>,
}

/// Raise the approval request of a prepared message and record the message
/// under it, so it can be sent once the request is decided. Returns the
/// request's id. A message that cannot be recorded leaves no request behind.
#[allow(clippy::too_many_arguments)]
async fn raise_and_record(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    mailbox: &Mailbox,
    to: &str,
    prepared: Prepared,
    params: RaiseParams,
) -> ServerResult<String> {
    let org_id = tenant.org_id().as_str().to_string();
    let record = raise_approval(
        state,
        tenant,
        caller,
        sdk,
        CreateApprovalRequest {
            category: RequestCategory::PublicationApprove.as_str().to_string(),
            step: prepared.step,
            evidence: params.evidence,
            task_id: params.task_id,
            session_id: params.session_id,
            expires_at: params.expires_at,
            surface: None,
        },
    )
    .await?;

    let request_id = record.id.0.to_string();
    let owner = match (&record.session_id, &record.task_id) {
        (Some(session), _) => EmailThreadOwner {
            kind: EmailThreadOwnerKind::Session,
            id: session.clone(),
        },
        (None, Some(task)) => EmailThreadOwner {
            kind: EmailThreadOwnerKind::Task,
            id: task.clone(),
        },
        (None, None) => EmailThreadOwner {
            kind: EmailThreadOwnerKind::Agent,
            id: caller.id.clone(),
        },
    };
    let recorded = async {
        let mut tx = state.db.begin_tenant_tx(&org_id).await?;
        let row = EmailOutbound::create(
            tx.as_mut(),
            &org_id,
            &NewOutbound {
                request_id: &request_id,
                channel_id: &mailbox.install.channel_id,
                to_address: to,
                subject: &prepared.subject,
                owner: &owner,
                reply_to: params.reply_to.as_ref(),
            },
        )
        .await?;
        tx.commit().await?;
        anyhow::Ok(row)
    }
    .await;
    if let Err(error) = recorded {
        // The request must not be left to be approved for a message that will
        // never be sent.
        withdraw_orphan(state, tenant, &record).await;
        return Err(internal(error));
    }
    Ok(request_id)
}

/// Withdraw an approval request whose email record could not be made.
async fn withdraw_orphan(state: &AppState, tenant: &TenantContext, record: &LoginRequestRecord) {
    let entry = audit_entry(
        ApprovalAuditEvent::Withdrawn,
        None,
        None,
        Some("the message could not be recorded".to_string()),
    );
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let withdrawn = store
        .update_approval(record.id, |current, document| {
            if !current.is_pending() {
                return Err(ah_local_db::Error::generic(
                    "Cannot transition: not pending",
                ));
            }
            push_audit(document, &entry)?;
            Ok(Some(DbStatus::Withdrawn))
        })
        .await;
    if let Err(error) = withdrawn {
        warn!(request_id = %record.id, %error, "an orphaned first-message request could not be withdrawn");
    }
}

fn internal(error: impl std::fmt::Display) -> ServerError {
    ServerError::Internal(error.to_string())
}

// ---------------------------------------------------------------------------
// Status and delivery
// ---------------------------------------------------------------------------

/// Where the first message decided by approval request `request_id` is,
/// without sending it.
pub async fn status(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    request_id: &str,
) -> ServerResult<FirstEmailStatus> {
    progress(state, tenant, caller, request_id, false).await
}

/// Send the first message decided by approval request `request_id` when it is
/// approved, once, and return where it is. Asking again after it was sent
/// returns the same ids and sends nothing.
pub async fn deliver(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    request_id: &str,
) -> ServerResult<FirstEmailStatus> {
    progress(state, tenant, caller, request_id, true).await
}

/// How long the approval request of a reminder lives when no one decides it.
const REMINDER_REQUEST_LIFETIME: chrono::Duration = chrono::Duration::days(3);

/// The caller a server-prepared reminder is raised and delivered as: an
/// agent's identity, so it can never approve its own request (APR-AREQ2), and
/// no task scope, because no agent token is involved.
pub(crate) fn follow_up_caller() -> Caller {
    Caller {
        id: "agent:email-follow-up".to_string(),
        kind: ah_rest_api_contract::ApprovalActorKind::Agent,
        task_scope: None,
    }
}

/// The subject a reminder carries: the thread's, as a reply.
fn reminder_subject(thread_subject: &str) -> String {
    if thread_subject.trim_start().to_ascii_lowercase().starts_with("re:") {
        thread_subject.trim().to_string()
    } else {
        format!("Re: {}", thread_subject.trim())
    }
}

/// Prepare the reminder of `thread` carrying `text`: raise its approval request
/// (`publication.approve`) as a reply in the thread, to the thread's
/// counterparty, from its mailbox, under the thread owner's session so that a
/// capability grant of that session may cover it, exactly as for any other
/// message (EML-AREQ3). Sends at once when a grant with no cancel window
/// covers it. A suppressed counterparty or a revoked mailbox is refused and no
/// request is raised (the outer error); once raised, the request's id is
/// returned with where the message is, or the error of the send that followed,
/// so the caller can record the request either way.
pub(crate) async fn start_reminder(
    state: &AppState,
    tenant: &TenantContext,
    thread: &StoredThread,
    text: &str,
) -> ServerResult<(String, ServerResult<FirstEmailStatus>)> {
    let org_id = tenant.org_id().as_str().to_string();
    validate_text(text).map_err(ServerError::BadRequest)?;
    let mailbox = resolve_mailbox(state, &org_id, Some(&thread.channel_id)).await?;
    let to = thread.counterparty.clone();
    let threads = AgentThreads::new(Arc::clone(&state.db));
    if let Some(suppressed) = threads.suppression(&mailbox.install, &to).await.map_err(internal)? {
        return Err(ServerError::Conflict(format!(
            "{to} is suppressed ({}): a bounce or complaint means the organization no longer writes to it",
            suppressed.reason.as_str()
        )));
    }
    let subject = reminder_subject(&thread.subject);
    let caller = follow_up_caller();
    let step = ApprovalStep {
        kind: ApprovalStepKind::Message,
        summary: format!("Email reminder to {to}: {subject}").chars().take(250).collect(),
        counterparty: Some(to.clone()),
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: Some(text.to_string()),
        details: vec![
            ApprovalDetail {
                label: "from".to_string(),
                value: mailbox.address.clone(),
            },
            ApprovalDetail {
                label: "subject".to_string(),
                value: subject.clone(),
            },
            ApprovalDetail {
                label: "thread".to_string(),
                value: "a reminder: no reply to the earlier message arrived".to_string(),
            },
        ],
        site: None,
        amount_minor: None,
        currency: None,
    };
    let (session_id, task_id) = match thread.owner.kind {
        EmailThreadOwnerKind::Session => (Some(thread.owner.id.clone()), None),
        EmailThreadOwnerKind::Task => (None, Some(thread.owner.id.clone())),
        EmailThreadOwnerKind::Agent => (None, None),
    };
    let request_id = raise_and_record(
        state,
        tenant,
        &caller,
        None,
        &mailbox,
        &to,
        Prepared { subject, step },
        RaiseParams {
            evidence: Vec::new(),
            task_id,
            session_id,
            expires_at: (chrono::Utc::now() + REMINDER_REQUEST_LIFETIME)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            reply_to: Some(ReplyTarget {
                thread_id: thread.thread_id.clone(),
                message_id: thread.last_sent_message_id.clone(),
            }),
        },
    )
    .await?;
    let status = progress(state, tenant, &caller, &request_id, true).await;
    Ok((request_id, status))
}

/// Where the reminder (or first message) decided by `request_id` is, sending
/// it first when it is a reminder that is due. A reminder is the server's own
/// message: nobody else delivers it, so it leaves when its request is decided
/// and, for a grant's cancel window, when the thread is next read.
pub(crate) async fn settle_reminder(
    state: &AppState,
    tenant: &TenantContext,
    request_id: &str,
) -> ServerResult<FirstEmailStatus> {
    let org_id = tenant.org_id().as_str().to_string();
    let outbound = read_outbound(state, &org_id, request_id).await?;
    progress(
        state,
        tenant,
        &follow_up_caller(),
        request_id,
        outbound.reply_to.is_some(),
    )
    .await
}

/// Whether `request_id` is the approval request of a reminder.
pub(crate) async fn is_reminder(state: &AppState, org_id: &str, request_id: &str) -> bool {
    let Ok(mut tx) = state.db.begin_tenant_tx(org_id).await else {
        return false;
    };
    let row = EmailOutbound::get(tx.as_mut(), org_id, request_id).await;
    let _ = tx.commit().await;
    matches!(row, Ok(Some(outbound)) if outbound.reply_to.is_some())
}

async fn read_outbound(
    state: &AppState,
    org_id: &str,
    request_id: &str,
) -> ServerResult<StoredOutbound> {
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    let row = EmailOutbound::get(tx.as_mut(), org_id, request_id).await?;
    tx.commit().await.map_err(internal)?;
    row.ok_or_else(|| ServerError::NotFound(format!("No first email for request '{request_id}'")))
}

/// Read the message and its request, send it when `send` and it is due, and
/// report where it is.
async fn progress(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    request_id: &str,
    send: bool,
) -> ServerResult<FirstEmailStatus> {
    let org_id = tenant.org_id().as_str().to_string();
    // Reading the request settles a granted step whose cancel window ran out
    // and expires one past its expiry; it also scopes an agent to its task.
    let record = load_request(state, tenant, caller, request_id).await?;
    let mut outbound = read_outbound(state, &org_id, request_id).await?;
    let document = approval_document(&record)?;
    if send && outbound.state == OutboundState::Awaiting && record.status == DbStatus::Completed {
        if let Some(decision) = &document.decision {
            if decision.outcome == ApprovalOutcome::Approved {
                outbound = send_approved(
                    state,
                    &org_id,
                    outbound,
                    decision.approved_text.as_deref().unwrap_or_default(),
                )
                .await?;
            }
        }
    }

    let approval = request_response(&record)?;
    let mailbox_address = match resolve_mailbox(state, &org_id, Some(&outbound.channel_id)).await {
        Ok(mailbox) => mailbox.address,
        // A mailbox revoked since: the message's own record is still served.
        Err(_) => String::new(),
    };
    let (state_of, reason) = classify(&record, &approval, &outbound);
    Ok(FirstEmailStatus {
        request_id: request_id.to_string(),
        state: state_of,
        from: mailbox_address,
        to: outbound.to_address.clone(),
        subject: outbound.subject.clone(),
        sent: outbound.message_id.as_ref().map(|message_id| SentEmailIds {
            message_id: message_id.clone(),
            thread_id: outbound.thread_id.clone().unwrap_or_else(|| message_id.clone()),
        }),
        reason,
        approval,
    })
}

/// The state a message is in, and the reason nothing was sent, from its
/// request and its own row.
fn classify(
    record: &LoginRequestRecord,
    approval: &ah_rest_api_contract::ApprovalRequest,
    outbound: &StoredOutbound,
) -> (FirstEmailState, Option<String>) {
    match outbound.state {
        OutboundState::Sent => return (FirstEmailState::Sent, None),
        OutboundState::Refused => return (FirstEmailState::Refused, outbound.refusal.clone()),
        OutboundState::Sending => return (FirstEmailState::Sending, None),
        OutboundState::Awaiting => {}
    }
    match record.status {
        DbStatus::Pending => (FirstEmailState::AwaitingApproval, None),
        DbStatus::Expired => (
            FirstEmailState::Expired,
            Some("the approval request expired without a decision".to_string()),
        ),
        DbStatus::Withdrawn => (
            FirstEmailState::Withdrawn,
            Some("the approval request was withdrawn or cancelled".to_string()),
        ),
        DbStatus::Completed => match approval.decision.as_ref().map(|d| d.outcome) {
            Some(ApprovalOutcome::Rejected) => (
                FirstEmailState::Rejected,
                Some(
                    approval
                        .decision
                        .as_ref()
                        .and_then(|d| d.reason.clone())
                        .unwrap_or_else(|| "rejected without a reason".to_string()),
                ),
            ),
            Some(ApprovalOutcome::Approved) => (FirstEmailState::Approved, None),
            None => (FirstEmailState::AwaitingApproval, None),
        },
    }
}

/// Send the approved message `outbound` with `text`: claim it, check the
/// recipient is still allowed, send through [`AgentThreads::send`] and record
/// the outcome. Returns the message as it is afterwards.
async fn send_approved(
    state: &AppState,
    org_id: &str,
    outbound: StoredOutbound,
    text: &str,
) -> ServerResult<StoredOutbound> {
    let request_id = outbound.request_id.clone();
    let claimed = {
        let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
        let claimed = EmailOutbound::claim(tx.as_mut(), org_id, &request_id).await?;
        tx.commit().await.map_err(internal)?;
        claimed
    };
    if !claimed {
        // Another caller is sending it, or already did.
        return read_outbound(state, org_id, &request_id).await;
    }
    let outcome = send_claimed(state, org_id, &outbound, text).await;
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    let result = match &outcome {
        Outcome::Sent {
            message_id,
            thread_id,
        } => {
            EmailOutbound::mark_sent(tx.as_mut(), org_id, &request_id, message_id, thread_id)
                .await?
        }
        Outcome::Refused(reason) => {
            EmailOutbound::mark_refused(tx.as_mut(), org_id, &request_id, reason).await?
        }
        Outcome::NotSent(_) => EmailOutbound::release(tx.as_mut(), org_id, &request_id).await?,
    };
    tx.commit().await.map_err(internal)?;
    if !result {
        warn!(
            request_id,
            "the claimed first email left `sending` by another route"
        );
    }
    match outcome {
        Outcome::NotSent(error) => Err(error),
        _ => read_outbound(state, org_id, &request_id).await,
    }
}

/// What came of the one send a claim allows.
enum Outcome {
    Sent {
        message_id: String,
        thread_id: String,
    },
    /// Never to be sent; the reason is for the agent.
    Refused(String),
    /// Certainly did not leave; the claim is given back so a later call may try.
    NotSent(ServerError),
}

async fn send_claimed(
    state: &AppState,
    org_id: &str,
    outbound: &StoredOutbound,
    text: &str,
) -> Outcome {
    if let Err(why) = validate_text(text) {
        return Outcome::Refused(format!("the approved text cannot be sent: {why}"));
    }
    // A reminder asks for an answer that has not come: once one arrived (or
    // the thread was closed) it would be sent into a conversation that moved
    // on, so it is not sent.
    if let Some(target) = &outbound.reply_to {
        let turn = async {
            let mut tx = state.db.begin_tenant_tx(org_id).await?;
            let thread = EmailThreads::get(tx.as_mut(), org_id, &target.thread_id).await?;
            tx.commit().await?;
            anyhow::Ok(thread.map(|thread| thread.turn))
        }
        .await;
        match turn {
            Ok(Some(ThreadTurn::Them)) => {}
            Ok(_) => {
                return Outcome::Refused(
                    "the thread moved on after the reminder was prepared (a reply arrived or it was closed)"
                        .to_string(),
                );
            }
            Err(error) => return Outcome::NotSent(internal(error)),
        }
    }
    let mailbox = match resolve_mailbox(state, org_id, Some(&outbound.channel_id)).await {
        Ok(mailbox) => mailbox,
        Err(error) => return Outcome::NotSent(error),
    };
    let client = match client_of(state, &mailbox.install) {
        Ok(client) => client,
        Err(error) => return Outcome::NotSent(error),
    };
    let mail = OutboundEmail {
        from: mailbox.address.clone(),
        to: vec![outbound.to_address.clone()],
        cc: Vec::new(),
        subject: outbound.subject.clone(),
        text_body: text.to_string(),
        html_body: None,
        in_reply_to: outbound.reply_to.as_ref().map(|target| target.message_id.clone()),
        references: outbound
            .reply_to
            .as_ref()
            .map(|target| vec![target.thread_id.clone()])
            .unwrap_or_default(),
    };
    let threads = AgentThreads::new(Arc::clone(&state.db));
    match threads.send(&mailbox.install, &client, &outbound.owner, mail).await {
        Ok(sent) => Outcome::Sent {
            thread_id: sent.thread_id,
            message_id: sent.message_id,
        },
        Err(error) => match error.downcast_ref::<AgentSendError>() {
            Some(AgentSendError::Suppressed { address, reason }) => Outcome::Refused(format!(
                "{address} is suppressed ({reason}): a bounce or complaint means the organization no longer writes to it"
            )),
            // Out, but not recorded in the thread table: the message is sent
            // and must not go again. A first message roots its own thread.
            Some(AgentSendError::NotRecorded { message_id, error }) => {
                warn!(message_id, %error, "a first email left but its thread could not be recorded");
                Outcome::Sent {
                    message_id: message_id.clone(),
                    thread_id: message_id.clone(),
                }
            }
            // The client refused it, or a check before the send failed: it
            // did not leave.
            Some(AgentSendError::NotSent(_)) | None => Outcome::NotSent(
                ServerError::ServiceUnavailable(format!("the email was not sent: {error}")),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_address_is_accepted_and_normalized() {
        assert_eq!(
            validate_recipient(" Sales.Desk+quote@Example.TEST "),
            Ok("sales.desk+quote@example.test".to_string())
        );
        assert_eq!(
            validate_recipient("o'brien@mail.example.test"),
            Ok("o'brien@mail.example.test".to_string())
        );
    }

    #[test]
    fn header_injection_and_other_forms_are_refused() {
        for bad in [
            "a@example.test\r\nBcc: victim@example.test",
            "a@example.test\nBcc: victim@example.test",
            "a@example.test\0",
            "a@example.test, b@example.test",
            "a@example.test;b@example.test",
            "Dealer <a@example.test>",
            "\"quoted local\"@example.test",
            "a@b@example.test",
            "no-at-sign.example.test",
            "@example.test",
            "a@",
            "a@localhost",
            "a@[192.0.2.1]",
            "a@192.0.2.1",
            "a@-bad.example.test",
            "a@bad-.example.test",
            "a@exa mple.test",
            ".a@example.test",
            "a.@example.test",
            "a..b@example.test",
            "a@example..test",
            "dealer@exämple.test",
            "",
            "   ",
        ] {
            assert!(validate_recipient(bad).is_err(), "{bad:?} must be refused");
        }
        let too_long = format!("{}@example.test", "a".repeat(65));
        assert!(validate_recipient(&too_long).is_err());
        let long_domain = format!("a@{}.test", "d".repeat(64));
        assert!(validate_recipient(&long_domain).is_err());
    }

    #[test]
    fn a_subject_is_one_bounded_line() {
        assert_eq!(
            validate_subject("  Quote request "),
            Ok("Quote request".to_string())
        );
        assert!(validate_subject("Quote\r\nBcc: victim@example.test").is_err());
        assert!(validate_subject("Quote\nrequest").is_err());
        assert!(validate_subject("   ").is_err());
        assert!(validate_subject(&"s".repeat(MAX_EMAIL_SUBJECT_CHARS + 1)).is_err());
        assert!(validate_subject(&"s".repeat(MAX_EMAIL_SUBJECT_CHARS)).is_ok());
    }

    #[test]
    fn a_text_is_bounded_and_free_of_nul() {
        assert!(validate_text("Dear seller,\r\n\tplease quote.\n").is_ok());
        assert!(validate_text("  \n ").is_err());
        assert!(validate_text("a\0b").is_err());
        assert!(validate_text("a\u{1b}[31mb").is_err());
        assert!(validate_text(&"t".repeat(MAX_EMAIL_TEXT_BYTES)).is_ok());
        assert!(validate_text(&"t".repeat(MAX_EMAIL_TEXT_BYTES + 1)).is_err());
    }
}
