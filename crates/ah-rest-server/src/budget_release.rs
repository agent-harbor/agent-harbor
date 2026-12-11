// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The release of a budget pause once no cap blocks it
//! (`specs/Spend-Circuit-Breakers.md` § "Release when no cap blocks";
//! milestone M5).
//!
//! A `paused_by_budget` session resumes by itself once none of its current
//! caps blocks its next turn: the window it was paused by rolled over (a
//! `daily`, `weekly` or `monthly` window reached its next UTC calendar
//! instance), or its effective policy no longer caps that window in the
//! tripped unit, or an approval raised the ceiling and the server stopped
//! before it resumed the session.
//!
//! # What blocks a session
//!
//! [`blocking_cap`] asks the session's own turn gate
//! ([`crate::spend_dispatch::session_turn_gate`]: every policy cap a turn of
//! the session is weighed against, plus its task's own ceiling, each raised
//! by the window's approved top-ups) whether it would refuse the next turn
//! for a spent cap, in the window instances of the time given, reading the
//! same ledger rollups the proxies' gate reads. Only a spent USD or token
//! cap blocks: the gate's other refusals (an exhausted subscription window,
//! an unpriced model) concern a turn's account or model, not the session.
//! The next turn's account is not known, so a USD cap is weighed as it is
//! for a turn billed per token, which `quota_only` accounting does not
//! exempt.
//!
//! # The release
//!
//! A session no cap blocks has its hold cleared
//! ([`crate::budget_approval::resume_with`]): one conditional write takes it
//! out of `paused_by_budget`, then it gets `BudgetConstraintExpired` (the
//! scope, window and unit of the trip), which releases its Smart Inbox item,
//! and `SessionResumed` (deliverer `system`), and it is woken as an
//! approval's resume wakes it. No `spend_budget_overrides` row is written.
//! The open page of the pause is retracted once no session stays paused on
//! its ceiling ([`crate::budget_pause::pause_key`]). The write is the one an
//! approval's resume does, under the same per-session lock, so of a release
//! and an approval of the same pause exactly one resumes the session.
//!
//! A session one of its caps still blocks stays paused, and its pause, item
//! and page are left as they are.
//!
//! # When it runs
//!
//! - The budget-pause worker's pass ([`release_unblocked_pauses`],
//!   `crate::budget_pause::start_paused_process_retirer`), when the server
//!   starts and then every
//!   [`crate::config::ServerConfig::budget_pause_poll_interval`]: a rolled
//!   over window, a changed policy, and an approval the server outlived are
//!   found by it.
//! - A plain resume, a prompt or a Manager decision that reaches a
//!   `paused_by_budget` session ([`admit_continuation`]): the session's caps
//!   are weighed at once, and it is released with the siblings paused on the
//!   same ceiling, or the request is refused with
//!   `409 session_paused_by_budget` naming the cap that blocks.
//! - An approval of a ceiling no current cap caps any more
//!   ([`release_uncapped`]): there is nothing to approve, so the session is
//!   released instead.
//!
//! An approval that raises a ceiling resumes the sessions paused on it
//! itself (`crate::budget_approval`).

use std::collections::BTreeSet;

use ah_llm_cost::{SpendRefusal, TurnRequest};
use ah_rest_api_contract::budget_approval::NOT_PAUSED_BY_BUDGET;
use ah_rest_api_contract::{
    BudgetPauseState, FilterQuery, Session, SessionBudgetConstraintExpiredEvent, SessionDeliverer,
    SessionEvent, SessionStatus,
};
use axum::http::StatusCode;

use crate::budget_approval::PausedSession;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The cap that blocks `session`'s next turn at `now_ms`, if any: the most
/// used spent USD or token cap of its turn gate (module docs), as the
/// [`BudgetPauseState`] a trip of it would carry (`tripped_at_ms` is
/// `now_ms`). `None` when no cap blocks it.
pub(crate) async fn blocking_cap(
    state: &AppState,
    session: &Session,
    now_ms: i64,
) -> ServerResult<Option<BudgetPauseState>> {
    let gate = Box::pin(crate::spend_dispatch::session_turn_gate(state, session)).await?;
    // A turn of no model and no account: the gate's cap checks come first
    // and decide on committed spend alone; what follows them (the
    // subscription window, the price of the model) is not about the session
    // and is ignored below.
    let probe = TurnRequest {
        model: "",
        prompt_tokens: 0,
        on: None,
        subscription: None,
    };
    let admission = gate
        .admit(&probe, now_ms)
        .await
        .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))?;
    let Some(SpendRefusal::BudgetExhausted(spent)) = admission.refusal() else {
        return Ok(None);
    };
    Ok(Some(BudgetPauseState {
        tripped_at_ms: u64::try_from(now_ms).unwrap_or_default(),
        scope: ah_spend_gate::scope_name(spent.scope_kind, &spent.scope_id),
        window: spent.window.as_str().to_string(),
        unit: spent.unit.as_str().to_string(),
        limit_value: spent.limit,
        spent_value: spent.spent,
        suggested_top_up: BudgetPauseState::suggested_top_up_for(spent.limit, spent.spent),
    }))
}

/// What re-weighing one paused session found.
#[derive(Debug)]
pub(crate) enum Reevaluation {
    /// The session is not paused by budget, or holds no pause in its
    /// timeline: nothing was done.
    NotPaused,
    /// A cap blocks it (`cap`): it stays paused on `paused`.
    Blocked {
        cap: BudgetPauseState,
        paused: Box<PausedSession>,
    },
    /// No cap blocked it. `released` says whether this call took it out of
    /// `paused_by_budget` (`false`: an approval, or another release, did so
    /// first, and this one recorded nothing).
    Clear {
        paused: Box<PausedSession>,
        released: bool,
    },
}

/// Re-weigh `session` (as listed, possibly stale) at `now_ms` and release
/// it when no cap blocks it (module docs). With `ceiling`, only a session
/// paused on that ceiling ([`crate::budget_pause::pause_key`]) is weighed;
/// any other is [`Reevaluation::NotPaused`].
pub(crate) async fn reevaluate(
    state: &AppState,
    session: &Session,
    now_ms: i64,
    ceiling: Option<&str>,
) -> ServerResult<Reevaluation> {
    let Some(paused) = Box::pin(crate::budget_approval::paused_session(state, session)).await?
    else {
        return Ok(Reevaluation::NotPaused);
    };
    if ceiling.is_some_and(|key| key != paused.key) {
        return Ok(Reevaluation::NotPaused);
    }
    if let Some(cap) = blocking_cap(state, session, now_ms).await? {
        return Ok(Reevaluation::Blocked {
            cap,
            paused: Box::new(paused),
        });
    }
    // The release's events are stamped with the time the caps were weighed
    // at, so they follow the trip they release.
    let at = u64::try_from(now_ms).unwrap_or_default();
    let expired = SessionEvent::BudgetConstraintExpired(
        SessionBudgetConstraintExpiredEvent::of_pause(&paused.pause, at),
    );
    let (report, released) = Box::pin(crate::budget_approval::resume_with(
        state,
        &session.id,
        expired,
        SessionDeliverer::System,
        at,
        &release_message(&paused.pause),
    ))
    .await;
    if released {
        tracing::info!(
            target: "ah_audit",
            event = "budget_constraint_expired",
            session_id = %session.id,
            scope = %paused.pause.scope,
            window = %paused.pause.window,
            unit = %paused.pause.unit,
            status = %report.status,
            woken = report.woken,
            "no cap blocks a session paused by budget any more; its hold is cleared"
        );
    }
    Ok(Reevaluation::Clear {
        paused: Box::new(paused),
        released,
    })
}

/// The continuation a released session's agent is handed.
fn release_message(pause: &BudgetPauseState) -> String {
    format!(
        "No spend cap blocks this session any more: the {} {} {} ceiling that paused it has \
         rolled over to a new window or is no longer capped. Continue the task from where you \
         stopped.",
        pause.scope, pause.window, pause.unit
    )
}

/// Which paused sessions a pass weighs.
#[derive(Clone, Copy)]
enum PassScope<'a> {
    /// Every session paused by budget, of every tenant.
    All,
    /// The sessions of organization `org_id` paused on ceiling `key`
    /// ([`crate::budget_pause::pause_key`]), one of which was released just
    /// before the pass.
    Ceiling { org_id: &'a str, key: &'a str },
}

/// The pass of the budget-pause worker: release every session paused by
/// budget that no cap blocks at `now_ms` (module docs). Returns the sessions
/// it released; one that cannot be weighed is logged and weighed again at
/// the next pass.
pub async fn release_unblocked_pauses(
    state: &AppState,
    now_ms: i64,
) -> anyhow::Result<Vec<String>> {
    pass(state, now_ms, PassScope::All).await
}

async fn pass(state: &AppState, now_ms: i64, scope: PassScope<'_>) -> anyhow::Result<Vec<String>> {
    let filters = FilterQuery {
        status: Some(SessionStatus::PausedByBudget.to_string()),
        ..FilterQuery::default()
    };
    let listed = match scope {
        PassScope::All => state.session_store.list_sessions(&filters).await?,
        PassScope::Ceiling { org_id, .. } => {
            state
                .session_store
                .list_sessions_for_tenant(
                    &filters,
                    org_id,
                    crate::handlers::sessions::allow_unscoped_sessions(state),
                )
                .await?
        }
    };
    let mut released = Vec::new();
    // The ceilings (organization, pause key) a released session stood on,
    // and those a session stays paused on: a page is retracted only when no
    // session stays paused on its ceiling.
    let mut cleared = BTreeSet::new();
    let mut held = BTreeSet::new();
    let ceiling = match scope {
        PassScope::All => None,
        PassScope::Ceiling { org_id, key } => {
            cleared.insert((org_id.to_string(), key.to_string()));
            Some(key)
        }
    };
    for session in listed.iter().filter(|session| session.status == SessionStatus::PausedByBudget) {
        match Box::pin(reevaluate(state, session, now_ms, ceiling)).await {
            Ok(Reevaluation::Clear {
                paused,
                released: true,
            }) => {
                released.push(session.id.clone());
                cleared.insert((paused.target.org_id.clone(), paused.key.clone()));
            }
            Ok(Reevaluation::Clear { .. } | Reevaluation::NotPaused) => {}
            Ok(Reevaluation::Blocked { cap, paused }) => {
                held.insert((paused.target.org_id.clone(), paused.key.clone()));
                tracing::debug!(
                    session_id = %session.id,
                    scope = %cap.scope,
                    window = %cap.window,
                    unit = %cap.unit,
                    "a session paused by budget stays paused: a cap blocks it"
                );
            }
            Err(error) => tracing::warn!(
                session_id = %session.id,
                %error,
                "a session paused by budget could not be weighed for its release"
            ),
        }
    }
    for (org_id, key) in cleared.difference(&held) {
        crate::budget_approval::retract_pages(state, org_id, key).await;
    }
    Ok(released)
}

/// Before a plain resume, a prompt or a Manager decision is delivered to
/// `session`: when it is `paused_by_budget`, weigh its caps now. A cap that
/// blocks it refuses the request with `409 session_paused_by_budget` naming
/// that cap; otherwise the session is released, with the sessions paused on
/// the same ceiling, and its status after the release is returned for the
/// request to carry on from. A session that no release moved out of
/// `paused_by_budget` (its status write failed, or it was paused again) is
/// refused as one a cap blocks. `Ok(None)` for a session that is not paused
/// by budget.
pub(crate) async fn admit_continuation(
    state: &AppState,
    session: &Session,
) -> ServerResult<Option<SessionStatus>> {
    if session.status != SessionStatus::PausedByBudget {
        return Ok(None);
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let evaluation = match Box::pin(reevaluate(state, session, now_ms, None)).await {
        Ok(evaluation) => evaluation,
        // The caps could not be weighed: the pause holds, as it did before
        // anything weighed them.
        Err(error) => {
            tracing::warn!(
                session_id = %session.id,
                %error,
                "the caps of a session paused by budget could not be weighed; the request is refused"
            );
            return Err(crate::budget_approval::paused_by_budget_refusal(
                &session.id,
                None,
            ));
        }
    };
    match evaluation {
        Reevaluation::Blocked { cap, .. } => Err(crate::budget_approval::paused_by_budget_refusal(
            &session.id,
            Some(&cap),
        )),
        // A `paused_by_budget` row whose timeline holds no pause: nothing
        // names a cap to weigh, so it is refused as before, unnamed.
        Reevaluation::NotPaused => Err(crate::budget_approval::paused_by_budget_refusal(
            &session.id,
            None,
        )),
        Reevaluation::Clear { paused, .. } => {
            // The siblings stand on the same ceiling, which no longer blocks
            // this session; each is weighed on its own caps.
            if let Err(error) = Box::pin(pass(
                state,
                now_ms,
                PassScope::Ceiling {
                    org_id: &paused.target.org_id,
                    key: &paused.key,
                },
            ))
            .await
            {
                tracing::warn!(
                    session_id = %session.id,
                    %error,
                    "the sessions paused on the ceiling of a released session could not be listed"
                );
            }
            // Released by this call or by an approval that came first: the
            // request carries on from what the session is now.
            let now = state
                .session_store
                .get_session(&session.id)
                .await
                .map_err(|error| ServerError::Internal(error.to_string()))?
                .ok_or_else(|| ServerError::SessionNotFound(session.id.clone()))?;
            // Still paused by budget: the release's status write failed, or
            // the session was paused again between the weighing and the
            // write. Nothing released it, so the request is refused as any
            // request reaching a paused session is, never answered as if it
            // had resumed it.
            if now.session.status == SessionStatus::PausedByBudget {
                return Err(crate::budget_approval::paused_by_budget_refusal_on_record(
                    state.session_store.as_ref(),
                    &session.id,
                )
                .await);
            }
            Ok(Some(now.session.status))
        }
    }
}

/// An approval of `paused`'s ceiling found that no current cap caps its
/// window in the tripped unit any more (`crate::budget_approval::ceiling_now`):
/// there is nothing to approve. The session is released instead, and the
/// approval answered `409 not_paused_by_budget` saying so; when another cap
/// still blocks it, `409 session_paused_by_budget` naming that cap.
pub(crate) async fn release_uncapped(state: &AppState, paused: &PausedSession) -> ServerError {
    let pause = &paused.pause;
    match Box::pin(admit_continuation(state, &paused.session)).await {
        Ok(status) => crate::budget_approval::refusal(
            StatusCode::CONFLICT,
            NOT_PAUSED_BY_BUDGET,
            format!(
                "no cap limits the {} {} ceiling in {} any more, so there is nothing to approve: \
                 session {} is released without an approval and is {}",
                pause.scope,
                pause.window,
                pause.unit,
                paused.session.id,
                status.unwrap_or_else(|| paused.session.status.clone())
            ),
            None,
        ),
        Err(error) => error,
    }
}
