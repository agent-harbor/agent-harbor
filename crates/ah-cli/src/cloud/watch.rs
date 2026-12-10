// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud watch` and `ah cloud approve`
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and waiting
//! states (CLD-M4)"; requirements CLD-AREQ4 and CLD-AREQ11, milestone CLD-M4).
//!
//! A watcher pass reads every session of the login, derives its state (with
//! the newest events page where the state needs it), records it in the
//! registry, compares it with what the watcher last *published*
//! ([`ah_claude_cloud::watch::observe`]), sends the limit follow-ups that are
//! due, answers approvals an `auto` rule allows, detects completed batches,
//! and commits the watch rows and the new events in one transaction
//! ([`ah_local_db::CloudWatchStore::commit_pass`]). The event log is then
//! delivered to each configured sink, each with its own checkpoint:
//!
//! * `coordinator`: `cloud.events.coordinator-command`, run once per event
//!   with no shell, the event JSON on stdin. With the key absent it is the
//!   fleet's `ai --record-event` when `ai` is on `PATH`
//!   ([`DEFAULT_COORDINATOR_PROGRAM`]), so a fleet host needs no
//!   configuration; `coordinator-command = []` turns it off;
//! * `attention`: `cloud.events.attention-log`, a fleet-attention
//!   `events.log` the watcher appends one line per routed event to.
//!
//! Both are read from the user configuration only. `ah cloud approve`
//! answers one pending `can_use_tool` request under the repository policy
//! ([`super::policy`]) and appends the record of who approved what to the
//! same event log.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::Duration;

use ah_claude_cloud::api::{Session, SortOrder, timestamp_ms};
use ah_claude_cloud::client::{ApprovalAnswer, DEFAULT_MAX_LIST_PAGES};
use ah_claude_cloud::login::AccountLogin;
use ah_claude_cloud::state::{CloudState, DerivedState, EventFacts, PendingAction};
use ah_claude_cloud::watch::{
    CloudEvent, DEFAULT_SILENT_AFTER_MS, KIND_APPROVAL_ANSWERED, KIND_LIMIT_FOLLOW_UP,
    LIMIT_FOLLOW_UP_TEXT, Observation, WatchRow, batch_complete_dedupe_key, batch_complete_event,
    batch_completion, follow_up_due, limit_reset_ms, needs_events, observe, routes_to_attention,
    state_key,
};
use ah_claude_cloud::{CloudClient, derive_state};
use ah_config_types::cloud::{CloudApprovalRule, CloudConfig};
use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, MAX_FACT_CHARS, MAX_STATE_DETAIL_CHARS, MAX_TEXT_CHARS,
    MAX_URL_CHARS,
};
use ah_local_db::{CloudWatchRow, CloudWatchStore, NewCloudEvent, StoredCloudEvent};
use clap::Args;
use serde_json::json;

use super::commands::{
    AccountChoice, CloudCommandFailed, CloudCommonArgs, CmdResult, Ctx, fit_text, record_of,
    registry_state, repository, validate_id, warn_unshared, write_record,
};
use super::policy::allowing_rule;
use super::registry::{Registry, configured_cloud_section};

/// The default seconds between watcher passes.
pub const DEFAULT_WATCH_INTERVAL_SECS: u64 = 60;
/// How long the coordinator command may run per event.
pub const COORDINATOR_TIMEOUT: Duration = Duration::from_secs(30);
/// The coordinator sink's checkpoint name.
pub const SINK_COORDINATOR: &str = "coordinator";
/// The fleet-attention sink's checkpoint name.
pub const SINK_ATTENTION: &str = "attention";
/// The program of the default coordinator sink: the fleet's `ai`, whose
/// `--record-event` appends to `@coordinator`'s feed
/// (`~/dotfiles/bin/ai-persistent-agents record-event`).
pub const DEFAULT_COORDINATOR_PROGRAM: &str = "ai";
/// Events read from the log per delivery batch.
const DELIVERY_BATCH: i64 = 200;

/// `ah cloud watch`.
#[derive(Args, Clone, Debug)]
pub struct WatchArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// Run one pass and exit
    #[arg(long)]
    pub once: bool,
    /// Seconds between passes
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WATCH_INTERVAL_SECS,
          value_parser = clap::value_parser!(u64).range(10..))]
    pub interval: u64,
    /// Watch only the sessions whose registry record carries this batch id
    #[arg(long, value_name = "ID")]
    pub batch: Option<String>,
    /// How long a running session may show no new event before it is
    /// published as silent (overrides `cloud.events.silent-after`; e.g. 30m)
    #[arg(long, value_name = "DURATION")]
    pub silent_after: Option<String>,
    /// Do not send the follow-up message to sessions whose limit has reset
    #[arg(long)]
    pub no_limit_follow_up: bool,
}

/// `ah cloud approve`.
#[derive(Args, Clone, Debug)]
pub struct ApproveArgs {
    #[command(flatten)]
    pub common: CloudCommonArgs,
    /// The session id (`session_…` or `cse_…`)
    pub id: String,
    /// Deny the request instead of allowing it (always permitted)
    #[arg(long)]
    pub deny: bool,
    /// Answer only if the pending request has this id
    #[arg(long, value_name = "ID")]
    pub request_id: Option<String>,
    /// Who approves (default: `$USER@<host>`), recorded with the answer
    #[arg(long, value_name = "NAME")]
    pub by: Option<String>,
    /// The message a denial tells the agent
    #[arg(long, value_name = "TEXT")]
    pub message: Option<String>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(super) fn host_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().trim().to_owned();
    if host.is_empty() {
        "unknown-host".to_owned()
    } else {
        host
    }
}

/// The coordinator sink as configured (spec § Events, "Sinks").
#[derive(Clone, Debug, PartialEq, Eq)]
enum Coordinator {
    /// `cloud.events.coordinator-command`: this argv, as written.
    Command(Vec<String>),
    /// The key is absent and [`DEFAULT_COORDINATOR_PROGRAM`] resolved to this
    /// path: it runs as `ai --record-event --type=<kind> --summary=<summary>
    /// --host=<host>`.
    Default(PathBuf),
}

/// The coordinator sink of `configured` (`cloud.events.coordinator-command`):
/// an argv whose program is not blank is that command; an empty list (or a
/// blank program) turns the sink off; an absent key is the default sink when
/// `resolve` finds [`DEFAULT_COORDINATOR_PROGRAM`], else none.
fn coordinator_of(
    configured: Option<Vec<String>>,
    resolve: impl FnOnce(&str) -> Option<PathBuf>,
) -> Option<Coordinator> {
    match configured {
        Some(argv) => argv
            .first()
            .is_some_and(|p| !p.trim().is_empty())
            .then_some(Coordinator::Command(argv)),
        None => resolve(DEFAULT_COORDINATOR_PROGRAM).map(Coordinator::Default),
    }
}

/// What the watcher was configured with (`[cloud.events]`,
/// `[cloud.approval]` and the flags).
struct WatchSettings {
    silent_after_ms: i64,
    limit_follow_up: bool,
    batch: Option<String>,
    rules: Vec<CloudApprovalRule>,
    coordinator: Option<Coordinator>,
    attention_log: Option<PathBuf>,
    host: String,
}

/// The `[cloud]` section of the user configuration; a file or section that
/// cannot be read is a usage error (the watcher would not know its sinks or
/// its policy).
fn cloud_config(ctx: &Ctx) -> CmdResult<CloudConfig> {
    configured_cloud_section(&ctx.access.user_config_path)
        .map(Option::unwrap_or_default)
        .map_err(|e| CloudCommandFailed::new("usage", format!("{e:#}"), ctx.json))
}

/// `~/x` as `$HOME/x`.
fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map_or_else(|| PathBuf::from(path), |h| h.join(rest)),
        None => PathBuf::from(path),
    }
}

fn settings(ctx: &Ctx, args: &WatchArgs) -> CmdResult<WatchSettings> {
    let config = cloud_config(ctx)?;
    let events = config.events.unwrap_or_default();
    let silent = args.silent_after.clone().or(events.silent_after);
    let silent_after_ms = match silent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => DEFAULT_SILENT_AFTER_MS,
        Some(text) => ah_config_types::duration::parse_config_duration(text)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .filter(|ms| *ms > 0)
            .ok_or_else(|| {
                CloudCommandFailed::new(
                    "usage",
                    format!("silent-after {text:?} is not a positive duration (e.g. 30m)"),
                    ctx.json,
                )
            })?,
    };
    let unconfigured = events.coordinator_command.is_none();
    let coordinator = coordinator_of(events.coordinator_command, |program| {
        which::which(program).ok()
    });
    if coordinator.is_none() && unconfigured {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "warning: cloud events: cloud.events.coordinator-command is not set and \
             `{DEFAULT_COORDINATOR_PROGRAM}` is not on PATH, so no event reaches the coordinator"
        );
    }
    let attention_log = events
        .attention_log
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(expand_home);
    Ok(WatchSettings {
        silent_after_ms,
        limit_follow_up: !args.no_limit_follow_up && events.limit_follow_up.unwrap_or(true),
        batch: args.batch.clone().filter(|b| !b.trim().is_empty()),
        rules: config.approval.map(|a| a.rules).unwrap_or_default(),
        coordinator,
        attention_log,
        host: host_name(),
    })
}

// ---------------------------------------------------------------------------
// Conversions between the store's rows and the watch logic's.

fn watch_row_of(row: CloudWatchRow) -> WatchRow {
    WatchRow {
        published_state: row
            .published_state
            .as_deref()
            .and_then(|s| CloudState::ALL.iter().copied().find(|state| state.as_str() == s)),
        session_id: row.session_id,
        published_key: row.published_key,
        last_event_at_ms: row.last_event_at_ms,
        running_seen_ms: row.running_seen_ms,
        silent_published: row.silent_published,
        follow_up_reset_ms: row.follow_up_reset_ms,
        auto_answered_request: row.auto_answered_request,
    }
}

fn store_row_of(row: &WatchRow) -> CloudWatchRow {
    CloudWatchRow {
        session_id: row.session_id.clone(),
        published_state: row.published_state.map(|s| s.as_str().to_owned()),
        published_key: fit_text(&row.published_key, MAX_STATE_DETAIL_CHARS),
        last_event_at_ms: row.last_event_at_ms,
        running_seen_ms: row.running_seen_ms,
        silent_published: row.silent_published,
        follow_up_reset_ms: row.follow_up_reset_ms,
        auto_answered_request: fit_text(&row.auto_answered_request, MAX_FACT_CHARS),
    }
}

/// `event` with every text field fitted as a registry field (one line,
/// bounded, secret-shaped text left out), ready for the log.
fn fitted(mut event: CloudEvent) -> CloudEvent {
    event.detail = fit_text(&event.detail, MAX_STATE_DETAIL_CHARS);
    event.title = event.title.map(|t| fit_text(&t, MAX_TEXT_CHARS)).filter(|t| !t.is_empty());
    event.url = event.url.map(|u| fit_text(&u, MAX_URL_CHARS)).filter(|u| !u.is_empty());
    event.account = event.account.map(|a| fit_text(&a, MAX_FACT_CHARS)).filter(|a| !a.is_empty());
    if let Some(pending) = event.pending_action.as_mut() {
        pending.tool_name = pending.tool_name.as_deref().map(|t| fit_text(t, MAX_FACT_CHARS));
        pending.request_id = pending.request_id.as_deref().map(|r| fit_text(r, MAX_FACT_CHARS));
        pending.command = pending
            .command
            .as_deref()
            .map(|c| fit_text(c, MAX_STATE_DETAIL_CHARS))
            .filter(|c| !c.is_empty());
    }
    event
}

fn new_event(event: &CloudEvent, dedupe_key: Option<String>) -> CmdResult<NewCloudEvent> {
    let body = serde_json::to_string(event).map_err(|e| CloudCommandFailed {
        code: "output".into(),
        message: format!("cannot encode an event: {e}"),
        json: false,
        answered: false,
    })?;
    Ok(NewCloudEvent {
        kind: event.kind.clone(),
        session_id: event.session_id.clone(),
        batch_id: event.batch_id.clone(),
        dedupe_key,
        at_ms: event.at_ms,
        body,
    })
}

fn event_of(stored: &StoredCloudEvent) -> Option<CloudEvent> {
    let mut event: CloudEvent = serde_json::from_str(&stored.body).ok()?;
    event.seq = Some(stored.seq);
    Some(event)
}

// ---------------------------------------------------------------------------
// One pass

/// What one pass decided for one session, before it is committed.
struct Planned {
    row: WatchRow,
    events: Vec<(CloudEvent, Option<String>)>,
}

/// The pending request's answerable facts, when the session waits on an
/// approval that has a request id.
fn answerable(derived: &DerivedState) -> Option<(&PendingAction, &str)> {
    // The repository-attach approval (`waiting-github`) is a tool approval
    // like any other since it was captured live (`add_repo`, 2026-12-10), so
    // it is answered under the policy too.
    if !matches!(
        derived.state,
        CloudState::WaitingApproval | CloudState::WaitingGithub
    ) {
        return None;
    }
    let pending = derived.pending_action.as_ref()?;
    let id = pending.request_id.as_deref().filter(|r| !r.is_empty())?;
    Some((pending, id))
}

/// The `cloud.approval-answered` event: who answered what, under which rule.
#[allow(clippy::too_many_arguments)]
fn approval_event(
    session: &Session,
    pending: &PendingAction,
    decision: &str,
    approver: &str,
    rule: &str,
    automatic: bool,
    sequence_num: Option<u64>,
    batch_id: Option<String>,
    now: i64,
) -> CloudEvent {
    let tool = pending.tool_name.as_deref().unwrap_or("tool");
    let what = pending
        .command
        .as_deref()
        .map_or_else(|| tool.to_owned(), |c| format!("{tool}: {c}"));
    fitted(CloudEvent {
        kind: KIND_APPROVAL_ANSWERED.to_owned(),
        at_ms: now,
        session_id: Some(session.id.clone()),
        batch_id,
        detail: format!("{decision} by {approver} under {rule}: {what}"),
        pending_action: Some(pending.clone()),
        title: session.title.clone(),
        url: session.session_url.clone(),
        facts: json!({
            "decision": decision,
            "approver": fit_text(approver, MAX_FACT_CHARS),
            "rule": fit_text(rule, MAX_FACT_CHARS),
            "auto": automatic,
            "sequence_num": sequence_num,
        }),
        ..CloudEvent::default()
    })
}

/// How [`answer_approval`] answers a pending request.
pub(super) enum Answer {
    Allow,
    /// `message` (default `Denied by <approver>`) is what the session reads.
    Deny {
        message: Option<String>,
    },
}

/// A posted and recorded answer.
pub(super) struct Answered {
    pub(super) decision: &'static str,
    /// `rule <n> (<repo>)` for an allow, `deny` for a deny.
    pub(super) rule: String,
    pub(super) sequence_num: Option<u64>,
    pub(super) duplicate: bool,
    /// The `cloud.approval-answered` event, already in the watcher's log.
    pub(super) event: CloudEvent,
}

/// Why [`answer_approval`] answered nothing.
#[derive(Debug)]
pub(super) struct AnswerFailed {
    /// `policy_refused`, `no_pending_approval`, `registry`, or the client's
    /// error code.
    pub(super) code: String,
    pub(super) message: String,
}

/// The `[[cloud.approval.rules]]` entry that allows `pending` in `session`'s
/// repository, by its label, or why none does (spec § Approvals, step 2),
/// and whether it is an `auto` rule.
pub(super) fn allow_rule(
    rules: &[CloudApprovalRule],
    session: &Session,
    pending: &PendingAction,
) -> Result<(String, bool), String> {
    allowing_rule(
        rules,
        repository(session).as_deref(),
        pending.tool_name.as_deref(),
        pending.command.as_deref(),
    )
    .map(|r| (r.label(), r.rule.auto))
}

/// Answers `session`'s pending `can_use_tool` request `request_id` and
/// records who answered what (spec § Approvals: `ah cloud approve`, steps 2
/// to 4). A deny is always permitted; an allow needs a rule of `rules`, and
/// echoes the request's input as `updatedInput`. Shared by `ah cloud
/// approve` and the ACP adapter's permission answers.
#[allow(clippy::too_many_arguments)]
pub(super) async fn answer_approval(
    client: &CloudClient,
    registry: &Registry,
    session: &Session,
    pending: &PendingAction,
    request_id: &str,
    answer: Answer,
    approver: &str,
    rules: &[CloudApprovalRule],
    automatic: bool,
) -> Result<Answered, AnswerFailed> {
    let failed = |code: &str, message: String| AnswerFailed {
        code: code.to_owned(),
        message,
    };
    let (decision, rule, answer) = match answer {
        Answer::Deny { message } => {
            let message = message.unwrap_or_else(|| format!("Denied by {approver}"));
            ("deny", "deny".to_owned(), ApprovalAnswer::Deny { message })
        }
        Answer::Allow => {
            let (rule, _) =
                allow_rule(rules, session, pending).map_err(|r| failed("policy_refused", r))?;
            let input = pending.input.clone().ok_or_else(|| {
                failed(
                    "no_pending_approval",
                    "the request's input cannot be read, so it cannot be allowed exactly as asked"
                        .to_owned(),
                )
            })?;
            ("allow", rule, ApprovalAnswer::Allow { input })
        }
    };
    let sent = client
        .post_control_response(&session.id, request_id, &answer)
        .await
        .map_err(|e| failed(e.code(), e.to_string()))?;
    let batch_id = registry
        .get_local(&session.id)
        .await
        .map_err(|e| failed("registry", format!("the cloud-session registry: {e}")))?
        .map(|r| r.batch_id)
        .filter(|b| !b.is_empty());
    let event = approval_event(
        session,
        pending,
        decision,
        approver,
        &rule,
        automatic,
        sent.sequence_num,
        batch_id,
        now_ms(),
    );
    let new = new_event(&event, None).map_err(|e| failed(&e.code, e.message))?;
    CloudWatchStore::new(registry.database().pool())
        .commit_pass(registry.org_id(), &[], &[new], now_ms())
        .await
        .map_err(|e| failed("registry", format!("the cloud-session registry: {e}")))?;
    Ok(Answered {
        decision,
        rule,
        sequence_num: sent.sequence_num,
        duplicate: sent.duplicate,
        event,
    })
}

/// Sends the limit follow-up when it is due, and records it on `row`.
async fn limit_follow_up(
    client: &CloudClient,
    session: &Session,
    row: &mut WatchRow,
    reset: Option<i64>,
    batch_id: Option<String>,
    now: i64,
) -> Option<CloudEvent> {
    let reset_ms = reset?;
    let outcome = client.post_user_message(&session.id, LIMIT_FOLLOW_UP_TEXT).await;
    let detail = match outcome {
        Ok(sent) => format!(
            "follow-up sent (sequence {})",
            sent.sequence_num.map_or_else(|| "unknown".to_owned(), |s| s.to_string())
        ),
        Err(error) if error.is_retryable() => {
            tracing::warn!(session = %session.id, %error, "cloud watch: limit follow-up failed; retrying next pass");
            return None;
        }
        Err(error) => format!("follow-up not sent: {}: {error}", error.code()),
    };
    row.follow_up_reset_ms = Some(reset_ms);
    Some(fitted(CloudEvent {
        kind: KIND_LIMIT_FOLLOW_UP.to_owned(),
        at_ms: now,
        session_id: Some(session.id.clone()),
        batch_id,
        detail,
        resets_at_ms: Some(reset_ms),
        title: session.title.clone(),
        url: session.session_url.clone(),
        ..CloudEvent::default()
    }))
}

/// Answers an approval an `auto` rule allows, and records it on `row`.
async fn auto_approve(
    client: &CloudClient,
    settings: &WatchSettings,
    session: &Session,
    derived: &DerivedState,
    row: &mut WatchRow,
    batch_id: Option<String>,
    now: i64,
) -> Option<CloudEvent> {
    let (pending, request_id) = answerable(derived)?;
    if row.auto_answered_request == request_id {
        return None;
    }
    let rule = allowing_rule(
        &settings.rules,
        repository(session).as_deref(),
        pending.tool_name.as_deref(),
        pending.command.as_deref(),
    )
    .ok()
    .filter(|allowing| allowing.rule.auto)?;
    let input = pending.input.clone()?;
    let approver = format!("ah-cloud-watch@{}", settings.host);
    match client
        .post_control_response(&session.id, request_id, &ApprovalAnswer::Allow { input })
        .await
    {
        Ok(sent) => {
            row.auto_answered_request = request_id.to_owned();
            Some(approval_event(
                session,
                pending,
                "allow",
                &approver,
                &rule.label(),
                true,
                sent.sequence_num,
                batch_id,
                now,
            ))
        }
        Err(error) => {
            tracing::warn!(session = %session.id, %error, "cloud watch: automatic approval failed");
            if !error.is_retryable() {
                // Never retried for this request: it stays surfaced to
                // fleet-attention by its `cloud.waiting-approval` event.
                row.auto_answered_request = request_id.to_owned();
            }
            None
        }
    }
}

/// One watcher pass; returns the events it appended to the log, in order.
async fn run_pass(
    ctx: &Ctx,
    client: &CloudClient,
    registry: &Registry,
    account: &AccountChoice,
    settings: &WatchSettings,
) -> CmdResult<Vec<CloudEvent>> {
    let now = now_ms();
    let walk = client
        .list_all_sessions(&[], DEFAULT_MAX_LIST_PAGES)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    if !walk.complete {
        tracing::warn!(
            "cloud watch: the session list stopped at the page limit; later sessions are not watched"
        );
    }
    let store = CloudWatchStore::new(registry.database().pool());
    let org = registry.org_id();
    let rows: HashMap<String, WatchRow> = store
        .rows(org)
        .await
        .map_err(|e| ctx.fail_registry(&e.into()))?
        .into_iter()
        .map(|r| (r.session_id.clone(), watch_row_of(r)))
        .collect();

    let mut planned: Vec<Planned> = Vec::new();
    let mut records: Vec<CloudSessionRecord> = Vec::new();
    let mut batches: BTreeSet<String> = BTreeSet::new();
    let mut readings = Vec::new();
    for session in &walk.sessions {
        let local = registry.get_local(&session.id).await.map_err(|e| ctx.fail_registry(&e))?;
        let batch_id = local.as_ref().map(|l| l.batch_id.clone()).filter(|b| !b.is_empty());
        if settings.batch.is_some() && batch_id != settings.batch {
            continue;
        }
        let prev = rows.get(&session.id);
        let last_event_at_ms = session.last_event_at.as_deref().and_then(timestamp_ms);
        let mut derived = derive_state(session, &EventFacts::default());
        let mut facts = EventFacts::default();
        let mut newest_seq = None;
        let mut page_events = Vec::new();
        if needs_events(prev, derived.state, last_event_at_ms) {
            match client.events_page(&session.id, SortOrder::Desc, None, None).await {
                Ok(page) => {
                    facts = EventFacts::from_events(&page.data);
                    newest_seq = page.data.iter().filter_map(|e| e.sequence_num).max();
                    derived = derive_state(session, &facts);
                    page_events = page.data;
                }
                // One session's events failing does not stop the pass: its
                // state stays the one the list gives.
                Err(error) => {
                    tracing::warn!(session = %session.id, %error, "cloud watch: events page unreadable");
                }
            }
        }
        let label = account.for_session(local.as_ref());
        let record = record_of(session, &derived, &label, newest_seq, local.as_ref());
        // The page's newest rate-limit event is a usage reading of the
        // session's account (CLD-M3, spec § Usage readings).
        readings.extend(super::launch::reading_of_events(
            &record.account,
            &session.id,
            &page_events,
            &settings.host,
        ));
        let reading = facts
            .latest_rate_limit
            .as_ref()
            .map(|r| r.info.clone())
            .or_else(|| session.external_metadata.rate_limit_info.clone());
        let resets_at_ms = (derived.state == CloudState::WaitingLimit)
            .then(|| reading.as_ref().and_then(limit_reset_ms))
            .flatten();
        let observation = Observation {
            session_id: session.id.clone(),
            state: Some(derived.state),
            key: state_key(&derived),
            detail: record.state_detail.clone(),
            pending_action: derived.pending_action.clone(),
            last_event_at_ms,
            batch_id: batch_id.clone(),
            account: Some(record.account.clone()),
            connection_status: session.connection_status.clone(),
            resets_at_ms,
            title: Some(record.title.clone()).filter(|t| !t.is_empty()),
            url: Some(record.url.clone()).filter(|u| !u.is_empty()),
        };
        let (mut row, events) = observe(prev, &observation, settings.silent_after_ms, now);
        let mut events: Vec<(CloudEvent, Option<String>)> =
            events.into_iter().map(|e| (fitted(e), None)).collect();
        if settings.limit_follow_up && follow_up_due(&row, derived.state, resets_at_ms, now) {
            if let Some(event) = limit_follow_up(
                client,
                session,
                &mut row,
                resets_at_ms,
                batch_id.clone(),
                now,
            )
            .await
            {
                events.push((event, None));
            }
        }
        if let Some(event) = auto_approve(
            client,
            settings,
            session,
            &derived,
            &mut row,
            batch_id.clone(),
            now,
        )
        .await
        {
            events.push((event, None));
        }
        if let Some(batch) = &batch_id {
            batches.insert(batch.clone());
        }
        records.push(record);
        planned.push(Planned { row, events });
    }

    // The registry first, so batch completion reads this pass's states.
    let sharing = registry.record_all(&records).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&sharing);
    super::launch::record_readings(registry, readings).await;
    let mut batch_events = Vec::new();
    for batch in &batches {
        let members = registry
            .list_local(&CloudSessionFilter {
                batch_id: Some(batch.clone()),
                ..CloudSessionFilter::default()
            })
            .await
            .map_err(|e| ctx.fail_registry(&e))?;
        let states: Vec<CloudState> = members
            .iter()
            .map(|m| {
                CloudState::ALL
                    .iter()
                    .copied()
                    .find(|s| s.as_str() == m.state.as_str())
                    .unwrap_or(CloudState::Unknown)
            })
            .collect();
        if let Some(counts) = batch_completion(&states) {
            let key = batch_complete_dedupe_key(batch, states.len());
            batch_events.push((fitted(batch_complete_event(batch, counts, now)), Some(key)));
        }
    }

    let mut store_rows = Vec::with_capacity(planned.len());
    let mut new_events = Vec::new();
    for plan in &planned {
        store_rows.push(store_row_of(&plan.row));
        for (event, key) in &plan.events {
            new_events.push(new_event(event, key.clone())?);
        }
    }
    for (event, key) in &batch_events {
        new_events.push(new_event(event, key.clone())?);
    }
    let appended = store
        .commit_pass(org, &store_rows, &new_events, now)
        .await
        .map_err(|e| ctx.fail_registry(&e.into()))?;
    Ok(appended.iter().filter_map(event_of).collect())
}

// ---------------------------------------------------------------------------
// Sinks

/// A configured sink.
enum Sink {
    Coordinator(Coordinator),
    Attention(PathBuf),
}

impl Sink {
    fn name(&self) -> &'static str {
        match self {
            Self::Coordinator(_) => SINK_COORDINATOR,
            Self::Attention(_) => SINK_ATTENTION,
        }
    }

    /// Whether this sink receives events of `kind` (spec § Events, the
    /// routing table).
    fn routes(&self, kind: &str) -> bool {
        match self {
            Self::Coordinator(_) => true,
            Self::Attention(_) => routes_to_attention(kind),
        }
    }

    async fn deliver(&self, event: &CloudEvent) -> Result<(), String> {
        match self {
            Self::Coordinator(coordinator) => run_coordinator(coordinator, event).await,
            Self::Attention(path) => append_attention_line(path, event),
        }
    }
}

fn sinks(settings: &WatchSettings) -> Vec<Sink> {
    let mut sinks = Vec::new();
    if let Some(coordinator) = &settings.coordinator {
        sinks.push(Sink::Coordinator(coordinator.clone()));
    }
    if let Some(path) = &settings.attention_log {
        sinks.push(Sink::Attention(path.clone()));
    }
    sinks
}

/// The name an event is listed under: its session, else `batch:<id>`.
fn event_subject(event: &CloudEvent) -> String {
    event
        .session_id
        .clone()
        .or_else(|| event.batch_id.as_ref().map(|b| format!("batch:{b}")))
        .unwrap_or_else(|| "-".to_owned())
}

/// The fleet-attention `events.log` line of `event`:
/// `<YYYY-MM-DD HH:MM:SS>\tCLOUD\t<subject>\t<kind>: <summary>`.
pub fn attention_line(event: &CloudEvent) -> String {
    let at = chrono::DateTime::from_timestamp_millis(event.at_ms)
        .map(|t| t.with_timezone(&chrono::Local).format("%F %T").to_string())
        .unwrap_or_else(|| "-".to_owned());
    let kind = event.kind.strip_prefix("cloud.").unwrap_or(&event.kind);
    let clean =
        |s: String| -> String { s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect() };
    format!(
        "{at}\tCLOUD\t{}\t{kind}: {}",
        clean(event_subject(event)),
        clean(event.summary())
    )
}

fn append_attention_line(path: &std::path::Path, event: &CloudEvent) -> Result<(), String> {
    use std::io::Write as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    // One write per line, so a concurrent reader never sees half of one.
    file.write_all(format!("{}\n", attention_line(event)).as_bytes())
        .map_err(|e| format!("append to {}: {e}", path.display()))
}

/// The argv the coordinator sink runs for `event` on `host`: a configured
/// command as written, the default one with the event's kind, summary and
/// host as arguments (`ai --record-event` reads no stdin). Each value is
/// joined to its option (`--summary=<text>`): argparse would take a separate
/// value that starts with `-` for an option, and the summary carries API
/// text.
fn coordinator_argv(coordinator: &Coordinator, event: &CloudEvent, host: &str) -> Vec<String> {
    match coordinator {
        Coordinator::Command(argv) => argv.clone(),
        Coordinator::Default(program) => vec![
            program.to_string_lossy().into_owned(),
            "--record-event".to_owned(),
            format!("--type={}", event.kind),
            format!("--summary={}", event.summary()),
            format!("--host={host}"),
        ],
    }
}

async fn run_coordinator(coordinator: &Coordinator, event: &CloudEvent) -> Result<(), String> {
    use tokio::io::AsyncWriteExt as _;
    let argv = coordinator_argv(coordinator, event, &host_name());
    let (program, args) = argv.split_first().ok_or("the coordinator command is empty")?;
    let body = serde_json::to_string(event).map_err(|e| e.to_string())?;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env("AH_CLOUD_EVENT_KIND", &event.kind)
        .env("AH_CLOUD_EVENT_SUMMARY", event.summary())
        .env(
            "AH_CLOUD_SESSION_ID",
            event.session_id.as_deref().unwrap_or_default(),
        )
        .env(
            "AH_CLOUD_BATCH_ID",
            event.batch_id.as_deref().unwrap_or_default(),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("run {program}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A command that does not read its stdin closes it early; that is
        // not a failed delivery.
        let _ = stdin.write_all(body.as_bytes()).await;
    }
    let output = tokio::time::timeout(COORDINATOR_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "{program} did not finish within {}s",
                COORDINATOR_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("wait for {program}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr: String = String::from_utf8_lossy(&output.stderr).chars().take(300).collect();
    Err(format!(
        "{program} exited with {}: {}",
        output.status,
        stderr.trim()
    ))
}

/// Delivers the log to each sink from its checkpoint, in order. A failed
/// delivery stops that sink at the failed event until the next pass.
async fn deliver(registry: &Registry, sinks: &[Sink]) -> Result<(), ah_local_db::Error> {
    let store = CloudWatchStore::new(registry.database().pool());
    let org = registry.org_id();
    for sink in sinks {
        let mut checkpoint = store.checkpoint(org, sink.name()).await?.unwrap_or(0);
        'sink: loop {
            let batch = store.events_after(org, checkpoint, DELIVERY_BATCH).await?;
            if batch.is_empty() {
                break;
            }
            for stored in &batch {
                if sink.routes(&stored.kind) {
                    match event_of(stored) {
                        Some(event) => {
                            if let Err(reason) = sink.deliver(&event).await {
                                tracing::warn!(sink = sink.name(), seq = stored.seq, %reason, "cloud watch: delivery failed; retrying next pass");
                                use std::io::Write as _;
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "warning: cloud events: the {} sink failed at event {}: {reason}",
                                    sink.name(),
                                    stored.seq
                                );
                                break 'sink;
                            }
                        }
                        None => {
                            tracing::warn!(
                                seq = stored.seq,
                                "cloud watch: an event in the log does not parse; skipped"
                            );
                        }
                    }
                }
                checkpoint = stored.seq;
                store.set_checkpoint(org, sink.name(), checkpoint, now_ms()).await?;
            }
        }
    }
    Ok(())
}

/// A sink seen for the first time starts at the log's current head, so
/// configuring one does not replay the device's whole history into it.
async fn start_new_sinks(registry: &Registry, sinks: &[Sink]) -> Result<(), ah_local_db::Error> {
    let store = CloudWatchStore::new(registry.database().pool());
    let org = registry.org_id();
    for sink in sinks {
        if store.checkpoint(org, sink.name()).await?.is_none() {
            let head = store.head(org).await?;
            store.set_checkpoint(org, sink.name(), head, now_ms()).await?;
        }
    }
    Ok(())
}

fn print_events(ctx: &Ctx, events: &[CloudEvent]) -> CmdResult<()> {
    for event in events {
        if ctx.json {
            let line = serde_json::to_string(event)
                .map_err(|e| ctx.fail_output(&anyhow::Error::new(e)))?;
            ctx.print_line(line)?;
        } else {
            ctx.print_line(format!(
                "[{}] {} {}: {}",
                event.seq.unwrap_or_default(),
                event.kind,
                event_subject(event),
                event.summary()
            ))?;
        }
    }
    Ok(())
}

/// `ah cloud watch`.
/// The held login a watch materializes before each pass (spec
/// Claude-Code-Web.md § "Held logins behind `AccountLogins`"): with
/// `--account <label>` and no `--claude-config-dir`, when the credential
/// registry holds a Claude account named `label`. `None` otherwise: the
/// watch then reads the login it is given, as before.
async fn held_watch_login(
    ctx: &Ctx,
    args: &WatchArgs,
) -> CmdResult<Option<(super::launch::HeldLogins, String, AccountLogin)>> {
    let label = match (&args.common.account, &args.common.claude_config_dir) {
        (Some(label), None) if !label.trim().is_empty() => label.clone(),
        _ => return Ok(None),
    };
    let logins = super::launch::HeldLogins::of(ctx)?;
    match logins.held(&label).await {
        Ok(Some(login)) => Ok(Some((logins, label, login))),
        Ok(None) => Ok(None),
        Err(e) => Err(CloudCommandFailed::new(
            "login_missing",
            e.to_string(),
            ctx.json,
        )),
    }
}

/// The client of one pass over the held login of `label`, materialized
/// again (refreshed when it expires within the launch margin), so a long
/// watch never outlives its access token. A failure is retried at the next
/// pass.
async fn held_pass_client(
    ctx: &Ctx,
    logins: &super::launch::HeldLogins,
    label: &str,
) -> CmdResult<CloudClient> {
    let unavailable = |why: String| CloudCommandFailed::new("login_unavailable", why, ctx.json);
    let login = logins
        .held(label)
        .await
        .map_err(|e| unavailable(e.to_string()))?
        .ok_or_else(|| unavailable(format!("the held login of {label} is gone")))?;
    super::launch::client_of(ctx, &login).map_err(|e| ctx.fail_cloud(&e))
}

pub(super) async fn watch(ctx: &Ctx, args: &WatchArgs) -> CmdResult<()> {
    let settings = settings(ctx, args)?;
    let held = held_watch_login(ctx, args).await?;
    let fixed_client = match held {
        Some(_) => None,
        None => Some(ctx.client(&args.common)?),
    };
    // The first pass uses the login materialized at the start; later passes
    // materialize again.
    let mut first_login = held.as_ref().map(|(_, _, login)| login.clone());
    let held = held.map(|(logins, label, _)| (logins, label));
    let account = ctx.account(&args.common);
    let registry = ctx.registry().await?;
    let sinks = sinks(&settings);
    start_new_sinks(&registry, &sinks)
        .await
        .map_err(|e| ctx.fail_registry(&e.into()))?;
    loop {
        let pass = match (&held, &fixed_client) {
            (Some((logins, label)), _) => match match first_login.take() {
                Some(login) => {
                    super::launch::client_of(ctx, &login).map_err(|e| ctx.fail_cloud(&e))
                }
                None => held_pass_client(ctx, logins, label).await,
            } {
                Ok(client) => run_pass(ctx, &client, &registry, &account, &settings).await,
                Err(error) => Err(error),
            },
            (None, Some(client)) => run_pass(ctx, client, &registry, &account, &settings).await,
            (None, None) => unreachable!("a watch without a held login has a fixed client"),
        };
        match pass {
            Ok(events) => print_events(ctx, &events)?,
            // A login that is gone, or refused as an untrusted device, ends
            // the watcher; anything else is retried at the next pass (a
            // single pass reports it).
            Err(error)
                if args.once
                    || matches!(
                        error.code.as_str(),
                        "login_missing" | "login_expired" | "trusted_device_required"
                    ) =>
            {
                return Err(error);
            }
            Err(error) => {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "warning: cloud watch pass failed: {error}"
                );
            }
        }
        // Delivery runs even after a failed pass: earlier events may still
        // wait for a sink.
        if let Err(error) = deliver(&registry, &sinks).await {
            if args.once {
                return Err(ctx.fail_registry(&error.into()));
            }
            tracing::warn!(%error, "cloud watch: delivery failed");
        }
        if args.once {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(args.interval)).await;
    }
}

// ---------------------------------------------------------------------------
// approve

/// `ah cloud approve`.
pub(super) async fn approve(ctx: &Ctx, args: &ApproveArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    let config = cloud_config(ctx)?;
    let rules = config.approval.map(|a| a.rules).unwrap_or_default();
    let client = ctx.client(&args.common)?;
    let account = ctx.account(&args.common);
    let session = client.get_session(&args.id).await.map_err(|e| ctx.fail_cloud(&e))?;
    let page = client
        .events_page(&args.id, SortOrder::Desc, None, None)
        .await
        .map_err(|e| ctx.fail_cloud(&e))?;
    let facts = EventFacts::from_events(&page.data);
    let derived = derive_state(&session, &facts);
    let newest_seq = page.data.iter().filter_map(|e| e.sequence_num).max();
    let registry = ctx.registry().await?;
    write_record(ctx, &registry, &session, &derived, &account, newest_seq).await?;

    let not_pending =
        |message: String| CloudCommandFailed::new("no_pending_approval", message, ctx.json);
    let Some((pending, request_id)) = answerable(&derived) else {
        return Err(not_pending(format!(
            "session {} has no pending tool approval with a request id (state {})",
            args.id,
            registry_state(&derived)
        )));
    };
    if let Some(want) = args.request_id.as_deref().filter(|w| *w != request_id) {
        return Err(not_pending(format!(
            "the pending request is {request_id}, not {want}; read it again with `ah cloud status`"
        )));
    }
    let approver = args.by.clone().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| {
        let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned());
        format!("{user}@{}", host_name())
    });
    let answer = if args.deny {
        Answer::Deny {
            message: args.message.clone(),
        }
    } else {
        Answer::Allow
    };
    let answered = answer_approval(
        &client, &registry, &session, pending, request_id, answer, &approver, &rules, false,
    )
    .await
    .map_err(|f| CloudCommandFailed::new(&f.code, f.message, ctx.json))?;
    let (decision, rule, event) = (answered.decision, answered.rule.clone(), &answered.event);
    let answer_json = json!({
        "session_id": args.id,
        "request_id": request_id,
        "decision": decision,
        "approver": approver,
        "rule": rule,
        "tool_name": pending.tool_name,
        "command": pending.command,
        "sequence_num": answered.sequence_num,
        "duplicate": answered.duplicate,
    });
    if ctx.json {
        return ctx.print_json(&answer_json);
    }
    ctx.print_line(format!(
        "{decision} {} request {request_id} ({}) by {approver} under {rule}",
        args.id,
        event.pending_action.as_ref().map_or_else(String::new, |p| {
            let tool = p.tool_name.as_deref().unwrap_or("tool");
            p.command.as_deref().map_or_else(|| tool.to_owned(), |c| format!("{tool}: {c}"))
        })
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_lines_have_four_tab_separated_fields() {
        let event = CloudEvent {
            kind: "cloud.waiting-approval".into(),
            at_ms: 1_700_000_000_000,
            session_id: Some("session_a".into()),
            detail: "Bash: cargo\ttest".into(),
            ..CloudEvent::default()
        };
        let line = attention_line(&event);
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 4, "{line}");
        assert_eq!(fields[1], "CLOUD");
        assert_eq!(fields[2], "session_a");
        assert!(fields[3].starts_with("waiting-approval: "), "{line}");
        let batch = CloudEvent {
            kind: "cloud.batch-complete".into(),
            batch_id: Some("b1".into()),
            ..CloudEvent::default()
        };
        assert_eq!(attention_line(&batch).split('\t').nth(2), Some("batch:b1"));
    }

    #[test]
    fn home_is_expanded_only_as_a_prefix() {
        assert_eq!(expand_home("/x/~/y"), PathBuf::from("/x/~/y"));
        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_home("~/a/b"), home.join("a/b"));
        }
    }
    #[test]
    fn the_coordinator_defaults_to_ai_only_when_the_key_is_absent() {
        let found = |_: &str| Some(PathBuf::from("/fleet/bin/ai"));
        let missing = |_: &str| None;
        // Absent: the default, when `ai` resolves; nothing otherwise.
        assert_eq!(
            coordinator_of(None, found),
            Some(Coordinator::Default(PathBuf::from("/fleet/bin/ai")))
        );
        assert_eq!(coordinator_of(None, missing), None);
        // `[]` or a blank program: off, even when `ai` resolves.
        assert_eq!(coordinator_of(Some(vec![]), found), None);
        assert_eq!(coordinator_of(Some(vec![" ".into()]), found), None);
        // A configured command is used as written.
        let argv = vec!["sh".to_owned(), "-c".to_owned(), "true".to_owned()];
        assert_eq!(
            coordinator_of(Some(argv.clone()), found),
            Some(Coordinator::Command(argv))
        );
    }

    #[test]
    fn the_default_coordinator_passes_kind_summary_and_host() {
        let event = CloudEvent {
            kind: "cloud.waiting-limit".into(),
            detail: "reset time unknown".into(),
            ..CloudEvent::default()
        };
        let argv = coordinator_argv(
            &Coordinator::Default(PathBuf::from("/fleet/bin/ai")),
            &event,
            "host-1",
        );
        assert_eq!(
            argv,
            [
                "/fleet/bin/ai",
                "--record-event",
                "--type=cloud.waiting-limit",
                "--summary=reset time unknown",
                "--host=host-1",
            ]
        );
        let configured = vec!["notify".to_owned()];
        assert_eq!(
            coordinator_argv(&Coordinator::Command(configured.clone()), &event, "host-1"),
            configured
        );
    }
}
