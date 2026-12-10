// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The graceful budget pause (`specs/Spend-Circuit-Breakers.md` § "Graceful
//! Pause, Smart Inbox Escalation, and Resumption Flow"; milestone M5).
//!
//! # Where a pause comes from
//!
//! The proxies' turn gate (`ah_spend_gate`, M3) raises a breaker signal on
//! the notification socket in two cases: a settled turn takes a hard cap to
//! its hard threshold, or the gate refuses a turn because a cap already stands
//! there. The second is how a campaign's running sibling is paused when
//! another session tripped a shared cap (campaign, role, department or org):
//! it finishes its current turn and its next one is refused (§ "Boundary 2",
//! item 3). The session's recorder writes either signal as
//! `SessionEvent::BudgetCircuitBreakerTripped`, which reaches this server like
//! every other recorder event.
//!
//! # What the server does with it
//!
//! [`crate::inbox::InboxTracker`] is told of every event the session store
//! publishes and hands each trip to the coordinator
//! ([`start_budget_pause_coordinator`]), which, one trip at a time:
//!
//! 1. moves the session to [`SessionStatus::PausedByBudget`] (the row's status
//!    and a status event, in one conditional write that never overwrites a
//!    status another writer set meanwhile), unless it is already paused, has
//!    ended, a later approval or resume already released the trip, or the
//!    trip was decided against a ceiling an approval has raised since;
//! 2. routes the escalation: the `spend.approve` escalation chain of the
//!    session's organization context
//!    (`OrgContext::escalation_people(RequestCategory::SpendApprove)`),
//!    filtered to the people whose `[org.spend]` monthly envelope has, after
//!    this month's approvals (`spend_budget_overrides`), room for the
//!    suggested top-up. The first of them bound to an account (the primary
//!    approver) gets one notification through the `NotificationRouter`,
//!    once per pause whoever it went to.
//!
//! The pause's metadata ([`BudgetPauseState`]) is the trip event's payload,
//! so the session's event log is where it is persisted. The Smart Inbox reads
//! it from there ([`crate::inbox`]): the sessions paused on one cap
//! ([`pause_key`]) are one `budget_approval_required` item, and the page goes
//! out once per pause of that cap ([`episode_key`] is the notification's
//! idempotency key), however many siblings trip it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError};

use ah_domain_types::spend::SpendWindowKind;
use ah_notification_routing::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationSource, Trust, Urgency,
};
use ah_org_context::{MonthlyUsd, OrgContext, RequestCategory};
use ah_rest_api_contract::{BudgetPauseState, Session, SessionStatus};
use serde_json::json;

use crate::dependencies::AgentProcessOwnership;
use crate::inbox::{BudgetTrip, WaitFold};
use crate::state::AppState;

/// How often, by default, the budget-pause worker passes over the sessions
/// paused by budget ([`crate::config::ServerConfig::budget_pause_poll_interval`]):
/// it releases those no cap blocks any more
/// ([`crate::budget_release::release_unblocked_pauses`]) and retires the
/// agent processes whose grace period has run out
/// ([`retire_paused_processes`]).
pub const BUDGET_PAUSE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// The notification kind of a budget-approval page. The routing contract's
/// kind for an exhausted quota or budget; the payload's `extras.type` says
/// which (`budget_approval_required`).
pub const BUDGET_APPROVAL_NOTIFICATION_KIND: NotificationKind = NotificationKind::QuotaExceeded;

/// The `extras.type` of a budget-approval page.
pub const BUDGET_APPROVAL_EXTRAS_TYPE: &str = "budget_approval_required";

/// The key of the cap a pause stands on: the sessions paused on one key are
/// one Smart Inbox item and one page.
///
/// A lifecycle window is one branch's or one campaign's, so its key names it:
/// a `per_branch` cap pauses only its own session, a `per_campaign` cap (of
/// the campaign, its role or its department) the campaign's sessions. A
/// calendar window of a role, a department or the organization is shared by
/// every campaign under it, so its key is the scope and window alone, and one
/// approval resumes them all (§ "Boundary 2", item 3: "for the campaign (or
/// higher scope)"). The branch and campaign scopes are named by their session
/// and campaign whatever their window.
pub fn pause_key(pause: &BudgetPauseState, session_id: &str, campaign: Option<&str>) -> String {
    ceiling_key(&pause.scope, &pause.window, session_id, campaign)
}

/// [`pause_key`] of the cap of `scope` (its wire name: `campaign`,
/// `role:<id>`, ...) over `window`, for session `session_id` of `campaign`:
/// the key a session paused on that cap stands on.
pub fn ceiling_key(scope: &str, window: &str, session_id: &str, campaign: Option<&str>) -> String {
    let campaign_or_session = campaign.unwrap_or(session_id);
    let owner = match (window, scope) {
        ("per_branch", _) | (_, "branch") => session_id,
        ("per_campaign", _) | (_, "campaign") => campaign_or_session,
        _ => "",
    };
    format!("{scope}|{window}|{owner}")
}

/// The key of one pause of a cap: [`pause_key`], the calendar window the
/// trip fell in, and the cap it tripped at. A later window, or a re-trip after
/// an approval raised the cap, is a new pause; another sibling tripping the
/// same cap in the same window is not.
pub fn episode_key(pause: &BudgetPauseState, key: &str) -> String {
    let window_start = SpendWindowKind::parse(&pause.window)
        .map(|window| {
            window.window_start_ms(i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX))
        })
        .unwrap_or(0);
    format!("budget-approval|{key}|{window_start}|{}", pause.limit_value)
}

/// The campaign (task) `session` belongs to, if any; `None` too when it
/// cannot be read, which only makes its pause its own item.
pub(crate) async fn session_campaign(state: &AppState, session: &Session) -> Option<String> {
    match crate::spend_dispatch::session_target(state, session).await {
        Ok(target) => target.campaign,
        Err(error) => {
            tracing::warn!(
                session_id = %session.id,
                "the campaign of a budget-paused session could not be read: {error}"
            );
            None
        }
    }
}

/// How many sessions and models the budget card lists.
const TOP_SPENDERS: usize = 5;

/// What consumed the window `pause` of `session` tripped, from the spend
/// ledger, for its Smart Inbox item (`InboxBudgetApproval::spend`). `None`
/// when the window names no ledger row, has no turns, or cannot be read
/// (logged): the item is still shown, without the breakdown.
pub(crate) async fn window_spend(
    state: &AppState,
    session: &Session,
    pause: &BudgetPauseState,
) -> Option<ah_rest_api_contract::InboxBudgetSpend> {
    let target = match crate::spend_dispatch::session_target(state, session).await {
        Ok(target) => target,
        Err(error) => {
            tracing::warn!(session_id = %session.id, "the spend window of a budget pause could not be resolved: {error}");
            return None;
        }
    };
    let key = crate::budget_approval::window_key(pause, &target, &session.id)?;
    match ah_local_db::SpendLedgerStore::new(state.db.pool())
        .window_shares(&target.org_id, &key)
        .await
    {
        Ok(shares) if shares.is_empty() => None,
        Ok(shares) => Some(summarize_spend(&shares, pause.unit == "usd")),
        Err(error) => {
            tracing::warn!(session_id = %session.id, %error, "the spend of a budget pause's window could not be read");
            None
        }
    }
}

/// The card's breakdown of a window's `shares`: the tokens by category, and
/// the top [`TOP_SPENDERS`] sessions and models, by cost when `by_cost` (a
/// USD cap) and by tokens otherwise, ties by id.
pub(crate) fn summarize_spend(
    shares: &[ah_local_db::SpendWindowShare],
    by_cost: bool,
) -> ah_rest_api_contract::InboxBudgetSpend {
    use ah_rest_api_contract::{BudgetSpendShare, BudgetTokenBreakdown, InboxBudgetSpend};
    let mut spend = InboxBudgetSpend::default();
    let mut sessions: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut models: HashMap<&str, (u64, u64)> = HashMap::new();
    for share in shares {
        let usage = &share.usage;
        let tokens = usage.total().unwrap_or(u64::MAX);
        spend.tokens = BudgetTokenBreakdown {
            uncached_input: spend.tokens.uncached_input.saturating_add(usage.uncached_input),
            cache_read: spend.tokens.cache_read.saturating_add(usage.cache_read),
            cache_write: spend.tokens.cache_write.saturating_add(
                usage
                    .cache_write_5m
                    .saturating_add(usage.cache_write_1h)
                    .saturating_add(usage.cache_write_default),
            ),
            output: spend.tokens.output.saturating_add(usage.output),
        };
        spend.cost_microdollars = spend.cost_microdollars.saturating_add(share.cost_microdollars);
        spend.unpriced_turns = spend.unpriced_turns.saturating_add(share.unpriced_turns);
        for (map, id) in [
            (&mut sessions, share.session_id.as_str()),
            (&mut models, share.model.as_str()),
        ] {
            let entry = map.entry(id).or_default();
            entry.0 = entry.0.saturating_add(tokens);
            entry.1 = entry.1.saturating_add(share.cost_microdollars);
        }
    }
    let top = |map: HashMap<&str, (u64, u64)>| {
        let mut list: Vec<BudgetSpendShare> = map
            .into_iter()
            .map(|(id, (tokens, cost_microdollars))| BudgetSpendShare {
                id: id.to_string(),
                tokens,
                cost_microdollars,
            })
            .collect();
        list.sort_by(|a, b| {
            let key = |share: &BudgetSpendShare| {
                if by_cost {
                    (share.cost_microdollars, share.tokens)
                } else {
                    (share.tokens, share.cost_microdollars)
                }
            };
            key(b).cmp(&key(a)).then_with(|| a.id.cmp(&b.id))
        });
        list.truncate(TOP_SPENDERS);
        list
    };
    spend.top_sessions = top(sessions);
    spend.top_models = top(models);
    spend
}

/// Start the coordinator (module docs). It runs for the server's lifetime.
pub fn start_budget_pause_coordinator(state: &AppState) -> tokio::task::JoinHandle<()> {
    // Subscribe before spawning, so no trip published once this returns is
    // missed.
    let mut trips = state.inbox.budget_trips();
    let state = state.clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match trips.recv().await {
                Ok(trip) => {
                    if let Err(error) = handle_trip(&state, &trip).await {
                        tracing::warn!(
                            session_id = %trip.session_id,
                            "a budget trip could not be handled: {error:#}"
                        );
                    }
                }
                Err(RecvError::Lagged(missed)) => tracing::warn!(
                    missed,
                    "the budget-pause coordinator fell behind and missed trips; their sessions \
                     are not moved to paused_by_budget"
                ),
                Err(RecvError::Closed) => break,
            }
        }
    })
}

/// Start the budget-pause worker, the server's `paused-process retirer`
/// dependency task (`specs/Spend-Circuit-Breakers.md` §
/// "`SessionStatus::PausedByBudget`", the paused-process retirement, and
/// § "Release when no cap blocks"): when the server starts and then every
/// [`crate::config::ServerConfig::budget_pause_poll_interval`], at the wall
/// clock, it releases the paused sessions no cap blocks any more
/// ([`crate::budget_release::release_unblocked_pauses`]), then retires the
/// idle agent processes of the sessions still paused whose grace period has
/// run out ([`retire_paused_processes`]). It runs for the server's lifetime.
///
/// Releasing first means a released session's process is resumed, not
/// retired. The pass at start completes an approval whose commit the server
/// outlived without resuming its sessions: their ceiling no longer blocks
/// them.
pub fn start_paused_process_retirer(state: &AppState) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    tokio::spawn(async move {
        // The first tick completes at once: the pass at start.
        let mut interval = tokio::time::interval(state.config.budget_pause_poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            if let Err(error) = Box::pin(crate::budget_release::release_unblocked_pauses(
                &state, now_ms,
            ))
            .await
            {
                tracing::warn!(
                    "the release of budget pauses no cap blocks could not list the paused \
                     sessions: {error}"
                );
            }
            if let Err(error) = Box::pin(retire_paused_processes(&state, now_ms)).await {
                tracing::warn!(
                    "the paused-process retirement could not list the paused sessions: {error}"
                );
            }
        }
    })
}

/// Retire the idle agent process of every session paused by budget whose
/// grace period, `[spend] paused_process_retire_after_secs` of its effective
/// policy (default 5400), has run out since its trip with no approval
/// (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`").
///
/// Only a process this server's task controller runs
/// ([`AgentProcessOwnership::DaemonManaged`]) is retired, through
/// [`crate::dependencies::TaskController::retire_agent_process`], which
/// keeps the session's workspace, snapshots and history and writes no
/// status: the session stays `paused_by_budget`, and an approval resumes it
/// through the dormant continuation on a fresh process
/// (`crate::budget_approval`'s wake). A session with no live process, or one
/// launched outside this server (`External`), is left as it is, so each
/// process is retired once. A server with no task controller runs no agent
/// processes and retires nothing. Returns the sessions whose process was
/// retired; one that fails is logged and tried again at the next pass.
pub async fn retire_paused_processes(state: &AppState, now_ms: i64) -> anyhow::Result<Vec<String>> {
    let Some(controller) = state.task_controller.clone() else {
        return Ok(Vec::new());
    };
    let paused = state
        .session_store
        .list_sessions(&ah_rest_api_contract::FilterQuery {
            status: Some(SessionStatus::PausedByBudget.to_string()),
            ..ah_rest_api_contract::FilterQuery::default()
        })
        .await?;
    let mut retired = Vec::new();
    for session in paused.iter().filter(|session| session.status == SessionStatus::PausedByBudget) {
        match Box::pin(retire_if_due(state, controller.as_ref(), session, now_ms)).await {
            Ok(true) => retired.push(session.id.clone()),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                session_id = %session.id,
                "the agent process of a session paused by budget could not be retired: {error:#}"
            ),
        }
    }
    Ok(retired)
}

/// The lock that serializes, for one session, the retirement of its agent
/// process ([`retire_paused_processes`]) against an approval's resume of it
/// (`crate::budget_approval`, which holds it from reading the process's
/// ownership until it has moved the session out of `paused_by_budget`).
///
/// Without it an approval landing between the retirement's read of the
/// session and its retirement of the process would resume the session into
/// its live process, which the retirement then ends: the approved session
/// would be `running` with no process. Under the lock, either the retirement
/// ends the process first and the approval finds none and resumes the session
/// through the dormant continuation, or the approval moves the session first
/// and the retirement, re-reading it, leaves the process alone.
pub(crate) async fn process_retirement_lock(session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let lock = {
        let mut registry = LOCKS
            .get_or_init(|| StdMutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Forget the locks nobody holds or waits for (the registry's own
        // reference is their only one), so the registry holds only the
        // sessions being retired or resumed right now.
        registry.retain(|_, lock| Arc::strong_count(lock) > 1);
        Arc::clone(registry.entry(session_id.to_string()).or_default())
    };
    lock.lock_owned().await
}

/// [`retire_paused_processes`] for one session: whether its process was
/// retired now.
async fn retire_if_due(
    state: &AppState,
    controller: &dyn crate::dependencies::TaskController,
    session: &Session,
    now_ms: i64,
) -> anyhow::Result<bool> {
    // Everything below runs under the session's retirement lock, so an
    // approval's resume of this session is either wholly before it (and the
    // status read below sees it) or wholly after it (and finds no process).
    let _serialized = process_retirement_lock(&session.id).await;
    // A session with no live process of this server's (already retired,
    // never launched here, or held by a terminal) has nothing to retire.
    if controller.agent_process_ownership(&session.id).await != AgentProcessOwnership::DaemonManaged
    {
        return Ok(false);
    }
    // The listing may be stale: an approval may have resumed the session
    // before this pass took the lock. Its process is then the approved
    // session's, and is kept.
    let still_paused = state
        .session_store
        .get_session(&session.id)
        .await?
        .is_some_and(|now| now.session.status == SessionStatus::PausedByBudget);
    if !still_paused {
        return Ok(false);
    }
    let history = crate::handlers::sessions::load_session_history(
        state.session_store.as_ref(),
        state.config.recordings_dir.as_deref(),
        &session.id,
        "budget_pause_retire",
    )
    .await;
    let Some(pause) = WaitFold::of(&history)
        .waiting_in(Some(&session.status))
        .filter(|waiting| waiting.kind == ah_inbox::InboxItemKind::BudgetApprovalRequired)
        .and_then(|waiting| waiting.budget.clone())
    else {
        return Ok(false);
    };
    let target = crate::spend_dispatch::session_target(state, session)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let caps = Box::pin(crate::spend_dispatch::scope_caps(state, &target, &[]))
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let grace_ms = i64::try_from(caps.paused_process_retire_after_secs.saturating_mul(1_000))
        .unwrap_or(i64::MAX);
    let tripped_at_ms = i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX);
    if now_ms < tripped_at_ms.saturating_add(grace_ms) {
        return Ok(false);
    }
    let retired = controller.retire_agent_process(&session.id).await?;
    if retired {
        tracing::info!(
            session_id = %session.id,
            scope = %pause.scope,
            window = %pause.window,
            tripped_at_ms,
            grace_secs = caps.paused_process_retire_after_secs,
            "retired the idle agent process of a session paused by budget; an approval resumes it \
             on a fresh process"
        );
    }
    Ok(retired)
}

/// What [`handle_trip`] did, for its caller's log and its tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TripOutcome {
    /// The session is gone, has ended, or a later approval or resume already
    /// released the trip: nothing was done.
    Ignored,
    /// The session is paused; `escalated_to` is the person paged, if one was.
    Paused { escalated_to: Option<String> },
}

/// Pause the session of `trip` and route its escalation (module docs).
pub async fn handle_trip(state: &AppState, trip: &BudgetTrip) -> anyhow::Result<TripOutcome> {
    let Some(internal) = state.session_store.get_session(&trip.session_id).await? else {
        return Ok(TripOutcome::Ignored);
    };
    if internal.session.status.is_terminal() {
        return Ok(TripOutcome::Ignored);
    }
    // The pause the session's own timeline holds: a trip replayed after the
    // approval or resume that released it pauses nothing.
    let history = crate::handlers::sessions::load_session_history(
        state.session_store.as_ref(),
        state.config.recordings_dir.as_deref(),
        &trip.session_id,
        "budget_pause_trip",
    )
    .await;
    let Some(pause) = WaitFold::of(&history)
        .waiting()
        .filter(|waiting| waiting.kind == ah_inbox::InboxItemKind::BudgetApprovalRequired)
        .and_then(|waiting| waiting.budget.clone())
    else {
        return Ok(TripOutcome::Ignored);
    };

    // A trip decided against a ceiling that an approval has raised since is
    // stale (a refusal racing the approval): the session stays as it is.
    if crate::budget_approval::trip_predates_approval(state, &internal.session, &pause).await? {
        return Ok(TripOutcome::Ignored);
    }

    // One conditional write: a status another writer set meanwhile (a stop,
    // a terminal status) is never overwritten by the pause.
    if !state
        .session_store
        .transition_session_status(
            &trip.session_id,
            &pausable_statuses(),
            SessionStatus::PausedByBudget,
        )
        .await?
    {
        let now = state.session_store.get_session(&trip.session_id).await?;
        if now.as_ref().map(|now| &now.session.status) != Some(&SessionStatus::PausedByBudget) {
            return Ok(TripOutcome::Ignored);
        }
    }

    let escalated_to = escalate(state, &internal.session, &pause).await?;
    Ok(TripOutcome::Paused { escalated_to })
}

/// The statuses a trip moves to `paused_by_budget`: every status that has not
/// ended and is not already that pause.
fn pausable_statuses() -> Vec<SessionStatus> {
    SessionStatus::all()
        .iter()
        .filter(|status| !status.is_terminal() && **status != SessionStatus::PausedByBudget)
        .cloned()
        .collect()
}

/// Page the primary approver of `pause`, once per pause of its cap. Returns
/// the person paged, `None` when nobody was (no organization context, nobody
/// in the chain with room in their envelope, no notification store, or the
/// pause was already paged).
async fn escalate(
    state: &AppState,
    session: &Session,
    pause: &BudgetPauseState,
) -> anyhow::Result<Option<String>> {
    let tenant = crate::spend_dispatch::session_tenant(session)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let org_id = tenant.org_id().as_str().to_string();
    let workspace = std::path::Path::new(&session.workspace.mount_path);
    let workspace = (!session.workspace.mount_path.is_empty()).then_some(workspace);
    let campaign = session_campaign(state, session).await;
    let key = pause_key(pause, &session.id, campaign.as_deref());
    // Each of the cases that page nobody is logged with the pause it is
    // about (`specs/Spend-Circuit-Breakers.md` § "Smart Inbox Escalation &
    // Notification Routing" item 2).
    let org = match crate::config::resolve_session_org_context(&state.db, &org_id, workspace).await
    {
        Ok(Some(org)) => org,
        // A solo workspace has no chain: the local operator holds every
        // grant, and the Smart Inbox item is their prompt.
        Ok(None) => {
            tracing::info!(
                session_id = %session.id,
                pause_key = %key,
                scope = %pause.scope,
                window = %pause.window,
                unit = %pause.unit,
                "the workspace has no [org], so its operator holds spend.approve and nobody is \
                 paged; the Smart Inbox item is the prompt"
            );
            return Ok(None);
        }
        Err(error) => {
            tracing::warn!(
                session_id = %session.id,
                pause_key = %key,
                "the organization context of a budget-paused session could not be resolved, so \
                 nobody is paged: {error:#}"
            );
            return Ok(None);
        }
    };

    let episode = episode_key(pause, &key);
    // One page per pause, whoever it went to: an approver whose envelope
    // filled between two siblings' trips must not make the pause page the
    // next person in the chain as well. The idempotency key is unique per
    // tenant, so it is looked up across every recipient.
    if let Some(store) = state.notification_routes.as_ref() {
        if store.find_by_idempotency_key(&org_id, &episode).await?.is_some() {
            return Ok(None);
        }
    }

    let month_start = SpendWindowKind::Monthly.window_start_ms(now_ms_i64());
    let ledger = ah_local_db::SpendLedgerStore::new(state.db.pool());
    let mut used = HashMap::new();
    for person in org.escalation_people(RequestCategory::SpendApprove) {
        let approved = ledger.approved_usd_microdollars_since(&org_id, person, month_start).await?;
        used.insert(person.to_string(), approved);
    }
    let Some((person, user_id)) = primary_approver(&org, pause, &used) else {
        tracing::warn!(
            session_id = %session.id,
            pause_key = %key,
            scope = %pause.scope,
            window = %pause.window,
            unit = %pause.unit,
            suggested_top_up = pause.suggested_top_up,
            "nobody in the spend.approve escalation chain covers the suggested top-up (no room \
             in their monthly envelope, or no account to page), so nobody is paged; the Smart \
             Inbox item is the only prompt"
        );
        return Ok(None);
    };

    let Some(router) = crate::notification_routes::in_process_router(state, &org_id) else {
        tracing::info!(
            session_id = %session.id,
            pause_key = %key,
            scope = %pause.scope,
            window = %pause.window,
            unit = %pause.unit,
            "no notification store is wired, so nobody is paged: the budget pause is in the \
             Smart Inbox but not pushed"
        );
        return Ok(None);
    };
    let recipient = NotificationRecipient::User(user_id);

    let urgency = if session.priority == ah_domain_types::SessionPriority::Urgent {
        Urgency::Critical
    } else {
        Urgency::High
    };
    let notification = NewNotification {
        recipient,
        kind: BUDGET_APPROVAL_NOTIFICATION_KIND,
        urgency,
        source: NotificationSource::Infrastructure {
            component: "spend-circuit-breaker".to_string(),
        },
        // Every word of it is the server's: scope, window and amounts.
        trust: Trust::Substrate,
        payload: NotificationPayload {
            title: format!(
                "Budget approval needed: {} {} cap reached",
                pause.scope, pause.window
            ),
            body: Some(format!(
                "Session {} is paused by budget: {} {} spent {} of {} {}. Approve +{} with \
                 `ah session resume {} --approve-budget` or from the Smart Inbox.",
                session.id,
                pause.scope,
                pause.window,
                display_amount(&pause.unit, pause.spent_value),
                display_amount(&pause.unit, pause.limit_value),
                pause.unit,
                display_amount(&pause.unit, pause.suggested_top_up),
                session.id,
            )),
            body_format: ContentFormat::Text,
            attachments: Vec::new(),
            extras: json!({
                "type": BUDGET_APPROVAL_EXTRAS_TYPE,
                "sessionId": session.id,
                "campaignId": campaign,
                "person": person,
                "pause": pause,
            }),
        },
        // Approvals arrive through the approve-budget surfaces, not as a
        // response to the page.
        expect_response: false,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(key),
        idempotency_key: Some(episode),
    };
    router.publish(notification).await?;
    Ok(Some(person))
}

/// The primary approver of `pause` in `org`: the first person of the
/// `spend.approve` escalation chain, in chain order, whose monthly envelope
/// has room for the suggested top-up after `used` (microdollars approved this
/// month, by person) and who is bound to an account to deliver to. Returns
/// the person and that account.
///
/// An `"unlimited"` envelope always has room. An amount has room for a USD
/// top-up no larger than what is left of it. A token or subscription-window
/// top-up has no USD figure, so, as for any spend of unspecified amount
/// (`ah_org_context::MonthlyUsd::covers`), only an unlimited envelope is
/// known to cover it. A person with no envelope has no `spend.approve`
/// authority.
pub fn primary_approver(
    org: &OrgContext,
    pause: &BudgetPauseState,
    used: &HashMap<String, u64>,
) -> Option<(String, String)> {
    org.escalation_people(RequestCategory::SpendApprove)
        .into_iter()
        .find_map(|person| {
            let covers = match org.spend_envelope(person)? {
                MonthlyUsd::Unlimited => true,
                MonthlyUsd::Amount(monthly_usd) if pause.unit == "usd" => {
                    let envelope = usd_to_microdollars(monthly_usd);
                    let used = used.get(person).copied().unwrap_or(0);
                    envelope.saturating_sub(used) >= pause.suggested_top_up
                }
                MonthlyUsd::Amount(_) => false,
            };
            if !covers {
                return None;
            }
            let account = org
                .people
                .iter()
                .find(|candidate| candidate.id == person)
                .and_then(|candidate| candidate.ah_user_ids.as_ref())
                .and_then(|ids| ids.first())?;
            Some((person.to_string(), account.clone()))
        })
}

/// A USD envelope in whole microdollars, rounded down (an envelope is never
/// read as larger than it is). Negative or non-finite amounts are zero.
fn usd_to_microdollars(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    // Saturates at u64::MAX for an absurd envelope, which still covers.
    (usd * 1_000_000.0).floor() as u64
}

/// An amount of `unit` for a person to read: dollars for `usd`.
fn display_amount(unit: &str, value: u64) -> String {
    match unit {
        "usd" => format!("${:.2}", value as f64 / 1_000_000.0),
        _ => value.to_string(),
    }
}

fn now_ms_i64() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    //! The pure halves of the coordinator: the consolidation keys and the
    //! primary approver. No mocks; the organization context is parsed from
    //! the same configuration shape the server resolves.
    use super::*;

    fn pause(scope: &str, window: &str, unit: &str, limit: u64, spent: u64) -> BudgetPauseState {
        BudgetPauseState {
            tripped_at_ms: 1_800_000_000_000,
            scope: scope.to_string(),
            window: window.to_string(),
            unit: unit.to_string(),
            limit_value: limit,
            spent_value: spent,
            suggested_top_up: BudgetPauseState::suggested_top_up_for(limit, spent),
        }
    }

    #[test]
    fn siblings_of_a_campaign_share_a_key_and_branches_do_not() {
        let campaign = pause("campaign", "per_campaign", "usd", 10_000_000, 10_100_000);
        assert_eq!(
            pause_key(&campaign, "a", Some("task-1")),
            pause_key(&campaign, "b", Some("task-1"))
        );
        assert_ne!(
            pause_key(&campaign, "a", Some("task-1")),
            pause_key(&campaign, "a", Some("task-2"))
        );
        let role_campaign = pause("role:implementation", "per_campaign", "usd", 1, 2);
        assert_eq!(
            pause_key(&role_campaign, "a", Some("task-1")),
            "role:implementation|per_campaign|task-1"
        );
        let branch = pause("role:implementation", "per_branch", "usd", 1, 2);
        assert_ne!(
            pause_key(&branch, "a", Some("task-1")),
            pause_key(&branch, "b", Some("task-1"))
        );
        // A calendar window of a shared scope spans campaigns.
        let org = pause("org", "daily", "tokens", 1, 2);
        assert_eq!(
            pause_key(&org, "a", Some("task-1")),
            pause_key(&org, "b", Some("task-2"))
        );
    }

    #[test]
    fn a_new_window_or_a_raised_cap_is_a_new_episode() {
        let first = pause("org", "daily", "usd", 10, 11);
        let key = pause_key(&first, "a", None);
        let mut next_day = first.clone();
        next_day.tripped_at_ms += 24 * 3_600 * 1_000;
        let mut raised = first.clone();
        raised.limit_value = 20;
        assert_ne!(episode_key(&first, &key), episode_key(&next_day, &key));
        assert_ne!(episode_key(&first, &key), episode_key(&raised, &key));
        let mut sibling = first.clone();
        sibling.tripped_at_ms += 60_000;
        assert_eq!(episode_key(&first, &key), episode_key(&sibling, &key));
    }

    fn org() -> OrgContext {
        let config: ah_config_types::org::OrgConfig = serde_json::from_value(json!({
            "roles": [
                { "id": "founder", "grants": ["*"] },
                { "id": "product-owner", "grants": ["spend.approve"] },
                { "id": "contributor", "grants": ["task.create"] }
            ],
            "people": [
                { "id": "maria", "roles": ["product-owner"], "ah-user-ids": ["user-maria"] },
                { "id": "zahary", "roles": ["founder"], "ah-user-ids": ["user-zahary"] },
                { "id": "sam", "roles": ["contributor"], "ah-user-ids": ["user-sam"] }
            ],
            "escalation": { "spend.approve": ["product-owner", "founder"], "default": ["contributor"] },
            "spend": {
                "founder": { "monthly-usd": "unlimited" },
                "product-owner": { "monthly-usd": 500 },
                "contributor": { "monthly-usd": 1000 }
            }
        }))
        .expect("org config");
        OrgContext::from_config(Some(&config)).expect("org context")
    }

    #[test]
    fn the_first_person_with_room_in_the_envelope_is_the_primary_approver() {
        let org = org();
        // $10 cap, $10.04 spent: the suggested top-up is $2.54.
        let usd = pause("campaign", "per_campaign", "usd", 10_000_000, 10_040_000);
        assert_eq!(
            primary_approver(&org, &usd, &HashMap::new()),
            Some(("maria".to_string(), "user-maria".to_string()))
        );
        // Maria has approved $498 this month: $2 is left, short of $2.54.
        let used = HashMap::from([("maria".to_string(), 498_000_000)]);
        assert_eq!(
            primary_approver(&org, &usd, &used),
            Some(("zahary".to_string(), "user-zahary".to_string()))
        );
        // A token top-up has no USD figure: only an unlimited envelope covers it.
        let tokens = pause("campaign", "per_campaign", "tokens", 1_000, 1_100);
        assert_eq!(
            primary_approver(&org, &tokens, &HashMap::new()),
            Some(("zahary".to_string(), "user-zahary".to_string()))
        );
        // The default chain (the contributor's) is never consulted for spend.approve.
        let huge = pause(
            "campaign",
            "per_campaign",
            "usd",
            4_000_000_000,
            4_000_000_000,
        );
        assert_eq!(
            primary_approver(&org, &huge, &HashMap::new()).map(|(person, _)| person),
            Some("zahary".to_string())
        );
    }

    #[test]
    fn the_card_ranks_spenders_by_the_tripped_unit() {
        use ah_domain_types::spend::SpendTurnUsage;
        let share =
            |session: &str, model: &str, uncached: u64, cost: u64| ah_local_db::SpendWindowShare {
                session_id: session.to_string(),
                model: model.to_string(),
                usage: SpendTurnUsage {
                    uncached_input: uncached,
                    cache_write_5m: 1,
                    cache_write_default: 2,
                    ..SpendTurnUsage::default()
                },
                cost_microdollars: cost,
                unpriced_turns: 0,
            };
        // `a` spends the most tokens, `b` the most money; `a` ran on two
        // models.
        let shares = [
            share("a", "m1", 900, 10),
            share("a", "m2", 100, 10),
            share("b", "m1", 10, 500),
        ];
        let by_cost = summarize_spend(&shares, true);
        let ids = |list: &[ah_rest_api_contract::BudgetSpendShare]| {
            list.iter().map(|share| share.id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&by_cost.top_sessions), ["b", "a"]);
        assert_eq!(ids(&by_cost.top_models), ["m1", "m2"]);
        assert_eq!(by_cost.tokens.uncached_input, 1_010);
        assert_eq!(by_cost.tokens.cache_write, 9, "the lifetimes are summed");
        assert_eq!(by_cost.cost_microdollars, 520);
        let by_tokens = summarize_spend(&shares, false);
        assert_eq!(ids(&by_tokens.top_sessions), ["a", "b"]);
        assert_eq!(by_tokens.top_sessions[0].tokens, 1_006);
        // At most five of each.
        let many: Vec<_> =
            (0..8).map(|i| share(&format!("s{i}"), &format!("m{i}"), i, i)).collect();
        assert_eq!(summarize_spend(&many, true).top_sessions.len(), 5);
    }
}
