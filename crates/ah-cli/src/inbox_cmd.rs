// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah inbox` (`specs/CLI/inbox.md`): the server's ordered inbox for scripts,
//! terminals and managers. Every command reads the order the server's
//! next-item selector computes (`GET /api/v1/inbox`); none computes its own.
//!
//! Implemented: `ah inbox list`, `answer` and `approve` (FM-REQ54; the latter
//! two are thin clients of the session question-answer and permission routes,
//! see [`plan_answer`] and [`plan_approve`]). `watch`, `next` and `prev` need the inbox
//! stream and the server cursors (Fleet-and-Campaign-Manager FM9,
//! Front-End-Surfaces FES-M13).
//!
//! The person's inbox also holds the browser handoffs waiting for them
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person"). Those are Notification Routing requests addressed to the
//! `operator` role, not session items, so the selector does not order them:
//! `ah inbox list` reads them as the WebUI's inbox does (`GET
//! /api/v1/notifications?recipient_role=operator&open=true&kind=…`) and lists
//! them after the selector's items.

use ah_rest_api_contract::{InboxItem, InboxItemKind, InboxResponse};
use anyhow::Result;
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

#[derive(Subcommand, Clone)]
pub enum InboxCommands {
    /// The inbox in selector order: one row per item with its position,
    /// kind, session, priority, boost and its one-line explanation
    List(InboxListArgs),
    /// Answer the question behind an inbox item (a blocked question or an
    /// async feedback request): `POST /api/v1/sessions/{id}/feedback/{request}/respond`
    Answer(InboxAnswerArgs),
    /// Allow the permission gate behind an inbox item
    /// (`POST /api/v1/sessions/{id}/feedback/{request}/respond`, `confirm`). An approval
    /// request (AREQ) is the operator's and is refused
    Approve(InboxApproveArgs),
    /// Change the tags of the feedback request behind an inbox item
    /// (`PATCH /api/v1/sessions/{id}/feedback/{request}/tags`), and print the
    /// tags it carries after the change
    Tag(InboxTagArgs),
    /// The email threads agents conduct (EML-AREQ3): whose turn, new replies,
    /// follow-ups; record a reply, set a follow-up or close a thread
    Threads {
        #[command(flatten)]
        rest: RestTargetArgs,
        #[command(subcommand)]
        command: crate::email_threads_cmd::ThreadsCommand,
    },
}

#[derive(Args, Clone)]
pub struct InboxAnswerArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The inbox item's id (the `id` of `ah inbox list --json`)
    #[arg(value_name = "ITEM_ID")]
    pub item_id: String,
    /// The answer
    #[arg(value_name = "TEXT")]
    pub text: String,
}

#[derive(Args, Clone)]
pub struct InboxTagArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The inbox item's id (the `id` of `ah inbox list --json`)
    #[arg(value_name = "ITEM_ID")]
    pub item_id: String,
    #[command(flatten)]
    pub tags: crate::feedback_cmd::TagChangeArgs,
}

#[derive(Args, Clone)]
pub struct InboxApproveArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The inbox item's id (the `id` of `ah inbox list --json`)
    #[arg(value_name = "ITEM_ID")]
    pub item_id: String,
}

/// What `answer` or `approve` sends: the route and its JSON body.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxAct {
    pub path: String,
    pub body: serde_json::Value,
    /// The item's session, for the confirmation line.
    pub session_id: String,
}

fn find_item<'a>(items: &'a [InboxItem], item_id: &str) -> Result<&'a InboxItem> {
    items
        .iter()
        .find(|item| item.id == item_id)
        .ok_or_else(|| anyhow::anyhow!("no inbox item {item_id} is waiting (see `ah inbox list`)"))
}

fn kind_name(kind: InboxItemKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{kind:?}"))
}

/// The session an item acts on, or the reason the command cannot act: an
/// item no session raised (an `unreviewed_note`) is answered nowhere here.
fn item_session<'a>(item: &'a InboxItem, what: &str) -> Result<&'a str> {
    item.session.as_ref().map(|session| session.id.as_str()).ok_or_else(|| {
        anyhow::anyhow!(
            "inbox item {} belongs to no session, so there is nothing for `ah inbox {what}` to resolve",
            item.id
        )
    })
}

fn act_path(session: &str, request: &str, tail: &str) -> String {
    format!(
        "/api/v1/sessions/{}/{tail}/{}",
        urlencoding::encode(session),
        urlencoding::encode(request)
    )
}

/// The request an item parked under, or the reason the command cannot act.
fn item_request<'a>(item: &'a InboxItem, what: &str) -> Result<&'a str> {
    item.request_id.as_deref().filter(|request| !request.is_empty()).ok_or_else(|| {
        anyhow::anyhow!(
            "inbox item {} names no request, so there is nothing for `ah inbox {what}` to resolve; answer it from the session or the WebUI",
            item.id
        )
    })
}

/// `ah inbox answer`: the route and body that answer `item_id`'s question.
/// Only a blocked question or an async feedback request has one.
pub fn plan_answer(items: &[InboxItem], item_id: &str, text: &str) -> Result<InboxAct> {
    let item = find_item(items, item_id)?;
    if !matches!(
        item.kind,
        InboxItemKind::BlockedQuestion | InboxItemKind::AsyncFeedback
    ) {
        anyhow::bail!(
            "inbox item {item_id} is a {}, not a question: `ah inbox answer` answers a blocked_question or async_feedback item",
            kind_name(item.kind)
        );
    }
    let request = item_request(item, "answer")?;
    let session = item_session(item, "answer")?;
    Ok(InboxAct {
        path: act_path(session, request, "feedback") + "/respond",
        body: serde_json::json!({ "response": { "text": text } }),
        session_id: session.to_string(),
    })
}

/// `ah inbox tag`: the route that changes the tags of the feedback request
/// behind `item_id` (`specs/Agent-Feedback.md` § Tags): on its session, or on
/// its task for an item no session raised. Only an `async_feedback` item, or a
/// `blocked_question` parked under a request id, has one; the body is the
/// caller's change.
pub fn plan_tag(
    items: &[InboxItem],
    item_id: &str,
    change: &ah_rest_api_contract::FeedbackTagsChange,
) -> Result<InboxAct> {
    let item = find_item(items, item_id)?;
    if !matches!(
        item.kind,
        InboxItemKind::BlockedQuestion | InboxItemKind::AsyncFeedback
    ) {
        anyhow::bail!(
            "inbox item {item_id} is a {}, not a question: `ah inbox tag` tags the feedback request behind a blocked_question or async_feedback item",
            kind_name(item.kind)
        );
    }
    let request = item_request(item, "tag")?;
    let (path, owner) = match (&item.session, &item.task_id) {
        (Some(session), _) => (
            act_path(&session.id, request, "feedback") + "/tags",
            session.id.clone(),
        ),
        (None, Some(task)) => (
            format!(
                "/api/v1/tasks/{}/feedback/{}/tags",
                urlencoding::encode(task),
                urlencoding::encode(request)
            ),
            task.clone(),
        ),
        (None, None) => anyhow::bail!(
            "inbox item {item_id} belongs to no session and no task, so there is nothing for `ah inbox tag` to resolve"
        ),
    };
    Ok(InboxAct {
        path,
        body: serde_json::to_value(change)?,
        session_id: owner,
    })
}

/// `ah inbox approve`: the route and body that allow `item_id`'s permission
/// gate (a held agent question whose options are permission kinds). An
/// approval request, a budget approval, a security approval (a sudo or egress
/// gate, decided through its own route), an AREQ approval and an interactive
/// command are a person's decisions and are refused here, before anything is
/// sent.
pub fn plan_approve(items: &[InboxItem], item_id: &str) -> Result<InboxAct> {
    let item = find_item(items, item_id)?;
    match item.kind {
        InboxItemKind::PermissionGate => {}
        InboxItemKind::SecurityApproval => anyhow::bail!(
            "inbox item {item_id} is a security_approval (a sudo or egress gate): decide it through \
             the gate's route, POST /api/v1/sessions/{{id}}/sudo-approvals/{{requestId}}/decision \
             or …/domain-approvals/{{requestId}}/decision, or on the session's page"
        ),
        InboxItemKind::CallVerdict => anyhow::bail!(
            "inbox item {item_id} is a call_verdict: the user confirms, edits or discards it, \
             POST /api/v1/voice/calls/{{callId}}/verdicts/{{n}}, or in the call's panel"
        ),
        // A connected server's note opens on its own hub, under the item's
        // `serverOrigin` (specs/Inbox-Prioritization.md § "A fleet's inbox
        // through the local daemon", "Acting on an item").
        InboxItemKind::UnreviewedNote => anyhow::bail!(
            "inbox item {item_id} is an unreviewed_note: the user reviews it on the WebUI's Notes \
             page, {}/notes?note={}",
            item.server_origin.as_deref().unwrap_or_default(),
            item.note.as_ref().map_or("<id>", |note| note.id.as_str())
        ),
        InboxItemKind::ApprovalRequest
        | InboxItemKind::BudgetApprovalRequired
        | InboxItemKind::AreqApproval => anyhow::bail!(
            "inbox item {item_id} is a {} (an approval request): the operator decides those, `ah inbox approve` only allows a session's permission gate",
            kind_name(item.kind)
        ),
        other => anyhow::bail!(
            "inbox item {item_id} is a {}, not a permission_gate: `ah inbox approve` only allows a session's permission gate",
            kind_name(other)
        ),
    }
    let request = item_request(item, "approve")?;
    let session = item_session(item, "approve")?;
    Ok(InboxAct {
        // The question-answer route, not `/permissions/{req}`: that route only
        // logs the decision and releases nothing. A gate is released by the
        // answer, and `confirm` selects its `allow_once` option.
        path: act_path(session, request, "feedback") + "/respond",
        body: serde_json::json!({ "response": { "confirm": true } }),
        session_id: session.to_string(),
    })
}

/// Post `act` and report it. A `200 { accepted: false, message }` (the
/// question-answer route's refusal that is not the caller's fault) fails the
/// command with the server's message.
async fn perform(
    target: &crate::rest_cli::RestTarget,
    act: InboxAct,
    done: &str,
    json: bool,
) -> Result<()> {
    let answer: serde_json::Value = target.post_json(&act.path, &act.body).await?;
    if answer.get("accepted").and_then(serde_json::Value::as_bool) == Some(false) {
        let message = answer
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the server did not accept it");
        anyhow::bail!("{message}");
    }
    if json {
        print_json(&answer)
    } else {
        write_stdout_line(format!("{done} (session {})", act.session_id))
    }
}

#[derive(Args, Clone)]
pub struct InboxListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Only items of sessions in that lifecycle status (`running`, `paused`, ...)
    #[arg(long, value_name = "STATUS")]
    pub status: Option<String>,
    /// Only items of this kind (repeatable): blocked_question, ended_turn,
    /// permission_gate, login_request, approval_request, async_feedback,
    /// budget_approval_required, security_approval, areq_approval,
    /// interactive_command, browser_handoff
    #[arg(long, value_name = "KIND", value_parser = parse_kind)]
    pub kind: Vec<ListKind>,
    /// Only the questions a running agent is blocked on now (`blockingLive`):
    /// answering one unblocks the agent. They lead the inbox's order; a
    /// question parked by an agent that has exited is left out.
    #[arg(long)]
    pub live_blocking: bool,
    /// Only the items matching this search: tag names, session names and
    /// ids, `tag:<name>`, `session:<name>` (every term must match)
    #[arg(long, value_name = "QUERY")]
    pub search: Option<String>,
    /// Only the items carrying this tag (adds the term `tag:<TAG>`)
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,
    /// Only the items of sessions matching this name or id (adds the term
    /// `session:<QUERY>`)
    #[arg(long, value_name = "QUERY")]
    pub session: Option<String>,
}

/// The kind name of a browser handoff in `ah inbox list` (`--kind`, and the
/// `kind` of its JSON object).
pub const BROWSER_HANDOFF_KIND: &str = "browser_handoff";

/// A `--kind` of `ah inbox list`: one of the selector's item kinds, or a
/// browser handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Item(InboxItemKind),
    BrowserHandoff,
}

fn parse_kind(value: &str) -> Result<ListKind, String> {
    if value == BROWSER_HANDOFF_KIND {
        return Ok(ListKind::BrowserHandoff);
    }
    serde_json::from_value(serde_json::Value::String(value.to_string()))
        .map(ListKind::Item)
        .map_err(|_| {
            format!(
                "unknown inbox item kind {value:?}: expected blocked_question, ended_turn, \
                 permission_gate, login_request, approval_request, async_feedback, \
                 budget_approval_required, security_approval, areq_approval, \
                 interactive_command or browser_handoff"
            )
        })
}

impl InboxListArgs {
    /// The search `--search`, `--tag` and `--session` make together (empty
    /// when none is given).
    pub fn search(&self) -> ah_rest_api_contract::InboxSearch {
        ah_rest_api_contract::InboxSearch::from_params(
            self.search.as_deref(),
            self.tag.as_deref(),
            self.session.as_deref(),
        )
    }

    /// Whether the selection keeps browser handoffs: no `--kind`, or one
    /// naming them, and no `--status` (a handoff is not a session item, so a
    /// session status selects none).
    fn wants_handoffs(&self) -> bool {
        // A search names tags and sessions; a handoff has neither, so a
        // search lists none.
        !self.live_blocking
            && self.status.is_none()
            && self.search().is_empty()
            && (self.kind.is_empty() || self.kind.contains(&ListKind::BrowserHandoff))
    }
}

/// Run `ah inbox <subcommand>`.
pub async fn handle_inbox_command(
    command: InboxCommands,
    config: &Config,
    json: bool,
) -> Result<()> {
    match command {
        InboxCommands::Threads { rest, command } => {
            let target = rest.client_or_observe_local_daemon(config).await?;
            crate::email_threads_cmd::run(
                command,
                crate::email_threads_cmd::Transport::Rest(&target),
                json,
            )
            .await
        }
        InboxCommands::Answer(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let inbox = target.rest_client().get_inbox().await?;
            let act = plan_answer(&inbox.items, &args.item_id, &args.text)?;
            perform(&target, act, &format!("Answered {}", args.item_id), json).await
        }
        InboxCommands::Approve(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let inbox = target.rest_client().get_inbox().await?;
            let act = plan_approve(&inbox.items, &args.item_id)?;
            perform(&target, act, &format!("Approved {}", args.item_id), json).await
        }
        InboxCommands::Tag(args) => {
            // Refused before any connection: a call that changes nothing.
            let change = args.tags.change()?;
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let inbox = target.rest_client().get_inbox().await?;
            let act = plan_tag(&inbox.items, &args.item_id, &change)?;
            let answer: serde_json::Value = target.patch_json(&act.path, &act.body).await?;
            if json {
                print_json(&answer)
            } else {
                write_stdout_line(crate::feedback_cmd::render_tags_line(&answer))
            }
        }
        InboxCommands::List(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            // A cold hub reads every session's history before it answers
            // (minutes, issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org):
            // say so on stderr, so a slow read does not look like a hang or
            // an empty inbox, and stdout keeps only the list (or the JSON).
            let inbox = with_progress(
                target.rest_client().get_inbox_matching(
                    args.search.as_deref(),
                    args.tag.as_deref(),
                    args.session.as_deref(),
                ),
                SLOW_READ_AFTER,
                SLOW_READ_EVERY,
                |elapsed| {
                    let _ = crate::rest_cli::write_stderr_line(still_loading_line(elapsed));
                },
            )
            .await?;
            let inbox = filter(inbox, &args)?;
            let handoffs = if args.wants_handoffs() {
                open_handoffs(target.rest_client()).await?
            } else {
                Vec::new()
            };
            if json {
                // A JSON array of the items, each the object `ah inbox watch`
                // events carry, then one `browser_handoff` object per open
                // handoff.
                let mut rows: Vec<serde_json::Value> =
                    inbox.items.iter().map(serde_json::to_value).collect::<Result<_, _>>()?;
                rows.extend(handoffs.iter().map(HandoffItem::to_json));
                print_json(&rows)
            } else {
                for line in list_lines(&inbox.items) {
                    write_stdout_line(line)?;
                }
                for line in handoff_lines(&handoffs, chrono::Utc::now()) {
                    write_stdout_line(line)?;
                }
                if inbox.items.is_empty() && handoffs.is_empty() {
                    crate::rest_cli::write_stderr_line("Nothing waits for you.")?;
                }
                Ok(())
            }
        }
    }
}

/// How long a read of the inbox runs before `ah inbox list` says it is still
/// loading.
const SLOW_READ_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// How often it says so again while the read runs.
const SLOW_READ_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// The stderr line of a read still running after `elapsed`.
fn still_loading_line(elapsed: std::time::Duration) -> String {
    format!(
        "still loading the inbox ({} s); a server that restarted reads every session's history first",
        elapsed.as_secs()
    )
}

/// Await `read`, calling `report` with the time spent once it has run for
/// `after`, and again every `every` until it finishes. The read's own result
/// is returned unchanged.
async fn with_progress<T>(
    read: impl std::future::Future<Output = T>,
    after: std::time::Duration,
    every: std::time::Duration,
    mut report: impl FnMut(std::time::Duration),
) -> T {
    let started = tokio::time::Instant::now();
    tokio::pin!(read);
    let mut next = started + after;
    loop {
        tokio::select! {
            result = &mut read => return result,
            () = tokio::time::sleep_until(next) => {
                report(started.elapsed());
                next += every;
            }
        }
    }
}

/// Keep the items `args` selects, in the server's order and with its
/// positions (a filtered list still says where each item stands overall).
fn filter(mut inbox: InboxResponse, args: &InboxListArgs) -> Result<InboxResponse> {
    if let Some(status) = &args.status {
        let wanted: ah_rest_api_contract::SessionStatus =
            serde_json::from_value(serde_json::Value::String(status.clone()))
                .map_err(|_| anyhow::anyhow!("unknown session status {status:?}"))?;
        // A status is a session's: an item no session raised has none.
        inbox
            .items
            .retain(|item| item.session.as_ref().is_some_and(|session| session.status == wanted));
    }
    if !args.kind.is_empty() {
        inbox.items.retain(|item| args.kind.contains(&ListKind::Item(item.kind)));
    }
    if args.live_blocking {
        inbox.items.retain(|item| item.blocking_live);
    }
    // Applied again to what the server sent: a server that predates the
    // search ignores `q` and sends everything.
    args.search().retain(&mut inbox.items);
    Ok(inbox)
}

/// The page of open handoffs one listing reads. The server selects the open
/// handoff kinds before its row limit, so only that many open handoffs at
/// once could hide one (each session raises at most
/// `ah_notification_routing::session_handoff::MAX_OPEN_HANDOFFS_PER_SESSION`).
const HANDOFF_LIST_LIMIT: u32 = 500;

/// One browser handoff waiting for the person, as `ah inbox list` shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffItem {
    /// The notification's id: what the person answers in the WebUI.
    pub id: String,
    pub title: String,
    /// `AutomationCaptcha`, `AutomationTwoFactor`, … (the notification kind).
    pub notification_kind: String,
    pub site: Option<String>,
    pub profile: Option<String>,
    /// The agent session the handoff was raised for, if any.
    pub session_id: Option<String>,
    pub raised_at: Option<chrono::DateTime<chrono::Utc>>,
    pub taken_over_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl HandoffItem {
    /// The handoff `row` (a `GET /api/v1/notifications` row) is, when it is
    /// one the person still has to answer: person-answered, of a handoff
    /// kind, and open. The same test as the WebUI's `isBrowserHandoff`.
    pub fn from_notification(row: &serde_json::Value) -> Option<Self> {
        let extras = &row["payload"]["extras"];
        let kind = row["kind"].as_str()?;
        let is_handoff_kind = handoff_kind_names().iter().any(|handoff| handoff == kind);
        let open = row["state"]
            .as_str()
            .and_then(ah_notification_routing::NotificationState::from_str_db)
            .is_some_and(|state| !state.is_terminal());
        if extras["answer_by"].as_str() != Some("person") || !is_handoff_kind || !open {
            return None;
        }
        let handoff = &extras[ah_notification_routing::session_handoff::HANDOFF_EXTRAS_KEY];
        let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
        let time = |value: &serde_json::Value| {
            value
                .as_str()
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .map(|at| at.with_timezone(&chrono::Utc))
        };
        Some(Self {
            id: text(&row["id"])?,
            title: text(&row["payload"]["title"]).unwrap_or_default(),
            notification_kind: kind.to_string(),
            site: text(&handoff["site"]).filter(|site| !site.is_empty()),
            profile: text(&handoff["profile"]).filter(|profile| !profile.is_empty()),
            session_id: text(
                &extras[ah_notification_routing::session_handoff::RAISED_BY_SESSION_EXTRAS_KEY],
            )
            .or_else(|| text(&handoff["agent_session_id"])),
            raised_at: time(&handoff["challenge_raised_at"]).or_else(|| time(&row["created_at"])),
            taken_over_at: time(&handoff["taken_over_at"]),
            expires_at: time(&row["expires_at"]),
        })
    }

    /// The `browser_handoff` object of `ah inbox list --json`. It never
    /// carries the remote view's URL (the handoff's secret): the person opens
    /// the page through the signed-in WebUI.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": BROWSER_HANDOFF_KIND,
            "id": self.id,
            "title": self.title,
            "notificationKind": self.notification_kind,
            "site": self.site,
            "profile": self.profile,
            "session": self.session_id.as_ref().map(|id| serde_json::json!({ "id": id })),
            "enteredAt": self.raised_at,
            "takenOverAt": self.taken_over_at,
            "expiresAt": self.expires_at,
        })
    }
}

/// The wire names of the notification kinds a browser handoff is published
/// as (`AutomationCaptcha`, …), as `GET /api/v1/notifications` writes them.
fn handoff_kind_names() -> Vec<String> {
    ah_notification_routing::session_handoff::HANDOFF_KINDS
        .iter()
        .filter_map(|kind| serde_json::to_value(kind).ok()?.as_str().map(str::to_string))
        .collect()
}

/// The open browser handoffs of the target's Notification Routing store,
/// newest first. A server without the store (`404`/`503`) has none; any other
/// failure is said on stderr and lists none, so the selector's items still
/// print.
async fn open_handoffs(client: &ah_rest_client::RestClient) -> Result<Vec<HandoffItem>> {
    let kinds = handoff_kind_names();
    let path = format!(
        "/api/v1/notifications?recipient_role={}&open=true&kind={}&limit={HANDOFF_LIST_LIMIT}",
        ah_notification_routing::session_handoff::HANDOFF_RECIPIENT_ROLE,
        kinds.join(","),
    );
    match client.get_json::<Vec<serde_json::Value>>(&path).await {
        Ok(rows) => Ok(rows.iter().filter_map(HandoffItem::from_notification).collect()),
        Err(ah_rest_client::RestClientError::ServerError { status, .. })
            if matches!(status.as_u16(), 404 | 503) =>
        {
            tracing::debug!(%status, "the server has no notification store; no handoffs to list");
            Ok(Vec::new())
        }
        // The selector's items are still worth listing: say what is missing
        // rather than fail the whole listing.
        Err(error) => {
            crate::rest_cli::write_stderr_line(format!(
                "Could not list the browser handoffs waiting for you: {error}"
            ))?;
            Ok(Vec::new())
        }
    }
}

/// The human-readable rows of the open handoffs, after the selector's items:
/// `h<n>. handoff  title · site (profile)  id  waiting …, taken over …`.
pub fn handoff_lines(handoffs: &[HandoffItem], now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    handoffs
        .iter()
        .enumerate()
        .map(|(index, handoff)| {
            let mut label = handoff.title.clone();
            match (&handoff.site, &handoff.profile) {
                (Some(site), Some(profile)) => label.push_str(&format!(" · {site} ({profile})")),
                (Some(site), None) => label.push_str(&format!(" · {site}")),
                (None, Some(profile)) => label.push_str(&format!(" · ({profile})")),
                (None, None) => {}
            }
            let mut explanation = match handoff.raised_at {
                Some(raised) => format!("waiting {}", span(now - raised)),
                None => "waiting".to_string(),
            };
            if let (Some(raised), Some(taken)) = (handoff.raised_at, handoff.taken_over_at) {
                explanation.push_str(&format!(", taken over after {}", span(taken - raised)));
            }
            explanation.push_str(" · answer in the WebUI");
            format!(
                "h{}. {:<16} {}  {}  {}",
                index + 1,
                "handoff",
                label,
                handoff.id,
                explanation
            )
        })
        .collect()
}

/// `delta` as the inbox's explanations write a wait ("3 minutes").
fn span(delta: chrono::TimeDelta) -> String {
    let secs = delta.num_seconds().max(0);
    let (value, unit) = match secs {
        0..60 => (secs, "second"),
        60..3_600 => (secs / 60, "minute"),
        3_600..86_400 => (secs / 3_600, "hour"),
        _ => (secs / 86_400, "day"),
    };
    format!("{value} {unit}{}", if value == 1 { "" } else { "s" })
}

/// The human-readable rows: `position. [kind] label · priority · explanation`,
/// then the item's question, if any, on its own indented line.
pub fn list_lines(items: &[InboxItem]) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        // A session's item is labelled by its session; an item no session
        // raised by its id, its explanation naming it ("Note · …"). An item a
        // daemon relays from a connected server names the server.
        let (label, id) = match &item.session {
            Some(session) => (session.label(), session.id.as_str()),
            None => (item.id.clone(), "-"),
        };
        let label = match &item.server {
            Some(server) => format!("{label} [{server}]"),
            None => label,
        };
        // Its tags end the row (`#bios #release-gate`), when it has any, a
        // character a tag may not hold escaped rather than sent to the
        // terminal.
        let tags: String = item
            .tags
            .iter()
            .map(|tag| format!("  #{}", ah_rest_api_contract::escape_tag_for_display(tag)))
            .collect();
        lines.push(format!(
            "{:>2}. {:<16} {}  {}  {}{tags}",
            item.position,
            kind_label(item.kind),
            label,
            id,
            item.explanation
        ));
        if let Some(question) = &item.question {
            let first = question.lines().next().unwrap_or_default();
            lines.push(format!("    ? {first}"));
        }
        // The agent's own choices, with the ids an answer may name.
        if let Some(payload) = item.question_payload.as_ref().filter(|p| !p.options.is_empty()) {
            let choices: Vec<String> = payload
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| match &option.id {
                    Some(id) => format!("[{id}] {}", option.label),
                    None => format!("[{}] {}", index + 1, option.label),
                })
                .collect();
            lines.push(format!("    options: {}", choices.join("  ")));
        }
        // The session's consent to the Manager, when the item carries it
        // (G4: the operator could not tell a consenting session's item apart).
        if let Some(manager) = &item.manager {
            lines.push(format!(
                "    manager: {}",
                crate::session_cmd::format_manager_consent(manager)
            ));
        }
    }
    lines
}

fn kind_label(kind: InboxItemKind) -> &'static str {
    match kind {
        InboxItemKind::BlockedQuestion => "question",
        InboxItemKind::EndedTurn => "turn ended",
        InboxItemKind::PermissionGate => "permission",
        InboxItemKind::LoginRequest => "login",
        InboxItemKind::LoginExpired => "login expired",
        InboxItemKind::ApprovalRequest => "approval",
        InboxItemKind::AsyncFeedback => "feedback",
        InboxItemKind::BudgetApprovalRequired => "budget approval",
        InboxItemKind::SecurityApproval => "security approval",
        InboxItemKind::AreqApproval => "AREQ approval",
        InboxItemKind::InteractiveCommand => "interactive command",
        InboxItemKind::CallVerdict => "call verdict",
        InboxItemKind::UnreviewedNote => "note",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read slower than [`SLOW_READ_AFTER`] is reported on stderr after it,
    /// then every [`SLOW_READ_EVERY`], and a quick read is not reported at
    /// all. The clock is tokio's paused test clock, so the times are exact.
    ///
    /// @spec specs/CLI/inbox.md
    #[tokio::test(start_paused = true)]
    async fn a_slow_inbox_read_says_it_is_still_loading() {
        let mut reports = Vec::new();
        let result = with_progress(
            async {
                tokio::time::sleep(std::time::Duration::from_secs(25)).await;
                7
            },
            SLOW_READ_AFTER,
            SLOW_READ_EVERY,
            |elapsed| reports.push(elapsed.as_secs()),
        )
        .await;
        assert_eq!(result, 7);
        assert_eq!(reports, vec![3, 13, 23]);
        assert_eq!(
            still_loading_line(std::time::Duration::from_secs(13)),
            "still loading the inbox (13 s); a server that restarted reads every session's history first"
        );

        let mut quick = Vec::new();
        let result = with_progress(
            async { "fast" },
            SLOW_READ_AFTER,
            SLOW_READ_EVERY,
            |elapsed| quick.push(elapsed),
        )
        .await;
        assert_eq!(result, "fast");
        assert!(quick.is_empty());
    }

    fn row(state: &str, answer_by: Option<&str>, kind: &str) -> serde_json::Value {
        let mut extras = serde_json::json!({
            "raised_by_session": "session-1",
            "visual_handoff_url": "<redacted>",
            "handoff": {
                "site": "shop.localhost",
                "profile": "fixture",
                "challenge_raised_at": "2026-11-14T10:00:00Z",
                "taken_over_at": "2026-11-14T10:01:30Z",
            },
        });
        if let Some(answer_by) = answer_by {
            extras["answer_by"] = serde_json::json!(answer_by);
        }
        serde_json::json!({
            "id": "0190-handoff",
            "kind": kind,
            "state": state,
            "created_at": "2026-11-14T10:00:00Z",
            "expires_at": null,
            "payload": { "title": "Solve the challenge", "extras": extras },
        })
    }

    /// Only an open, person-answered request of a handoff kind is a handoff
    /// of the inbox (the WebUI's `isBrowserHandoff`).
    #[test]
    fn only_open_person_answered_handoffs_are_listed() {
        let item = HandoffItem::from_notification(&row(
            "awaiting_response",
            Some("person"),
            "AutomationCaptcha",
        ))
        .expect("an open handoff");
        assert_eq!(item.session_id.as_deref(), Some("session-1"));
        assert_eq!(item.site.as_deref(), Some("shop.localhost"));
        for (state, answer_by, kind) in [
            ("completed", Some("person"), "AutomationCaptcha"),
            ("retracted", Some("person"), "AutomationCaptcha"),
            ("awaiting_response", None, "AutomationCaptcha"),
            ("awaiting_response", Some("person"), "TaskCompletion"),
        ] {
            assert!(
                HandoffItem::from_notification(&row(state, answer_by, kind)).is_none(),
                "{state} {answer_by:?} {kind}"
            );
        }
    }

    #[test]
    fn a_handoff_row_names_its_site_wait_and_takeover_but_never_its_view() {
        let item = HandoffItem::from_notification(&row(
            "awaiting_response",
            Some("person"),
            "AutomationTwoFactor",
        ))
        .unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-14T10:05:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let lines = handoff_lines(std::slice::from_ref(&item), now);
        assert_eq!(
            lines,
            vec![
                "h1. handoff          Solve the challenge · shop.localhost (fixture)  0190-handoff  \
                 waiting 5 minutes, taken over after 1 minute · answer in the WebUI"
                    .to_string()
            ]
        );
        let json = item.to_json();
        assert_eq!(json["kind"], BROWSER_HANDOFF_KIND);
        assert_eq!(json["session"]["id"], "session-1");
        assert!(!json.to_string().contains("visual_handoff_url"), "{json}");
    }

    /// `ah inbox approve` on an `unreviewed_note` names the page that
    /// reviews it: this hub's `/notes?note=<id>`, or, for a connected
    /// server's note on a daemon's merged inbox, that hub's page under the
    /// item's `serverOrigin` (specs/Inbox-Prioritization.md § "A fleet's
    /// inbox through the local daemon", "Acting on an item").
    #[test]
    fn a_note_is_refused_naming_the_page_on_its_own_hub() {
        let note = |extra: serde_json::Value| -> InboxItem {
            let mut wire = serde_json::json!({
                "id": "note:n-1",
                "kind": "unreviewed_note",
                "priority": "low",
                "effectivePriority": "low",
                "position": 1,
                "explanation": "Note · rotate the key",
                "enteredAt": "2026-12-07T08:00:00Z",
                "note": {
                    "id": "n-1",
                    "capturedAt": "2026-12-07T08:00:00Z",
                    "surface": "phone-app",
                    "excerpt": "rotate the key"
                }
            });
            for (key, value) in extra.as_object().expect("object") {
                wire[key] = value.clone();
            }
            serde_json::from_value(wire).expect("an InboxItem")
        };
        let refusal = |item: InboxItem| {
            plan_approve(&[item], "note:n-1")
                .expect_err("a note is not approved")
                .to_string()
        };
        assert!(
            refusal(note(serde_json::json!({}))).ends_with("Notes page, /notes?note=n-1"),
            "{}",
            refusal(note(serde_json::json!({})))
        );
        let remote = note(serde_json::json!({
            "server": "hub",
            "serverOrigin": "https://hub.example/ah"
        }));
        let message = refusal(remote);
        assert!(
            message.ends_with("Notes page, https://hub.example/ah/notes?note=n-1"),
            "{message}"
        );
    }

    /// G4 of the Bridge Manager step-0 smoke (2026-12-04): two waiting
    /// questions, one from a session that consented to the Manager and one
    /// from a session that did not, listed identically. An item that
    /// carries its session's `manager` block (`InboxItem.manager`) gets an
    /// indented `manager:` line after its question, in the words of `ah
    /// session show`; an item without one (no consent, or a fleet item a
    /// hub's inbox does not annotate) gets none.
    ///
    /// Fails if the consenting item has no line or a wrong one, or the other
    /// item gets one.
    #[test]
    fn a_consenting_sessions_item_says_what_the_manager_may_answer() {
        use ah_rest_api_contract::{InboxSessionSummary, ManagerRequest};
        let item = |id: &str, position: u32, manager: Option<ManagerRequest>| InboxItem {
            id: id.to_string(),
            kind: InboxItemKind::BlockedQuestion,
            session: Some(InboxSessionSummary {
                id: format!("session-{id}"),
                title: Some("a worker".to_string()),
                host: None,
                agent: ah_domain_types::AgentSoftware::Claude,
                status: ah_rest_api_contract::SessionStatus::Running,
                handle: None,
                label: String::new(),
            }),
            priority: ah_domain_types::SessionPriority::Normal,
            effective_priority: ah_domain_types::SessionPriority::Normal,
            boost: None,
            position,
            explanation: "Normal priority".to_string(),
            entered_at: chrono::Utc::now(),
            question: Some("Which color?".to_string()),
            cache_warmth: None,
            budget: None,
            server: None,
            server_origin: None,
            task_id: None,
            task_title: None,
            request_id: None,
            manager,
            manager_role: None,
            manager_composing: None,
            security: None,
            areq: None,
            command: None,
            call: None,
            note: None,
            last_message: None,
            manager_disposition: None,
            blocking_live: false,
            question_payload: None,
            rotation: None,
            tags: Vec::new(),
        };
        let consenting = item(
            "a",
            1,
            Some(ManagerRequest {
                auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
                ..ManagerRequest::default()
            }),
        );
        let lines = list_lines(&[consenting, item("b", 2, None)]);
        assert_eq!(lines.len(), 5, "{lines:#?}");
        assert_eq!(lines[1], "    ? Which color?", "{lines:#?}");
        assert_eq!(lines[2], "    manager: may answer questions", "{lines:#?}");
        assert!(lines[3].contains("session-b"), "{lines:#?}");
        assert_eq!(lines[4], "    ? Which color?", "{lines:#?}");
    }

    #[test]
    fn browser_handoff_is_a_kind_of_the_listing() {
        assert_eq!(parse_kind("browser_handoff"), Ok(ListKind::BrowserHandoff));
        assert_eq!(
            parse_kind("login_request"),
            Ok(ListKind::Item(InboxItemKind::LoginRequest))
        );
        assert!(parse_kind("critical").unwrap_err().contains("browser_handoff"));
    }
}
