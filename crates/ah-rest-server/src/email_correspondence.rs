// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked correspondence: the record of each external email thread an agent
//! conducts, its replies, and its follow-up (`specs/Communication-Channels.md`
//! EML-AREQ3; milestone AQ5 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! # The record
//!
//! A thread's record ([`ah_local_db::EmailThreads`]) is made when an agent
//! sends the first message of a thread ([`crate::email_agent_threads`]). It
//! says who the counterparty is, what was asked, when the last message went
//! out, whose turn it is ([`ThreadTurn`]) and when to follow up; a person or
//! the agent reads it through the routes of [`crate::handlers::email_threads`].
//!
//! # Replies
//!
//! A reply that passed the authentication gate of the mailbox is a row of the
//! thread, `new` until [`record_reply_summary`] stores what it says. The state
//! is the row's, so it survives a restart. [`receive_reply`] makes the row, puts
//! the thread on our turn, deletes the thread's pending follow-up task and
//! withdraws a reminder that was waiting on its approval: a reminder asks for an
//! answer that has now come.
//!
//! # Follow-ups
//!
//! A follow-up is a one-shot Scheduled Task (`specs/Scheduled-Tasks.md`, the
//! `at` trigger) whose target is the sentinel payload [`FOLLOW_UP_KIND`], which
//! [`crate::scheduled_task_system_handlers::EmailFollowUpHandler`] runs in
//! process. When it fires, [`on_follow_up_due`] checks that the thread still
//! waits on its counterparty and prepares a reminder
//! ([`crate::email_first_message::start_reminder`]): an approval request
//! (`publication.approve`) for a message in the thread, which waits on a
//! person unless a capability grant of the owning session covers it. The same
//! send path as every other message then sends it once, after the decision.

use std::sync::Arc;

use ah_bot_manager::adapters::email::mime::ParsedEmail;
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{
    Database, EmailThreadOwnerKind, EmailThreads, LoginRequestStore, NewReply, ReplyReceipt,
    ReplyRecordOutcome, ReplyState, ScheduledTasksStore, StoredReply, StoredThread, TenantContext,
    TenantId, ThreadOutcome, ThreadTurn, WakeupKind, normalize_message_id,
};
use ah_rest_api_contract::{
    ApprovalOutcome, CloseThreadRequest, EmailFollowUp, EmailReminder, EmailReplyState,
    EmailThreadList, EmailThreadOutcome, EmailThreadOwnerView, EmailThreadQuery, EmailThreadReply,
    EmailThreadTurn, EmailThreadView, FirstEmailState, FirstEmailStatus, MAX_FOLLOW_UP_DAYS,
    MAX_REPLY_SUMMARY_CHARS, MAX_THREAD_ASKED_CHARS, MAX_THREAD_LIST, MAX_THREAD_NOTE_CHARS,
    RecordReplyRequest, ScheduleFollowUpRequest, UpdateThreadRequest,
};
use chrono::{DateTime, Utc};
use tracing::warn;

use crate::email_first_message::{
    follow_up_caller, settle_reminder, start_reminder, validate_text,
};
use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{Caller, parse_id, withdraw_loaded};
use crate::state::AppState;

/// The `kind` of the sentinel payload of a follow-up's scheduled task.
pub const FOLLOW_UP_KIND: &str = "system.email_follow_up";

/// The name prefix of a follow-up's scheduled task (the task id follows, so
/// the `(org, name)` uniqueness never makes two follow-ups collide).
const FOLLOW_UP_NAME_PREFIX: &str = "email-follow-up-";

/// How many characters of a reply's text its record keeps.
const REPLY_EXCERPT_CHARS: usize = 2000;
/// The longest sender address recorded.
const MAX_SENDER_CHARS: usize = 320;
/// How many threads one list returns by default.
const DEFAULT_THREAD_LIST: i64 = 100;
/// How much of what was asked a default reminder repeats.
const DEFAULT_REMINDER_ASKED_CHARS: usize = 300;

fn internal(error: impl std::fmt::Display) -> ServerError {
    ServerError::Internal(error.to_string())
}

fn tenant_of(org_id: &str) -> anyhow::Result<TenantContext> {
    Ok(TenantContext::new(TenantId::new(org_id).map_err(
        |error| anyhow::anyhow!("invalid organization {org_id}: {error}"),
    )?))
}

fn rfc3339(instant: DateTime<Utc>) -> String {
    instant.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// A bounded block of text a caller wrote: trimmed, at most `max_chars`
/// characters, free of control characters other than line breaks and tabs
/// (a NUL would truncate it in the stores that treat it as a terminator).
/// `what` names it in the refusal. Empty text is refused unless `allow_empty`.
fn bounded_text(
    raw: &str,
    what: &str,
    max_chars: usize,
    allow_empty: bool,
) -> ServerResult<String> {
    if raw.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err(ServerError::BadRequest(format!(
            "{what} carries a control character"
        )));
    }
    let text = raw.trim();
    if text.is_empty() && !allow_empty {
        return Err(ServerError::BadRequest(format!("{what} is empty")));
    }
    if text.chars().count() > max_chars {
        return Err(ServerError::BadRequest(format!(
            "{what} is longer than {max_chars} characters"
        )));
    }
    Ok(text.to_string())
}

/// Parse a follow-up instant: RFC 3339 with an explicit offset
/// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>), so the instant never
/// depends on a time zone the caller did not state.
fn parse_instant(raw: &str) -> ServerResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .map(|instant| instant.with_timezone(&Utc))
        .map_err(|error| {
            ServerError::BadRequest(format!(
                "'at' must be an RFC 3339 instant with an explicit offset \
                 (2026-12-01T09:00:00+01:00 or ...Z): {error}"
            ))
        })
}

/// What the recorded text of `raw` keeps of a reply's body or sender: free of
/// control characters (a NUL cannot be stored everywhere) and at most `max`
/// characters.
fn clean_excerpt(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

/// Whether `caller` may read and change `thread`. A person may (the thread is
/// their organization's, and the tenant scope of every query keeps it so); an
/// agent only its own: the task or session that owns the thread, or the agent
/// itself when it is the owner. Anything else is "not found", so an agent
/// cannot tell another agent's thread from none.
async fn may_use(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread: &StoredThread,
) -> ServerResult<bool> {
    if caller.kind == ah_rest_api_contract::ApprovalActorKind::Person {
        return Ok(true);
    }
    Ok(match thread.owner.kind {
        EmailThreadOwnerKind::Task => {
            caller.task_scope.as_deref() == Some(thread.owner.id.as_str())
        }
        EmailThreadOwnerKind::Session => match &caller.task_scope {
            Some(task) => {
                crate::sdk_auth::session_belongs_to_task(state, tenant, &thread.owner.id, task)
                    .await?
            }
            None => false,
        },
        EmailThreadOwnerKind::Agent => thread.owner.id == caller.id,
    })
}

async fn read_thread(
    state: &AppState,
    org_id: &str,
    thread_id: &str,
) -> ServerResult<StoredThread> {
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    let thread = EmailThreads::get(tx.as_mut(), org_id, thread_id).await?;
    tx.commit().await.map_err(internal)?;
    thread.ok_or_else(|| ServerError::NotFound(format!("No email thread '{thread_id}'")))
}

/// The thread `thread_id` of the caller's organization, when the caller may use
/// it.
async fn load_thread(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
) -> ServerResult<StoredThread> {
    let org_id = tenant.org_id().as_str().to_string();
    let thread = read_thread(state, &org_id, &normalize_message_id(thread_id)).await?;
    if may_use(state, tenant, caller, &thread).await? {
        Ok(thread)
    } else {
        Err(ServerError::NotFound(format!(
            "No email thread '{thread_id}'"
        )))
    }
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

fn turn_view(turn: ThreadTurn) -> EmailThreadTurn {
    match turn {
        ThreadTurn::Them => EmailThreadTurn::Them,
        ThreadTurn::Us => EmailThreadTurn::Us,
        ThreadTurn::Closed => EmailThreadTurn::Closed,
    }
}

fn outcome_view(outcome: ThreadOutcome) -> EmailThreadOutcome {
    match outcome {
        ThreadOutcome::Quote => EmailThreadOutcome::Quote,
        ThreadOutcome::Order => EmailThreadOutcome::Order,
        ThreadOutcome::Refusal => EmailThreadOutcome::Refusal,
        ThreadOutcome::NoAnswer => EmailThreadOutcome::NoAnswer,
        ThreadOutcome::Other => EmailThreadOutcome::Other,
    }
}

fn outcome_of(outcome: EmailThreadOutcome) -> ThreadOutcome {
    match outcome {
        EmailThreadOutcome::Quote => ThreadOutcome::Quote,
        EmailThreadOutcome::Order => ThreadOutcome::Order,
        EmailThreadOutcome::Refusal => ThreadOutcome::Refusal,
        EmailThreadOutcome::NoAnswer => ThreadOutcome::NoAnswer,
        EmailThreadOutcome::Other => ThreadOutcome::Other,
    }
}

fn turn_of(turn: EmailThreadTurn) -> ThreadTurn {
    match turn {
        EmailThreadTurn::Them => ThreadTurn::Them,
        EmailThreadTurn::Us => ThreadTurn::Us,
        EmailThreadTurn::Closed => ThreadTurn::Closed,
    }
}

fn reply_view(reply: StoredReply) -> EmailThreadReply {
    EmailThreadReply {
        message_id: reply.message_id,
        from: reply.sender,
        received_at: reply.received_at,
        excerpt: reply.excerpt,
        state: match reply.state {
            ReplyState::New => EmailReplyState::New,
            ReplyState::Recorded => EmailReplyState::Recorded,
        },
        summary: reply.summary,
        recorded_at: reply.recorded_at,
        recorded_by: reply.recorded_by,
    }
}

/// The reminder a thread's status shows: where its request and message are.
fn reminder_view(request_id: &str, status: &FirstEmailStatus) -> EmailReminder {
    let text = status
        .approval
        .decision
        .as_ref()
        .and_then(|decision| decision.approved_text.clone())
        .or_else(|| status.approval.step.text.clone());
    EmailReminder {
        request_id: request_id.to_string(),
        state: status.state,
        text,
        reason: status.reason.clone(),
    }
}

/// The record of `thread` as the REST API serves it. `detail` adds the
/// replies. A reminder that was approved but not yet sent is sent first (it is
/// the server's own message and nobody else delivers it; reading the thread
/// settles it as reading an approval request settles a granted step).
async fn view_of(
    state: &AppState,
    tenant: &TenantContext,
    thread: StoredThread,
    detail: bool,
) -> ServerResult<EmailThreadView> {
    let org_id = tenant.org_id().as_str().to_string();
    // The reminder first: sending it changes the thread.
    let reminder = match thread.reminder_request_id.as_deref() {
        Some(request_id) => match settle_reminder(state, tenant, request_id).await {
            Ok(status) => Some(reminder_view(request_id, &status)),
            Err(error) => {
                warn!(request_id, %error, "the reminder of an email thread could not be read");
                None
            }
        },
        None => None,
    };
    let thread = if reminder.is_some() {
        read_thread(state, &org_id, &thread.thread_id).await.unwrap_or(thread)
    } else {
        thread
    };
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    let new_replies =
        EmailThreads::new_reply_count(tx.as_mut(), &org_id, &thread.thread_id).await?;
    let replies = if detail {
        EmailThreads::replies(tx.as_mut(), &org_id, &thread.thread_id).await?
    } else {
        Vec::new()
    };
    tx.commit().await.map_err(internal)?;
    let reminder_waits = reminder
        .as_ref()
        .is_some_and(|reminder| reminder.state == FirstEmailState::AwaitingApproval);
    Ok(EmailThreadView {
        needs_attention: thread.turn == ThreadTurn::Us || reminder_waits,
        id: thread.thread_id,
        channel_id: thread.channel_id,
        counterparty: thread.counterparty,
        subject: thread.subject,
        asked: thread.asked,
        owner: EmailThreadOwnerView {
            kind: thread.owner.kind.as_str().to_string(),
            id: thread.owner.id,
        },
        turn: turn_view(thread.turn),
        last_sent_at: thread.last_sent_at,
        follow_up: match (thread.follow_up_at, thread.follow_up_task_id) {
            (Some(at), Some(task_id)) => Some(EmailFollowUp {
                at,
                task_id,
                reminder_text: thread.follow_up_text,
            }),
            _ => None,
        },
        reminder,
        outcome: thread.outcome.map(outcome_view),
        outcome_note: thread.outcome_note,
        new_replies,
        replies: replies.into_iter().map(reply_view).collect(),
        created_at: thread.created_at,
        updated_at: thread.updated_at,
    })
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The caller's threads, those on our turn first. An agent sees only the
/// threads it owns.
pub async fn list_threads(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    query: &EmailThreadQuery,
) -> ServerResult<EmailThreadList> {
    let org_id = tenant.org_id().as_str().to_string();
    let limit = query.limit.unwrap_or(DEFAULT_THREAD_LIST);
    if !(1..=MAX_THREAD_LIST).contains(&limit) {
        return Err(ServerError::BadRequest(format!(
            "limit must be between 1 and {MAX_THREAD_LIST}"
        )));
    }
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    let threads = EmailThreads::list(
        tx.as_mut(),
        &org_id,
        query.turn.map(turn_of),
        MAX_THREAD_LIST,
    )
    .await?;
    tx.commit().await.map_err(internal)?;
    let mut items = Vec::new();
    for thread in threads {
        if items.len() as i64 >= limit {
            break;
        }
        if !may_use(state, tenant, caller, &thread).await? {
            continue;
        }
        let view = view_of(state, tenant, thread, false).await?;
        if query.needs_attention.is_some_and(|wanted| view.needs_attention != wanted) {
            continue;
        }
        items.push(view);
    }
    let total = i64::try_from(items.len()).unwrap_or(i64::MAX);
    Ok(EmailThreadList { items, total })
}

/// One thread with its replies.
pub async fn get_thread(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    view_of(state, tenant, thread, true).await
}

// ---------------------------------------------------------------------------
// Changing a thread
// ---------------------------------------------------------------------------

/// Set what was asked.
pub async fn update_thread(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
    body: UpdateThreadRequest,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    if let Some(asked) = body.asked {
        let asked = bounded_text(&asked, "what was asked", MAX_THREAD_ASKED_CHARS, false)?;
        let org_id = tenant.org_id().as_str().to_string();
        let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
        EmailThreads::set_asked(tx.as_mut(), &org_id, &thread.thread_id, &asked).await?;
        tx.commit().await.map_err(internal)?;
    }
    get_thread(state, tenant, caller, &thread.thread_id).await
}

/// Record what the reply `message_id` says: the reply is `recorded` from then
/// on and shown with the summary. Recording again replaces the summary.
pub async fn record_reply_summary(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
    message_id: &str,
    body: RecordReplyRequest,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    let summary = bounded_text(&body.summary, "the summary", MAX_REPLY_SUMMARY_CHARS, false)?;
    let org_id = tenant.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    let outcome = EmailThreads::record_summary(
        tx.as_mut(),
        &org_id,
        &thread.thread_id,
        &normalize_message_id(message_id),
        &summary,
        &caller.id,
    )
    .await?;
    tx.commit().await.map_err(internal)?;
    if outcome == ReplyRecordOutcome::NotFound {
        return Err(ServerError::NotFound(format!(
            "The thread has no reply '{message_id}'"
        )));
    }
    get_thread(state, tenant, caller, &thread.thread_id).await
}

/// Close the thread with its outcome. Its pending follow-up is cancelled and a
/// reminder waiting on its approval is withdrawn.
pub async fn close_thread(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
    body: CloseThreadRequest,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    let note = body
        .note
        .as_deref()
        .map(|note| bounded_text(note, "the note", MAX_THREAD_NOTE_CHARS, true))
        .transpose()?
        .filter(|note| !note.is_empty());
    let org_id = tenant.org_id().as_str().to_string();
    if let Some(task_id) = &thread.follow_up_task_id {
        delete_follow_up_task(&state.db, tenant, task_id).await.map_err(internal)?;
    }
    if let Some(request_id) = &thread.reminder_request_id {
        withdraw_pending_reminder(state, tenant, request_id, "the thread was closed").await;
    }
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    EmailThreads::close(
        tx.as_mut(),
        &org_id,
        &thread.thread_id,
        outcome_of(body.outcome),
        note.as_deref(),
    )
    .await?;
    tx.commit().await.map_err(internal)?;
    get_thread(state, tenant, caller, &thread.thread_id).await
}

// ---------------------------------------------------------------------------
// Follow-ups
// ---------------------------------------------------------------------------

/// Delete the follow-up's scheduled task `task_id` (a soft delete, the same
/// the `DELETE /api/v1/scheduled-tasks/{id}` route makes); a task that is gone
/// or already deleted is not an error, so cancelling is idempotent.
async fn delete_follow_up_task(
    db: &Arc<Database>,
    tenant: &TenantContext,
    task_id: &str,
) -> anyhow::Result<()> {
    let org_id = tenant.org_id().as_str();
    let store = ScheduledTasksStore::for_database(db.as_ref(), tenant);
    match store.get_task(org_id, task_id).await? {
        Some(task) if task.status != ScheduledTaskStatus::Disabled => {
            store.delete_task(org_id, task_id).await?;
        }
        _ => {}
    }
    Ok(())
}

/// Tell the Runner a task changed: both the DB signal other hosts read and the
/// in-process channel, as `PATCH /api/v1/scheduled-tasks/{id}` does.
async fn wake_runner(state: &AppState, tenant: &TenantContext, task_id: &str) {
    let org_id = tenant.org_id().as_str();
    let store = ScheduledTasksStore::for_database(state.db.as_ref(), tenant);
    if let Err(error) = store
        .emit_wakeup_signal(org_id, Some(task_id), WakeupKind::Patch, Utc::now())
        .await
    {
        warn!(%error, task_id, "a follow-up's wake-up signal could not be recorded");
    }
    if let Some(tx) = state.scheduled_tasks_wakeup_tx.as_ref() {
        let _ = tx.send(());
    }
}

/// The scheduled task of a follow-up of `thread` due at `at`.
fn follow_up_task(
    org_id: &str,
    thread: &StoredThread,
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ScheduledTask {
    let id = uuid::Uuid::now_v7().to_string();
    ScheduledTask {
        name: format!("{FOLLOW_UP_NAME_PREFIX}{id}"),
        id,
        org_id: org_id.to_string(),
        description: Some(format!(
            "Follow up on the email thread \"{}\" with {}",
            thread.subject, thread.counterparty
        )),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::At { at },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: serde_json::json!({
                "kind": FOLLOW_UP_KIND,
                "threadId": thread.thread_id,
            }),
        },
        // One fire, and the reminder it prepares must not be made twice.
        concurrency_policy: ConcurrencyPolicy::Forbid,
        // A host that was down at the instant sends the reminder on return.
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(5),
            max_age_days: Some(90),
        },
        next_fire_at: Some(at),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        // A reminder that could not be prepared must reach the operator.
        notify_on_failure: true,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

/// Set the thread's follow-up: a one-shot Scheduled Task due at `body.at`,
/// replacing the pending one. Only a thread waiting on its counterparty has a
/// follow-up to set. `body.reminder_text` is the reminder the agent prepared
/// for it; the server writes a short default otherwise.
pub async fn schedule_follow_up(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
    body: ScheduleFollowUpRequest,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    let org_id = tenant.org_id().as_str().to_string();
    let at = parse_instant(&body.at)?;
    let now = state.scheduled_tasks_clock.now();
    let schedule = ScheduleSpec {
        trigger: ScheduleTrigger::At { at },
        timezone: "UTC".to_string(),
        jitter_secs: 0,
        natural_language_hint: None,
    };
    ah_scheduled_tasks_parser::check_one_shot(&schedule, now)
        .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    if at > now + chrono::Duration::days(MAX_FOLLOW_UP_DAYS) {
        return Err(ServerError::BadRequest(format!(
            "a follow-up may be at most {MAX_FOLLOW_UP_DAYS} days ahead"
        )));
    }
    let reminder_text = match body.reminder_text.as_deref() {
        Some(text) => {
            validate_text(text).map_err(ServerError::BadRequest)?;
            Some(text.to_string())
        }
        None => None,
    };
    if thread.turn != ThreadTurn::Them {
        return Err(ServerError::Conflict(
            "a follow-up applies to a thread that waits on its counterparty: this one waits on us or is closed"
                .to_string(),
        ));
    }

    let task = follow_up_task(&org_id, &thread, at, now);
    ScheduledTasksStore::for_database(state.db.as_ref(), tenant)
        .create_task(&task)
        .await
        .map_err(internal)?;
    let set = async {
        let mut tx = state.db.begin_tenant_tx(&org_id).await?;
        let set = EmailThreads::set_follow_up(
            tx.as_mut(),
            &org_id,
            &thread.thread_id,
            &rfc3339(at),
            &task.id,
            reminder_text.as_deref(),
        )
        .await?;
        tx.commit().await?;
        anyhow::Ok(set)
    }
    .await;
    // The thread moved on (a reply made it ours) between the check and the
    // write, or the write failed: the task must not be left to fire.
    if !matches!(set, Ok(true)) {
        let _ = delete_follow_up_task(&state.db, tenant, &task.id).await;
        return match set {
            Ok(_) => Err(ServerError::Conflict(
                "the thread no longer waits on its counterparty".to_string(),
            )),
            Err(error) => Err(internal(error)),
        };
    }
    // The follow-up it replaces is cancelled.
    if let Some(previous) = &thread.follow_up_task_id {
        delete_follow_up_task(&state.db, tenant, previous).await.map_err(internal)?;
    }
    wake_runner(state, tenant, &task.id).await;
    get_thread(state, tenant, caller, &thread.thread_id).await
}

/// Cancel the thread's pending follow-up: its task is deleted and the thread
/// shows none.
pub async fn cancel_follow_up(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    thread_id: &str,
) -> ServerResult<EmailThreadView> {
    let thread = load_thread(state, tenant, caller, thread_id).await?;
    if let Some(task_id) = &thread.follow_up_task_id {
        delete_follow_up_task(&state.db, tenant, task_id).await.map_err(internal)?;
        let org_id = tenant.org_id().as_str().to_string();
        let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
        EmailThreads::clear_follow_up(tx.as_mut(), &org_id, &thread.thread_id, Some(task_id))
            .await?;
        tx.commit().await.map_err(internal)?;
    }
    get_thread(state, tenant, caller, &thread.thread_id).await
}

// ---------------------------------------------------------------------------
// A reply arrives
// ---------------------------------------------------------------------------

/// Withdraw the reminder request `request_id` when it still waits on a
/// decision: it asks for an answer that came, or for a thread that was closed.
/// A request already decided is left (its send is refused when the thread has
/// moved on). Best effort: a failure is logged, never fatal to the reply.
async fn withdraw_pending_reminder(
    state: &AppState,
    tenant: &TenantContext,
    request_id: &str,
    why: &str,
) {
    let withdrawn = async {
        let id = parse_id(request_id)?;
        let record = LoginRequestStore::new(state.db.as_ref(), tenant).get(id).await?;
        match record {
            Some(record) if record.is_pending() => withdraw_loaded(
                state,
                tenant,
                &follow_up_caller(),
                &record,
                Some(why.to_string()),
            )
            .await
            .map(|_| ()),
            _ => Ok(()),
        }
    }
    .await;
    if let Err(error) = withdrawn {
        warn!(request_id, %error, "a stale email reminder could not be withdrawn");
    }
}

/// A reply reached the thread `thread_id` (EML-AREQ3): record it as `new`,
/// put the thread on our turn, delete the thread's pending follow-up task and
/// withdraw a reminder that waits on its approval. Idempotent per reply: the
/// same message again changes nothing.
///
/// The follow-up task is deleted first and the reply recorded last, so a
/// failure in between is repeated by the redelivery of the message; the
/// scheduled task's own fire re-checks the thread (see [`on_follow_up_due`]),
/// so even a task that outlived a lost deletion sends nothing once a reply is
/// recorded.
pub(crate) async fn receive_reply(
    db: &Arc<Database>,
    state: Option<&AppState>,
    org_id: &str,
    thread_id: &str,
    reply: &ParsedEmail,
) -> anyhow::Result<ReplyReceipt> {
    let message_id = normalize_message_id(&reply.message_id);
    if message_id.is_empty() {
        warn!(
            thread_id,
            "a reply with no Message-ID cannot be recorded on its thread"
        );
        return Ok(ReplyReceipt::NoThread);
    }
    let tenant = tenant_of(org_id)?;
    let sender = clean_excerpt(&reply.from, MAX_SENDER_CHARS);
    let excerpt = clean_excerpt(&reply.text_body, REPLY_EXCERPT_CHARS);

    let mut tx = db.begin_tenant_tx(org_id).await?;
    let thread = EmailThreads::get(tx.as_mut(), org_id, thread_id).await?;
    let known = match &thread {
        Some(_) => EmailThreads::has_reply(tx.as_mut(), org_id, thread_id, &message_id).await?,
        None => false,
    };
    tx.commit().await?;
    let Some(thread) = thread else {
        return Ok(ReplyReceipt::NoThread);
    };
    if known {
        return Ok(ReplyReceipt::Duplicate);
    }

    if let Some(task_id) = &thread.follow_up_task_id {
        delete_follow_up_task(db, &tenant, task_id).await?;
    }
    if let (Some(state), Some(request_id)) = (state, &thread.reminder_request_id) {
        withdraw_pending_reminder(state, &tenant, request_id, "a reply arrived").await;
    }
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let receipt = EmailThreads::receive_reply(
        tx.as_mut(),
        org_id,
        thread_id,
        &NewReply {
            message_id: &message_id,
            sender: &sender,
            excerpt: &excerpt,
        },
    )
    .await?;
    tx.commit().await?;
    if receipt == ReplyReceipt::Capped {
        warn!(
            thread_id,
            "the thread holds its limit of replies; this one is not recorded"
        );
    }
    Ok(receipt)
}

// ---------------------------------------------------------------------------
// The follow-up passes
// ---------------------------------------------------------------------------

/// What a follow-up that fired came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpOutcome {
    /// A reminder was prepared: its approval request, and where its message is.
    Prepared {
        /// The reminder's approval request.
        request_id: String,
        /// Where the message is (waiting on the approval, or sent).
        state: FirstEmailState,
    },
    /// Nothing was prepared; the reason says why (a reply arrived, the thread
    /// closed, or the follow-up was replaced).
    Skipped(&'static str),
}

/// The reminder text when the agent prepared none: it repeats what was asked
/// and asks where it stands. The words are the server's; the approver reads
/// them before they go out.
fn default_reminder_text(thread: &StoredThread) -> String {
    let asked = clean_excerpt(&thread.asked, DEFAULT_REMINDER_ASKED_CHARS)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let about = if asked.is_empty() || asked == thread.subject {
        format!("my earlier message \"{}\"", thread.subject)
    } else {
        format!("my earlier message \"{}\" ({asked})", thread.subject)
    };
    format!(
        "Hello,\n\nI am following up on {about}. Could you let me know where this stands?\n\nThank you."
    )
}

/// The follow-up task `task` of thread `thread_id` fired: when the thread still
/// waits on its counterparty, prepare the reminder under the approval rules.
///
/// Everything is re-read here, so a task that outlived its cancellation (a
/// reply, a closed thread, a replaced follow-up) prepares nothing: the thread
/// must still name this task as its follow-up and still be on their turn.
pub async fn on_follow_up_due(
    state: &AppState,
    task: &ScheduledTask,
    thread_id: &str,
) -> ServerResult<FollowUpOutcome> {
    let tenant = tenant_of(&task.org_id).map_err(internal)?;
    let org_id = task.org_id.as_str();
    let thread = match read_thread(state, org_id, thread_id).await {
        Ok(thread) => thread,
        Err(ServerError::NotFound(_)) => return Ok(FollowUpOutcome::Skipped("the thread is gone")),
        Err(error) => return Err(error),
    };
    if thread.follow_up_task_id.as_deref() != Some(task.id.as_str()) {
        return Ok(FollowUpOutcome::Skipped(
            "the follow-up was cancelled or replaced",
        ));
    }
    let clear = || async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        EmailThreads::clear_follow_up(tx.as_mut(), org_id, thread_id, Some(&task.id)).await?;
        tx.commit().await?;
        anyhow::Ok(())
    };
    if thread.turn != ThreadTurn::Them {
        clear().await.map_err(internal)?;
        return Ok(FollowUpOutcome::Skipped(
            "a reply arrived or the thread was closed",
        ));
    }
    let text = thread.follow_up_text.clone().unwrap_or_else(|| default_reminder_text(&thread));
    let started = start_reminder(state, &tenant, &thread, &text).await;
    // The follow-up is spent whatever came of it: the fire is the one chance.
    clear().await.map_err(internal)?;
    let (request_id, status) = started?;
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    EmailThreads::set_reminder(tx.as_mut(), org_id, thread_id, &request_id).await?;
    tx.commit().await.map_err(internal)?;
    let status = status?;
    Ok(FollowUpOutcome::Prepared {
        request_id,
        state: status.state,
    })
}

// ---------------------------------------------------------------------------
// A reminder is decided
// ---------------------------------------------------------------------------

/// A reminder's approval request was decided: send it when approved (the
/// server's own message; no agent delivers it) and return what the owning
/// session is told in place of the generic "you may take this step", which
/// would make it send the reminder a second time. `None` when `request` is not
/// a reminder.
pub(crate) async fn reminder_decided(
    state: &AppState,
    tenant: &TenantContext,
    request: &ah_local_db::LoginRequestRecord,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
) -> Option<String> {
    let org_id = tenant.org_id().as_str();
    let request_id = request.id.0.to_string();
    if !crate::email_first_message::is_reminder(state, org_id, &request_id).await {
        return None;
    }
    Some(match outcome {
        ApprovalOutcome::Approved => match settle_reminder(state, tenant, &request_id).await {
            Ok(status) if status.state == FirstEmailState::Sent => format!(
                "The reminder to {} on the email thread \"{}\" was approved and Agent Harbor sent it. Do not send it again.",
                status.to, status.subject
            ),
            Ok(status) => format!(
                "The reminder to {} on the email thread \"{}\" was approved; Agent Harbor sends it itself (now: {:?}). Do not send it yourself.",
                status.to, status.subject, status.state
            ),
            Err(error) => {
                warn!(request_id, %error, "an approved reminder could not be sent; it is retried when its thread is read");
                "The reminder was approved; Agent Harbor sends it itself. Do not send it yourself."
                    .to_string()
            }
        },
        ApprovalOutcome::Rejected => format!(
            "The reminder on the email thread was rejected: {}. Nothing was sent; the thread still waits on the counterparty.",
            reason.unwrap_or("no reason given")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_up_instants_need_an_explicit_offset() {
        assert!(parse_instant("2026-12-01T09:00:00+01:00").is_ok());
        assert_eq!(
            parse_instant("2026-12-01T09:00:00+01:00").unwrap(),
            parse_instant("2026-12-01T08:00:00Z").unwrap()
        );
        for bad in [
            "2026-12-01T09:00:00",
            "2026-12-01",
            "tomorrow",
            "",
            "1764579600",
        ] {
            assert!(parse_instant(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn bounded_text_is_bounded_and_free_of_control_characters() {
        assert_eq!(bounded_text("  ok  ", "x", 10, false).unwrap(), "ok");
        assert!(bounded_text("   ", "x", 10, false).is_err());
        assert_eq!(bounded_text("   ", "x", 10, true).unwrap(), "");
        assert!(bounded_text("a\0b", "x", 10, false).is_err());
        assert!(bounded_text("a\u{1b}[31m", "x", 10, false).is_err());
        assert!(bounded_text("a\nb\tc", "x", 10, false).is_ok());
        assert!(bounded_text(&"é".repeat(11), "x", 10, false).is_err());
        assert!(bounded_text(&"é".repeat(10), "x", 10, false).is_ok());
    }

    #[test]
    fn a_recorded_excerpt_drops_control_characters_and_is_bounded() {
        assert_eq!(clean_excerpt("a\0b\u{7}c\nd", 10), "abc\nd");
        assert_eq!(clean_excerpt(&"x".repeat(50), 5), "xxxxx");
    }
}
